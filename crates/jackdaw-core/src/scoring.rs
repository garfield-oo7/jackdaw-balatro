//! Scoring a played hand: `G.FUNCS.evaluate_play` (state_events.lua:571-1086), `eval_card`
//! (common_events.lua:580-656) and `level_up_hand` (common_events.lua:464-493).

use jackdaw_data::HANDS;

use crate::area::AreaId;
use crate::area::Ids;
use crate::card::Card;
use crate::event::Event;
use crate::game::Game;
use crate::hand_eval::{EvalCard, EvalCards, EvalFlags, HandType, PokerHands};
use crate::joker::{
    Ctx, HOOK_AFTER, HOOK_BEFORE, HOOK_DEBUFFED, HOOK_DESTROYING, HOOK_IND_HAND, HOOK_IND_PLAY,
    HOOK_OTHER_JOKER, HOOK_REMOVE_CARDS, HOOK_REP_HAND, HOOK_REP_PLAY, HOOK_USES_HANDS, Kind,
};
use crate::lua;
use crate::state::LastScore;
use crate::trace::{ScoreEvent, ScoreKind};

/// `card:get_edition()` (card.lua:1016-1031): an edition's scoring bonuses.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EditionMods {
    pub chip_mod: Option<f64>,
    pub mult_mod: Option<f64>,
    pub x_mult_mod: Option<f64>,
}

/// `extra = {mult_mod, chip_mod, swap, func}` in a joker's individual effect.
#[derive(Clone, Debug, Default)]
pub struct ExtraMods {
    pub mult_mod: Option<f64>,
    pub chip_mod: Option<f64>,
    pub swap: bool,
    /// `extra.func`, run when the effect is applied: 8 Ball queues its Tarot (card.lua:3110).
    pub event: Option<Event>,
}

/// An effect table: an `eval_card` result or a `calculate_joker` return. Lua tables with
/// optional keys; `None` is nil.
#[derive(Clone, Debug, Default)]
pub struct Effect {
    pub chips: Option<f64>,
    pub mult: Option<f64>,
    pub x_mult: Option<f64>,
    pub p_dollars: Option<f64>,
    pub dollars: Option<f64>,
    pub h_mult: Option<f64>,
    pub h_dollars: Option<f64>,
    pub edition: Option<EditionMods>,
    pub extra: Option<ExtraMods>,
    /// joker_main / other_joker effects.
    pub chip_mod: Option<f64>,
    pub mult_mod: Option<f64>,
    pub xmult_mod: Option<f64>,
    pub repetitions: Option<f64>,
    /// The card credited (`card = self`; Blueprint credits itself).
    pub card: Option<u32>,
    pub message: bool,
    pub saved: bool,
    pub remove: bool,
    pub level_up: bool,
    /// Blue Seal's `ret.effect`.
    pub effect: bool,
}

impl Effect {
    /// `next(t) == nil`.
    pub fn is_empty(&self) -> bool {
        let Effect {
            chips,
            mult,
            x_mult,
            p_dollars,
            dollars,
            h_mult,
            h_dollars,
            edition,
            extra,
            chip_mod,
            mult_mod,
            xmult_mod,
            repetitions,
            card,
            message,
            saved,
            remove,
            level_up,
            effect,
        } = self;
        chips.is_none()
            && mult.is_none()
            && x_mult.is_none()
            && p_dollars.is_none()
            && dollars.is_none()
            && h_mult.is_none()
            && h_dollars.is_none()
            && edition.is_none()
            && extra.is_none()
            && chip_mod.is_none()
            && mult_mod.is_none()
            && xmult_mod.is_none()
            && repetitions.is_none()
            && card.is_none()
            && !message
            && !saved
            && !remove
            && !level_up
            && !effect
    }
}

/// `mod_mult(_mult)` (misc_functions.lua:691).
pub fn mod_mult(m: f64) -> f64 {
    m
}

impl Game {
    /// `mod_chips(_chips)` (misc_functions.lua:684-689): the `chips_dollar_cap` challenge rule.
    pub fn mod_chips(&self, chips: f64) -> f64 {
        if self.gs.modifier("chips_dollar_cap").is_some() {
            return chips.min(self.gs.dollars.max(0.0));
        }
        chips
    }

    /// The joker flags hand evaluation reads (non-debuffed Four Fingers, Shortcut).
    pub fn eval_flags(&self) -> EvalFlags {
        EvalFlags {
            four_fingers: self.has_joker_center(jackdaw_data::centers::J_FOUR_FINGERS),
            shortcut: self.has_joker_center(jackdaw_data::centers::J_SHORTCUT),
        }
    }

