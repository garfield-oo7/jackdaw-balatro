//! `Card:calculate_joker(context)` (card.lua:2291-4062): the context a call carries and the
//! dispatch.
//!
//! Lua passes a table with optional keys and branches on the first context flag that is set
//! (`open_booster`, `buying_card`, ..., then the `G.jokers` contexts `before`, `after` and the
//! main step). [`Kind`] is that flag; the other fields are the table's other keys.
//!
//! The shared parts of the function live here: the debuff check, Blueprint and Brainstorm
//! (card.lua:2304-2334), the `getting_sliced` and `blueprint` guards of some branches, and the
//! main step's value-driven rules (Loyalty Card, then any joker's `x_mult`, `t_mult` and
//! `t_chips`, card.lua:3632-3671). Each joker's own branches are one function, found through
//! the batch registries ([`lookup`]); within a call only one context branch can match, so a
//! joker's function matches on [`Ctx::kind`].
//!
//! A joker counts as ported once it has a function (or is listed in [`PASSIVE`]); a step that
//! would consult any other joker is refused as unported.

pub mod api;
mod batch_a;
mod batch_b;
mod batch_c;
mod batch_d;
mod batch_e;

use jackdaw_data::{BlindId, CenterId, CenterSet};

use crate::area::AreaId;
use crate::game::Game;
use crate::hand_eval::HandType;
use crate::scoring::Effect;

/// The context flag `calculate_joker` branches on, in Lua's branch order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    OpenBooster,
    BuyingCard,
    SellingSelf,
    SellingCard,
    RerollShop,
    EndingShop,
    SkipBlind,
    SkippingBooster,
    PlayingCardAdded,
    FirstHandDrawn,
    SettingBlind,
    DestroyingCard,
    CardsDestroyed,
    RemovePlayingCards,
    UsingConsumeable,
    DebuffedHand,
    PreDiscard,
    Discard,
    EndOfRound,
    Individual,
    Repetition,
    OtherJoker,
    /// `cardarea == G.jokers` with `before`.
    Before,
    /// `cardarea == G.jokers` with `after`.
    After,
    /// `cardarea == G.jokers` with neither (`joker_main`).
    JokerMain,
}

/// A `calculate_joker` context table. The card lists borrow from the caller, so building one
/// allocates nothing.
#[derive(Clone, Debug)]
pub struct Ctx<'a> {
    pub kind: Kind,
    pub cardarea: Option<AreaId>,
    pub full_hand: &'a [u32],
    pub scoring_hand: &'a [u32],
    pub scoring_name: Option<HandType>,
    pub poker_hands_mask: u16,
    pub other_card: Option<u32>,
    pub other_joker: Option<u32>,
    pub destroying_card: Option<u32>,
    /// `end_of_round` with `individual`.
    pub individual: bool,
    /// `end_of_round` with `repetition`.
    pub repetition: bool,
    pub game_over: bool,
    /// `pre_discard` from The Hook.
    pub hook: bool,
    /// `remove_playing_cards`'s `removed` and `cards_destroyed`'s `glass_shattered`.
    pub removed: &'a [u32],
    /// `card_effects`: whether each collected effect table is non-empty.
    pub card_effects: &'a [bool],
    /// `setting_blind`'s `blind`.
    pub blind: Option<BlindId>,
    /// `card` (the card bought, sold or added, ...).
    pub card: Option<u32>,
    /// `playing_card_added`'s `cards`.
    pub cards: &'a [u32],
    /// `using_consumeable`'s `consumeable`.
    pub consumeable: Option<u32>,
    /// Blueprint / Brainstorm depth (`context.blueprint`), 0 when not copying.
    pub blueprint: u32,
    /// The first copier (`context.blueprint_card`).
    pub blueprint_card: Option<u32>,
}

impl<'a> Ctx<'a> {
    pub fn new(kind: Kind) -> Ctx<'a> {
        Ctx {
            kind,
            cardarea: None,
            full_hand: &[],
            scoring_hand: &[],
            scoring_name: None,
            poker_hands_mask: 0,
            other_card: None,
            other_joker: None,
            destroying_card: None,
            individual: false,
            repetition: false,
            game_over: false,
            hook: false,
            removed: &[],
            card_effects: &[],
            blind: None,
            card: None,
            cards: &[],
            consumeable: None,
            blueprint: 0,
            blueprint_card: None,
        }
    }

    /// `next(context.poker_hands[hand])`.
    #[inline]
    pub fn has_hand(&self, hand: HandType) -> bool {
        (self.poker_hands_mask & (1u16 << hand.index())) != 0
    }

    /// `context.blueprint_card or self`.
    pub fn source(&self, id: u32) -> u32 {
        self.blueprint_card.unwrap_or(id)
    }
}

