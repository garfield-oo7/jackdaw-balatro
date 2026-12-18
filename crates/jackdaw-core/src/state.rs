//! The run state: Lua's `G.GAME` plus the card areas, in typed form.
//!
//! Field names follow `G.GAME` (and the canonical snapshot schema, `docs/snapshot-schema.md`).
//! Lua numbers are `f64` throughout, so arithmetic and overflow behave as in the game.

use std::collections::BTreeMap;

use jackdaw_data::{BlindId, CenterId, TagId};

use crate::card::{Card, Rank, Suit};
use crate::hand_eval::HandType;
use crate::rng::Rng;

/// `Clone` for a struct, field by field, with a `clone_from` that clones each field into the
/// old one: vectors and tables keep their allocations, so copying a run into a game that held
/// one allocates little. A field missing from the list fails to build `clone`.
macro_rules! clone_fields {
    ($ty:ident { $($field:ident),* $(,)? }) => {
        impl Clone for $ty {
            fn clone(&self) -> Self {
                $ty { $($field: self.$field.clone()),* }
            }

            fn clone_from(&mut self, source: &Self) {
                $(self.$field.clone_from(&source.$field);)*
            }
        }
    };
}

pub(crate) use clone_fields;

/// The game phase (the engine's view of `G.STATE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    BlindSelect,
    SelectingHand,
    RoundEval,
    Shop,
    PackOpening,
    GameOver,
}

impl Phase {
    pub const ALL: [Phase; 6] = [
        Phase::BlindSelect,
        Phase::SelectingHand,
        Phase::RoundEval,
        Phase::Shop,
        Phase::PackOpening,
        Phase::GameOver,
    ];

    /// The snapshot name (`"blind_select"`, ...).
    pub fn name(self) -> &'static str {
        match self {
            Phase::BlindSelect => "blind_select",
            Phase::SelectingHand => "selecting_hand",
            Phase::RoundEval => "round_eval",
            Phase::Shop => "shop",
            Phase::PackOpening => "pack_opening",
            Phase::GameOver => "game_over",
        }
    }

    pub fn from_name(name: &str) -> Option<Phase> {
        Phase::ALL.into_iter().find(|p| p.name() == name)
    }
}

/// One of the ante's three blinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BlindSlot {
    Small,
    Big,
    Boss,
}

impl BlindSlot {
    pub const ALL: [BlindSlot; 3] = [BlindSlot::Small, BlindSlot::Big, BlindSlot::Boss];

    pub fn name(self) -> &'static str {
        match self {
            BlindSlot::Small => "Small",
            BlindSlot::Big => "Big",
            BlindSlot::Boss => "Boss",
        }
    }

    pub fn from_name(name: &str) -> Option<BlindSlot> {
        BlindSlot::ALL.into_iter().find(|b| b.name() == name)
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// `G.hand.config.sort`: the order every automatic hand sort uses (cardarea.lua:577-590). The
/// sort buttons set it (button_callbacks.lua:36-48).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HandSort {
    /// By `get_nominal()`, descending (the default).
    #[default]
    Desc,
    /// By `get_nominal('suit')`, descending.
    SuitDesc,
}

impl HandSort {
    pub fn name(self) -> &'static str {
        match self {
            HandSort::Desc => "desc",
            HandSort::SuitDesc => "suit desc",
        }
    }

    pub fn from_name(name: &str) -> Option<HandSort> {
        [HandSort::Desc, HandSort::SuitDesc]
            .into_iter()
            .find(|s| s.name() == name)
    }
}

/// A value from a dynamic Lua table (`G.GAME.modifiers`, `G.GAME.pool_flags`).
#[derive(Clone, Debug, PartialEq)]
pub enum LuaValue {
    Bool(bool),
    Num(f64),
    Str(String),
    Table(BTreeMap<String, LuaValue>),
}

impl LuaValue {
    pub fn truthy(&self) -> bool {
        !matches!(self, LuaValue::Bool(false))
    }

