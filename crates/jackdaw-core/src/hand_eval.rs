//! Poker-hand evaluation: `evaluate_poker_hand` and its helpers (`functions/misc_functions.lua`
//! 376-621) and `G.FUNCS.get_poker_hand_info` (`functions/state_events.lua` 540-569).
//!
//! A literal port: the same passes in the same order, so each poker hand's groups hold the same
//! cards in the same order as in Lua. Jokers' scoring conditions (`next(poker_hands["Pair"])`)
//! and the scoring hand depend on those groups, including Lua's quirks: the downgrades at the
//! end make a full house's "Pair" the three-of-a-kind cards, and exactly two pairs (not three)
//! make Two Pair. Groups are fixed-capacity, so evaluation never allocates.

/// The most cards one evaluation takes.
pub const MAX_CARDS: usize = 16;
const MAX_GROUPS: usize = MAX_CARDS / 2;

/// The twelve poker hands, in Lua `order` (`G.GAME.hands`), best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HandType {
    FlushFive,
    FlushHouse,
    FiveOfAKind,
    StraightFlush,
    FourOfAKind,
    FullHouse,
    Flush,
    Straight,
    ThreeOfAKind,
    TwoPair,
    Pair,
    HighCard,
}

impl HandType {
    pub const ALL: [HandType; 12] = [
        Self::FlushFive,
        Self::FlushHouse,
        Self::FiveOfAKind,
        Self::StraightFlush,
        Self::FourOfAKind,
        Self::FullHouse,
        Self::Flush,
        Self::Straight,
        Self::ThreeOfAKind,
        Self::TwoPair,
        Self::Pair,
        Self::HighCard,
    ];

    /// Index into `G.GAME.hands` order (0 = Flush Five).
    pub fn index(self) -> usize {
        self as usize
    }

    /// The Lua name (`"Flush Five"`, ...).
    pub fn name(self) -> &'static str {
        jackdaw_data::HANDS[self.index()].name
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.name() == name)
    }
}

/// The order `pairs(G.GAME.hands)` visits the hands in: the game's own LuaJIT 2.0.5 on
/// `init_game_object`'s `hands` constructor (G182, `scripts/luajit205_probe.py hands-order`;
/// LuaJIT 2.0 hashes strings without a seed, and Steamodded only rewrites the existing keys).
/// Confirmed live: To Do List's hand matches the game's on every seed tried. The most played
/// hand's tie-break, To Do List and the Orbital Tag depend on it.
pub const PAIRS_ORDER: [HandType; 12] = [
    HandType::FlushHouse,
    HandType::FullHouse,
    HandType::Flush,
    HandType::Pair,
    HandType::HighCard,
    HandType::StraightFlush,
    HandType::Straight,
    HandType::TwoPair,
    HandType::FlushFive,
    HandType::FiveOfAKind,
    HandType::ThreeOfAKind,
    HandType::FourOfAKind,
];

/// Lua's flush-suit order in `get_flush`.
pub const FLUSH_SUITS: [&str; 4] = ["Spades", "Hearts", "Clubs", "Diamonds"];

/// What evaluation needs from a card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvalCard {
    /// `card:get_id()`: the rank id 2-14, or `None` for a Stone card. Lua returns a fresh random
    /// negative id on every call for a Stone card (`card.lua` `Card:get_id`), so it never groups
    /// with another card or joins a straight. (A vampired Stone card reports its rank.)
    pub id: Option<u8>,
    /// `card:is_suit(suit, nil, true)` (the flush test) for each of [`FLUSH_SUITS`], as bits.
    pub flush_suits: u8,
    /// `card:get_nominal()`, compared by `get_highest`.
    pub nominal: f64,
}

/// The most cards a group holds: an x-of-a-kind holds x <= 5, flushes and straights only form
/// in hands of five cards or fewer, and the hands built from two groups (Two Pair, Full House,
/// Flush House, Straight Flush) take at most five positions.
const GROUP_CAP: usize = 5;

/// The evaluation views of a hand, on the stack.
#[derive(Clone, Copy)]
pub struct EvalCards {
    len: usize,
    cards: [EvalCard; MAX_CARDS],
}