/// One joker's branches of `calculate_joker`, for the card with this sort id.
pub type CalcFn = fn(&mut Game, u32, &mut Ctx<'_>) -> Option<Effect>;

/// The ported joker with this center key.
fn lookup(key: &str) -> Option<CalcFn> {
    batch_a::lookup(key)
        .or_else(|| batch_b::lookup(key))
        .or_else(|| batch_c::lookup(key))
        .or_else(|| batch_d::lookup(key))
        .or_else(|| batch_e::lookup(key))
}

/// What `calculate_joker` does for a center, decided once per center.
#[derive(Clone, Copy)]
enum Dispatch {
    Blueprint,
    Brainstorm,
    /// The shared rules only.
    Passive,
    Calc(CalcFn),
    Unported,
}

/// Scoring-phase hooks a joker can react to during `evaluate_play`. Lets `scoring.rs` skip
/// per-card and O(J^2) joker loops when no held joker handles that hook.
pub(crate) const HOOK_BEFORE: u16 = 1 << 0;
pub(crate) const HOOK_REP_PLAY: u16 = 1 << 1;
pub(crate) const HOOK_IND_PLAY: u16 = 1 << 2;
pub(crate) const HOOK_IND_HAND: u16 = 1 << 3;
pub(crate) const HOOK_REP_HAND: u16 = 1 << 4;
pub(crate) const HOOK_OTHER_JOKER: u16 = 1 << 5;
pub(crate) const HOOK_DESTROYING: u16 = 1 << 6;
pub(crate) const HOOK_REMOVE_CARDS: u16 = 1 << 7;
pub(crate) const HOOK_DEBUFFED: u16 = 1 << 8;
pub(crate) const HOOK_AFTER: u16 = 1 << 9;
pub(crate) const HOOK_DISCARD: u16 = 1 << 10;
/// Set for jokers that query `ctx.has_hand` (either in their own handler or via `config.type`).
pub(crate) const HOOK_USES_HANDS: u16 = 1 << 11;
/// Set for jokers that may mutate `GameState`, `Card`, `Rng`, or `Runtime` buffers during
/// `evaluate_play_score_only` (`Before`, `Repetition`, `Individual`, `JokerMain`, `OtherJoker`,
/// `DebuffedHand`). Used by `Game::score_play_with_undo` to guarantee zero state leakage.
pub(crate) const HOOK_MUTATES_SCORE: u16 = 1 << 12;
const HOOK_ALL: u16 = (1 << 13) - 1;

/// Scoring and discard hooks for a joker center key. Any joker not listed only reacts outside
/// scoring/discards or during `JokerMain` (which always runs).
fn score_hooks_for(key: &str) -> u16 {
    match key {
        "j_blueprint" | "j_brainstorm" => HOOK_ALL,
        // Kind::Before (all mutate state during scoring)
        "j_ride_the_bus" | "j_space" | "j_square" | "j_obelisk" | "j_midas_mask" | "j_vampire"
        | "j_dna" | "j_todo_list" => HOOK_BEFORE | HOOK_MUTATES_SCORE,
        "j_runner" | "j_trousers" => HOOK_BEFORE | HOOK_USES_HANDS | HOOK_MUTATES_SCORE,
        "j_superposition" | "j_seance" => HOOK_USES_HANDS | HOOK_MUTATES_SCORE,
        "j_green_joker" => HOOK_BEFORE | HOOK_DISCARD | HOOK_MUTATES_SCORE,
        // Kind::JokerMain mutators (RNG, consumable creation, card_mut)
        "j_loyalty_card" | "j_misprint" | "j_vagabond" => HOOK_MUTATES_SCORE,
        // Kind::PreDiscard / Kind::Discard
        "j_burnt" | "j_faceless" | "j_mail" | "j_trading" | "j_castle" | "j_hit_the_road"
        | "j_ramen" | "j_yorick" => HOOK_DISCARD,
        // Kind::Repetition (Play)
        "j_hack" | "j_dusk" | "j_sock_and_buskin" | "j_hanging_chad" => HOOK_REP_PLAY,
        "j_selzer" => HOOK_REP_PLAY | HOOK_AFTER,
        // Kind::Repetition (Hand)
        "j_mime" => HOOK_REP_HAND,
        // Kind::Individual (Play) — non-mutating
        "j_greedy_joker" | "j_lusty_joker" | "j_wrathful_joker" | "j_gluttenous_joker"
        | "j_fibonacci" | "j_scary_face" | "j_even_steven" | "j_odd_todd" | "j_scholar"
        | "j_photograph" | "j_ancient" | "j_walkie_talkie" | "j_smiley" | "j_arrowhead"
        | "j_onyx_agate" | "j_idol" | "j_triboulet" => HOOK_IND_PLAY,
        // Kind::Individual (Play) — mutating (card_mut / rng / buffer_dollars / consumeable_buffer)
        "j_8_ball" | "j_business" | "j_hiker" | "j_lucky_cat" | "j_ticket" | "j_rough_gem"
        | "j_bloodstone" | "j_wee" => HOOK_IND_PLAY | HOOK_MUTATES_SCORE,
        // Kind::Individual (Hand) — non-mutating
        "j_shoot_the_moon" | "j_baron" | "j_raised_fist" => HOOK_IND_HAND,
        // Kind::Individual (Hand) — mutating
        "j_reserved_parking" => HOOK_IND_HAND | HOOK_MUTATES_SCORE,
        // Kind::OtherJoker
        "j_baseball" => HOOK_OTHER_JOKER,
        // Kind::DestroyingCard
        "j_sixth_sense" => HOOK_DESTROYING,
        // Kind::RemovePlayingCards
        "j_glass" | "j_caino" => HOOK_REMOVE_CARDS,
        // Kind::DebuffedHand (pay_during mutates dollar_buffer / queue)
        "j_matador" => HOOK_DEBUFFED | HOOK_MUTATES_SCORE,
        // Kind::After
        "j_ice_cream" => HOOK_AFTER,
        _ => 0,
    }
}

/// Undo classification for jokers that set `HOOK_BEFORE | HOOK_MUTATES_SCORE`, allowing
/// `Game::score_play_with_plan` to run in-place and restore only the tiny scalar fields mutated
/// during `evaluate_play_score_only` instead of cloning the full `Game`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoKind {
    Clean,
    Mult,
    XMult,
    ExtraChips,
    Loyalty,
    QueueOnly,
    PlayedPerma,
    RollBoundOnly,
    Copy,
    Irreversible,
}