    pub fn as_num(&self) -> Option<f64> {
        match self {
            LuaValue::Num(x) => Some(*x),
            _ => None,
        }
    }

    fn bits_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (LuaValue::Bool(a), LuaValue::Bool(b)) => a == b,
            (LuaValue::Num(a), LuaValue::Num(b)) => a.to_bits() == b.to_bits(),
            (LuaValue::Str(a), LuaValue::Str(b)) => a == b,
            (LuaValue::Table(a), LuaValue::Table(b)) => btree_eq_by(a, b, LuaValue::bits_eq),
            _ => false,
        }
    }
}

fn btree_eq_by<K: Eq, V>(
    a: &BTreeMap<K, V>,
    b: &BTreeMap<K, V>,
    eq: impl Fn(&V, &V) -> bool,
) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((ka, va), (kb, vb))| ka == kb && eq(va, vb))
}

/// `G.GAME.starting_params`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct StartingParams {
    pub dollars: f64,
    pub hand_size: f64,
    pub discards: f64,
    pub hands: f64,
    pub reroll_cost: f64,
    pub joker_slots: f64,
    pub consumable_slots: f64,
    pub ante_scaling: f64,
    pub no_faces: bool,
    pub erratic_suits_and_ranks: bool,
}

/// `G.GAME.round_resets`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RoundResets {
    pub hands: f64,
    pub discards: f64,
    pub reroll_cost: f64,
    pub temp_reroll_cost: Option<f64>,
    pub temp_handsize: Option<f64>,
    pub ante: f64,
    pub blind_ante: f64,
    /// `blind_states[slot]` (`Select`, `Current`, `Upcoming`, `Skipped`, `Defeated`).
    pub blind_states: [&'static str; 3],
    /// `blind_choices[slot]`; the boss is unset before the first ante is rolled.
    pub blind_choices: [Option<BlindId>; 3],
    /// `blind_tags` for Small and Big; `None` when not rolled yet (`blind_tags` absent).
    pub blind_tags: Option<[Option<TagId>; 2]>,
    pub boss_rerolled: bool,
}

impl RoundResets {
    /// The values `blind_states` takes.
    pub const STATES: [&'static str; 6] = [
        "Select", "Current", "Upcoming", "Skipped", "Defeated", "Hide",
    ];

    pub fn blind_state(&self, slot: BlindSlot) -> &'static str {
        self.blind_states[slot.index()]
    }

    pub fn set_blind_state(&mut self, slot: BlindSlot, state: &'static str) {
        self.blind_states[slot.index()] = state;
    }

    pub fn blind_choice(&self, slot: BlindSlot) -> Option<BlindId> {
        self.blind_choices[slot.index()]
    }
}

/// `G.GAME.current_round`.
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentRound {
    pub hands_left: f64,
    pub hands_played: f64,
    pub discards_left: f64,
    pub discards_used: f64,
    pub reroll_cost: f64,
    pub reroll_cost_increase: f64,
    pub free_rerolls: f64,
    pub jokers_purchased: f64,
    /// The ante's shop voucher.
    pub voucher: Option<CenterId>,
    pub most_played_poker_hand: HandType,
    /// The Idol's card this round.
    pub idol_card: (Suit, Rank),
    /// Mail-In Rebate's rank.
    pub mail_card: Rank,
    /// Ancient Joker's suit (unset before the first roll).
    pub ancient_card: Option<Suit>,
    /// Castle's suit.
    pub castle_card: Suit,
}

/// `G.GAME.round_bonus`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RoundBonus {
    pub next_hands: f64,
    pub discards: f64,
}

/// The current blind (`G.GAME.blind`).
#[derive(Clone, Debug, PartialEq)]
pub struct BlindState {
    /// `None` for the empty blind between rounds.
    pub key: Option<BlindId>,
    pub chips: f64,
    pub mult: f64,
    pub dollars: f64,
    pub boss: bool,
    pub disabled: bool,
    pub triggered: bool,
    /// The Fish / Crimson Heart one-shot flag.
    pub prepped: bool,
    /// The Eye: hands already played this round.
    pub eye_hands: Vec<HandType>,
    /// The Mouth: the locked hand.
    pub mouth_hand: Option<HandType>,
    /// The Water: discards it removed.
    pub discards_sub: Option<f64>,
    /// The Needle: hands it removed.
    pub hands_sub: Option<f64>,
}