impl FromIterator<EvalCard> for EvalCards {
    fn from_iter<I: IntoIterator<Item = EvalCard>>(iter: I) -> EvalCards {
        let blank = EvalCard {
            id: None,
            flush_suits: 0,
            nominal: 0.0,
        };
        let mut out = EvalCards {
            len: 0,
            cards: [blank; MAX_CARDS],
        };
        for c in iter {
            assert!(
                out.len < MAX_CARDS,
                "evaluating more than {MAX_CARDS} cards"
            );
            out.cards[out.len] = c;
            out.len += 1;
        }
        out
    }
}

impl std::ops::Deref for EvalCards {
    type Target = [EvalCard];

    fn deref(&self) -> &[EvalCard] {
        &self.cards[..self.len]
    }
}

/// Positions in the evaluated hand (0-based).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Group {
    idx: [u8; GROUP_CAP],
    len: u8,
}

impl Default for Group {
    fn default() -> Self {
        Self {
            idx: [0; GROUP_CAP],
            len: 0,
        }
    }
}

impl Group {
    fn push(&mut self, i: usize) {
        self.idx[self.len as usize] = i as u8;
        self.len += 1;
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.idx[..self.len as usize]
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn contains(&self, i: usize) -> bool {
        self.as_slice().contains(&(i as u8))
    }
}

impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

/// A poker hand's entry in `evaluate_poker_hand`'s result: a list of groups.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Groups {
    g: [Group; MAX_GROUPS],
    len: u8,
}

impl Groups {
    fn push(&mut self, group: Group) {
        self.g[self.len as usize] = group;
        self.len += 1;
    }

    fn single(group: Group) -> Self {
        let mut gs = Self::default();
        gs.push(group);
        gs
    }

    /// The first `n` groups (Lua's `{t[1], t[2], ..., t[n]}` with trailing nils dropped).
    fn first(&self, n: usize) -> Self {
        let mut gs = *self;
        gs.len = gs.len.min(n as u8);
        gs
    }

    pub fn as_slice(&self) -> &[Group] {
        &self.g[..self.len as usize]
    }

    /// `next(t) ~= nil`.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }
}

impl std::fmt::Debug for Groups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

/// `evaluate_poker_hand(hand)`: every poker hand's groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PokerHands {
    by_type: [Groups; 12],
}

impl PokerHands {
    pub fn get(&self, hand: HandType) -> &Groups {
        &self.by_type[hand.index()]
    }

    /// `next(poker_hands[hand])`: the hand contains this poker hand.
    pub fn contains(&self, hand: HandType) -> bool {
        !self.get(hand).is_empty()
    }

    /// Bitmask of all contained poker hands (`1 << hand.index()`).
    pub(crate) fn mask(&self) -> u16 {
        let mut m = 0u16;
        for h in HandType::ALL {
            if self.contains(h) {
                m |= 1u16 << h.index();
            }
        }
        m
    }

    fn set(&mut self, hand: HandType, groups: Groups) {
        self.by_type[hand.index()] = groups;
    }
}

/// The joker flags that change how hands are formed (`find_joker` on non-debuffed jokers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalFlags {
    /// Four Fingers: flushes and straights need 4 cards.
    pub four_fingers: bool,
    /// Shortcut: straights may skip single ranks.
    pub shortcut: bool,
}

/// `get_X_same(num, hand)` for num 2, 3, 4 and 5 (in that order), from one pass over the hand.
fn get_x_same_all(hand: &[EvalCard]) -> [Groups; 4] {
    let mut ret = [Groups::default(); 4];
    if hand.len() < 2 {
        return ret;
    }
    let mut count = [0u8; 15];
    let mut rank_mask = 0u16;
    let mut max_count = 0u8;
    if hand.len() <= 5 {
        let mut at = [[0u8; 5]; 15];
        for (i, c) in hand.iter().enumerate() {
            if let Some(id) = c.id {
                let id = id as usize;
                let k = count[id] as usize;
                at[id][k] = i as u8;
                let n = count[id] + 1;
                count[id] = n;
                rank_mask |= 1u16 << id;
                if n > max_count {
                    max_count = n;
                }
            }
        }
        if max_count < 2 {
            return ret;
        }
        let top = (max_count as usize).min(5);
        for num in 2..=top {
            let slot = &mut ret[num - 2];
            let mut m = rank_mask;
            while m != 0 {
                let id = (15 - m.leading_zeros()) as usize;
                m &= !(1u16 << id);
                if count[id] as usize == num {
                    let mut g = Group::default();
                    for &i in &at[id][..num] {
                        g.push(usize::from(i));
                    }
                    slot.push(g);
                }
            }
        }
        return ret;
    }
    let mut at = [[0u8; MAX_CARDS]; 15];
    for (i, c) in hand.iter().enumerate() {
        if let Some(id) = c.id {
            let id = id as usize;
            at[id][count[id] as usize] = i as u8;
            let n = count[id] + 1;
            count[id] = n;
            rank_mask |= 1u16 << id;
            if n > max_count {
                max_count = n;
            }
        }
    }
    if max_count < 2 {
        return ret;
    }
    let top = (max_count as usize).min(5);
    for num in 2..=top {
        let slot = &mut ret[num - 2];
        let mut m = rank_mask;
        while m != 0 {
            let id = (15 - m.leading_zeros()) as usize;
            m &= !(1u16 << id);
            if count[id] as usize == num {
                let mut g = Group::default();
                for &i in &at[id][..num] {
                    g.push(usize::from(i));
                }
                slot.push(g);
            }
        }
    }
    ret
}