    /// The evaluation view of cards (`get_id`, flush suits with Smeared Joker, `get_nominal`).
    pub fn eval_cards<'a>(&self, cards: impl IntoIterator<Item = &'a Card>) -> EvalCards {
        let smeared = self.has_joker_center(jackdaw_data::centers::J_SMEARED);
        cards
            .into_iter()
            .map(|c| EvalCard {
                id: c.get_id(),
                flush_suits: c.flush_suits(smeared),
                nominal: c.get_nominal(false),
            })
            .collect()
    }

    /// `level_up_hand(card, hand, instant, amount)` (common_events.lua:464-493).
    pub(crate) fn level_up_hand(&mut self, hand: HandType, amount: f64) {
        let base = &HANDS[hand.index()];
        let h = self.gs.hand_mut(hand);
        h.level = (h.level + amount).max(0.0);
        h.mult = (base.s_mult + base.l_mult * (h.level - 1.0)).max(1.0);
        h.chips = (base.s_chips + base.l_chips * (h.level - 1.0)).max(0.0);
    }

    /// `eval_card(card, context)` for a joker or consumable in `G.jokers` context:
    /// `card:calculate_joker(context)`, or the edition with `context.edition`.
    pub(crate) fn eval_joker(&mut self, id: u32, ctx: &mut Ctx<'_>) -> Option<Effect> {
        self.calculate_joker(id, ctx)
    }

    /// `card:get_edition()`.
    fn edition_mods(&self, id: u32) -> Option<EditionMods> {
        let c = self.gs.areas.card(id)?;
        let e = c.get_edition()?;
        Some(EditionMods {
            chip_mod: e.chips.get(),
            mult_mod: e.mult.get(),
            x_mult_mod: e.x_mult.get(),
        })
    }

    /// `eval_card(card, {cardarea = G.play, ...})` for a scoring playing card.
    fn eval_played_card(&mut self, id: u32) -> Effect {
        let mut ret = Effect::default();
        let Some(card_ro) = self.gs.areas.card(id) else {
            return ret;
        };
        let is_lucky = !card_ro.debuff && card_ro.effect() == Some("Lucky Card");
        if !is_lucky {
            let chips = card_ro.get_chip_bonus();
            if chips > 0.0 {
                ret.chips = Some(chips);
            }
            if !card_ro.debuff && !card_ro.is_joker() && card_ro.ability.mult > 0.0 {
                ret.mult = Some(card_ro.ability.mult);
            }
            let x_mult = card_ro.get_chip_x_mult();
            if x_mult > 0.0 {
                ret.x_mult = Some(x_mult);
            }
            let mut p_dollars = 0.0;
            if !card_ro.debuff {
                if card_ro.seal == Some(crate::card::Seal::Gold) {
                    p_dollars += 3.0;
                }
                if card_ro.ability.p_dollars > 0.0 {
                    p_dollars += card_ro.ability.p_dollars;
                }
            }
            ret.edition = card_ro.get_edition().map(|e| EditionMods {
                chip_mod: e.chips.get(),
                mult_mod: e.mult.get(),
                x_mult_mod: e.x_mult.get(),
            });
            if p_dollars > 0.0 {
                ret.p_dollars = Some(p_dollars);
                // Card:get_p_dollars feeds the dollar buffer (card.lua:1084-1087).
                self.rt.dollar_buffer += p_dollars;
                self.queue(Event::ClearDollarBuffer);
            }
            return ret;
        }
        let normal = self.gs.probabilities_normal;
        let rng = &mut self.gs.rng;
        let Some(card) = self.gs.areas.card_mut(id) else {
            return ret;
        };
        let chips = card.get_chip_bonus();
        if chips > 0.0 {
            ret.chips = Some(chips);
        }
        let mult = card.get_chip_mult(rng, normal);
        if mult > 0.0 {
            ret.mult = Some(mult);
        }
        let x_mult = card.get_chip_x_mult();
        if x_mult > 0.0 {
            ret.x_mult = Some(x_mult);
        }
        let p_dollars = card.get_p_dollars(rng, normal);
        ret.edition = card.get_edition().map(|e| EditionMods {
            chip_mod: e.chips.get(),
            mult_mod: e.mult.get(),
            x_mult_mod: e.x_mult.get(),
        });
        if p_dollars > 0.0 {
            ret.p_dollars = Some(p_dollars);
            // Card:get_p_dollars feeds the dollar buffer (card.lua:1084-1087).
            self.rt.dollar_buffer += p_dollars;
            self.queue(Event::ClearDollarBuffer);
        }
        ret
    }

    /// `eval_card(card, {cardarea = G.hand, ...})` for a held playing card.
    fn eval_held_card(&mut self, id: u32) -> Effect {
        let mut ret = Effect::default();
        let Some(c) = self.gs.areas.card(id) else {
            return ret;
        };
        let h_mult = c.get_chip_h_mult();
        if h_mult > 0.0 {
            ret.h_mult = Some(h_mult);
        }
        let h_x_mult = c.get_chip_h_x_mult();
        if h_x_mult > 0.0 {
            ret.x_mult = Some(h_x_mult);
        }
        ret
    }

    /// The scoring context for a card of the played hand.
    fn scoring_ctx<'a>(&self, kind: Kind, s: &'a Scoring) -> Ctx<'a> {
        let mut ctx = Ctx::new(kind);
        ctx.full_hand = &s.full_hand;
        ctx.scoring_hand = &s.scoring_hand;
        ctx.scoring_name = Some(s.text);
        ctx.poker_hands = s.poker_hands.as_ref();
        ctx
    }

    /// `G.FUNCS.evaluate_play()` (state_events.lua:571-1086).
    pub(crate) fn evaluate_play(&mut self) {
        self.evaluate_play_inner(false);
    }

    /// Inner `evaluate_play`. When `defer_set_chips` is true and no other events are queued (nor
    /// `HOOK_AFTER` / `debuff_played_cards` present), returns `Some(new_chips)` without pushing
    /// `Event::SetChips` to `self.rt.queue`, avoiding `VecDeque` allocation on the fast path.
    pub(crate) fn evaluate_play_inner(&mut self, defer_set_chips: bool) -> Option<f64> {
        let full_hand = self.gs.areas.ids(AreaId::Play);
        // Single pass over jokers for scoring hooks and passive flags; also scan consumables
        // for the four passive flags so accepted snapshots with jokers in `areas.consumables`
        // match `Game::has_joker_center`, while keeping hook dispatch scoped to `areas.jokers`.
        let (mut four_fingers, mut shortcut, mut smeared, mut splash) =
            (false, false, false, false);
        let mut hooks = 0u16;
        for j in self.gs.areas.jokers() {
            hooks |= crate::joker::center_score_hooks(j.center);
            if !j.debuff {
                match j.center {
                    jackdaw_data::centers::J_FOUR_FINGERS => four_fingers = true,
                    jackdaw_data::centers::J_SHORTCUT => shortcut = true,
                    jackdaw_data::centers::J_SMEARED => smeared = true,
                    jackdaw_data::centers::J_SPLASH => splash = true,
                    _ => {}
                }
            }
        }
        for c in self.gs.areas.consumables() {
            if !c.debuff {
                match c.center {
                    jackdaw_data::centers::J_FOUR_FINGERS => four_fingers = true,
                    jackdaw_data::centers::J_SHORTCUT => shortcut = true,
                    jackdaw_data::centers::J_SMEARED => smeared = true,
                    jackdaw_data::centers::J_SPLASH => splash = true,
                    _ => {}
                }
            }
        }
        let info = crate::hand_eval::get_poker_hand_summary_from_cards(
            self.gs.areas.play(),
            smeared,
            EvalFlags {
                four_fingers,
                shortcut,
            },
        );
        let text = info.hand?;
        let h = self.gs.hand_mut(text);
        h.played += 1.0;
        h.played_this_round += 1.0;
        h.visible = true;
        self.gs.last_hand_played = Some(text);

        // The scoring hand: the best hand's cards, plus every played Stone Card (or every
        // played card with Splash), in play order.
        let mut scoring = Ids::from_slice(&[]);
        if splash {
            scoring = full_hand.clone();
        } else if full_hand.len() <= 8 {
            let mut mask = 0u8;
            for &i in info.scoring.as_slice() {
                mask |= 1u8 << i;
            }
            for (i, c) in self.gs.areas.play().iter().enumerate() {
                if c.is_stone() {
                    mask |= 1u8 << i;
                }
            }
            for (i, &id) in full_hand.iter().enumerate() {
                if (mask & (1u8 << i)) != 0 {
                    scoring.push(id);
                }
            }
        } else {
            for &i in info.scoring.as_slice() {
                scoring.push(full_hand[i as usize]);
            }
            for c in self.gs.areas.play() {
                if c.is_stone() && !scoring.contains(&c.sort_id) {
                    scoring.push(c.sort_id);
                }
            }
            scoring.sort_by_key(|id| full_hand.iter().position(|p| p == id));
        }
        let poker_hands = (hooks & HOOK_USES_HANDS != 0).then(|| PokerHands::from_mask(info.mask));
        let s = Scoring {
            full_hand,
            scoring_hand: scoring,
            text,
            poker_hands,
        };
        let full_hand = &s.full_hand;
        let scoring = &s.scoring_hand;
        self.trace_play(text, full_hand, scoring);
        // Joker effects per card: empty until a joker triggers (zero allocations in the common case).
        let mut joker_effects: Vec<Effect> = Vec::new();
        // Recording only: the joker each later effect came from, and what repeats a card (one
        // entry per repetition). Empty vectors don't allocate.
        let mut whose: Vec<u32> = Vec::new();
        let mut again: Vec<u32> = Vec::new();
        let tracing = self.trace.enabled;

        let mut mult;
        let mut hand_chips;
        let debuffed = self.blind_debuff_hand(full_hand.len(), info.mask, text, false);
        if !debuffed {
            if hooks & HOOK_BEFORE != 0 {
                for j in self.gs.areas.ids(AreaId::Jokers) {
                    let mut ctx = self.scoring_ctx(Kind::Before, &s);
                    ctx.cardarea = Some(AreaId::Jokers);
                    let Some(e) = self.eval_joker(j, &mut ctx) else {
                        continue;
                    };
                    let by = Some(e.card.unwrap_or(j));
                    if let Some(x) = e.dollars {
                        // To Do List: paid as it triggers.
                        let h = self.gs.hand(text);
                        let (c, m) = (h.chips, h.mult);
                        self.record(|| ScoreEvent::new(ScoreKind::Joker, by, c, m).dollars(x));
                    }
                    if e.level_up {
                        self.level_up_hand(text, 1.0);
                        let h = self.gs.hand(text);
                        let (level, c, m) = (h.level, h.chips, h.mult);
                        self.record(|| ScoreEvent::new(ScoreKind::LevelUp, by, c, m).level(level));
                    }
                }
            }
            mult = mod_mult(self.gs.hand(text).mult);
            hand_chips = self.mod_chips(self.gs.hand(text).chips);
            let level = self.gs.hand(text).level;
            self.record(|| ScoreEvent::new(ScoreKind::Hand, None, hand_chips, mult).level(level));
            let (m, c, changed) = self.blind_modify_hand(mult, hand_chips);
            mult = mod_mult(m);
            hand_chips = self.mod_chips(c);
            if changed {
                self.record(|| ScoreEvent::new(ScoreKind::Blind, None, hand_chips, mult));
            }

            for &id in scoring {
                if self.gs.areas.card(id).is_some_and(|c| c.debuff) {
                    if let Some(b) = self.gs.blind.as_mut() {
                        b.triggered = true;
                    }
                    self.record(|| {
                        ScoreEvent::new(ScoreKind::Debuffed, Some(id), hand_chips, mult)
                    });
                    continue;
                }
                let mut reps = 1usize;
                again.clear();
                if let Some(n) = self.red_seal_repetitions(id) {
                    reps += n;
                    if tracing {
                        again.extend(std::iter::repeat_n(id, n));
                    }
                }
                if hooks & HOOK_REP_PLAY != 0 {
                    for j in self.gs.areas.ids(AreaId::Jokers) {
                        let mut ctx = self.scoring_ctx(Kind::Repetition, &s);
                        ctx.cardarea = Some(AreaId::Play);
                        ctx.other_card = Some(id);
                        if let Some(e) = self.eval_joker(j, &mut ctx) {
                            let n = e.repetitions.unwrap_or(0.0) as usize;
                            reps += n;
                            if tracing {
                                again.extend(std::iter::repeat_n(e.card.unwrap_or(j), n));
                            }
                        }
                    }
                }
                for r in 0..reps {
                    if r > 0 {
                        let by = again.get(r - 1).copied();
                        self.record(|| {
                            ScoreEvent::new(ScoreKind::Retrigger, by, hand_chips, mult).target(id)
                        });
                    }
                    joker_effects.clear();
                    whose.clear();
                    let card_eff = self.eval_played_card(id);
                    if hooks & HOOK_IND_PLAY != 0 {
                        for k in self.gs.areas.ids(AreaId::Jokers) {
                            let mut ctx = self.scoring_ctx(Kind::Individual, &s);
                            ctx.cardarea = Some(AreaId::Play);
                            ctx.other_card = Some(id);
                            if let Some(e) = self.calculate_joker(k, &mut ctx) {
                                joker_effects.push(e);
                                if tracing {
                                    whose.push(k);
                                }
                            }
                        }
                    }
                    if self.gs.areas.card(id).is_some_and(|c| c.lucky_trigger)
                        && let Some(c) = self.gs.areas.card_mut(id)
                    {
                        c.lucky_trigger = false;
                    }
                    for (n, e) in std::iter::once(&card_eff)
                        .chain(joker_effects.iter())
                        .enumerate()
                    {
                        // The card's own bonus, or a joker's effect on it.
                        let (kind, by, on) = if n == 0 {
                            (ScoreKind::Card, Some(id), None)
                        } else {
                            let by = e.card.or_else(|| whose.get(n - 1).copied());
                            (ScoreKind::Joker, by, Some(id))
                        };
                        let ev = |kind, c, m| {
                            let ev = ScoreEvent::new(kind, by, c, m);
                            if let Some(t) = on { ev.target(t) } else { ev }
                        };
                        if let Some(x) = e.chips {
                            hand_chips = self.mod_chips(lua::add(hand_chips, x));
                            self.record(|| ev(kind, hand_chips, mult).chips(x));
                        }
                        if let Some(x) = e.mult {
                            mult = mod_mult(lua::add(mult, x));
                            self.record(|| ev(kind, hand_chips, mult).mult(x));
                        }
                        if let Some(x) = e.p_dollars {
                            self.queue(Event::EaseDollars(x));
                            self.record(|| ev(kind, hand_chips, mult).dollars(x));
                        }
                        if let Some(x) = e.dollars {
                            self.queue(Event::EaseDollars(x));
                            self.record(|| ev(kind, hand_chips, mult).dollars(x));
                        }
                        if let Some(x) = &e.extra {
                            if let Some(m) = x.mult_mod {
                                mult = mod_mult(lua::add(mult, m));
                                self.record(|| ev(kind, hand_chips, mult).mult(m));
                            }
                            if let Some(c) = x.chip_mod {
                                hand_chips = self.mod_chips(lua::add(hand_chips, c));
                                self.record(|| ev(kind, hand_chips, mult).chips(c));
                            }
                            if x.swap {
                                let old = mult;
                                mult = mod_mult(hand_chips);
                                hand_chips = self.mod_chips(old);
                                self.record(|| ev(kind, hand_chips, mult).swapped());
                            }
                            if let Some(ev) = &x.event {
                                self.queue(ev.clone());
                            }
                        }
                        if let Some(x) = e.x_mult {
                            mult = mod_mult(lua::mul(mult, x));
                            self.record(|| ev(kind, hand_chips, mult).x_mult(x));
                        }
                        if let Some(ed) = e.edition {
                            let kind = ScoreKind::Edition;
                            hand_chips =
                                self.mod_chips(lua::add(hand_chips, ed.chip_mod.unwrap_or(0.0)));
                            if let Some(x) = ed.chip_mod {
                                self.record(|| ev(kind, hand_chips, mult).chips(x));
                            }
                            mult = lua::add(mult, ed.mult_mod.unwrap_or(0.0));
                            if let Some(x) = ed.mult_mod {
                                self.record(|| ev(kind, hand_chips, mult).mult(x));
                            }
                            mult = mod_mult(lua::mul(mult, ed.x_mult_mod.unwrap_or(1.0)));
                            if let Some(x) = ed.x_mult_mod {
                                self.record(|| ev(kind, hand_chips, mult).x_mult(x));
                            }
                        }
                    }
                }
            }

            let has_hand_ind = hooks & HOOK_IND_HAND != 0;
            let has_hand_rep = hooks & HOOK_REP_HAND != 0;
            for id in self.gs.areas.ids(AreaId::Hand) {
                // Fast skip when no held-card joker is active and the card has no held-card effect.
                if !has_hand_ind
                    && self
                        .gs
                        .areas
                        .card(id)
                        .is_some_and(|c| c.get_chip_h_mult() <= 0.0 && c.get_chip_h_x_mult() <= 0.0)
                {
                    continue;
                }
                let mut reps = 1usize;
                let mut j = 0;
                again.clear();
                while j < reps {
                    if j > 0 {
                        let by = again.get(j - 1).copied();
                        self.record(|| {
                            ScoreEvent::new(ScoreKind::Retrigger, by, hand_chips, mult).target(id)
                        });
                    }
                    joker_effects.clear();
                    whose.clear();
                    let card_eff = self.eval_held_card(id);
                    if has_hand_ind {
                        for k in self.gs.areas.ids(AreaId::Jokers) {
                            let mut ctx = self.scoring_ctx(Kind::Individual, &s);
                            ctx.cardarea = Some(AreaId::Hand);
                            ctx.other_card = Some(id);
                            if let Some(e) = self.calculate_joker(k, &mut ctx) {
                                joker_effects.push(e);
                                if tracing {
                                    whose.push(k);
                                }
                            }
                        }
                    }
                    if j == 0 {
                        let card_non_empty = !card_eff.is_empty();
                        let has_effect = card_non_empty || !joker_effects.is_empty();
                        if has_effect && let Some(n) = self.red_seal_repetitions(id) {
                            reps += n;
                            if tracing {
                                again.extend(std::iter::repeat_n(id, n));
                            }
                        }
                        if has_hand_rep {
                            let n_eff = 1 + joker_effects.len();
                            let mut ce_inline = [false; 16];
                            let mut ce_spill = Vec::new();
                            let card_effects: &[bool] = if n_eff <= ce_inline.len() {
                                ce_inline[0] = card_non_empty;
                                for (dst, e) in ce_inline[1..n_eff].iter_mut().zip(&joker_effects) {
                                    *dst = !e.is_empty();
                                }
                                &ce_inline[..n_eff]
                            } else {
                                ce_spill.reserve(n_eff);
                                ce_spill.push(card_non_empty);
                                ce_spill.extend(joker_effects.iter().map(|e| !e.is_empty()));
                                &ce_spill
                            };
                            for k in self.gs.areas.ids(AreaId::Jokers) {
                                let mut ctx = self.scoring_ctx(Kind::Repetition, &s);
                                ctx.cardarea = Some(AreaId::Hand);
                                ctx.other_card = Some(id);
                                ctx.card_effects = card_effects;
                                if let Some(e) = self.eval_joker(k, &mut ctx) {
                                    let n = e.repetitions.unwrap_or(0.0) as usize;
                                    reps += n;
                                    if tracing {
                                        again.extend(std::iter::repeat_n(e.card.unwrap_or(k), n));
                                    }
                                }
                            }
                        }
                    }
                    for (n, e) in std::iter::once(&card_eff)
                        .chain(joker_effects.iter())
                        .enumerate()
                    {
                        // The held card's own bonus, or a joker's effect on it.
                        let (kind, by, on) = if n == 0 {
                            (ScoreKind::Held, Some(id), None)
                        } else {
                            let by = e.card.or_else(|| whose.get(n - 1).copied());
                            (ScoreKind::Joker, by, Some(id))
                        };
                        let ev = |c, m| {
                            let ev = ScoreEvent::new(kind, by, c, m);
                            if let Some(t) = on { ev.target(t) } else { ev }
                        };
                        if let Some(x) = e.dollars {
                            self.queue(Event::EaseDollars(x));
                            self.record(|| ev(hand_chips, mult).dollars(x));
                        }
                        if let Some(x) = e.h_mult {
                            mult = mod_mult(lua::add(mult, x));
                            self.record(|| ev(hand_chips, mult).mult(x));
                        }
                        if let Some(x) = e.x_mult {
                            mult = mod_mult(lua::mul(mult, x));
                            self.record(|| ev(hand_chips, mult).x_mult(x));
                        }
                    }
                    j += 1;
                }
            }

            let jokers = self.gs.areas.ids(AreaId::Jokers);
            let consumables = self.gs.areas.ids(AreaId::Consumables);
            let has_other_joker = hooks & HOOK_OTHER_JOKER != 0;
            for id in jokers.iter().chain(consumables.iter()).copied() {
                let edition = self.edition_mods(id);
                let ed_event = |c, m| ScoreEvent::new(ScoreKind::Edition, Some(id), c, m);
                if let Some(ed) = edition {
                    if let Some(c) = ed.chip_mod {
                        hand_chips = self.mod_chips(lua::add(hand_chips, c));
                        self.record(|| ed_event(hand_chips, mult).chips(c));
                    }
                    if let Some(m) = ed.mult_mod {
                        mult = mod_mult(lua::add(mult, m));
                        self.record(|| ed_event(hand_chips, mult).mult(m));
                    }
                }
                let mut ctx = self.scoring_ctx(Kind::JokerMain, &s);
                ctx.cardarea = Some(AreaId::Jokers);
                if let Some(e) = self.eval_joker(id, &mut ctx) {
                    let by = Some(e.card.unwrap_or(id));
                    let ev = |c, m| ScoreEvent::new(ScoreKind::Joker, by, c, m);
                    if let Some(m) = e.mult_mod {
                        mult = mod_mult(lua::add(mult, m));
                        self.record(|| ev(hand_chips, mult).mult(m));
                    }
                    if let Some(c) = e.chip_mod {
                        hand_chips = self.mod_chips(lua::add(hand_chips, c));
                        self.record(|| ev(hand_chips, mult).chips(c));
                    }
                    if let Some(x) = e.xmult_mod {
                        mult = mod_mult(lua::mul(mult, x));
                        self.record(|| ev(hand_chips, mult).x_mult(x));
                    }
                    if let Some(x) = e.dollars {
                        // Matador: paid as it triggers.
                        self.record(|| ev(hand_chips, mult).dollars(x));
                    }
                }
                if has_other_joker {
                    for v in self.gs.areas.ids(AreaId::Jokers) {
                        let mut ctx = self.scoring_ctx(Kind::OtherJoker, &s);
                        ctx.other_joker = Some(id);
                        if let Some(e) = self.calculate_joker(v, &mut ctx) {
                            let by = Some(e.card.unwrap_or(v));
                            let ev = |c, m| ScoreEvent::new(ScoreKind::Joker, by, c, m).target(id);
                            if let Some(m) = e.mult_mod {
                                mult = mod_mult(lua::add(mult, m));
                                self.record(|| ev(hand_chips, mult).mult(m));
                            }
                            if let Some(c) = e.chip_mod {
                                hand_chips = self.mod_chips(lua::add(hand_chips, c));
                                self.record(|| ev(hand_chips, mult).chips(c));
                            }
                            if let Some(x) = e.xmult_mod {
                                mult = mod_mult(lua::mul(mult, x));
                                self.record(|| ev(hand_chips, mult).x_mult(x));
                            }
                        }
                    }
                }
                if let Some(x) = edition.and_then(|e| e.x_mult_mod) {
                    mult = mod_mult(lua::mul(mult, x));
                    self.record(|| ed_event(hand_chips, mult).x_mult(x));
                }
            }

            if let Some((c, m)) = self.back_final_scoring_step(hand_chips, mult) {
                mult = mod_mult(m);
                hand_chips = self.mod_chips(c);
                self.record(|| ScoreEvent::new(ScoreKind::Plasma, None, hand_chips, mult));
            }

            let mut destroyed = Vec::new();
            let has_destroying = hooks & HOOK_DESTROYING != 0;
            for &id in scoring {
                let mut hit = false;
                if has_destroying {
                    for j in self.gs.areas.ids(AreaId::Jokers) {
                        let mut ctx = Ctx::new(Kind::DestroyingCard);
                        ctx.destroying_card = Some(id);
                        ctx.full_hand = full_hand;
                        if self.calculate_joker(j, &mut ctx).is_some() {
                            hit = true;
                            break;
                        }
                    }
                }
                let glass = self.gs.areas.card(id).and_then(|c| {
                    (c.name() == "Glass Card" && !c.debuff).then(|| c.ability.extra.num())
                });
                if let Some(extra) = glass {
                    let roll = self.gs.rng.chance("glass");
                    if roll < self.gs.probabilities_normal / extra.unwrap_or(4.0) {
                        hit = true;
                    }
                }
                if hit {
                    let is_glass = self
                        .gs
                        .areas
                        .card(id)
                        .is_some_and(|c| c.name() == "Glass Card");
                    if let Some(c) = self.gs.areas.card_mut(id) {
                        if is_glass {
                            c.shattered = true;
                        } else {
                            c.destroyed = true;
                        }
                    }
                    destroyed.push(id);
                    self.record(|| {
                        ScoreEvent::new(ScoreKind::Destroyed, Some(id), hand_chips, mult)
                            .shattered(is_glass)
                    });
                }
            }
            if hooks & HOOK_REMOVE_CARDS != 0 {
                for j in self.gs.areas.ids(AreaId::Jokers) {
                    let mut ctx = Ctx::new(Kind::RemovePlayingCards);
                    ctx.cardarea = Some(AreaId::Jokers);
                    ctx.removed = &destroyed;
                    self.eval_joker(j, &mut ctx);
                }
            }
            for id in destroyed {
                self.queue(Event::RemoveCard(id));
            }
        } else {
            if tracing {
                let h = self.gs.hand(text);
                let (level, c, m) = (h.level, self.mod_chips(h.chips), mod_mult(h.mult));
                self.record(|| ScoreEvent::new(ScoreKind::Hand, None, c, m).level(level));
            }
            mult = mod_mult(0.0);
            hand_chips = self.mod_chips(0.0);
            self.record(|| ScoreEvent::new(ScoreKind::NotAllowed, None, hand_chips, mult));
            if hooks & HOOK_DEBUFFED != 0 {
                for j in self.gs.areas.ids(AreaId::Jokers) {
                    let mut ctx = self.scoring_ctx(Kind::DebuffedHand, &s);
                    ctx.cardarea = Some(AreaId::Jokers);
                    if let Some(e) = self.eval_joker(j, &mut ctx)
                        && let Some(x) = e.dollars
                    {
                        // Matador: paid as it triggers.
                        let by = Some(e.card.unwrap_or(j));
                        self.record(|| {
                            ScoreEvent::new(ScoreKind::Joker, by, hand_chips, mult).dollars(x)
                        });
                    }
                }
            }
        }

        let total = lua::floor(lua::mul(hand_chips, mult));
        let new_chips = lua::add(self.gs.chips, total);
        let deferred = if defer_set_chips
            && self.rt.queue.is_empty()
            && hooks & HOOK_AFTER == 0
            && self.gs.modifiers.is_empty()
        {
            Some(new_chips)
        } else {
            self.queue(Event::SetChips(new_chips));
            if hooks & HOOK_AFTER != 0 {
                for j in self.gs.areas.ids(AreaId::Jokers) {
                    let mut ctx = self.scoring_ctx(Kind::After, &s);
                    ctx.cardarea = Some(AreaId::Jokers);
                    self.eval_joker(j, &mut ctx);
                }
            }
            if self.gs.modifier("debuff_played_cards").is_some() {
                self.queue(Event::PermaDebuff(scoring.to_vec()));
            }
            None
        };
        self.gs.sim.last_score = Some(LastScore {
            hand_type: text,
            chips: hand_chips,
            mult,
            total,
            // Every payout of the hand fed `G.GAME.dollar_buffer`; its clearing events run later.
            dollars: self.rt.dollar_buffer,
            debuffed,
        });
        deferred
    }
}