/// A poker hand's row in `G.GAME.hands`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandState {
    pub level: f64,
    pub chips: f64,
    pub mult: f64,
    pub played: f64,
    pub played_this_round: f64,
    pub visible: bool,
}

const CENTER_WORDS: usize = jackdaw_data::CENTERS.len().div_ceil(64);

/// A set of centers (`G.GAME.used_jokers`, `G.GAME.used_vouchers`), one bit per center.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct CenterBits([u64; CENTER_WORDS]);

impl CenterBits {
    pub fn contains(&self, c: CenterId) -> bool {
        let i = usize::from(c.0);
        self.0[i / 64] & (1 << (i % 64)) != 0
    }

    pub fn insert(&mut self, c: CenterId) {
        let i = usize::from(c.0);
        self.0[i / 64] |= 1 << (i % 64);
    }

    pub fn remove(&mut self, c: CenterId) {
        let i = usize::from(c.0);
        self.0[i / 64] &= !(1 << (i % 64));
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }

    /// The members, in center order.
    pub fn iter(&self) -> impl Iterator<Item = CenterId> + '_ {
        // The set bits of each word, lowest first: center order, skipping empty words.
        self.0.iter().enumerate().flat_map(|(w, &word)| {
            let mut bits = word;
            std::iter::from_fn(move || {
                (bits != 0).then(|| {
                    let i = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    CenterId(i as u16)
                })
            })
        })
    }

    /// The members' keys in key order, as Lua's `pairs` order would never give but the snapshot
    /// lists them.
    pub fn sorted_keys(&self) -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = self.iter().map(CenterId::key).collect();
        keys.sort_unstable();
        keys
    }
}

impl std::fmt::Debug for CenterBits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.sorted_keys()).finish()
    }
}

impl FromIterator<CenterId> for CenterBits {
    fn from_iter<I: IntoIterator<Item = CenterId>>(iter: I) -> CenterBits {
        let mut bits = CenterBits::default();
        for c in iter {
            bits.insert(c);
        }
        bits
    }
}

/// `G.GAME.bosses_used`: how often each boss appeared, by blind index (`None`: no entry).
/// Stored as a presence bitmap plus raw `f64` slots so every `f64` bit pattern (including
/// signed zero and all NaN payloads) is preserved while shrinking the table from 480 B to 248 B.
#[derive(Clone, Copy)]
pub struct BossCounts {
    present: u64,
    vals: [f64; jackdaw_data::BLINDS.len()],
}

impl BossCounts {
    pub fn empty() -> BossCounts {
        const { assert!(jackdaw_data::BLINDS.len() <= 64) };
        BossCounts {
            present: 0,
            vals: [0.0; jackdaw_data::BLINDS.len()],
        }
    }

    pub fn get(&self, b: BlindId) -> Option<f64> {
        let i = usize::from(b.0);
        ((self.present & (1u64 << i)) != 0).then(|| self.vals[i])
    }

    pub fn set(&mut self, b: BlindId, n: f64) {
        let i = usize::from(b.0);
        self.present |= 1u64 << i;
        self.vals[i] = n;
    }

    /// The entries, in blind order.
    pub fn iter(&self) -> impl Iterator<Item = (BlindId, f64)> + '_ {
        self.vals.iter().enumerate().filter_map(|(i, &n)| {
            ((self.present & (1u64 << i)) != 0).then_some((BlindId(i as u8), n))
        })
    }
}

impl PartialEq for BossCounts {
    fn eq(&self, other: &BossCounts) -> bool {
        if self.present != other.present {
            return false;
        }
        let mut m = self.present;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            if self.vals[i] != other.vals[i] {
                return false;
            }
        }
        true
    }
}