pub(crate) fn center_undo_kind(center: CenterId) -> UndoKind {
    let hooks = center_score_hooks(center);
    if (hooks & (HOOK_BEFORE | HOOK_MUTATES_SCORE)) == 0 {
        return UndoKind::Clean;
    }
    match center.key() {
        "j_ride_the_bus" | "j_green_joker" | "j_trousers" => UndoKind::Mult,
        "j_obelisk" | "j_lucky_cat" => UndoKind::XMult,
        "j_square" | "j_runner" | "j_wee" => UndoKind::ExtraChips,
        "j_loyalty_card" => UndoKind::Loyalty,
        "j_ticket" | "j_rough_gem" | "j_todo_list" | "j_matador" | "j_superposition"
        | "j_seance" | "j_vagabond" => UndoKind::QueueOnly,
        "j_hiker" => UndoKind::PlayedPerma,
        "j_misprint" | "j_bloodstone" | "j_business" | "j_reserved_parking" | "j_space"
        | "j_8_ball" => UndoKind::RollBoundOnly,
        "j_blueprint" | "j_brainstorm" => UndoKind::Copy,
        _ => UndoKind::Irreversible,
    }
}

/// Precomputed `config.type` requirement for [`Game::joker_main_shared`], eliminating per-combo
/// `config("type")` + `HandType::from_name` linear string scans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandTypeReq {
    /// No `config.type` (or empty string): `type_ok(any)` is `any`.
    Empty,
    /// Valid `HandType` name in `config.type`: `type_ok(_)` is `ctx.has_hand(h)`.
    Hand(HandType),
    /// Non-empty unrecognized `config.type`: `type_ok(_)` is always `false`.
    Invalid,
}