/// The played hand as the scoring contexts see it.
struct Scoring {
    full_hand: Ids,
    scoring_hand: Ids,
    text: HandType,
    poker_hands: Option<PokerHands>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::debug::{AddKey, AddSpec};
    use crate::run::RunSpec;

    #[test]
    fn passive_joker_in_consumables_area_still_applies() {
        for id in [
            jackdaw_data::centers::J_FOUR_FINGERS,
            jackdaw_data::centers::J_SHORTCUT,
            jackdaw_data::centers::J_SMEARED,
            jackdaw_data::centers::J_SPLASH,
        ] {
            assert_eq!(jackdaw_data::same_name_centers(id), &[id]);
        }

        let spec = RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "SPLASH1".into(),
            challenge: None,
        };
        let mut g = Game::new_run(&spec).unwrap();
        g.step(&Action::SelectBlind).unwrap();
        g.debug_add(&AddSpec::new(AddKey::Joker(
            jackdaw_data::centers::J_SPLASH,
        )))
        .unwrap();

        // Move Splash from areas.jokers to areas.consumables via snapshot import.
        let mut snap = g.snapshot();
        let splash = snap["areas"]["jokers"]
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        snap["areas"]["consumables"]
            .as_array_mut()
            .unwrap()
            .push(splash);
        let mut g = Game::from_snapshot(&snap).unwrap();
        assert!(g.gs.areas.jokers().is_empty());
        assert_eq!(g.gs.areas.consumables().len(), 1);

        // Pick two cards of distinct ranks from hand (first two non-matching ranks).
        let hand = g.gs.areas.hand();
        let c1 = &hand[0];
        let (idx2, c2) = hand
            .iter()
            .enumerate()
            .find(|(_, c)| c.get_id() != c1.get_id())
            .expect("hand has two distinct ranks");
        let expected_chips = 5.0 + c1.get_chip_bonus() + c2.get_chip_bonus();

        g.step(&Action::PlayHand(vec![0, idx2])).unwrap();
        let score = g.gs.sim.last_score.as_ref().expect("hand scored");
        assert_eq!(score.hand_type, HandType::HighCard);
        assert_eq!(score.chips, expected_chips);
    }
}
