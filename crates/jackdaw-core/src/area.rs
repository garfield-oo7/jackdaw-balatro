//! Card areas (`CardArea`, cardarea.lua): the ten areas of [`Areas`] addressed by id, with the
//! gameplay part of the Lua methods.
//!
//! Card identity is the sort id: Lua code holds card references across events, and the port
//! holds sort ids and looks the card up again ([`Areas::card`], [`Areas::locate`]). The cards
//! live in an arena and the areas list their slots, so moving a card between or within areas
//! moves a slot number, never the card.
//!
//! Facing follows Lua: `CardArea:align_cards` turns every card in the deck and the discard pile
//! face down (cardarea.lua:415, 427), and `emplace` turns a face-down card face up when it lands
//! anywhere else unless it stays flipped (cardarea.lua:38). The snapshot writes deck and
//! discard cards as face up, since their facing carries no information there.

use std::sync::Arc;

use crate::card::{Card, Facing};
use crate::rng::{Rng, shuffle};

/// Reorder `items` so that position `k` holds the item that was at `order[k]` (a permutation
/// of the positions). Each cycle of the permutation moves its items once, plus one copy.
pub(crate) fn permute<T: Copy>(items: &mut [T], order: &[usize]) {
    let n = items.len();
    if n <= 64 {
        let mut seen = 0u64;
        for start in 0..n {
            if (seen & (1u64 << start)) != 0 {
                continue;
            }
            let first = items[start];
            let mut k = start;
            loop {
                seen |= 1u64 << k;
                let from = order[k];
                if from == start {
                    items[k] = first;
                    break;
                }
                items[k] = items[from];
                k = from;
            }
        }
        return;
    }
    let mut seen_inline = [false; 256];
    let mut seen_spill = Vec::new();
    let seen: &mut [bool] = if n <= seen_inline.len() {
        &mut seen_inline[..n]
    } else {
        seen_spill.resize(n, false);
        &mut seen_spill
    };
    for start in 0..n {
        if seen[start] {
            continue;
        }
        let first = items[start];
        let mut k = start;
        loop {
            seen[k] = true;
            let from = order[k];
            if from == start {
                items[k] = first;
                break;
            }
            items[k] = items[from];
            k = from;
        }
    }
}

/// The sort ids of an area's cards, kept on the stack for areas of up to [`Ids::INLINE`] cards
/// (the loops over the jokers or the hand run for every scored card).
#[derive(Clone)]
pub struct Ids {
    len: usize,
    inline: [u32; Ids::INLINE],
    spill: Vec<u32>,
}

impl Ids {
    pub const INLINE: usize = 16;

    pub fn push(&mut self, id: u32) {
        if self.len < Ids::INLINE {
            self.inline[self.len] = id;
        } else {
            if self.len == Ids::INLINE {
                self.spill = self.inline.to_vec();
            }
            self.spill.push(id);
        }
        self.len += 1;
    }

    pub fn from_slice(ids: &[u32]) -> Ids {
        let mut out = Ids {
            len: ids.len(),
            inline: [0; Ids::INLINE],
            spill: Vec::new(),
        };
        if ids.len() <= Ids::INLINE {
            out.inline[..ids.len()].copy_from_slice(ids);
        } else {
            out.spill = ids.to_vec();
        }
        out
    }
}

impl std::ops::Deref for Ids {
    type Target = [u32];

    fn deref(&self) -> &[u32] {
        if self.len <= Ids::INLINE {
            &self.inline[..self.len]
        } else {
            &self.spill
        }
    }
}

impl std::ops::DerefMut for Ids {
    fn deref_mut(&mut self) -> &mut [u32] {
        if self.len <= Ids::INLINE {
            &mut self.inline[..self.len]
        } else {
            &mut self.spill
        }
    }
}

impl std::fmt::Debug for Ids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

impl PartialEq for Ids {
    fn eq(&self, other: &Ids) -> bool {
        **self == **other
    }
}

impl<'a> IntoIterator for &'a Ids {
    type Item = &'a u32;
    type IntoIter = std::slice::Iter<'a, u32>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for Ids {
    type Item = u32;
    type IntoIter = IdsIter;

    fn into_iter(self) -> IdsIter {
        let end = self.len;
        IdsIter {
            ids: self,
            at: 0,
            end,
        }
    }
}

/// [`Ids`] by value.
pub struct IdsIter {
    ids: Ids,
    at: usize,
    end: usize,
}

impl Iterator for IdsIter {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.at == self.end {
            return None;
        }
        self.at += 1;
        Some(self.ids[self.at - 1])
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.at;
        (n, Some(n))
    }
}

impl DoubleEndedIterator for IdsIter {
    fn next_back(&mut self) -> Option<u32> {
        if self.at == self.end {
            return None;
        }
        self.end -= 1;
        Some(self.ids[self.end])
    }
}

impl ExactSizeIterator for IdsIter {}

/// The cards [`Areas::draw_cards`] moves.
#[derive(Clone, Copy, Debug)]
pub enum Draw<'a> {
    /// These cards, in this order; a card no longer in the area (or listed twice) is skipped.
    Cards(&'a [u32]),
    /// The area's next cards, one after the other (`CardArea:draw_card_from`): the last card of
    /// a deck or discard pile, else the first.
    Next(usize),
}

/// One of the run's card areas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AreaId {
    Deck,
    Hand,
    Discard,
    Play,
    Jokers,
    Consumables,
    ShopJokers,
    ShopVouchers,
    ShopBooster,
    PackCards,
}

/// `CardArea.config.type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaType {
    Deck,
    Discard,
    Hand,
    Play,
    /// `G.jokers` and `G.consumeables` (game.lua:2235-2245).
    Joker,
    /// The shop's three areas (UI_definitions.lua:638-655).
    Shop,
    /// `G.pack_cards` (UI_definitions.lua:1631).
    Consumeable,
}

impl AreaId {
    pub const ALL: [AreaId; 10] = [
        AreaId::Deck,
        AreaId::Hand,
        AreaId::Discard,
        AreaId::Play,
        AreaId::Jokers,
        AreaId::Consumables,
        AreaId::ShopJokers,
        AreaId::ShopVouchers,
        AreaId::ShopBooster,
        AreaId::PackCards,
    ];

    /// The snapshot name (`Areas::NAMES`).
    pub fn name(self) -> &'static str {
        Areas::NAMES[self as usize]
    }

    pub fn kind(self) -> AreaType {
        match self {
            AreaId::Deck => AreaType::Deck,
            AreaId::Discard => AreaType::Discard,
            AreaId::Hand => AreaType::Hand,
            AreaId::Play => AreaType::Play,
            AreaId::Jokers | AreaId::Consumables => AreaType::Joker,
            AreaId::ShopJokers | AreaId::ShopVouchers | AreaId::ShopBooster => AreaType::Shop,
            AreaId::PackCards => AreaType::Consumeable,
        }
    }

    /// Deck and discard keep their cards face down.
    pub fn face_down(self) -> bool {
        matches!(self.kind(), AreaType::Deck | AreaType::Discard)
    }

    /// Areas that hold playing cards between steps (`G.playing_cards` lives in these).
    pub const PLAYING: [AreaId; 4] = [AreaId::Deck, AreaId::Hand, AreaId::Discard, AreaId::Play];

    /// Every other area: the jokers, consumables, shop and pack.
    pub const NOT_PLAYING: [AreaId; 6] = [
        AreaId::Jokers,
        AreaId::Consumables,
        AreaId::ShopJokers,
        AreaId::ShopVouchers,
        AreaId::ShopBooster,
        AreaId::PackCards,
    ];
}

/// No slot: a sort id no card in an area carries.
const NO_SLOT: u32 = u32::MAX;

/// The area of a free slot.
const FREE: u8 = u8::MAX;

/// How a card lands in area `id` (`CardArea:emplace`, cardarea.lua:32-44): face down in the deck
/// and the discard pile; elsewhere a face-down card turns face up unless it stays flipped, and
/// one that stays flipped in the hand is `wheel_flipped`. A card that goes into the deck is one
/// the player loses track of, so its view epoch goes up.
#[inline]
fn land(card: &mut Card, id: AreaId, stay_flipped: bool) {
    if id.face_down() {
        card.facing = Facing::Back;
        if id == AreaId::Deck {
            card.view_epoch = card.view_epoch.wrapping_add(1);
        }
        return;
    }
    if card.facing == Facing::Back && !stay_flipped {
        card.facing = Facing::Front;
        card.wheel_flipped = false;
    }
    if id == AreaId::Hand && stay_flipped {
        card.wheel_flipped = true;
    }
}

/// The card areas, in area order.
///
/// The cards live in an arena and never move while they stay in an area: each area is a list
/// of arena slots, so drawing, shuffling, sorting and reordering move 4-byte slots instead of
/// whole cards, and a card is found by its sort id in one lookup. A card taken out of its area
/// ([`Areas::remove_card`]) leaves the arena and its slot is reused.
///
/// Equality and `Debug` see the areas' card sequences, not the arena's layout.
const HOME_INLINE: usize = 64;

/// Per-slot area tags, stored inline for arenas up to 64 cards (the common case) so `Areas::clone`
/// skips a heap allocation for `home`.
struct HomeVec {
    len: usize,
    inline: [u8; HOME_INLINE],
    spill: Vec<u8>,
}

impl Default for HomeVec {
    fn default() -> Self {
        HomeVec {
            len: 0,
            inline: [FREE; HOME_INLINE],
            spill: Vec::new(),
        }
    }
}

impl Clone for HomeVec {
    fn clone(&self) -> Self {
        if self.len <= HOME_INLINE {
            HomeVec {
                len: self.len,
                inline: self.inline,
                spill: Vec::new(),
            }
        } else {
            HomeVec {
                len: self.len,
                inline: [FREE; HOME_INLINE],
                spill: self.spill.clone(),
            }
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.len = source.len;
        if source.len <= HOME_INLINE {
            self.inline[..source.len].copy_from_slice(&source.inline[..source.len]);
            self.spill.clear();
        } else {
            self.spill.clone_from(&source.spill);
        }
    }
}

impl HomeVec {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        if self.len <= HOME_INLINE {
            &self.inline[..self.len]
        } else {
            &self.spill
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len <= HOME_INLINE {
            &mut self.inline[..self.len]
        } else {
            &mut self.spill
        }
    }

    #[inline]
    fn push(&mut self, val: u8) {
        if self.len < HOME_INLINE {
            self.inline[self.len] = val;
        } else {
            if self.len == HOME_INLINE {
                self.spill.clear();
                self.spill.reserve(HOME_INLINE * 2);
                self.spill.extend_from_slice(&self.inline);
            }
            self.spill.push(val);
        }
        self.len += 1;
    }

    fn clear(&mut self) {
        self.len = 0;
        self.spill.clear();
    }