/// [`Dispatch`], scoring hook mask, and precomputed `config.type` requirement, by center index.
static DISPATCH: std::sync::LazyLock<Vec<(Dispatch, u16, HandTypeReq)>> =
    std::sync::LazyLock::new(|| {
        jackdaw_data::CENTERS
            .iter()
            .map(|c| {
                if c.set != CenterSet::Joker {
                    return (Dispatch::Passive, 0, HandTypeReq::Empty);
                }
                let req = match c.config("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "" => HandTypeReq::Empty,
                    s => match HandType::from_name(s) {
                        Some(h) => HandTypeReq::Hand(h),
                        None => HandTypeReq::Invalid,
                    },
                };
                let uses_hands = if matches!(req, HandTypeReq::Hand(_)) {
                    HOOK_USES_HANDS
                } else {
                    0
                };
                match c.key {
                    "j_blueprint" => (Dispatch::Blueprint, HOOK_ALL, req),
                    "j_brainstorm" => (Dispatch::Brainstorm, HOOK_ALL, req),
                    key if PASSIVE.contains(&key) => {
                        (Dispatch::Passive, score_hooks_for(key) | uses_hands, req)
                    }
                    key => match lookup(key) {
                        Some(f) => (Dispatch::Calc(f), score_hooks_for(key) | uses_hands, req),
                        None => (Dispatch::Unported, HOOK_ALL, req),
                    },
                }
            })
            .collect()
    });

fn dispatch(center: CenterId) -> Dispatch {
    DISPATCH[usize::from(center.0)].0
}

#[inline]
pub(crate) fn center_score_hooks(center: CenterId) -> u16 {
    DISPATCH[usize::from(center.0)].1
}

#[inline]
fn center_hand_type_req(center: CenterId) -> HandTypeReq {
    DISPATCH[usize::from(center.0)].2
}

/// Jokers with no branch of their own in `calculate_joker`: their effects are passive
/// (`add_to_deck`, hand evaluation flags, prices, rerolls, ...) or the shared rules here.
pub const PASSIVE: &[&str] = &[
    // The main step's shared rules: Loyalty Card, then `t_mult`, `t_chips`, or `x_mult` with a
    // hand type.
    "j_loyalty_card",
    "j_jolly",
    "j_zany",
    "j_mad",
    "j_crazy",
    "j_droll",
    "j_sly",
    "j_wily",
    "j_clever",
    "j_devious",
    "j_crafty",
    "j_duo",
    "j_trio",
    "j_family",
    "j_order",
    "j_tribe",
    // `add_to_deck` / `remove_from_deck` (card.lua:564-700).
    "j_juggler",
    "j_drunkard",
    "j_merry_andy",
    "j_troubadour",
    "j_credit_card",
    "j_chaos",
    "j_oops",
    "j_to_the_moon",
    "j_astronomer",
    // `calculate_dollar_bonus` (card.lua:1655-1679).
    "j_golden",
    "j_cloud_9",
    "j_satellite",
    "j_delayed_grat",
    // Hand evaluation and pools.
    "j_four_fingers",
    "j_shortcut",
    "j_smeared",
    "j_pareidolia",
    "j_splash",
    "j_ring_master",
];

/// Whether every effect of the joker with this center key is ported.
pub fn is_ported(key: &str) -> bool {
    jackdaw_data::center_by_key(key).is_some_and(|c| !matches!(dispatch(c), Dispatch::Unported))
}

/// The center keys of the ported jokers, in center order.
pub fn ported() -> Vec<&'static str> {
    jackdaw_data::CENTERS
        .iter()
        .filter(|c| c.set == CenterSet::Joker && is_ported(c.key))
        .map(|c| c.key)
        .collect()
}

impl Game {
    /// `playing_card_joker_effects(cards)` (misc_functions.lua:1580-1584): every joker sees the
    /// playing cards just added to the deck.
    pub fn playing_card_joker_effects(&mut self, cards: &[u32]) {
        for j in self.joker_ids() {
            let mut ctx = Ctx::new(Kind::PlayingCardAdded);
            ctx.cards = cards;
            self.calculate_joker(j, &mut ctx);
        }
    }

    /// `card:calculate_joker(context)` for any card.
    pub(crate) fn calculate_joker(&mut self, id: u32, ctx: &mut Ctx<'_>) -> Option<Effect> {
        let card = self.gs.areas.joker_card(id)?;
        if card.debuff {
            return None;
        }
        match card.set() {
            CenterSet::Planet => self.observatory(id, ctx),
            CenterSet::Joker => self.calculate_joker_card(id, ctx),
            _ => None,
        }
    }