fn get_flush(hand: &[EvalCard], flags: EvalFlags) -> Groups {
    let need = if flags.four_fingers { 4 } else { 5 };
    if hand.len() > 5 || hand.len() < need {
        return Groups::default();
    }
    if need == 5 {
        let common = hand.iter().fold(0x0Fu8, |m, c| m & c.flush_suits);
        if common == 0 {
            return Groups::default();
        }
        let mut t = Group::default();
        for i in 0..5 {
            t.push(i);
        }
        return Groups::single(t);
    }
    for bit in 0..4 {
        let mut t = Group::default();
        for (i, c) in hand.iter().enumerate() {
            if c.flush_suits & (1 << bit) != 0 {
                t.push(i);
            }
        }
        if t.len() >= need {
            return Groups::single(t);
        }
    }
    Groups::default()
}

fn get_straight(hand: &[EvalCard], flags: EvalFlags) -> Groups {
    let need = if flags.four_fingers { 4 } else { 5 };
    if hand.len() > 5 || hand.len() < need {
        return Groups::default();
    }
    let mut rmask = 0u16;
    for c in hand {
        if let Some(id) = c.id
            && id > 1
            && id < 15
        {
            rmask |= 1u16 << id;
        }
    }
    if (rmask.count_ones() as usize) < need {
        return Groups::default();
    }
    if !flags.shortcut && need == 5 {
        let ext = rmask | ((rmask >> 13) & 2);
        if (ext & (ext >> 1) & (ext >> 2) & (ext >> 3) & (ext >> 4)) == 0 {
            return Groups::default();
        }
    }
    let mut ids = [Group::default(); 15];
    for (i, c) in hand.iter().enumerate() {
        if let Some(id) = c.id
            && id > 1
            && id < 15
        {
            ids[id as usize].push(i);
        }
    }
    let mut t = Group::default();
    let mut straight_length = 0;
    let mut straight = false;
    let mut skipped_rank = false;
    for j in 1..=14usize {
        let rank = if j == 1 { 14 } else { j };
        if !ids[rank].is_empty() {
            straight_length += 1;
            skipped_rank = false;
            for &i in ids[rank].as_slice() {
                t.push(i as usize);
            }
        } else if flags.shortcut && !skipped_rank && j != 14 {
            skipped_rank = true;
        } else {
            straight_length = 0;
            skipped_rank = false;
            if !straight {
                t = Group::default();
            }
            if straight {
                break;
            }
        }
        if straight_length >= need {
            straight = true;
        }
    }
    if straight {
        Groups::single(t)
    } else {
        Groups::default()
    }
}

fn get_highest(hand: &[EvalCard]) -> Groups {
    let mut highest: Option<usize> = None;
    for (i, c) in hand.iter().enumerate() {
        if highest.is_none_or(|h| c.nominal > hand[h].nominal) {
            highest = Some(i);
        }
    }
    match highest {
        Some(h) => {
            let mut g = Group::default();
            g.push(h);
            Groups::single(g)
        }
        None => Groups::default(),
    }
}

fn concat(a: &Group, b: &Group) -> Group {
    let mut g = *a;
    for &i in b.as_slice() {
        g.push(i as usize);
    }
    g
}