    fn resize(&mut self, new_len: usize, val: u8) {
        if new_len <= HOME_INLINE {
            if new_len > self.len {
                self.inline[self.len..new_len].fill(val);
            }
            self.spill.clear();
        } else {
            if self.len <= HOME_INLINE {
                self.spill.clear();
                self.spill.extend_from_slice(&self.inline[..self.len]);
            }
            self.spill.resize(new_len, val);
        }
        self.len = new_len;
    }
}

impl std::ops::Deref for HomeVec {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::ops::DerefMut for HomeVec {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

const LIST_INLINE: usize = 8;

/// An area's slot list: inline up to 8 cards (covers Hand, Play, Jokers, Consumables, Shop,
/// Pack, and small Discard with zero heap allocations) and copy-on-write `Arc<Vec<u32>>` with
/// a logical length for larger areas (Deck, big Discard) so `Clone` and popping from the top
/// of `Deck` allocate nothing.
pub(crate) enum AreaList {
    Inline { len: u8, buf: [u32; LIST_INLINE] },
    Shared { buf: Arc<Vec<u32>>, len: usize },
}

impl Default for AreaList {
    fn default() -> Self {
        AreaList::Inline {
            len: 0,
            buf: [0; LIST_INLINE],
        }
    }
}

impl Clone for AreaList {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            AreaList::Inline { len, buf } => AreaList::Inline {
                len: *len,
                buf: *buf,
            },
            AreaList::Shared { buf, len } => {
                if *len <= LIST_INLINE {
                    let mut out = [0u32; LIST_INLINE];
                    out[..*len].copy_from_slice(&buf[..*len]);
                    AreaList::Inline {
                        len: *len as u8,
                        buf: out,
                    }
                } else {
                    AreaList::Shared {
                        buf: Arc::clone(buf),
                        len: *len,
                    }
                }
            }
        }
    }

    #[inline]
    fn clone_from(&mut self, source: &Self) {
        match source {
            AreaList::Inline { len, buf } => {
                *self = AreaList::Inline {
                    len: *len,
                    buf: *buf,
                };
            }
            AreaList::Shared { buf, len } => {
                if *len <= LIST_INLINE {
                    let mut out = [0u32; LIST_INLINE];
                    out[..*len].copy_from_slice(&buf[..*len]);
                    *self = AreaList::Inline {
                        len: *len as u8,
                        buf: out,
                    };
                } else if let AreaList::Shared {
                    buf: dst_buf,
                    len: dst_len,
                } = self
                    && Arc::ptr_eq(dst_buf, buf)
                {
                    *dst_len = *len;
                } else {
                    *self = AreaList::Shared {
                        buf: Arc::clone(buf),
                        len: *len,
                    };
                }
            }
        }
    }
}

impl AreaList {
    #[inline(always)]
    fn as_slice(&self) -> &[u32] {
        match self {
            AreaList::Inline { len, buf } => &buf[..*len as usize],
            AreaList::Shared { buf, len } => &buf[..*len],
        }
    }

    #[inline(always)]
    fn len(&self) -> usize {
        match self {
            AreaList::Inline { len, .. } => *len as usize,
            AreaList::Shared { len, .. } => *len,
        }
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn make_vec(&mut self, extra: usize) -> &mut Vec<u32> {
        match self {
            AreaList::Inline { len, buf } => {
                let n = *len as usize;
                let mut v = Vec::with_capacity((n + extra).max(16));
                v.extend_from_slice(&buf[..n]);
                *self = AreaList::Shared {
                    buf: Arc::new(v),
                    len: n,
                };
                match self {
                    AreaList::Shared { buf, .. } => Arc::make_mut(buf),
                    AreaList::Inline { .. } => unreachable!(),
                }
            }
            AreaList::Shared { buf, len } => {
                let v = Arc::make_mut(buf);
                v.truncate(*len);
                v
            }
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u32] {
        match self {
            AreaList::Inline { len, buf } => &mut buf[..*len as usize],
            AreaList::Shared { buf, len } => {
                let v = Arc::make_mut(buf);
                v.truncate(*len);
                &mut v[..]
            }
        }
    }

    #[inline]
    fn push(&mut self, val: u32) {
        match self {
            AreaList::Inline { len, buf } if (*len as usize) < LIST_INLINE => {
                buf[*len as usize] = val;
                *len += 1;
            }
            _ => {
                let v = self.make_vec(1);
                v.push(val);
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    #[inline]
    fn insert(&mut self, idx: usize, val: u32) {
        match self {
            AreaList::Inline { len, buf } if (*len as usize) < LIST_INLINE => {
                let n = *len as usize;
                buf.copy_within(idx..n, idx + 1);
                buf[idx] = val;
                *len += 1;
            }
            _ => {
                let v = self.make_vec(1);
                v.insert(idx, val);
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    #[inline]
    fn remove(&mut self, idx: usize) -> u32 {
        match self {
            AreaList::Inline { len, buf } => {
                let n = *len as usize;
                let val = buf[idx];
                buf.copy_within(idx + 1..n, idx);
                *len -= 1;
                val
            }
            AreaList::Shared { buf, len } => {
                let v = Arc::make_mut(buf);
                v.truncate(*len);
                let val = v.remove(idx);
                *len = v.len();
                val
            }
        }
    }

    #[inline]
    fn swap(&mut self, i: usize, j: usize) {
        self.as_mut_slice().swap(i, j);
    }

    #[inline]
    fn clear(&mut self) {
        match self {
            AreaList::Inline { len, .. } => *len = 0,
            AreaList::Shared { len, .. } => *len = 0,
        }
    }

    #[inline]
    fn truncate(&mut self, new_len: usize) {
        match self {
            AreaList::Inline { len, .. } => {
                if new_len < *len as usize {
                    *len = new_len as u8;
                }
            }
            AreaList::Shared { len, .. } => {
                if new_len < *len {
                    *len = new_len;
                }
            }
        }
    }

    #[inline]
    fn extend_from_slice(&mut self, src: &[u32]) {
        if src.is_empty() {
            return;
        }
        match self {
            AreaList::Inline { len, buf } if (*len as usize) + src.len() <= LIST_INLINE => {
                let n = *len as usize;
                buf[n..n + src.len()].copy_from_slice(src);
                *len = (n + src.len()) as u8;
            }
            _ => {
                let v = self.make_vec(src.len());
                v.extend_from_slice(src);
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    #[inline]
    fn extend_rev_slice(&mut self, src: &[u32]) {
        if src.is_empty() {
            return;
        }
        match self {
            AreaList::Inline { len, buf } if (*len as usize) + src.len() <= LIST_INLINE => {
                let mut n = *len as usize;
                for &x in src.iter().rev() {
                    buf[n] = x;
                    n += 1;
                }
                *len = n as u8;
            }
            _ => {
                let v = self.make_vec(src.len());
                v.extend(src.iter().rev().copied());
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    fn extend_iter(&mut self, iter: impl ExactSizeIterator<Item = u32>) {
        let add = iter.len();
        if add == 0 {
            return;
        }
        match self {
            AreaList::Inline { len, buf } if (*len as usize) + add <= LIST_INLINE => {
                let mut n = *len as usize;
                for x in iter {
                    buf[n] = x;
                    n += 1;
                }
                *len = n as u8;
            }
            _ => {
                let v = self.make_vec(add);
                v.extend(iter);
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    fn splice_front(&mut self, iter: impl ExactSizeIterator<Item = u32>) {
        let add = iter.len();
        if add == 0 {
            return;
        }
        match self {
            AreaList::Inline { len, buf } if (*len as usize) + add <= LIST_INLINE => {
                let n = *len as usize;
                buf.copy_within(0..n, add);
                for (i, x) in iter.enumerate() {
                    buf[i] = x;
                }
                *len = (n + add) as u8;
            }
            _ => {
                let v = self.make_vec(add);
                v.splice(0..0, iter);
                let new_len = v.len();
                if let AreaList::Shared { len, .. } = self {
                    *len = new_len;
                }
            }
        }
    }

    fn drain_front(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        match self {
            AreaList::Inline { len, buf } => {
                let n = *len as usize;
                buf.copy_within(count..n, 0);
                *len = (n - count) as u8;
            }
            AreaList::Shared { buf, len } => {
                let v = Arc::make_mut(buf);
                v.truncate(*len);
                v.drain(..count);
                *len = v.len();
            }
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&u32) -> bool) {
        match self {
            AreaList::Inline { len, buf } => {
                let n = *len as usize;
                let mut out = 0usize;
                for i in 0..n {
                    let x = buf[i];
                    if keep(&x) {
                        buf[out] = x;
                        out += 1;
                    }
                }
                *len = out as u8;
            }
            AreaList::Shared { buf, len } => {
                let v = Arc::make_mut(buf);
                v.truncate(*len);
                v.retain(|x| keep(x));
                *len = v.len();
            }
        }
    }
}

/// Bit 63 of `ov_mask`: set if any slot `>= 63` is present in `ov`.
const OV_HIGH: u64 = 1u64 << 63;

/// Maximum sparse overrides held on a shared `cards` arena before materializing.
const OV_LIMIT: usize = 20;

#[inline(always)]
fn ov_bit(slot: usize) -> u64 {
    if slot < 63 { 1u64 << slot } else { OV_HIGH }
}

static EMPTY_OV_SLOTS: [u16; OV_LIMIT] = [0; OV_LIMIT];

#[cold]
#[inline(never)]
fn card_at_slow<'a>(
    cards: &'a [Card],
    ov_slots: &'a [u16; OV_LIMIT],
    ov: &'a [Card],
    slot: usize,
) -> &'a Card {
    if slot < u16::MAX as usize {
        let target = slot as u16;
        let len = ov.len();
        for (i, &s) in ov_slots[..len].iter().enumerate() {
            if s == target {
                return &ov[i];
            }
        }
    }
    &cards[slot]
}

#[inline(always)]
fn card_at_parts<'a>(
    cards: &'a [Card],
    ov_mask: u64,
    ov_slots: &'a [u16; OV_LIMIT],
    ov: &'a [Card],
    slot: usize,
) -> &'a Card {
    if ov_mask != 0 && (ov_mask & ov_bit(slot)) != 0 {
        return card_at_slow(cards, ov_slots, ov, slot);
    }
    &cards[slot]
}

#[derive(Default)]
pub struct Areas {
    /// The cards, by slot (copy-on-write across clones). A free slot holds a stale card no area
    /// lists.
    cards: Arc<Vec<Card>>,
    /// Bitmask of slots overridden in `ov` (0 when `ov` is empty).
    ov_mask: u64,
    /// Slot indices for the active `ov[..ov.len()]` entries, packed in one cache line.
    ov_slots: [u16; OV_LIMIT],
    /// Sparse per-slot mutations applied on top of a shared `cards` arena.
    ov: Vec<Card>,
    /// True if any playing card might have `ability.forced_selection == true`.
    maybe_forced: bool,
    /// Each slot's area (`AreaId as u8`), or `FREE`.
    home: HomeVec,
    /// Free slots, the last freed last.
    free: Vec<u32>,
    /// Each area's cards in order, as slots (`AreaId` order).
    lists: [AreaList; 10],
    /// By sort id: the slot of the area card with it, or `NO_SLOT` (copy-on-write).
    by_sort: Arc<Vec<u32>>,
}

impl Clone for Areas {
    fn clone(&self) -> Self {
        Areas {
            cards: Arc::clone(&self.cards),
            ov_mask: self.ov_mask,
            ov_slots: self.ov_slots,
            ov: if self.ov_mask == 0 {
                Vec::new()
            } else {
                self.ov.clone()
            },
            maybe_forced: self.maybe_forced,
            home: self.home.clone(),
            free: self.free.clone(),
            lists: self.lists.clone(),
            by_sort: Arc::clone(&self.by_sort),
        }
    }

    /// Clones into the old allocations: copying a run into a game that held one allocates
    /// little.
    fn clone_from(&mut self, source: &Self) {
        if !Arc::ptr_eq(&self.cards, &source.cards) {
            self.cards = Arc::clone(&source.cards);
        }
        self.ov_mask = source.ov_mask;
        if source.ov_mask == 0 {
            self.ov.clear();
        } else {
            let n = source.ov.len();
            self.ov_slots[..n].copy_from_slice(&source.ov_slots[..n]);
            self.ov.clone_from(&source.ov);
        }
        self.maybe_forced = source.maybe_forced;
        self.home.clone_from(&source.home);
        self.free.clone_from(&source.free);
        for (a, b) in self.lists.iter_mut().zip(&source.lists) {
            a.clone_from(b);
        }
        if !Arc::ptr_eq(&self.by_sort, &source.by_sort) {
            self.by_sort = Arc::clone(&source.by_sort);
        }
    }
}

impl PartialEq for Areas {
    fn eq(&self, other: &Areas) -> bool {
        AreaId::ALL.iter().all(|&a| self.get(a) == other.get(a))
    }
}

impl std::fmt::Debug for Areas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Areas");
        for a in AreaId::ALL {
            s.field(a.name(), &self.get(a));
        }
        s.finish()
    }
}

/// `0, 1, 2, ...`: the slots of [`Cards::from_slice`].
static IDENTITY: [u32; 1024] = {
    let mut ids = [0u32; 1024];
    let mut i = 0;
    while i < ids.len() {
        ids[i] = i as u32;
        i += 1;
    }
    ids
};

/// A card [`Areas::detach`] took out of its area, to [`Areas::attach`] to one. Dropping it
/// instead leaks its arena slot until the areas are rebuilt.
#[derive(Debug)]
pub struct Detached(u32);

/// An area's cards, in order (or any slice of cards, [`Cards::from_slice`]).
#[derive(Clone, Copy)]
pub struct Cards<'a> {
    slots: &'a [u32],
    arena: &'a [Card],
    ov_mask: u64,
    ov_slots: &'a [u16; OV_LIMIT],
    ov: &'a [Card],
}

impl<'a> Cards<'a> {
    /// A slice of up to 1024 cards seen as an area's.
    pub fn from_slice(cards: &'a [Card]) -> Cards<'a> {
        Cards {
            slots: &IDENTITY[..cards.len()],
            arena: cards,
            ov_mask: 0,
            ov_slots: &EMPTY_OV_SLOTS,
            ov: &[],
        }
    }

    pub fn len(self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(self) -> bool {
        self.slots.is_empty()
    }

    #[inline]
    pub fn get(self, i: usize) -> Option<&'a Card> {
        self.slots
            .get(i)
            .map(|&s| card_at_parts(self.arena, self.ov_mask, self.ov_slots, self.ov, s as usize))
    }

    /// Card `i` (panics past the end).
    #[inline]
    pub fn at(self, i: usize) -> &'a Card {
        card_at_parts(
            self.arena,
            self.ov_mask,
            self.ov_slots,
            self.ov,
            self.slots[i] as usize,
        )
    }

    pub fn first(self) -> Option<&'a Card> {
        self.get(0)
    }

    #[inline]
    pub fn last(self) -> Option<&'a Card> {
        self.slots
            .last()
            .map(|&s| card_at_parts(self.arena, self.ov_mask, self.ov_slots, self.ov, s as usize))
    }

    pub fn iter(self) -> CardsIter<'a> {
        CardsIter {
            slots: self.slots.iter(),
            arena: self.arena,
            ov_mask: self.ov_mask,
            ov_slots: self.ov_slots,
            ov: self.ov,
        }
    }

    pub fn to_vec(self) -> Vec<Card> {
        self.iter().copied().collect()
    }

    /// The first `n` cards (all of them when there are fewer).
    pub fn take(self, n: usize) -> Cards<'a> {
        Cards {
            slots: &self.slots[..n.min(self.slots.len())],
            arena: self.arena,
            ov_mask: self.ov_mask,
            ov_slots: self.ov_slots,
            ov: self.ov,
        }
    }

    /// The cards' sort ids, in order.
    pub fn ids(self) -> Ids {
        let mut ids = Ids::from_slice(&[]);
        for c in self {
            ids.push(c.sort_id);
        }
        ids
    }
}

impl std::ops::Index<usize> for Cards<'_> {
    type Output = Card;

    fn index(&self, i: usize) -> &Card {
        self.at(i)
    }
}

impl<'a> IntoIterator for Cards<'a> {
    type Item = &'a Card;
    type IntoIter = CardsIter<'a>;

    fn into_iter(self) -> CardsIter<'a> {
        self.iter()
    }
}

impl std::fmt::Debug for Cards<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for Cards<'_> {
    fn eq(&self, other: &Cards<'_>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

/// [`Cards::iter`].
#[derive(Clone)]
pub struct CardsIter<'a> {
    slots: std::slice::Iter<'a, u32>,
    arena: &'a [Card],
    ov_mask: u64,
    ov_slots: &'a [u16; OV_LIMIT],
    ov: &'a [Card],
}

impl<'a> Iterator for CardsIter<'a> {
    type Item = &'a Card;

    #[inline]
    fn next(&mut self) -> Option<&'a Card> {
        self.slots
            .next()
            .map(|&s| card_at_parts(self.arena, self.ov_mask, self.ov_slots, self.ov, s as usize))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.slots.size_hint()
    }
}

impl DoubleEndedIterator for CardsIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.slots
            .next_back()
            .map(|&s| card_at_parts(self.arena, self.ov_mask, self.ov_slots, self.ov, s as usize))
    }
}

impl ExactSizeIterator for CardsIter<'_> {}

impl std::iter::FusedIterator for CardsIter<'_> {}

/// An area's cards, in order, to change in place.
pub struct CardsMut<'a> {
    slots: &'a [u32],
    arena: &'a mut [Card],
}

impl<'a> CardsMut<'a> {
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&Card> {
        self.slots.get(i).map(|&s| &self.arena[s as usize])
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut Card> {
        self.slots.get(i).map(|&s| &mut self.arena[s as usize])
    }

    /// Card `i`, for as long as the area is borrowed (panics past the end).
    pub fn into_at(self, i: usize) -> &'a mut Card {
        &mut self.arena[self.slots[i] as usize]
    }