impl Default for BossCounts {
    fn default() -> BossCounts {
        BossCounts::empty()
    }
}

impl std::fmt::Debug for BossCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(self.iter().map(|(b, n)| (b.key(), n)))
            .finish()
    }
}

/// `G.GAME.used_jokers` and friends.
#[derive(Debug, PartialEq, Default)]
pub struct Sets {
    /// Every center created this run (`used_jokers` covers all sets).
    pub used_jokers: CenterBits,
    pub used_vouchers: CenterBits,
    /// Challenge bans: centers, tags or blinds.
    pub banned_keys: std::collections::BTreeSet<String>,
    pub pool_flags: BTreeMap<String, LuaValue>,
    /// Times each boss appeared.
    pub bosses_used: BossCounts,
}

/// `G.GAME.consumeable_usage` / `consumeable_usage_total`.
#[derive(Debug, PartialEq, Default)]
pub struct ConsumeableUsage {
    pub by_key: BTreeMap<&'static str, f64>,
    /// `tarot`, `planet`, `spectral`, `tarot_planet`, `all` (empty until the first use).
    pub totals: BTreeMap<String, f64>,
}

impl Clone for ConsumeableUsage {
    fn clone(&self) -> Self {
        ConsumeableUsage {
            by_key: self.by_key.clone(),
            totals: self.totals.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        if !btree_eq_by(&self.by_key, &source.by_key, |a, b| {
            a.to_bits() == b.to_bits()
        }) {
            self.by_key.clone_from(&source.by_key);
        }
        if !btree_eq_by(&self.totals, &source.totals, |a, b| {
            a.to_bits() == b.to_bits()
        }) {
            self.totals.clone_from(&source.totals);
        }
    }
}

pub use crate::area::Areas;

/// An open booster pack.
#[derive(Clone, Debug, PartialEq)]
pub struct PackState {
    /// `Arcana`, `Celestial`, `Spectral`, `Standard`, `Buffoon`.
    pub kind: String,
    pub choices_remaining: f64,
    /// Sort ids of the cards an Arcana/Spectral pack dealt into the hand, still held.
    pub dealt: Vec<u32>,
    /// The phase the pack returns to.
    pub return_phase: Phase,
}

/// A tag in `G.GAME.tags` (`Tag`, tag.lua).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeldTag {
    pub id: TagId,
    /// `self.triggered`: the tag has fired and leaves `G.GAME.tags` with its `yep` / `nope`
    /// events. Every step ends after those events, so a snapshot never holds one.
    pub triggered: bool,
    /// The Orbital Tag's hand (`self.ability.orbital_hand`, tag.lua:101-112).
    pub orbital_hand: Option<HandType>,
}

impl HeldTag {
    pub fn new(id: TagId) -> HeldTag {
        HeldTag {
            id,
            triggered: false,
            orbital_hand: None,
        }
    }
}

/// The last played hand's result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LastScore {
    pub hand_type: HandType,
    pub chips: f64,
    pub mult: f64,
    pub total: f64,
    pub dollars: f64,
    pub debuffed: bool,
}

/// Simulator state with no single `G.GAME` field.
#[derive(Debug, PartialEq, Default)]
pub struct SimState {
    /// The sort id the next card gets.
    pub next_sort_id: u32,
    /// Booster keys queued by tags (Double Tag), opened when the current pack closes.
    pub pending_tag_packs: Vec<CenterId>,
    /// Marble Joker stones joining the bottom of the deck after the next round-start shuffle.
    pub pending_deck_bottom: Vec<Card>,
    pub shop_d6ed: bool,
    /// A Coupon Tag already applied this shop (`G.GAME.shop_free`, tag.lua:448).
    pub shop_free: bool,
    /// Luxury Tax: `G.hand.config.last_poll_size` (cardarea.lua:245).
    pub hand_last_poll_size: f64,
    pub last_blind_was_boss: bool,
    /// What `cash_out` pays (only meaningful in round_eval).
    pub pending_cashout: f64,
    pub last_score: Option<LastScore>,
    /// Every tag awarded this run, minus consumed Double Tags (observation v1 encodes it).
    pub tag_history: Vec<TagId>,
}