    /// Observatory: a held Planet multiplies its own hand (card.lua:2293-2302).
    fn observatory(&self, id: u32, ctx: &Ctx<'_>) -> Option<Effect> {
        let card = self.gs.areas.joker_card(id)?;
        let hand = card
            .center()
            .config("hand_type")
            .and_then(|v| v.as_str())
            .and_then(HandType::from_name);
        if ctx.kind == Kind::JokerMain
            && self
                .gs
                .sets
                .used_vouchers
                .contains(jackdaw_data::centers::V_OBSERVATORY)
            && hand == ctx.scoring_name
        {
            let x = jackdaw_data::centers::V_OBSERVATORY
                .get()
                .config_num("extra")
                .expect("Observatory's multiplier");
            return Some(Effect {
                xmult_mod: Some(x),
                message: true,
                ..Effect::default()
            });
        }
        None
    }

    /// The joker part of `calculate_joker` (card.lua:2303-4060).
    fn calculate_joker_card(&mut self, id: u32, ctx: &mut Ctx<'_>) -> Option<Effect> {
        let card = self.gs.areas.joker_card(id)?;
        let key = card.center.key();
        let sliced = card.getting_sliced;
        let what = dispatch(card.center);
        // Blueprint copies the joker to its right, Brainstorm the leftmost one.
        let copied = match what {
            Dispatch::Blueprint => {
                let jokers = self.gs.areas.jokers();
                jokers
                    .iter()
                    .position(|c| c.sort_id == id)
                    .and_then(|i| jokers.get(i + 1))
                    .map(|c| c.sort_id)
            }
            Dispatch::Brainstorm => self.gs.areas.jokers().first().map(|c| c.sort_id),
            _ => None,
        };
        if let Some(other) = copied.filter(|&o| o != id) {
            ctx.blueprint += 1;
            ctx.blueprint_card = Some(ctx.blueprint_card.unwrap_or(id));
            if ctx.blueprint as usize > self.gs.areas.jokers().len() + 1 {
                return None;
            }
            if let Some(mut ret) = self.calculate_joker(other, ctx) {
                ret.card = ctx.blueprint_card;
                return Some(ret);
            }
        }
        match ctx.kind {
            Kind::SettingBlind | Kind::PlayingCardAdded if sliced => return None,
            Kind::EndOfRound if !ctx.individual && !ctx.repetition && ctx.blueprint > 0 => {
                return None;
            }
            Kind::JokerMain => {
                if let Some(e) = self.joker_main_shared(id, ctx) {
                    return Some(e);
                }
            }
            _ => {}
        }
        match what {
            Dispatch::Calc(f) => f(self, id, ctx),
            Dispatch::Unported => {
                self.unported(&format!("joker {key}"));
                None
            }
            _ => None,
        }
    }

    /// The start of the main step (card.lua:3632-3671): Loyalty Card, then the rules every
    /// joker passes through by its ability values.
    fn joker_main_shared(&mut self, id: u32, ctx: &Ctx<'_>) -> Option<Effect> {
        let card = self.gs.areas.joker_card(id)?;
        let name = card.name();
        if name == "Loyalty Card" {
            return self.loyalty_card(id, ctx);
        }
        let a = &card.ability;
        let req = center_hand_type_req(card.center);
        let type_ok = |any: bool| match req {
            HandTypeReq::Hand(h) => ctx.has_hand(h),
            HandTypeReq::Empty => any,
            HandTypeReq::Invalid => false,
        };
        if name != "Seeing Double" && a.x_mult > 1.0 && type_ok(true) {
            return Some(Effect {
                xmult_mod: Some(a.x_mult),
                message: true,
                ..Effect::default()
            });
        }
        if a.t_mult > 0.0 && type_ok(false) {
            return Some(Effect {
                mult_mod: Some(a.t_mult),
                message: true,
                ..Effect::default()
            });
        }
        if a.t_chips > 0.0 && type_ok(false) {
            return Some(Effect {
                chip_mod: Some(a.t_chips),
                message: true,
                ..Effect::default()
            });
        }
        None
    }