/// `evaluate_poker_hand(hand)`.
pub fn evaluate_poker_hand(hand: &[EvalCard], flags: EvalFlags) -> PokerHands {
    assert!(hand.len() <= MAX_CARDS, "evaluating {} cards", hand.len());
    use HandType::*;
    let [p2, p3, p4, p5] = get_x_same_all(hand);
    let flush = get_flush(hand, flags);
    let straight = get_straight(hand, flags);
    let highest = get_highest(hand);

    let mut r = PokerHands::default();
    if !p5.is_empty() && !flush.is_empty() {
        r.set(FlushFive, p5);
    }
    if !p3.is_empty() && !p2.is_empty() && !flush.is_empty() {
        r.set(FlushHouse, Groups::single(concat(&p3.g[0], &p2.g[0])));
    }
    if !p5.is_empty() {
        r.set(FiveOfAKind, p5);
    }
    if !flush.is_empty() && !straight.is_empty() {
        let f = flush.g[0];
        let mut ret = f;
        for &i in straight.g[0].as_slice() {
            if !f.contains(i as usize) {
                ret.push(i as usize);
            }
        }
        r.set(StraightFlush, Groups::single(ret));
    }
    if !p4.is_empty() {
        r.set(FourOfAKind, p4);
    }
    if !p3.is_empty() && !p2.is_empty() {
        r.set(FullHouse, Groups::single(concat(&p3.g[0], &p2.g[0])));
    }
    if !flush.is_empty() {
        r.set(Flush, flush);
    }
    if !straight.is_empty() {
        r.set(Straight, straight);
    }
    if !p3.is_empty() {
        r.set(ThreeOfAKind, p3);
    }
    if p2.len() == 2 || (p3.len() == 1 && p2.len() == 1) {
        let a = p2.g[0];
        let b = if p2.len() >= 2 { p2.g[1] } else { p3.g[0] };
        r.set(TwoPair, Groups::single(concat(&a, &b)));
    }
    if !p2.is_empty() {
        r.set(Pair, p2);
    }
    if !highest.is_empty() {
        r.set(HighCard, highest);
    }
    // Lower hands are rebuilt from the higher ones (misc_functions.lua 512-522).
    if !r.get(FiveOfAKind).is_empty() {
        let g = r.get(FiveOfAKind).first(4);
        r.set(FourOfAKind, g);
    }
    if !r.get(FourOfAKind).is_empty() {
        let g = r.get(FourOfAKind).first(3);
        r.set(ThreeOfAKind, g);
    }
    if !r.get(ThreeOfAKind).is_empty() {
        let g = r.get(ThreeOfAKind).first(2);
        r.set(Pair, g);
    }
    r
}

/// `G.FUNCS.get_poker_hand_info(cards)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandInfo {
    /// The best poker hand; `None` for no cards (Lua's `'NULL'`).
    pub hand: Option<HandType>,
    pub poker_hands: PokerHands,
    /// `scoring_hand`: the best hand's first group.
    pub scoring: Group,
    /// A straight flush whose lowest id is 10 or more ("Royal Flush").
    pub royal: bool,
}

/// `G.FUNCS.get_poker_hand_info(cards)`.
pub fn get_poker_hand_info(hand: &[EvalCard], flags: EvalFlags) -> HandInfo {
    let poker_hands = evaluate_poker_hand(hand, flags);
    let best = HandType::ALL.into_iter().find(|&h| poker_hands.contains(h));
    let scoring = best.map(|h| poker_hands.get(h).g[0]).unwrap_or_default();
    let royal = best == Some(HandType::StraightFlush)
        && scoring
            .as_slice()
            .iter()
            .all(|&i| hand[i as usize].id.is_some_and(|id| id >= 10));
    HandInfo {
        hand: best,
        poker_hands,
        scoring,
        royal,
    }
}

/// Compact result of poker-hand evaluation for scoring: the best hand, a 12-bit containment mask
/// (`1 << hand.index()`), a bitmask over `0..played.len()` of the primary scoring group, and the
/// Royal Flush flag (8 bytes instead of `HandInfo`'s ~596 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HandSummary {
    pub hand: Option<HandType>,
    pub mask: u16,
    pub scoring_mask: u16,
    pub royal: bool,
}