/// The whole run.
#[derive(Debug, PartialEq)]
pub struct GameState {
    pub phase: Phase,
    // run
    pub back: CenterId,
    pub stake: f64,
    pub challenge: Option<String>,
    pub win_ante: f64,
    pub won: bool,
    // game scalars
    pub dollars: f64,
    pub chips: f64,
    pub round: f64,
    pub skips: f64,
    pub hands_played: f64,
    pub unused_discards: f64,
    pub interest_cap: f64,
    pub interest_amount: f64,
    pub discount_percent: f64,
    pub inflation: f64,
    pub rental_rate: f64,
    pub bankrupt_at: f64,
    pub base_reroll_cost: f64,
    pub edition_rate: f64,
    pub joker_rate: f64,
    pub tarot_rate: f64,
    pub planet_rate: f64,
    pub spectral_rate: f64,
    pub playing_card_rate: f64,
    pub probabilities_normal: f64,
    /// `G.hand.config.real_card_limit` (the hand size before clamping at 0).
    pub hand_size: f64,
    pub hand_sort: HandSort,
    pub joker_slots: f64,
    pub consumable_slots: f64,
    pub starting_deck_size: f64,
    pub last_tarot_planet: Option<CenterId>,
    pub last_hand_played: Option<HandType>,
    pub pack_size: f64,
    pub ecto_minus: f64,
    pub perishable_rounds: f64,
    pub blind_on_deck: Option<BlindSlot>,
    pub shop_joker_max: f64,
    pub first_shop_buffoon: bool,
    /// `G.GAME.orbital_choices`: ante (as its string key) -> the Orbital Tag hand for the
    /// Small, Big and Boss blind (UI_definitions.lua:1506-1516).
    pub orbital_choices: BTreeMap<String, [HandType; 3]>,
    // tables
    pub starting_params: StartingParams,
    pub modifiers: BTreeMap<String, LuaValue>,
    pub round_resets: RoundResets,
    pub current_round: CurrentRound,
    pub round_bonus: RoundBonus,
    pub blind: Option<BlindState>,
    pub hands: [HandState; 12],
    /// `G.GAME.tags`, in order.
    pub tags: Vec<HeldTag>,
    pub sets: Sets,
    pub consumeable_usage: ConsumeableUsage,
    pub areas: Areas,
    pub pack: Option<PackState>,
    pub rng: Rng,
    pub sim: SimState,
}

impl GameState {
    pub fn hand(&self, hand: HandType) -> &HandState {
        &self.hands[hand.index()]
    }

    pub fn hand_mut(&mut self, hand: HandType) -> &mut HandState {
        &mut self.hands[hand.index()]
    }

    /// `G.GAME.modifiers[key]` when set and truthy.
    pub fn modifier(&self, key: &str) -> Option<&LuaValue> {
        self.modifiers.get(key).filter(|v| v.truthy())
    }

    /// Allocate the next card sort id (`G.sort_id = G.sort_id + 1`).
    pub fn next_sort_id(&mut self) -> u32 {
        let id = self.sim.next_sort_id;
        self.sim.next_sort_id += 1;
        id
    }
}