    /// `f` on each card, in order.
    pub fn for_each(self, mut f: impl FnMut(&mut Card)) {
        for &s in self.slots {
            f(&mut self.arena[s as usize]);
        }
    }
}

impl std::ops::Index<usize> for CardsMut<'_> {
    type Output = Card;

    fn index(&self, i: usize) -> &Card {
        &self.arena[self.slots[i] as usize]
    }
}

impl std::ops::IndexMut<usize> for CardsMut<'_> {
    fn index_mut(&mut self, i: usize) -> &mut Card {
        &mut self.arena[self.slots[i] as usize]
    }
}

/// `Areas::deck()`, `Areas::hand()`, ...: an area's cards by name.
macro_rules! area_accessors {
    ($($name:ident $name_mut:ident $id:ident),* $(,)?) => {
        impl Areas {
            $(
                pub fn $name(&self) -> Cards<'_> {
                    self.get(AreaId::$id)
                }

                pub fn $name_mut(&mut self) -> CardsMut<'_> {
                    self.get_mut(AreaId::$id)
                }
            )*
        }
    };
}

area_accessors! {
    deck deck_mut Deck,
    hand hand_mut Hand,
    discard discard_mut Discard,
    play play_mut Play,
    jokers jokers_mut Jokers,
    consumables consumables_mut Consumables,
    shop_jokers shop_jokers_mut ShopJokers,
    shop_vouchers shop_vouchers_mut ShopVouchers,
    shop_booster shop_booster_mut ShopBooster,
    pack_cards pack_cards_mut PackCards,
}

impl Areas {
    pub const NAMES: [&'static str; 10] = [
        "deck",
        "hand",
        "discard",
        "play",
        "jokers",
        "consumables",
        "shop_jokers",
        "shop_vouchers",
        "shop_booster",
        "pack_cards",
    ];

    #[inline(always)]
    fn card_at(&self, slot: usize) -> &Card {
        card_at_parts(&self.cards, self.ov_mask, &self.ov_slots, &self.ov, slot)
    }

    /// Ensure `self.cards` is uniquely owned and has all sparse overrides flushed into it.
    fn materialize_cards(&mut self) -> &mut Vec<Card> {
        let cards = Arc::make_mut(&mut self.cards);
        if self.ov_mask != 0 {
            for (i, card) in self.ov.drain(..).enumerate() {
                cards[self.ov_slots[i] as usize] = card;
            }
            self.ov_mask = 0;
        }
        cards
    }

    #[cold]
    #[inline(never)]
    fn card_slot_mut_slow(&mut self, slot: usize) -> &mut Card {
        if Arc::strong_count(&self.cards) == 1 {
            let cards = self.materialize_cards();
            return &mut cards[slot];
        }
        if slot >= u16::MAX as usize {
            let cards = self.materialize_cards();
            return &mut cards[slot];
        }
        let bit = ov_bit(slot);
        let target = slot as u16;
        let len = self.ov.len();
        if self.ov_mask & bit != 0
            && let Some(pos) = self.ov_slots[..len].iter().position(|&s| s == target)
        {
            return &mut self.ov[pos];
        }
        if len >= OV_LIMIT {
            let cards = self.materialize_cards();
            return &mut cards[slot];
        }
        let copy = self.cards[slot];
        self.ov_slots[len] = target;
        self.ov.push(copy);
        self.ov_mask |= bit;
        &mut self.ov[len]
    }

    #[inline]
    fn card_slot_mut(&mut self, slot: usize) -> &mut Card {
        if self.ov_mask == 0 && Arc::strong_count(&self.cards) == 1 {
            return &mut Arc::make_mut(&mut self.cards)[slot];
        }
        self.card_slot_mut_slow(slot)
    }

    /// If `self.cards` is now uniquely owned, flush any sparse overrides back into it so
    /// subsequent reads and clones take the zero-overlay fast path.
    #[inline]
    pub(crate) fn flush_if_unique(&mut self) {
        if self.ov_mask != 0 && Arc::strong_count(&self.cards) == 1 {
            let cards = Arc::make_mut(&mut self.cards);
            for (i, card) in self.ov.drain(..).enumerate() {
                cards[self.ov_slots[i] as usize] = card;
            }
            self.ov_mask = 0;
        }
    }

    #[inline]
    fn reserve_ov_for(&mut self, needed: usize) {
        if self.ov.len() + needed <= OV_LIMIT {
            if self.ov.is_empty() {
                if self.ov.capacity() < needed {
                    self.ov.reserve_exact(needed);
                }
            } else {
                let extra = needed.saturating_sub(self.ov.capacity() - self.ov.len());
                if extra > 0 {
                    self.ov.reserve_exact(extra);
                }
            }
        }
    }