    /// Loyalty Card (card.lua:3632-3652): every `every + 1` hands it gives `Xmult`. Without a
    /// Blueprint the shared rules still run after it when it returns nothing.
    fn loyalty_card(&mut self, id: u32, ctx: &Ctx<'_>) -> Option<Effect> {
        let hands_played = self.gs.hands_played;
        let card = self.gs.areas.card_mut(id)?;
        let t = card.ability.extra.table()?;
        let every = t.num("every")?;
        let xmult = t.num("Xmult")?;
        let remaining = crate::lua::modulo(
            every - 1.0 - (hands_played - card.ability.hands_played_at_create),
            every + 1.0,
        );
        card.ability.loyalty_remaining = crate::card::OptF64::some(remaining);
        // Its next hand gives the x mult: it shakes until then (card.lua:3643-3645).
        if remaining == 0.0 && ctx.blueprint == 0 {
            card.juice = true;
        }
        if remaining == every {
            return Some(Effect {
                xmult_mod: Some(xmult),
                message: true,
                ..Effect::default()
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_hooks_match_all_joker_keys() {
        // Every key listed in `score_hooks_for` must be a real joker center in jackdaw-data.
        const HOOKED_KEYS: &[&str] = &[
            "j_blueprint",
            "j_brainstorm",
            "j_ride_the_bus",
            "j_space",
            "j_runner",
            "j_square",
            "j_trousers",
            "j_green_joker",
            "j_obelisk",
            "j_midas_mask",
            "j_vampire",
            "j_dna",
            "j_todo_list",
            "j_hack",
            "j_dusk",
            "j_sock_and_buskin",
            "j_hanging_chad",
            "j_selzer",
            "j_mime",
            "j_greedy_joker",
            "j_lusty_joker",
            "j_wrathful_joker",
            "j_gluttenous_joker",
            "j_8_ball",
            "j_fibonacci",
            "j_scary_face",
            "j_even_steven",
            "j_odd_todd",
            "j_scholar",
            "j_business",
            "j_hiker",
            "j_photograph",
            "j_lucky_cat",
            "j_ancient",
            "j_walkie_talkie",
            "j_smiley",
            "j_ticket",
            "j_rough_gem",
            "j_bloodstone",
            "j_arrowhead",
            "j_onyx_agate",
            "j_idol",
            "j_triboulet",
            "j_wee",
            "j_shoot_the_moon",
            "j_baron",
            "j_reserved_parking",
            "j_raised_fist",
            "j_baseball",
            "j_sixth_sense",
            "j_glass",
            "j_caino",
            "j_matador",
            "j_ice_cream",
            "j_burnt",
            "j_faceless",
            "j_mail",
            "j_trading",
            "j_castle",
            "j_hit_the_road",
            "j_ramen",
            "j_yorick",
            "j_loyalty_card",
            "j_misprint",
            "j_vagabond",
            "j_superposition",
            "j_seance",
        ];
        for &key in HOOKED_KEYS {
            let c = jackdaw_data::center_by_key(key)
                .unwrap_or_else(|| panic!("unknown joker key {key:?} in score_hooks_for"));
            assert_eq!(c.get().set, CenterSet::Joker, "{key} is not a joker");
            assert_ne!(center_score_hooks(c), 0, "{key} has zero hooks");
        }
        // Every non-zero scoring/discard hook entry in DISPATCH for ported jokers must be in
        // HOOKED_KEYS (excluding HOOK_USES_HANDS which is derived from `config.type` too).
        // Non-joker centers must always report zero hooks so held consumables never disable fast paths.
        for (i, c) in jackdaw_data::CENTERS.iter().enumerate() {
            let id = CenterId(i as u16);
            let h = center_score_hooks(id);
            if c.set != CenterSet::Joker {
                assert_eq!(h, 0, "non-joker center {} has non-zero hooks {h:#x}", c.key);
                continue;
            }
            if (h & !HOOK_USES_HANDS) != 0 {
                assert!(
                    HOOKED_KEYS.contains(&c.key),
                    "hooked joker {} missing from HOOKED_KEYS",
                    c.key
                );
            }
            if c.config("type")
                .and_then(|v| v.as_str())
                .is_some_and(|s| HandType::from_name(s).is_some())
            {
                assert_ne!(
                    h & HOOK_USES_HANDS,
                    0,
                    "hand-typed joker {} missing HOOK_USES_HANDS",
                    c.key
                );
            }
        }
        for key in [
            "j_superposition",
            "j_seance",
            "j_runner",
            "j_trousers",
            "j_blueprint",
            "j_brainstorm",
        ] {
            let c = jackdaw_data::center_by_key(key).unwrap();
            assert_ne!(
                center_score_hooks(c) & HOOK_USES_HANDS,
                0,
                "{key} missing HOOK_USES_HANDS"
            );
        }
        // `Ctx` keeps only public fields so struct-update syntax remains valid downstream.
        let ctx = Ctx {
            hook: true,
            ..Ctx::new(Kind::PreDiscard)
        };
        assert!(ctx.hook);
    }
}