/// Evaluate `cards` (`1..=5`) directly into a [`HandSummary`] using register-only `u16`
/// bit-parallel rank counters and bitmask flush/straight detection. Exact match with
/// [`get_poker_hand_info`] for every hand.
pub(crate) fn get_poker_hand_summary_from_slice(
    cards: &[&crate::card::Card],
    smeared: bool,
    flags: EvalFlags,
) -> HandSummary {
    use HandType::*;
    let n = cards.len();
    debug_assert!((1..=5).contains(&n));

    let mut eval_ids = [0u8; 5];
    let mut m1 = 0u16;
    let mut m2 = 0u16;
    let mut m3 = 0u16;
    let mut m4 = 0u16;
    let mut m5 = 0u16;
    for (i, &c) in cards.iter().enumerate() {
        // Match `eval_cards` -> `Card::get_nominal` panic behavior on accepted snapshots whose
        // played card has no `base`.
        let _ = c.base.as_ref().expect("get_nominal on a playing card");
        let r = c.get_id().unwrap_or(0);
        eval_ids[i] = r;
        let bit = (1u16 << r) & 0x7FFC;
        m5 |= m4 & bit;
        m4 |= m3 & bit;
        m3 |= m2 & bit;
        m2 |= m1 & bit;
        m1 |= bit;
    }

    let need = if flags.four_fingers { 4 } else { 5 };
    let flush_mask: u8 = if n < need {
        0
    } else if need == 5 {
        let mut common = 0x0Fu8;
        for &c in cards {
            common &= c.flush_suits(smeared);
            if common == 0 {
                break;
            }
        }
        if common != 0 { 0x1F } else { 0 }
    } else {
        let mut fs = [0u8; 5];
        for (dst, &c) in fs[..n].iter_mut().zip(cards) {
            *dst = c.flush_suits(smeared);
        }
        let mut found = 0u8;
        for bit in 0..4u8 {
            let sb = 1u8 << bit;
            let mut sm = 0u8;
            for (i, &f) in fs[..n].iter().enumerate() {
                if (f & sb) != 0 {
                    sm |= 1u8 << i;
                }
            }
            if sm.count_ones() as usize >= need {
                found = sm;
                break;
            }
        }
        found
    };

    let straight_mask: u8 = if n < need || (m1.count_ones() as usize) < need {
        0
    } else if !flags.shortcut {
        let ext = m1 | ((m1 >> 13) & 2);
        if need == 5 {
            if (ext & (ext >> 1) & (ext >> 2) & (ext >> 3) & (ext >> 4)) != 0 {
                0x1F
            } else {
                0
            }
        } else {
            let run4 = ext & (ext >> 1) & (ext >> 2) & (ext >> 3);
            if run4 == 0 {
                0
            } else {
                let s_ext = run4 | (run4 << 1) | (run4 << 2) | (run4 << 3);
                let s_ranks = (s_ext & 0x7FFC) | ((s_ext & 2) << 13);
                let mut sm = 0u8;
                for (i, &r) in eval_ids[..n].iter().enumerate() {
                    if (s_ranks & (1u16 << r)) != 0 {
                        sm |= 1u8 << i;
                    }
                }
                sm
            }
        }
    } else {
        let mut s_ranks = 0u16;
        let mut straight_length = 0usize;
        let mut straight = false;
        let mut skipped_rank = false;
        for j in 1..=14usize {
            let rank = if j == 1 { 14 } else { j };
            let rbit = 1u16 << rank;
            if (m1 & rbit) != 0 {
                straight_length += 1;
                skipped_rank = false;
                s_ranks |= rbit;
            } else if !skipped_rank && j != 14 {
                skipped_rank = true;
            } else {
                straight_length = 0;
                skipped_rank = false;
                if !straight {
                    s_ranks = 0;
                }
                if straight {
                    break;
                }
            }
            if straight_length >= need {
                straight = true;
            }
        }
        if straight {
            let mut sm = 0u8;
            for (i, &r) in eval_ids[..n].iter().enumerate() {
                if (s_ranks & (1u16 << r)) != 0 {
                    sm |= 1u8 << i;
                }
            }
            sm
        } else {
            0
        }
    };

    let has_5 = m5 != 0;
    let has_4 = m4 != 0;
    let has_3 = m3 != 0;
    let has_2 = m2 != 0;
    // For n <= 5, `m2` has >= 2 distinct ranks iff the hand is Two Pair (2+2) or Full House (3+2).
    let has_two_pair = (m2 & m2.wrapping_sub(1)) != 0;
    let has_fh = has_3 && has_two_pair;
    let has_flush = flush_mask != 0;
    let has_straight = straight_mask != 0;

    let mut mask = 1u16 << HighCard.index();
    if has_5 && has_flush {
        mask |= 1u16 << FlushFive.index();
    }
    if has_fh && has_flush {
        mask |= 1u16 << FlushHouse.index();
    }
    if has_5 {
        mask |= 1u16 << FiveOfAKind.index();
    }
    if has_flush && has_straight {
        mask |= 1u16 << StraightFlush.index();
    }
    if has_4 {
        mask |= 1u16 << FourOfAKind.index();
    }
    if has_fh {
        mask |= 1u16 << FullHouse.index();
    }
    if has_flush {
        mask |= 1u16 << Flush.index();
    }
    if has_straight {
        mask |= 1u16 << Straight.index();
    }
    if has_3 {
        mask |= 1u16 << ThreeOfAKind.index();
    }
    if has_two_pair {
        mask |= 1u16 << TwoPair.index();
    }
    if has_2 {
        mask |= 1u16 << Pair.index();
    }

    let best = HandType::ALL[mask.trailing_zeros() as usize];
    let scoring_mask: u8 = match best {
        FlushFive | FiveOfAKind | FlushHouse | FullHouse => 0x1F,
        StraightFlush => flush_mask | straight_mask,
        Flush => flush_mask,
        Straight => straight_mask,
        FourOfAKind | ThreeOfAKind | TwoPair | Pair => {
            let target_ranks = match best {
                FourOfAKind => m4,
                ThreeOfAKind => m3,
                _ => m2,
            };
            let mut sm = 0u8;
            for (i, &r) in eval_ids[..n].iter().enumerate() {
                if (target_ranks & (1u16 << r)) != 0 {
                    sm |= 1u8 << i;
                }
            }
            sm
        }
        HighCard => {
            let mut best_i = 0usize;
            let mut best_nom = cards[0].get_nominal(false);
            for (i, c) in cards.iter().enumerate().take(n).skip(1) {
                let nom = c.get_nominal(false);
                if nom > best_nom {
                    best_nom = nom;
                    best_i = i;
                }
            }
            1u8 << best_i
        }
    };
    let royal = best == StraightFlush && {
        let mut all_ten_plus = true;
        let mut sm = scoring_mask;
        while sm != 0 {
            let i = sm.trailing_zeros() as usize;
            sm &= sm - 1;
            if eval_ids[i] < 10 {
                all_ten_plus = false;
                break;
            }
        }
        all_ten_plus
    };
    HandSummary {
        hand: Some(best),
        mask,
        scoring_mask: u16::from(scoring_mask),
        royal,
    }
}