    pub fn get(&self, id: AreaId) -> Cards<'_> {
        Cards {
            slots: self.lists[id as usize].as_slice(),
            arena: &self.cards,
            ov_mask: self.ov_mask,
            ov_slots: &self.ov_slots,
            ov: &self.ov,
        }
    }

    pub fn get_mut(&mut self, id: AreaId) -> CardsMut<'_> {
        if matches!(
            id,
            AreaId::Deck | AreaId::Hand | AreaId::Discard | AreaId::Play
        ) {
            self.maybe_forced = true;
        }
        self.materialize_cards();
        let arena = Arc::make_mut(&mut self.cards);
        CardsMut {
            slots: self.lists[id as usize].as_slice(),
            arena,
        }
    }

    pub fn by_name(&self, name: &str) -> Option<Cards<'_>> {
        let k = Areas::NAMES.iter().position(|&n| n == name)?;
        Some(self.get(AreaId::ALL[k]))
    }

    /// The cards of the areas `which`, in no particular order (the arena's): for passes whose
    /// order doesn't matter. One sweep over the arena, however the cards are spread.
    pub fn unordered(&self, which: &[AreaId]) -> impl Iterator<Item = &Card> {
        let mask = which.iter().fold(0u16, |m, &a| m | 1 << a as u16);
        let cards = self.cards.as_slice();
        let ov_mask = self.ov_mask;
        let ov_slots = &self.ov_slots;
        let ov = self.ov.as_slice();
        self.home
            .as_slice()
            .iter()
            .enumerate()
            .filter(move |&(_, &h)| h != FREE && mask & (1 << h) != 0)
            .map(move |(slot, _)| card_at_parts(cards, ov_mask, ov_slots, ov, slot))
    }

    /// Every card in an area, in no particular order (the arena's), to change in place: for
    /// changes that don't depend on the order.
    pub fn for_each_card_mut(&mut self, mut f: impl FnMut(AreaId, &mut Card)) {
        self.maybe_forced = true;
        self.materialize_cards();
        let cards = Arc::make_mut(&mut self.cards);
        for (c, &h) in cards.iter_mut().zip(self.home.as_slice()) {
            if h != FREE {
                f(AreaId::ALL[h as usize], c);
            }
        }
    }

    /// Put `card` in a slot of area `id` (not yet in its list).
    fn alloc(&mut self, id: AreaId, card: Card) -> u32 {
        if card.ability.forced_selection {
            self.maybe_forced = true;
        }
        let sort = card.sort_id as usize;
        let slot = match self.free.pop() {
            Some(s) => {
                *self.card_slot_mut(s as usize) = card;
                self.home[s as usize] = id as u8;
                s
            }
            None => {
                let cards = self.materialize_cards();
                cards.push(card);
                let idx = (cards.len() - 1) as u32;
                self.home.push(id as u8);
                idx
            }
        };
        let by_sort = Arc::make_mut(&mut self.by_sort);
        if sort >= by_sort.len() {
            by_sort.resize(sort + 1, NO_SLOT);
        }
        debug_assert_eq!(
            by_sort[sort], NO_SLOT,
            "two cards in the areas with sort id {sort}"
        );
        by_sort[sort] = slot;
        slot
    }

    /// Free `slot` (already out of its list) and return its card.
    fn release(&mut self, slot: u32) -> Card {
        let card = *self.card_at(slot as usize);
        self.home[slot as usize] = FREE;
        self.free.push(slot);
        let by_sort = Arc::make_mut(&mut self.by_sort);
        if let Some(s) = by_sort.get_mut(card.sort_id as usize)
            && *s == slot
        {
            *s = NO_SLOT;
        }
        card
    }

    /// Append `card` to area `id` as it is (no facing change, no alignment): for building
    /// areas.
    pub fn push(&mut self, id: AreaId, card: Card) {
        let slot = self.alloc(id, card);
        self.lists[id as usize].push(slot);
    }

    /// Insert `card` at position `i` of area `id` as it is.
    pub fn insert(&mut self, id: AreaId, i: usize, card: Card) {
        let slot = self.alloc(id, card);
        self.lists[id as usize].insert(i, slot);
    }

    /// Take card `i` out of area `id`.
    pub fn remove(&mut self, id: AreaId, i: usize) -> Card {
        let slot = self.lists[id as usize].remove(i);
        self.release(slot)
    }

    /// Replace area `id`'s cards with `cards`, as they are. Into empty areas (a new run's
    /// deck) the vector becomes the arena, so the cards don't move.
    pub fn set(&mut self, id: AreaId, cards: Vec<Card>) {
        if self.home.iter().all(|&h| h == FREE) {
            let n = cards.len();
            self.maybe_forced = cards.iter().any(|c| c.ability.forced_selection);
            self.ov_mask = 0;
            self.ov.clear();
            let top = cards.iter().map(|c| c.sort_id as usize + 1).max();
            // Room for the sort ids of the cards a run makes later.
            let mut by_sort = Vec::with_capacity(top.unwrap_or(0) + Ids::INLINE * 4);
            by_sort.resize(top.unwrap_or(0), NO_SLOT);
            for (slot, c) in cards.iter().enumerate() {
                let s = &mut by_sort[c.sort_id as usize];
                debug_assert_eq!(
                    *s, NO_SLOT,
                    "two cards in the areas with sort id {}",
                    c.sort_id
                );
                *s = slot as u32;
            }
            self.cards = Arc::new(cards);
            self.home.clear();
            self.home.resize(n, id as u8);
            self.free.clear();
            for l in &mut self.lists {
                l.clear();
            }
            self.lists[id as usize].extend_iter(0..n as u32);
            self.by_sort = Arc::new(by_sort);
            return;
        }
        self.clear(id);
        for c in cards {
            self.push(id, c);
        }
    }

    /// Take every card out of area `id`.
    pub fn clear(&mut self, id: AreaId) {
        let mut list = std::mem::take(&mut self.lists[id as usize]);
        for &slot in list.as_slice() {
            self.release(slot);
        }
        list.clear();
        self.lists[id as usize] = list;
    }

    /// Take every card out of every area.
    pub fn clear_all(&mut self) {
        self.ov_mask = 0;
        self.ov.clear();
        self.maybe_forced = false;
        if let Some(cards) = Arc::get_mut(&mut self.cards) {
            cards.clear();
        } else {
            self.cards = Arc::new(Vec::new());
        }
        self.home.clear();
        self.free.clear();
        for l in &mut self.lists {
            l.clear();
        }
        if let Some(by_sort) = Arc::get_mut(&mut self.by_sort) {
            by_sort.clear();
        } else {
            self.by_sort = Arc::new(Vec::new());
        }
    }

    /// Swap cards `i` and `j` of area `id`.
    pub fn swap(&mut self, id: AreaId, i: usize, j: usize) {
        self.lists[id as usize].swap(i, j);
    }

    /// Move cards between `Hand` and `Deck` in place so `Hand` holds `sort_ids` in that order,
    /// and `Deck` holds the remaining deck cards (in order) followed by the remaining hand cards
    /// (in order). Deck cards entering the hand turn face up (`wheel_flipped = false`); hand cards
    /// entering the deck turn face down (`view_epoch += 1`). Transactional on error.
    pub(crate) fn set_hand_from_deck(&mut self, sort_ids: &[u32]) -> Result<(), String> {
        const MARKED: u8 = u8::MAX - 1;
        let hand_id = AreaId::Hand as u8;
        let deck_id = AreaId::Deck as u8;
        debug_assert_ne!(MARKED, FREE);

        // Validate every sort id before mutating anything.
        for (i, &id) in sort_ids.iter().enumerate() {
            if sort_ids[..i].contains(&id) {
                return Err(format!("card {id} is given twice"));
            }
            let Some(slot) = self.slot_of(id) else {
                return Err(format!("card {id} is not in the hand or the deck"));
            };
            let home = self.home[slot];
            if home != hand_id && home != deck_id {
                return Err(format!("card {id} is not in the hand or the deck"));
            }
        }

        let mut old_hand = std::mem::take(&mut self.lists[AreaId::Hand as usize]);
        let mut old_deck = std::mem::take(&mut self.lists[AreaId::Deck as usize]);

        // Materialize so a board constructed by `debug_set_hand` (often cloned many times by a
        // lookahead scorer) starts with `ov_mask == 0`.
        self.materialize_cards();
        let cards = Arc::make_mut(&mut self.cards);
        for &id in sort_ids {
            let slot = self.by_sort[id as usize] as usize;
            if self.home[slot] == deck_id {
                let c = &mut cards[slot];
                c.facing = Facing::Front;
                c.wheel_flipped = false;
            }
            self.home[slot] = MARKED;
        }
        old_deck.retain(|&s| self.home[s as usize] != MARKED);
        for &s in old_hand.as_slice() {
            if self.home[s as usize] != MARKED {
                let c = &mut cards[s as usize];
                c.facing = Facing::Back;
                // Into the deck: the player's view loses track of it, as with any card there.
                c.view_epoch = c.view_epoch.wrapping_add(1);
                self.home[s as usize] = deck_id;
                old_deck.push(s);
            }
        }

        old_hand.clear();
        for &id in sort_ids {
            let slot = self.by_sort[id as usize] as usize;
            self.home[slot] = hand_id;
            old_hand.push(slot as u32);
        }

        self.lists[AreaId::Hand as usize] = old_hand;
        self.lists[AreaId::Deck as usize] = old_deck;
        Ok(())
    }

    /// Lightweight `set_hand_from_deck` for temporary scoring boards (`Game::debug_set_hand_for_scoring`):
    /// updates `Hand`, `Deck`, and `home` without materializing the shared `cards` arena or
    /// mutating `facing`/`wheel_flipped`/`view_epoch` (none of which affect play scoring).
    pub(crate) fn set_hand_from_deck_for_scoring(
        &mut self,
        sort_ids: &[u32],
    ) -> Result<(), String> {
        const MARKED: u8 = u8::MAX;
        let hand_id = AreaId::Hand as u8;
        let deck_id = AreaId::Deck as u8;

        for (k, &id) in sort_ids.iter().enumerate() {
            let slot = self.by_sort.get(id as usize).copied().unwrap_or(NO_SLOT);
            if slot == NO_SLOT {
                return Err(format!("card {id} is not in the hand or deck"));
            }
            let h = self.home[slot as usize];
            if h != hand_id && h != deck_id {
                return Err(format!("card {id} is not in the hand or deck"));
            }
            if sort_ids[..k].contains(&id) {
                return Err(format!("card {id} listed twice"));
            }
        }

        let mut old_hand = std::mem::take(&mut self.lists[AreaId::Hand as usize]);
        let mut old_deck = std::mem::take(&mut self.lists[AreaId::Deck as usize]);

        for &id in sort_ids {
            let slot = self.by_sort[id as usize] as usize;
            self.home[slot] = MARKED;
        }
        old_deck.retain(|&s| self.home[s as usize] != MARKED);
        for &s in old_hand.as_slice() {
            if self.home[s as usize] != MARKED {
                self.home[s as usize] = deck_id;
                old_deck.push(s);
            }
        }

        old_hand.clear();
        for &id in sort_ids {
            let slot = self.by_sort[id as usize] as usize;
            self.home[slot] = hand_id;
            old_hand.push(slot as u32);
        }

        self.lists[AreaId::Hand as usize] = old_hand;
        self.lists[AreaId::Deck as usize] = old_deck;
        Ok(())
    }

    /// Keep the cards of area `id` for which `keep` holds, in order; take the others out.
    pub fn retain(&mut self, id: AreaId, mut keep: impl FnMut(&Card) -> bool) {
        let mut list = std::mem::take(&mut self.lists[id as usize]);
        let mut dropped = Ids::from_slice(&[]);
        let cards = self.cards.as_slice();
        let ov_mask = self.ov_mask;
        let ov_slots = &self.ov_slots;
        let ov = self.ov.as_slice();
        list.retain(|&s| {
            let k = keep(card_at_parts(cards, ov_mask, ov_slots, ov, s as usize));
            if !k {
                dropped.push(s);
            }
            k
        });
        for s in dropped {
            self.release(s);
        }
        self.lists[id as usize] = list;
    }

    /// Reorder area `id` so that position `k` holds the card that was at `order[k]`.
    pub fn reorder(&mut self, id: AreaId, order: &[usize]) {
        permute(self.lists[id as usize].as_mut_slice(), order);
    }

    /// Sort `Hand` in place for hands of up to 16 cards, matching `flow::sort_hand`'s exact
    /// one-card-prefix insertion rule (including equal-key ties) and finite-nominal check.
    pub(crate) fn sort_hand_small(&mut self, suit_sort: bool) {
        let cards = self.cards.as_slice();
        let ov_mask = self.ov_mask;
        let ov_slots = &self.ov_slots;
        let ov = self.ov.as_slice();
        let list = self.lists[AreaId::Hand as usize].as_mut_slice();
        let n = list.len();
        debug_assert!((2..=16).contains(&n));
        let mut pairs = [(0.0f64, 0u32); 16];
        for (p, &slot) in pairs[..n].iter_mut().zip(list.iter()) {
            let key =
                card_at_parts(cards, ov_mask, ov_slots, ov, slot as usize).get_nominal(suit_sort);
            assert!(!key.is_nan(), "nominals are finite");
            *p = (key, slot);
        }
        // Match `sort_hand`'s original single-card-appended fast path: when the first `n - 1`
        // cards are strictly descending, insert the last card at the first slot `<= last`
        // (placing an equal last key before its equal).
        if pairs[..n - 1].windows(2).all(|w| w[0].0 > w[1].0) {
            let last = pairs[n - 1];
            let at = pairs[..n - 1].partition_point(|&(k, _)| k > last.0);
            if at != n - 1 {
                list.copy_within(at..n - 1, at + 1);
                list[at] = last.1;
            }
            return;
        }
        // Stable insertion sort descending (matches `slice::sort_by` on finite `f64` keys).
        for i in 1..n {
            let cur = pairs[i];
            let mut j = i;
            while j > 0 && cur.0 > pairs[j - 1].0 {
                pairs[j] = pairs[j - 1];
                j -= 1;
            }
            pairs[j] = cur;
        }
        for (dst, &(_, slot)) in list.iter_mut().zip(&pairs[..n]) {
            *dst = slot;
        }
    }

    /// Move cards at strictly ascending hand positions `sorted_pos` from `Hand` to `Play`,
    /// updating `times_played` and `played_this_ante` in the same pass.
    pub(crate) fn play_from_hand_positions(&mut self, sorted_pos: &[usize]) {
        let mut hand = std::mem::take(&mut self.lists[AreaId::Hand as usize]);
        let mut play = std::mem::take(&mut self.lists[AreaId::Play as usize]);
        let mut take_mask = 0u64;
        if self.ov_mask == 0
            && let Some(cards) = Arc::get_mut(&mut self.cards)
        {
            for &pos in sorted_pos {
                let slot = hand.as_slice()[pos];
                let c = &mut cards[slot as usize];
                if let Some(b) = c.base.as_mut() {
                    b.times_played += 1.0;
                }
                c.ability.played_this_ante = true;
                land(c, AreaId::Play, false);
                self.home[slot as usize] = AreaId::Play as u8;
                play.push(slot);
                if pos < 64 {
                    take_mask |= 1u64 << pos;
                }
            }
        } else {
            // Reserve room for both the played cards and the upcoming drawn cards in one alloc.
            self.reserve_ov_for(sorted_pos.len() * 2);
            for &pos in sorted_pos {
                let slot = hand.as_slice()[pos];
                let c = self.card_slot_mut(slot as usize);
                if let Some(b) = c.base.as_mut() {
                    b.times_played += 1.0;
                }
                c.ability.played_this_ante = true;
                land(c, AreaId::Play, false);
                self.home[slot as usize] = AreaId::Play as u8;
                play.push(slot);
                if pos < 64 {
                    take_mask |= 1u64 << pos;
                }
            }
        }
        if hand.len() <= 64 {
            let mut idx = 0usize;
            hand.retain(|_| {
                let keep = (take_mask & (1u64 << idx)) == 0;
                idx += 1;
                keep
            });
        } else {
            let mut cur = 0usize;
            let mut pi = 0usize;
            hand.retain(|_| {
                let drop = pi < sorted_pos.len() && sorted_pos[pi] == cur;
                if drop {
                    pi += 1;
                }
                cur += 1;
                !drop
            });
        }
        self.lists[AreaId::Hand as usize] = hand;
        self.lists[AreaId::Play as usize] = play;
    }

    /// Move cards at strictly ascending hand positions `sorted_pos` from `Hand` to `Play`
    /// without mutating card structs (`times_played`, `played_this_ante`, `facing`), keeping
    /// the CoW overlay untouched (`ov_mask == 0`) for score-only evaluation.
    pub(crate) fn play_from_hand_positions_score_only(&mut self, sorted_pos: &[usize]) {
        let mut hand = std::mem::take(&mut self.lists[AreaId::Hand as usize]);
        let mut play = std::mem::take(&mut self.lists[AreaId::Play as usize]);
        let mut take_mask = 0u64;
        for &pos in sorted_pos {
            let slot = hand.as_slice()[pos];
            self.home[slot as usize] = AreaId::Play as u8;
            play.push(slot);
            if pos < 64 {
                take_mask |= 1u64 << pos;
            }
        }
        if hand.len() <= 64 {
            let mut idx = 0usize;
            hand.retain(|_| {
                let keep = (take_mask & (1u64 << idx)) == 0;
                idx += 1;
                keep
            });
        } else {
            let mut cur = 0usize;
            let mut pi = 0usize;
            hand.retain(|_| {
                let drop = pi < sorted_pos.len() && sorted_pos[pi] == cur;
                if drop {
                    pi += 1;
                }
                cur += 1;
                !drop
            });
        }
        self.lists[AreaId::Hand as usize] = hand;
        self.lists[AreaId::Play as usize] = play;
    }

    /// Snapshot of `Hand` slots (`<= 8` inline, 0 allocs) before `play_from_hand_positions_score_only`,
    /// paired with [`Areas::restore_hand_from_play`].
    #[inline]
    pub(crate) fn save_hand_list(&self) -> AreaList {
        self.lists[AreaId::Hand as usize].clone()
    }

    /// Undo [`Areas::play_from_hand_positions_score_only`]: returns all slots in `Play` back to
    /// `home = Hand`, clears `Play`, and restores the saved `Hand` list.
    #[inline]
    pub(crate) fn restore_hand_from_play(&mut self, saved_hand: AreaList) {
        let play = &mut self.lists[AreaId::Play as usize];
        for &slot in play.as_slice() {
            self.home[slot as usize] = AreaId::Hand as u8;
        }
        play.clear();
        self.lists[AreaId::Hand as usize] = saved_hand;
    }

    /// Restore `Hand`, `Deck`, and `home` from another `Areas` sharing the same card arena
    /// (`DiscardBatchScorer`: ~120 B instead of cloning the full 3 KB `Game`).
    #[inline]
    pub(crate) fn restore_hand_deck_from(&mut self, src: &Areas) {
        self.lists[AreaId::Hand as usize].clone_from(&src.lists[AreaId::Hand as usize]);
        self.lists[AreaId::Deck as usize].clone_from(&src.lists[AreaId::Deck as usize]);
        self.home.clone_from(&src.home);
    }

    /// Move every card currently in `Play` to `Discard` in bulk (when none shattered/destroyed).
    pub(crate) fn discard_all_play(&mut self) {
        let mut play = std::mem::take(&mut self.lists[AreaId::Play as usize]);
        if self.ov_mask == 0
            && let Some(cards) = Arc::get_mut(&mut self.cards)
        {
            for &slot in play.as_slice() {
                let c = &mut cards[slot as usize];
                c.facing = Facing::Back;
                self.home[slot as usize] = AreaId::Discard as u8;
            }
        } else {
            for &slot in play.as_slice() {
                let c = self.card_slot_mut(slot as usize);
                c.facing = Facing::Back;
                self.home[slot as usize] = AreaId::Discard as u8;
            }
        }
        let discard = &mut self.lists[AreaId::Discard as usize];
        if discard.is_empty() {
            std::mem::swap(discard, &mut play);
        } else {
            discard.extend_from_slice(play.as_slice());
            play.clear();
        }
        self.lists[AreaId::Play as usize] = play;
    }

    /// Draw `count` cards from the top of `Deck` into `Hand` directly without building `Ids`.
    pub(crate) fn draw_deck_to_hand_fast(&mut self, count: usize, stay_flipped: bool) {
        let mut deck = std::mem::take(&mut self.lists[AreaId::Deck as usize]);
        let n = deck.len();
        let count = count.min(n);
        if count > 0 {
            let start = n - count;
            if self.ov_mask == 0
                && let Some(cards) = Arc::get_mut(&mut self.cards)
            {
                for &slot in deck.as_slice()[start..].iter().rev() {
                    let c = &mut cards[slot as usize];
                    land(c, AreaId::Hand, stay_flipped);
                    self.home[slot as usize] = AreaId::Hand as u8;
                }
            } else {
                self.reserve_ov_for(count);
                for &slot in deck.as_slice()[start..].iter().rev() {
                    let c = self.card_slot_mut(slot as usize);
                    land(c, AreaId::Hand, stay_flipped);
                    self.home[slot as usize] = AreaId::Hand as u8;
                }
            }
            self.lists[AreaId::Hand as usize].extend_rev_slice(&deck.as_slice()[start..]);
            deck.truncate(start);
        }
        self.lists[AreaId::Deck as usize] = deck;
    }

    /// Move cards at strictly ascending hand positions `sorted_pos` from `Hand` to `Discard`,
    /// marking `ability.discarded = true` and `facing = Back` in one pass.
    pub(crate) fn discard_from_hand_positions(&mut self, sorted_pos: &[usize]) {
        let mut hand = std::mem::take(&mut self.lists[AreaId::Hand as usize]);
        let mut discard = std::mem::take(&mut self.lists[AreaId::Discard as usize]);
        let mut take_mask = 0u64;
        if self.ov_mask == 0
            && let Some(cards) = Arc::get_mut(&mut self.cards)
        {
            for &pos in sorted_pos {
                let slot = hand.as_slice()[pos];
                let c = &mut cards[slot as usize];
                c.ability.discarded = true;
                c.facing = Facing::Back;
                self.home[slot as usize] = AreaId::Discard as u8;
                discard.push(slot);
                if pos < 64 {
                    take_mask |= 1u64 << pos;
                }
            }
        } else {
            self.reserve_ov_for(sorted_pos.len() * 2);
            for &pos in sorted_pos {
                let slot = hand.as_slice()[pos];
                let c = self.card_slot_mut(slot as usize);
                c.ability.discarded = true;
                c.facing = Facing::Back;
                self.home[slot as usize] = AreaId::Discard as u8;
                discard.push(slot);
                if pos < 64 {
                    take_mask |= 1u64 << pos;
                }
            }
        }
        if hand.len() <= 64 {
            let mut idx = 0usize;
            hand.retain(|_| {
                let keep = (take_mask & (1u64 << idx)) == 0;
                idx += 1;
                keep
            });
        } else {
            let mut cur = 0usize;
            let mut pi = 0usize;
            hand.retain(|_| {
                let drop = pi < sorted_pos.len() && sorted_pos[pi] == cur;
                if drop {
                    pi += 1;
                }
                cur += 1;
                !drop
            });
        }
        self.lists[AreaId::Hand as usize] = hand;
        self.lists[AreaId::Discard as usize] = discard;
    }

    /// Clear `ability.forced_selection` on every playing card.
    pub(crate) fn clear_forced_selection(&mut self) {
        if !self.maybe_forced {
            return;
        }
        let mask = AreaId::PLAYING
            .iter()
            .fold(0u16, |m, &a| m | (1 << a as u16));
        let mut to_clear = Ids::from_slice(&[]);
        for (slot, &h) in self.home.as_slice().iter().enumerate() {
            if h != FREE && (mask & (1 << h)) != 0 && self.card_at(slot).ability.forced_selection {
                to_clear.push(slot as u32);
            }
        }
        for slot in to_clear {
            self.card_slot_mut(slot as usize).ability.forced_selection = false;
        }
        self.maybe_forced = false;
    }

    /// Sort area `id` stably by `cmp`.
    pub fn sort_by(&mut self, id: AreaId, mut cmp: impl FnMut(&Card, &Card) -> std::cmp::Ordering) {
        let cards = self.cards.as_slice();
        let ov_mask = self.ov_mask;
        let ov_slots = &self.ov_slots;
        let ov = self.ov.as_slice();
        self.lists[id as usize].as_mut_slice().sort_by(|&a, &b| {
            cmp(
                card_at_parts(cards, ov_mask, ov_slots, ov, a as usize),
                card_at_parts(cards, ov_mask, ov_slots, ov, b as usize),
            )
        });
    }

    /// Move the card at position `from` of area `id` to position `to`, shifting the cards
    /// between.
    pub fn move_card(&mut self, id: AreaId, from: usize, to: usize) {
        let list = &mut self.lists[id as usize];
        let slot = list.remove(from);
        list.insert(to, slot);
    }

    /// The area and index of the card with this sort id.
    pub fn locate(&self, sort_id: u32) -> Option<(AreaId, usize)> {
        let slot = *self.by_sort.get(sort_id as usize)?;
        if slot == NO_SLOT {
            return None;
        }
        let a = self.home[slot as usize] as usize;
        let i = self.lists[a].as_slice().iter().position(|&s| s == slot)?;
        Some((AreaId::ALL[a], i))
    }

    fn slot_of(&self, sort_id: u32) -> Option<usize> {
        match self.by_sort.get(sort_id as usize) {
            Some(&s) if s != NO_SLOT => Some(s as usize),
            _ => None,
        }
    }

    pub fn card(&self, sort_id: u32) -> Option<&Card> {
        self.slot_of(sort_id).map(|s| self.card_at(s))
    }

    pub fn card_mut(&mut self, sort_id: u32) -> Option<&mut Card> {
        let s = self.slot_of(sort_id)?;
        let h = self.home[s];
        if h <= AreaId::Play as u8 {
            self.maybe_forced = true;
        }
        Some(self.card_slot_mut(s))
    }

    /// Mutable card access for internal engine mutations that never set `ability.forced_selection`.
    pub(crate) fn card_mut_no_forced(&mut self, sort_id: u32) -> Option<&mut Card> {
        let s = self.slot_of(sort_id)?;
        Some(self.card_slot_mut(s))
    }

    /// The area of the card with this sort id.
    pub fn area_of(&self, sort_id: u32) -> Option<AreaId> {
        self.slot_of(sort_id)
            .map(|s| AreaId::ALL[self.home[s] as usize])
    }

    /// [`Areas::card`] (`calculate_joker`'s cards are among the jokers and consumables).
    pub fn joker_card(&self, sort_id: u32) -> Option<&Card> {
        self.card(sort_id)
    }

    /// The sort ids of an area's cards, in order.
    pub fn ids(&self, id: AreaId) -> Ids {
        self.get(id).ids()
    }

    /// [`Areas::remove_card`], the card staying where it is in the arena until
    /// [`Areas::attach`] puts it in an area (meanwhile no area holds it, and only
    /// [`Areas::detached`] finds it).
    pub fn detach(&mut self, id: AreaId, sort_id: Option<u32>) -> Option<Detached> {
        let list = self.lists[id as usize].as_slice();
        let index = match sort_id {
            Some(s) => {
                let slot = self.slot_of(s)?;
                list.iter().position(|&x| x as usize == slot)?
            }
            None if matches!(id.kind(), AreaType::Deck | AreaType::Discard) => {
                list.len().checked_sub(1)?
            }
            None if list.is_empty() => return None,
            None => 0,
        };
        let slot = self.lists[id as usize].remove(index);
        self.home[slot as usize] = FREE;
        let card_sort_id = self.card_at(slot as usize).sort_id as usize;
        Arc::make_mut(&mut self.by_sort)[card_sort_id] = NO_SLOT;
        Some(Detached(slot))
    }

    /// A detached card.
    pub fn detached(&self, d: &Detached) -> &Card {
        self.card_at(d.0 as usize)
    }

    /// [`Areas::emplace`] for a detached card.
    pub fn attach(&mut self, id: AreaId, d: Detached, front: bool, stay_flipped: bool) {
        let slot = d.0;
        let card = self.card_slot_mut(slot as usize);
        land(card, id, stay_flipped);
        let sort = card.sort_id as usize;
        if card.ability.forced_selection {
            self.maybe_forced = true;
        }
        self.home[slot as usize] = id as u8;
        let by_sort = Arc::make_mut(&mut self.by_sort);
        debug_assert_eq!(by_sort[sort], NO_SLOT);
        by_sort[sort] = slot;
        let list = &mut self.lists[id as usize];
        if front || id.kind() == AreaType::Deck {
            list.insert(0, slot);
        } else {
            list.push(slot);
        }
        self.align(id);
    }

    /// `CardArea:emplace(card, location, stay_flipped)` (cardarea.lua:32-64), minus UI.
    pub fn emplace(&mut self, id: AreaId, mut card: Card, front: bool, stay_flipped: bool) {
        land(&mut card, id, stay_flipped);
        let slot = self.alloc(id, card);
        let list = &mut self.lists[id as usize];
        if front || id.kind() == AreaType::Deck {
            list.insert(0, slot);
        } else {
            list.push(slot);
        }
        self.align(id);
    }

    /// `emplace` each card in turn, in one move (a deck takes each new card in front).
    pub fn emplace_all(&mut self, id: AreaId, new: Vec<Card>) {
        let mut slots = Vec::with_capacity(new.len());
        for mut card in new {
            land(&mut card, id, false);
            slots.push(self.alloc(id, card));
        }
        let list = &mut self.lists[id as usize];
        if id.kind() == AreaType::Deck {
            list.splice_front(slots.into_iter().rev());
        } else {
            list.extend_from_slice(&slots);
        }
        self.align(id);
    }

    /// `draw_card`'s moves from `from` to `to`, made at once: every card lands as
    /// [`Areas::emplace`] puts it (none stays flipped) and the result is that of moving them one
    /// at a time. Only slots move. Returns the sort ids moved, in the order they moved.
    pub fn draw_cards(&mut self, from: AreaId, to: AreaId, draw: Draw<'_>) -> Ids {
        self.draw_cards_flipped(from, to, draw, false)
    }

    /// [`Areas::draw_cards`] where every card lands as [`Areas::emplace`] puts it with
    /// `stay_flipped`.
    pub fn draw_cards_flipped(
        &mut self,
        from: AreaId,
        to: AreaId,
        draw: Draw<'_>,
        stay_flipped: bool,
    ) -> Ids {
        debug_assert_ne!(from, to);
        let entering_playing = !AreaId::PLAYING.contains(&from) && AreaId::PLAYING.contains(&to);
        let mut src = std::mem::take(&mut self.lists[from as usize]);
        let n = src.len();
        if let Draw::Next(count) = draw {
            let count = count.min(n);
            let mut moved = Ids::from_slice(&[]);
            if matches!(from.kind(), AreaType::Deck | AreaType::Discard) {
                let start = n - count;
                if self.ov_mask == 0
                    && let Some(cards) = Arc::get_mut(&mut self.cards)
                {
                    for &slot in src.as_slice()[start..].iter().rev() {
                        let c = &mut cards[slot as usize];
                        if entering_playing && c.ability.forced_selection {
                            self.maybe_forced = true;
                        }
                        moved.push(c.sort_id);
                        land(c, to, stay_flipped);
                        self.home[slot as usize] = to as u8;
                    }
                } else {
                    self.reserve_ov_for(count);
                    for &slot in src.as_slice()[start..].iter().rev() {
                        let c = self.card_slot_mut(slot as usize);
                        let forced = c.ability.forced_selection;
                        moved.push(c.sort_id);
                        land(c, to, stay_flipped);
                        if entering_playing && forced {
                            self.maybe_forced = true;
                        }
                        self.home[slot as usize] = to as u8;
                    }
                }
                let dst = &mut self.lists[to as usize];
                if to.kind() == AreaType::Deck {
                    dst.splice_front(src.as_slice()[start..].iter().copied());
                } else {
                    dst.extend_rev_slice(&src.as_slice()[start..]);
                }
                src.truncate(start);
            } else {
                if self.ov_mask == 0
                    && let Some(cards) = Arc::get_mut(&mut self.cards)
                {
                    for &slot in &src.as_slice()[..count] {
                        let c = &mut cards[slot as usize];
                        if entering_playing && c.ability.forced_selection {
                            self.maybe_forced = true;
                        }
                        moved.push(c.sort_id);
                        land(c, to, stay_flipped);
                        self.home[slot as usize] = to as u8;
                    }
                } else {
                    self.reserve_ov_for(count);
                    for &slot in &src.as_slice()[..count] {
                        let c = self.card_slot_mut(slot as usize);
                        let forced = c.ability.forced_selection;
                        moved.push(c.sort_id);
                        land(c, to, stay_flipped);
                        if entering_playing && forced {
                            self.maybe_forced = true;
                        }
                        self.home[slot as usize] = to as u8;
                    }
                }
                let dst = &mut self.lists[to as usize];
                if to.kind() == AreaType::Deck {
                    dst.splice_front(src.as_slice()[..count].iter().rev().copied());
                } else {
                    dst.extend_from_slice(&src.as_slice()[..count]);
                }
                src.drain_front(count);
            }
            self.lists[from as usize] = src;
            self.align(to);
            return moved;
        }
        // The positions in `from` of the cards that move, in the order they move.
        let mut order = Ids::from_slice(&[]);
        let mut moved = Ids::from_slice(&[]);
        if n <= 64 {
            let mut taken = 0u64;
            match draw {
                Draw::Cards(ids) => {
                    let slice = src.as_slice();
                    for &id in ids {
                        if let Some(slot) = self.slot_of(id)
                            && let Some(p) = slice.iter().position(|&s| s as usize == slot)
                            && (taken & (1u64 << p)) == 0
                        {
                            taken |= 1u64 << p;
                            order.push(p as u32);
                        }
                    }
                }
                Draw::Next(_) => unreachable!(),
            }
            if self.ov_mask == 0
                && let Some(cards) = Arc::get_mut(&mut self.cards)
            {
                for &p in &order {
                    let slot = src.as_slice()[p as usize];
                    let c = &mut cards[slot as usize];
                    if entering_playing && c.ability.forced_selection {
                        self.maybe_forced = true;
                    }
                    moved.push(c.sort_id);
                    land(c, to, stay_flipped);
                    self.home[slot as usize] = to as u8;
                }
            } else {
                self.reserve_ov_for(order.len());
                for &p in &order {
                    let slot = src.as_slice()[p as usize];
                    let c = self.card_slot_mut(slot as usize);
                    let forced = c.ability.forced_selection;
                    moved.push(c.sort_id);
                    land(c, to, stay_flipped);
                    if entering_playing && forced {
                        self.maybe_forced = true;
                    }
                    self.home[slot as usize] = to as u8;
                }
            }
            let dst = &mut self.lists[to as usize];
            if to.kind() == AreaType::Deck {
                dst.splice_front(order.iter().rev().map(|&p| src.as_slice()[p as usize]));
            } else {
                dst.extend_iter(order.iter().map(|&p| src.as_slice()[p as usize]));
            }
            if order.len() == n {
                src.clear();
            } else {
                let mut at = 0usize;
                src.retain(|_| {
                    let keep = (taken & (1u64 << at)) == 0;
                    at += 1;
                    keep
                });
            }
            self.lists[from as usize] = src;
            self.align(to);
            return moved;
        }
        let mut taken_inline = [false; 256];
        let mut taken_spill = Vec::new();
        let taken: &mut [bool] = if n <= taken_inline.len() {
            &mut taken_inline[..n]
        } else {
            taken_spill.resize(n, false);
            &mut taken_spill
        };
        match draw {
            Draw::Cards(ids) => {
                let slice = src.as_slice();
                for &id in ids {
                    // `remove_card(card)` finds nothing for a card that already moved.
                    if let Some(slot) = self.slot_of(id)
                        && let Some(p) = slice.iter().position(|&s| s as usize == slot)
                        && !taken[p]
                    {
                        taken[p] = true;
                        order.push(p as u32);
                    }
                }
            }
            Draw::Next(_) => unreachable!(),
        }
        if self.ov_mask == 0
            && let Some(cards) = Arc::get_mut(&mut self.cards)
        {
            for &p in &order {
                let slot = src.as_slice()[p as usize];
                let c = &mut cards[slot as usize];
                if entering_playing && c.ability.forced_selection {
                    self.maybe_forced = true;
                }
                moved.push(c.sort_id);
                land(c, to, stay_flipped);
                self.home[slot as usize] = to as u8;
            }
        } else {
            self.reserve_ov_for(order.len());
            for &p in &order {
                let slot = src.as_slice()[p as usize];
                let c = self.card_slot_mut(slot as usize);
                let forced = c.ability.forced_selection;
                moved.push(c.sort_id);
                land(c, to, stay_flipped);
                if entering_playing && forced {
                    self.maybe_forced = true;
                }
                self.home[slot as usize] = to as u8;
            }
        }
        let dst = &mut self.lists[to as usize];
        if to.kind() == AreaType::Deck {
            // Each card goes in front of the ones before it.
            dst.splice_front(order.iter().rev().map(|&p| src.as_slice()[p as usize]));
        } else {
            dst.extend_iter(order.iter().map(|&p| src.as_slice()[p as usize]));
        }
        if order.len() == n {
            src.clear();
        } else {
            let mut at = 0;
            src.retain(|_| {
                at += 1;
                !taken[at - 1]
            });
        }
        self.lists[from as usize] = src;
        self.align(to);
        moved
    }

    /// `CardArea:remove_card(card)` (cardarea.lua:66-92): the given card, or the area's next
    /// card (the last one of a deck or discard pile, else the first).
    pub fn remove_card(&mut self, id: AreaId, sort_id: Option<u32>) -> Option<Card> {
        let list = self.lists[id as usize].as_slice();
        let index = match sort_id {
            Some(s) => {
                let slot = self.slot_of(s)?;
                list.iter().position(|&x| x as usize == slot)?
            }
            None if matches!(id.kind(), AreaType::Deck | AreaType::Discard) => {
                list.len().checked_sub(1)?
            }
            None if list.is_empty() => return None,
            None => 0,
        };
        Some(self.remove(id, index))
    }

    /// `CardArea:align_cards()` (cardarea.lua:410-552) where it changes order: positions follow
    /// the index everywhere except that pinned jokers sit leftmost, newest first (line 528).
    pub fn align(&mut self, id: AreaId) {
        if id.kind() == AreaType::Joker && self.get(id).iter().any(|c| c.pinned) {
            let cards = self.cards.as_slice();
            let ov_mask = self.ov_mask;
            let ov_slots = &self.ov_slots;
            let ov = self.ov.as_slice();
            let list = self.lists[id as usize].as_mut_slice();
            let mut keyed: Vec<((bool, i64, usize), u32)> = list
                .iter()
                .enumerate()
                .map(|(k, &s)| {
                    let c = card_at_parts(cards, ov_mask, ov_slots, ov, s as usize);
                    let key = if c.pinned {
                        (false, -i64::from(c.sort_id), k)
                    } else {
                        (true, 0, k)
                    };
                    (key, s)
                })
                .collect();
            keyed.sort_unstable_by_key(|&(key, _)| key);
            for (slot, (_, s)) in list.iter_mut().zip(keyed) {
                *slot = s;
            }
        }
    }

    /// `CardArea:shuffle(seed)` (cardarea.lua:572): `pseudoshuffle(self.cards, pseudoseed(seed))`.
    /// The next frame's `align_cards` puts pinned jokers back in front (cardarea.lua:528; G200).
    pub fn shuffle(&mut self, id: AreaId, rng: &mut Rng, key: &str) {
        let seed = rng.seed(key);
        let cards = self.cards.as_slice();
        let ov_mask = self.ov_mask;
        let ov_slots = &self.ov_slots;
        let ov = self.ov.as_slice();
        let list = self.lists[id as usize].as_mut_slice();
        // pseudoshuffle sorts by sort_id first when the entries carry one (misc_functions.lua),
        // then swaps.
        if !list
            .is_sorted_by_key(|&s| card_at_parts(cards, ov_mask, ov_slots, ov, s as usize).sort_id)
        {
            // Sort ids are unique, so any sort gives the stable sort's order. The sort runs on
            // (sort id, slot) words, away from the cards.
            let mut keyed_inline = [0u64; 256];
            let mut keyed_spill = Vec::new();
            let keyed: &mut [u64] = if list.len() <= keyed_inline.len() {
                &mut keyed_inline[..list.len()]
            } else {
                keyed_spill.resize(list.len(), 0);
                &mut keyed_spill
            };
            for (k, &s) in keyed.iter_mut().zip(list.iter()) {
                *k = (u64::from(card_at_parts(cards, ov_mask, ov_slots, ov, s as usize).sort_id)
                    << 32)
                    | u64::from(s);
            }
            keyed.sort_unstable();
            for (s, &k) in list.iter_mut().zip(keyed.iter()) {
                *s = k as u32;
            }
        }
        shuffle(list, seed);
        self.align(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::CostContext;
    use jackdaw_data::{card_by_key, centers};

    fn card(sort_id: u32, facing: Facing) -> Card {
        const FRONTS: [&str; 8] = ["S_A", "H_K", "D_2", "C_T", "S_5", "H_9", "D_J", "C_3"];
        let front = card_by_key(FRONTS[sort_id as usize % FRONTS.len()]);
        let mut c = Card::new(
            sort_id,
            centers::C_BASE,
            front,
            0.0,
            &CostContext::default(),
        );
        c.facing = facing;
        c
    }

    /// The moves one `draw_card` event at a time, as the event handler makes them.
    fn one_at_a_time(areas: &mut Areas, from: AreaId, to: AreaId, draw: Draw<'_>) -> Vec<u32> {
        let mut moved = Vec::new();
        let mut step = |areas: &mut Areas, id: Option<u32>| {
            if let Some(c) = areas.remove_card(from, id) {
                moved.push(c.sort_id);
                areas.emplace(to, c, false, false);
            }
        };
        match draw {
            Draw::Cards(ids) => ids.iter().for_each(|&id| step(areas, Some(id))),
            Draw::Next(n) => (0..n).for_each(|_| step(areas, None)),
        }
        moved
    }

    #[test]
    fn batched_draws_move_the_cards_as_single_draws_do() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut below = |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n.max(1)
        };
        for _ in 0..2_000 {
            let mut areas = Areas::default();
            let mut next_id = 1;
            for a in AreaId::PLAYING {
                for _ in 0..below(14) {
                    let facing = if below(2) == 0 {
                        Facing::Front
                    } else {
                        Facing::Back
                    };
                    areas.push(a, card(next_id, facing));
                    next_id += 1;
                }
            }
            let from = AreaId::PLAYING[below(4) as usize];
            let to = loop {
                let to = AreaId::PLAYING[below(4) as usize];
                if to != from {
                    break to;
                }
            };
            // Cards of `from`, others, and repeats, in any order.
            let ids: Vec<u32> = (0..below(9))
                .map(|_| 1 + below(next_id as u64) as u32)
                .collect();
            let count = below(16) as usize;
            for draw in [Draw::Cards(&ids), Draw::Next(count)] {
                let mut single = areas.clone();
                let expected = one_at_a_time(&mut single, from, to, draw);
                let mut batched = areas.clone();
                let moved = batched.draw_cards(from, to, draw);
                assert_eq!(*moved, expected[..], "{from:?} -> {to:?} {draw:?}");
                assert_eq!(batched, single, "{from:?} -> {to:?} {draw:?}");
                batched.check();
                single.check();
            }
        }
    }

    impl Areas {
        /// The arena's bookkeeping agrees with the lists: every listed slot is used once, by
        /// its area, and found by its sort id; every other slot is free.
        fn check(&self) {
            let mut listed = vec![false; self.cards.len()];
            for (a, list) in self.lists.iter().enumerate() {
                for &s in list.as_slice() {
                    assert!(
                        !std::mem::replace(&mut listed[s as usize], true),
                        "slot {s} twice"
                    );
                    assert_eq!(self.home[s as usize] as usize, a);
                    assert_eq!(self.by_sort[self.card_at(s as usize).sort_id as usize], s);
                }
            }
            for (s, &l) in listed.iter().enumerate() {
                assert_eq!(l, self.home[s] != FREE, "slot {s}");
                assert_eq!(l, !self.free.contains(&(s as u32)), "slot {s}");
            }
            let mapped = self.by_sort.iter().filter(|&&s| s != NO_SLOT).count();
            assert_eq!(mapped, listed.iter().filter(|&&l| l).count());
        }
    }

    /// The areas as plain vectors of cards, moved the way they were before the arena.
    #[derive(Clone, Debug, PartialEq)]
    struct Model([Vec<Card>; 10]);

    impl Model {
        fn of(areas: &Areas) -> Model {
            Model(AreaId::ALL.map(|a| areas.get(a).to_vec()))
        }

        fn locate(&self, sort_id: u32) -> Option<(AreaId, usize)> {
            AreaId::ALL.into_iter().find_map(|a| {
                self.0[a as usize]
                    .iter()
                    .position(|c| c.sort_id == sort_id)
                    .map(|i| (a, i))
            })
        }

        fn remove_card(&mut self, id: AreaId, sort_id: Option<u32>) -> Option<Card> {
            let cards = &mut self.0[id as usize];
            let index = match sort_id {
                Some(s) => cards.iter().position(|c| c.sort_id == s)?,
                None if matches!(id.kind(), AreaType::Deck | AreaType::Discard) => {
                    cards.len().checked_sub(1)?
                }
                None if cards.is_empty() => return None,
                None => 0,
            };
            Some(cards.remove(index))
        }

        fn emplace(&mut self, id: AreaId, mut card: Card, front: bool, stay_flipped: bool) {
            super::land(&mut card, id, stay_flipped);
            if front || id.kind() == AreaType::Deck {
                self.0[id as usize].insert(0, card);
            } else {
                self.0[id as usize].push(card);
            }
            self.align(id);
        }

        fn align(&mut self, id: AreaId) {
            let cards = &mut self.0[id as usize];
            if id.kind() == AreaType::Joker && cards.iter().any(|c| c.pinned) {
                let mut keyed: Vec<(usize, Card)> = cards.iter().copied().enumerate().collect();
                keyed.sort_by_key(|(k, c)| {
                    if c.pinned {
                        (false, -i64::from(c.sort_id), *k)
                    } else {
                        (true, 0, *k)
                    }
                });
                *cards = keyed.into_iter().map(|(_, c)| c).collect();
            }
        }

        fn shuffle(&mut self, id: AreaId, seed: f64) {
            let cards = &mut self.0[id as usize];
            let mut order: Vec<usize> = (0..cards.len()).collect();
            order.sort_by_key(|&i| cards[i].sort_id);
            crate::rng::shuffle(&mut order, seed);
            let old = cards.clone();
            for (slot, &k) in cards.iter_mut().zip(&order) {
                *slot = old[k];
            }
            self.align(id);
        }
    }

    /// Random moves on the arena match the same moves on vectors of cards, and the arena's
    /// bookkeeping holds throughout.
    #[test]
    fn the_arena_moves_cards_as_vectors_do() {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut below = |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n.max(1)
        };
        let mut rng = Rng::new("ARENA");
        for round in 0..300 {
            let mut areas = Areas::default();
            let mut next_id = 1;
            let deck: Vec<Card> = (0..below(60))
                .map(|_| {
                    next_id += 1;
                    card(next_id - 1, Facing::Back)
                })
                .collect();
            areas.set(AreaId::Deck, deck);
            let mut model = Model::of(&areas);
            for _ in 0..60 {
                let a = AreaId::ALL[below(10) as usize];
                let b = AreaId::ALL[below(10) as usize];
                let pick = |model: &Model, below: &mut dyn FnMut(u64) -> u64| {
                    let cards = &model.0[a as usize];
                    (!cards.is_empty() && below(4) != 0)
                        .then(|| cards[below(cards.len() as u64) as usize].sort_id)
                };
                let op = below(9);
                match op {
                    0 => {
                        let mut c = card(next_id, Facing::Back);
                        c.pinned = below(3) == 0;
                        next_id += 1;
                        let front = below(2) == 0;
                        let flip = below(2) == 0;
                        areas.emplace(a, c, front, flip);
                        model.emplace(a, c, front, flip);
                    }
                    1 => {
                        let id = pick(&model, &mut below);
                        assert_eq!(areas.remove_card(a, id), model.remove_card(a, id));
                    }
                    2 if a != b => {
                        let id = pick(&model, &mut below);
                        let flip = below(2) == 0;
                        let d = areas.detach(a, id);
                        let m = model.remove_card(a, id);
                        assert_eq!(d.as_ref().map(|d| *areas.detached(d)), m);
                        if let (Some(d), Some(m)) = (d, m) {
                            areas.attach(b, d, false, flip);
                            model.emplace(b, m, false, flip);
                        }
                    }
                    3 => {
                        let mut same = rng.clone();
                        areas.shuffle(a, &mut rng, "arena");
                        model.shuffle(a, same.seed("arena"));
                    }
                    4 if !model.0[a as usize].is_empty() => {
                        let n = model.0[a as usize].len();
                        let (i, j) = (below(n as u64) as usize, below(n as u64) as usize);
                        areas.swap(a, i, j);
                        model.0[a as usize].swap(i, j);
                    }
                    5 => {
                        let k = below(4) as u32;
                        areas.retain(a, |c| c.sort_id % 4 != k);
                        model.0[a as usize].retain(|c| c.sort_id % 4 != k);
                    }
                    6 if a != b => {
                        let n = below(6) as usize;
                        let flip = below(2) == 0;
                        let moved = areas.draw_cards_flipped(a, b, Draw::Next(n), flip);
                        for _ in 0..moved.len() {
                            let c = model.remove_card(a, None).expect("moved");
                            model.emplace(b, c, false, flip);
                        }
                        // `draw_cards` aligns the target even when nothing moved.
                        model.align(b);
                    }
                    7 if !model.0[a as usize].is_empty() => {
                        let n = model.0[a as usize].len();
                        let (i, j) = (below(n as u64) as usize, below(n as u64) as usize);
                        areas.move_card(a, i, j);
                        let c = model.0[a as usize].remove(i);
                        model.0[a as usize].insert(j, c);
                    }
                    _ => {
                        let id = 1 + below(next_id as u64) as u32;
                        assert_eq!(areas.locate(id), model.locate(id));
                        assert_eq!(
                            areas.card(id),
                            model.locate(id).map(|(a, i)| &model.0[a as usize][i])
                        );
                    }
                }
                assert!(Model::of(&areas) == model, "round {round}, move {op}");
                areas.check();
            }
            let copy = areas.clone();
            assert_eq!(copy, areas);
            let mut into = Areas::default();
            into.clone_from(&areas);
            into.check();
            assert_eq!(into, areas);
        }
    }

    #[test]
    fn cow_overlay_high_slots_overflow_and_forced_selection() {
        // Build an arena with 70 cards (> 63 to exercise OV_HIGH bit 63).
        let mut base = Areas::default();
        let deck: Vec<Card> = (1..=70).map(|id| card(id, Facing::Back)).collect();
        base.set(AreaId::Deck, deck);
        base.check();

        // Clone to share `cards`, then mutate slot 64 (OV_HIGH) and verify slot 65 stays untouched.
        let mut shared = base.clone();
        shared.card_mut(65).unwrap().ability.bonus = 42.0; // slot 64
        assert_eq!(shared.card(65).unwrap().ability.bonus, 42.0);
        assert_eq!(shared.card(66).unwrap().ability.bonus, 0.0); // slot 65 shares OV_HIGH bit!
        assert_eq!(base.card(65).unwrap().ability.bonus, 0.0);
        shared.check();

        // Mutate > OV_LIMIT cards on a shared clone to trigger materialization cleanly.
        let mut overflow = base.clone();
        for id in 1..=(OV_LIMIT as u32 + 5) {
            overflow.card_mut_no_forced(id).unwrap().ability.bonus = f64::from(id);
        }
        assert_eq!(overflow.ov_mask, 0);
        for id in 1..=(OV_LIMIT as u32 + 5) {
            assert_eq!(overflow.card(id).unwrap().ability.bonus, f64::from(id));
            assert_eq!(base.card(id).unwrap().ability.bonus, 0.0);
        }
        overflow.check();

        // `maybe_forced` must still clear forced_selection set through `hand_mut()` or `card_mut()`.
        let mut forced = base.clone();
        forced.draw_deck_to_hand_fast(8, false);
        forced.clear_forced_selection();
        assert!(!forced.maybe_forced);
        forced.hand_mut()[0].ability.forced_selection = true;
        assert!(forced.maybe_forced);
        forced.clear_forced_selection();
        assert!(forced.hand().iter().all(|c| !c.ability.forced_selection));
        assert!(!forced.maybe_forced);

        // `flush_if_unique` flushes overlays once the other clone is dropped.
        let mut alone = base.clone();
        alone.card_mut_no_forced(1).unwrap().ability.bonus = 99.0;
        assert_ne!(alone.ov_mask, 0);
        drop(base);
        drop(shared);
        alone.flush_if_unique();
        assert_eq!(alone.ov_mask, 0);
        assert_eq!(alone.card(1).unwrap().ability.bonus, 99.0);
        alone.check();

        // Moving a forced card from a non-playing area (`PackCards`) into `Hand` must mark
        // `maybe_forced` so `clear_forced_selection` clears it.
        let mut moved = Areas::default();
        moved.push(AreaId::PackCards, card(1, Facing::Front));
        assert!(!moved.maybe_forced);
        moved.pack_cards_mut()[0].ability.forced_selection = true;
        moved.draw_cards(AreaId::PackCards, AreaId::Hand, Draw::Next(1));
        assert!(moved.maybe_forced);
        moved.clear_forced_selection();
        assert!(!moved.hand()[0].ability.forced_selection);
        assert!(!moved.maybe_forced);

        // `sort_hand_small` must preserve the original 1-card prefix tie-breaking rule:
        // two cards with identical rounded nominals place the second card first.
        let mut tied = Areas::default();
        let mut c1 = card(1, Facing::Front);
        let mut c2 = card(2, Facing::Front);
        c1.base.as_mut().unwrap().suit_nominal_original = 1e30;
        c2.base.as_mut().unwrap().suit_nominal_original = 1e30;
        tied.push(AreaId::Hand, c1);
        tied.push(AreaId::Hand, c2);
        tied.sort_hand_small(false);
        assert_eq!(tied.hand()[0].sort_id, 2);
        assert_eq!(tied.hand()[1].sort_id, 1);
    }

    #[test]
    #[should_panic(expected = "nominals are finite")]
    fn sort_hand_small_panics_on_nan_nominal() {
        let mut areas = Areas::default();
        let c1 = card(1, Facing::Front);
        let mut c2 = card(2, Facing::Front);
        c2.base.as_mut().unwrap().suit_nominal_original = f64::NAN;
        areas.push(AreaId::Hand, c1);
        areas.push(AreaId::Hand, c2);
        areas.sort_hand_small(false);
    }
}