impl Clone for Sets {
    fn clone(&self) -> Self {
        Sets {
            used_jokers: self.used_jokers,
            used_vouchers: self.used_vouchers,
            banned_keys: self.banned_keys.clone(),
            pool_flags: self.pool_flags.clone(),
            bosses_used: self.bosses_used,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.used_jokers = source.used_jokers;
        self.used_vouchers = source.used_vouchers;
        if self.banned_keys != source.banned_keys {
            self.banned_keys.clone_from(&source.banned_keys);
        }
        if !btree_eq_by(&self.pool_flags, &source.pool_flags, LuaValue::bits_eq) {
            self.pool_flags.clone_from(&source.pool_flags);
        }
        self.bosses_used = source.bosses_used;
    }
}

clone_fields!(SimState {
    next_sort_id,
    pending_tag_packs,
    pending_deck_bottom,
    shop_d6ed,
    shop_free,
    hand_last_poll_size,
    last_blind_was_boss,
    pending_cashout,
    last_score,
    tag_history,
});

impl Clone for GameState {
    fn clone(&self) -> Self {
        GameState {
            phase: self.phase,
            back: self.back,
            stake: self.stake,
            challenge: self.challenge.clone(),
            win_ante: self.win_ante,
            won: self.won,
            dollars: self.dollars,
            chips: self.chips,
            round: self.round,
            skips: self.skips,
            hands_played: self.hands_played,
            unused_discards: self.unused_discards,
            interest_cap: self.interest_cap,
            interest_amount: self.interest_amount,
            discount_percent: self.discount_percent,
            inflation: self.inflation,
            rental_rate: self.rental_rate,
            bankrupt_at: self.bankrupt_at,
            base_reroll_cost: self.base_reroll_cost,
            edition_rate: self.edition_rate,
            joker_rate: self.joker_rate,
            tarot_rate: self.tarot_rate,
            planet_rate: self.planet_rate,
            spectral_rate: self.spectral_rate,
            playing_card_rate: self.playing_card_rate,
            probabilities_normal: self.probabilities_normal,
            hand_size: self.hand_size,
            hand_sort: self.hand_sort,
            joker_slots: self.joker_slots,
            consumable_slots: self.consumable_slots,
            starting_deck_size: self.starting_deck_size,
            last_tarot_planet: self.last_tarot_planet,
            last_hand_played: self.last_hand_played,
            pack_size: self.pack_size,
            ecto_minus: self.ecto_minus,
            perishable_rounds: self.perishable_rounds,
            blind_on_deck: self.blind_on_deck,
            shop_joker_max: self.shop_joker_max,
            first_shop_buffoon: self.first_shop_buffoon,
            orbital_choices: self.orbital_choices.clone(),
            starting_params: self.starting_params.clone(),
            modifiers: self.modifiers.clone(),
            round_resets: self.round_resets.clone(),
            current_round: self.current_round.clone(),
            round_bonus: self.round_bonus.clone(),
            blind: self.blind.clone(),
            hands: self.hands,
            tags: self.tags.clone(),
            sets: self.sets.clone(),
            consumeable_usage: self.consumeable_usage.clone(),
            areas: self.areas.clone(),
            pack: self.pack.clone(),
            rng: self.rng.clone(),
            sim: self.sim.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.phase = source.phase;
        self.back = source.back;
        self.stake = source.stake;
        self.challenge.clone_from(&source.challenge);
        self.win_ante = source.win_ante;
        self.won = source.won;
        self.dollars = source.dollars;
        self.chips = source.chips;
        self.round = source.round;
        self.skips = source.skips;
        self.hands_played = source.hands_played;
        self.unused_discards = source.unused_discards;
        self.interest_cap = source.interest_cap;
        self.interest_amount = source.interest_amount;
        self.discount_percent = source.discount_percent;
        self.inflation = source.inflation;
        self.rental_rate = source.rental_rate;
        self.bankrupt_at = source.bankrupt_at;
        self.base_reroll_cost = source.base_reroll_cost;
        self.edition_rate = source.edition_rate;
        self.joker_rate = source.joker_rate;
        self.tarot_rate = source.tarot_rate;
        self.planet_rate = source.planet_rate;
        self.spectral_rate = source.spectral_rate;
        self.playing_card_rate = source.playing_card_rate;
        self.probabilities_normal = source.probabilities_normal;
        self.hand_size = source.hand_size;
        self.hand_sort = source.hand_sort;
        self.joker_slots = source.joker_slots;
        self.consumable_slots = source.consumable_slots;
        self.starting_deck_size = source.starting_deck_size;
        self.last_tarot_planet = source.last_tarot_planet;
        self.last_hand_played = source.last_hand_played;
        self.pack_size = source.pack_size;
        self.ecto_minus = source.ecto_minus;
        self.perishable_rounds = source.perishable_rounds;
        self.blind_on_deck = source.blind_on_deck;
        self.shop_joker_max = source.shop_joker_max;
        self.first_shop_buffoon = source.first_shop_buffoon;
        if self.orbital_choices != source.orbital_choices {
            self.orbital_choices.clone_from(&source.orbital_choices);
        }
        self.starting_params.clone_from(&source.starting_params);
        if !btree_eq_by(&self.modifiers, &source.modifiers, LuaValue::bits_eq) {
            self.modifiers.clone_from(&source.modifiers);
        }
        self.round_resets.clone_from(&source.round_resets);
        self.current_round.clone_from(&source.current_round);
        self.round_bonus.clone_from(&source.round_bonus);
        self.blind.clone_from(&source.blind);
        self.hands = source.hands;
        self.tags.clone_from(&source.tags);
        self.sets.clone_from(&source.sets);
        self.consumeable_usage.clone_from(&source.consumeable_usage);
        self.areas.clone_from(&source.areas);
        self.pack.clone_from(&source.pack);
        self.rng.clone_from(&source.rng);
        self.sim.clone_from(&source.sim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_from_preserves_signed_zero_bits_in_maps() {
        let spec = crate::run::RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "TEST".into(),
            challenge: None,
        };
        let mut dst = crate::game::Game::new_run(&spec).unwrap().gs;
        dst.consumeable_usage.by_key.insert("c_fool", 0.0);
        dst.consumeable_usage.totals.insert("all".into(), 0.0);
        dst.sets.pool_flags.insert("f".into(), LuaValue::Num(0.0));
        dst.modifiers.insert(
            "m".into(),
            LuaValue::Table(BTreeMap::from([("nested".into(), LuaValue::Num(0.0))])),
        );

        let mut src = dst.clone();
        src.consumeable_usage.by_key.insert("c_fool", -0.0);
        src.consumeable_usage.totals.insert("all".into(), -0.0);
        src.sets.pool_flags.insert("f".into(), LuaValue::Num(-0.0));
        src.modifiers.insert(
            "m".into(),
            LuaValue::Table(BTreeMap::from([("nested".into(), LuaValue::Num(-0.0))])),
        );

        dst.clone_from(&src);
        assert_eq!(
            dst.consumeable_usage.by_key["c_fool"].to_bits(),
            (-0.0f64).to_bits()
        );
        assert_eq!(
            dst.consumeable_usage.totals["all"].to_bits(),
            (-0.0f64).to_bits()
        );
        assert_eq!(
            dst.sets.pool_flags["f"].as_num().unwrap().to_bits(),
            (-0.0f64).to_bits()
        );
        let LuaValue::Table(ref t) = dst.modifiers["m"] else {
            panic!("expected nested table");
        };
        assert_eq!(t["nested"].as_num().unwrap().to_bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn boss_counts_preserves_signed_zero_and_nan_eq() {
        let b = jackdaw_data::blinds::BL_HOOK;
        let mut a = BossCounts::empty();
        a.set(b, -0.0);
        let c = a;
        assert_eq!(c.get(b).unwrap().to_bits(), (-0.0f64).to_bits());
        let mut pos = BossCounts::empty();
        pos.set(b, 0.0);
        assert_eq!(a, pos);
        let mut nan1 = BossCounts::empty();
        nan1.set(b, f64::NAN);
        assert_ne!(nan1, nan1);
        assert_ne!(nan1, BossCounts::empty());
        // Direct Rust callers can also store the sNaN bit pattern OptF64 reserves for None.
        let snan = f64::from_bits(0x7FF4_0000_0000_0001);
        let mut s = BossCounts::empty();
        s.set(b, snan);
        assert_eq!(s.get(b).unwrap().to_bits(), snan.to_bits());
        assert_eq!(s.iter().count(), 1);
        assert_ne!(s, BossCounts::empty());
        assert_ne!(s, s);
    }
}