/// Evaluate `cards` directly into a [`HandSummary`] without constructing `EvalCards` or the
/// 588-byte `PokerHands` table. Exact match with [`get_poker_hand_info`] for every hand.
pub(crate) fn get_poker_hand_summary_from_cards(
    cards: crate::area::Cards<'_>,
    smeared: bool,
    flags: EvalFlags,
) -> HandSummary {
    let n = cards.len();
    if n == 0 {
        return HandSummary {
            hand: None,
            mask: 0,
            scoring_mask: 0,
            royal: false,
        };
    }
    if n > 5 {
        let eval_cards: EvalCards = cards
            .iter()
            .map(|c| EvalCard {
                id: c.get_id(),
                flush_suits: c.flush_suits(smeared),
                nominal: c.get_nominal(false),
            })
            .collect();
        let info = get_poker_hand_info(&eval_cards, flags);
        let mut scoring_mask = 0u16;
        for &i in info.scoring.as_slice() {
            scoring_mask |= 1u16 << i;
        }
        return HandSummary {
            hand: info.hand,
            mask: info.poker_hands.mask(),
            scoring_mask,
            royal: info.royal,
        };
    }
    let mut refs: [&crate::card::Card; 5] = [&cards[0]; 5];
    for (i, dst) in refs[1..n].iter_mut().enumerate() {
        *dst = &cards[i + 1];
    }
    get_poker_hand_summary_from_slice(&refs[..n], smeared, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: u8, suit: usize) -> EvalCard {
        EvalCard {
            id: Some(id),
            flush_suits: 1 << suit,
            nominal: f64::from(id),
        }
    }

    #[test]
    fn hand_type_names_follow_lua_order() {
        assert_eq!(HandType::FlushFive.name(), "Flush Five");
        assert_eq!(HandType::HighCard.name(), "High Card");
        assert_eq!(HandType::from_name("Two Pair"), Some(HandType::TwoPair));
    }

    #[test]
    fn full_house_pair_is_the_three_cards() {
        let hand = [card(5, 0), card(5, 1), card(9, 2), card(5, 3), card(9, 0)];
        let info = get_poker_hand_info(&hand, EvalFlags::default());
        assert_eq!(info.hand, Some(HandType::FullHouse));
        assert_eq!(info.scoring.as_slice(), &[0, 1, 3, 2, 4]);
        // Lua rebuilds "Pair" from "Three of a Kind": the three fives, not the nines.
        assert_eq!(
            info.poker_hands.get(HandType::Pair).as_slice()[0].as_slice(),
            &[0, 1, 3]
        );
    }

    #[test]
    fn empty_hand_is_null() {
        let info = get_poker_hand_info(&[], EvalFlags::default());
        assert_eq!(info.hand, None);
        assert!(info.scoring.is_empty());
    }

    #[test]
    fn summary_from_cards_matches_get_poker_hand_info() {
        use crate::area::Cards;
        use crate::card::{Card, CostContext, Rank, Suit};
        use jackdaw_data::centers;

        let mut rng: u64 = 0x51a7_cafe_1234_5678;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let centers_pool = [centers::C_BASE, centers::M_STONE, centers::M_WILD];
        for smeared in [false, true] {
            for four_fingers in [false, true] {
                for shortcut in [false, true] {
                    let flags = EvalFlags {
                        four_fingers,
                        shortcut,
                    };
                    for case in 0..400u32 {
                        let len = (next() % 7) as usize; // 0..=6 cards (tests fast 0..=5 and >5 fallback)
                        let mut cards = Vec::with_capacity(len);
                        for k in 0..len {
                            let suit = Suit::ALL[(next() % 4) as usize];
                            let rank = Rank::ALL[(next() % 13) as usize];
                            let center = centers_pool[(next() % 8).min(2) as usize];
                            let front = crate::card::Base::front_for(suit, rank);
                            let mut c = Card::new(
                                case * 10 + k as u32 + 1,
                                center,
                                Some(front),
                                0.0,
                                &CostContext::default(),
                            );
                            c.debuff = next() % 7 == 0;
                            cards.push(c);
                        }
                        let eval: EvalCards = cards
                            .iter()
                            .map(|c| EvalCard {
                                id: c.get_id(),
                                flush_suits: c.flush_suits(smeared),
                                nominal: c.get_nominal(false),
                            })
                            .collect();
                        let want = get_poker_hand_info(&eval, flags);
                        let got = get_poker_hand_summary_from_cards(
                            Cards::from_slice(&cards),
                            smeared,
                            flags,
                        );
                        let want_mask = want
                            .scoring
                            .as_slice()
                            .iter()
                            .fold(0u16, |acc, &i| acc | (1u16 << i));
                        assert_eq!(got.hand, want.hand);
                        assert_eq!(got.mask, want.poker_hands.mask());
                        assert_eq!(got.scoring_mask, want_mask);
                        assert_eq!(got.royal, want.royal);
                    }
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "get_nominal on a playing card")]
    fn summary_from_cards_panics_on_missing_base_even_with_pair() {
        use crate::area::Cards;
        use crate::card::{Card, CostContext, Rank, Suit};
        use jackdaw_data::centers;

        let f1 = crate::card::Base::front_for(Suit::Spades, Rank::Ace);
        let f2 = crate::card::Base::front_for(Suit::Hearts, Rank::Ace);
        let c1 = Card::new(1, centers::C_BASE, Some(f1), 0.0, &CostContext::default());
        let c2 = Card::new(2, centers::C_BASE, Some(f2), 0.0, &CostContext::default());
        let c3 = Card::new(3, centers::C_BASE, None, 0.0, &CostContext::default());
        let _ = get_poker_hand_summary_from_cards(
            Cards::from_slice(&[c1, c2, c3]),
            false,
            EvalFlags::default(),
        );
    }
}
