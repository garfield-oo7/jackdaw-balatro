//! Scoring a played hand: `G.FUNCS.evaluate_play` (state_events.lua:571-1086), `eval_card`
//! (common_events.lua:580-656) and `level_up_hand` (common_events.lua:464-493).

use jackdaw_data::HANDS;

use crate::area::AreaId;
use crate::area::Ids;
use crate::card::Card;
use crate::event::Event;
use crate::game::Game;
use crate::hand_eval::{EvalCard, EvalCards, EvalFlags, HandType};
use crate::joker::{
    Ctx, HOOK_AFTER, HOOK_BEFORE, HOOK_DEBUFFED, HOOK_DESTROYING, HOOK_IND_HAND, HOOK_IND_PLAY,
    HOOK_MUTATES_SCORE, HOOK_OTHER_JOKER, HOOK_REMOVE_CARDS, HOOK_REP_HAND, HOOK_REP_PLAY, Kind,
    UndoKind,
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

pub(crate) const MAX_UNDO_JOKERS: usize = 16;

/// Precomputed per-board scoring metadata shared across all combos of one hand (or all draws of
/// a discard menu): avoids re-scanning `jokers`, `consumables`, `blind`, `modifiers`, `tags`, and
/// `has_update_cards` on every combo.
#[derive(Clone, Debug)]
pub struct ScorePlan {
    pub(crate) hooks: u16,
    pub(crate) four_fingers: bool,
    pub(crate) shortcut: bool,
    pub(crate) smeared: bool,
    pub(crate) splash: bool,
    pub(crate) has_update_cards: bool,
    pub(crate) can_score_only: bool,
    pub(crate) can_undo_jokers: bool,
    pub(crate) can_undo_base: bool,
    pub(crate) readonly_base: bool,
    pub(crate) undo_jokers: [(u32, UndoKind); MAX_UNDO_JOKERS],
    pub(crate) undo_joker_len: u8,
    pub(crate) undo_played_perma: bool,
    pub(crate) undo_queue: bool,
    pub(crate) undo_blind: bool,
    pub(crate) undo_needs_roll_bound: bool,
    pub(crate) jokers_ids: Ids,
    pub(crate) consumables_ids: Ids,
}

impl Game {
    /// Compute a [`ScorePlan`] once for a `SelectingHand` board before scoring many combos.
    pub fn score_plan(&self) -> ScorePlan {
        let jokers_ids = self.gs.areas.ids(AreaId::Jokers);
        let consumables_ids = self.gs.areas.ids(AreaId::Consumables);
        let (mut four_fingers, mut shortcut, mut smeared, mut splash) =
            (false, false, false, false);
        let mut hooks = 0u16;
        let mut can_undo_jokers = true;
        let mut undo_jokers = [(0u32, UndoKind::Clean); MAX_UNDO_JOKERS];
        let mut undo_joker_len = 0usize;
        let mut undo_played_perma = false;
        let mut undo_queue = false;
        let mut undo_needs_roll_bound = false;
        let mut record_undo = |sort_id: u32, kind: UndoKind| match kind {
            UndoKind::Clean | UndoKind::Copy => {}
            UndoKind::Mult | UndoKind::XMult | UndoKind::ExtraChips | UndoKind::Loyalty => {
                if undo_joker_len < MAX_UNDO_JOKERS {
                    undo_jokers[undo_joker_len] = (sort_id, kind);
                    undo_joker_len += 1;
                } else {
                    can_undo_jokers = false;
                }
            }
            UndoKind::QueueOnly => undo_queue = true,
            UndoKind::PlayedPerma => undo_played_perma = true,
            UndoKind::RollBoundOnly => {
                undo_needs_roll_bound = true;
                undo_queue = true;
            }
            UndoKind::Irreversible => can_undo_jokers = false,
        };
        for j in self.gs.areas.jokers() {
            hooks |= crate::joker::center_score_hooks(j.center);
            record_undo(j.sort_id, crate::joker::center_undo_kind(j.center));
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
        let mut consumables_affect_score = false;
        let has_observatory = self
            .gs
            .sets
            .used_vouchers
            .contains(jackdaw_data::centers::V_OBSERVATORY);
        for c in self.gs.areas.consumables() {
            if c.is_joker() {
                hooks |=
                    crate::joker::center_score_hooks(c.center) & (HOOK_BEFORE | HOOK_MUTATES_SCORE);
                record_undo(c.sort_id, crate::joker::center_undo_kind(c.center));
                consumables_affect_score = true;
            } else if c.edition.is_some()
                || (has_observatory && c.set() == jackdaw_data::CenterSet::Planet)
            {
                consumables_affect_score = true;
            }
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
        let has_update_cards = self.has_update_cards();
        let active_boss = self.active_boss_name();
        let can_score_only = self.gs.areas.play().is_empty()
            && self.rt.queue.is_empty()
            && self.rt.highlighted.is_empty()
            && self.gs.modifiers.is_empty()
            && self.gs.tags.is_empty()
            && !self.trace.enabled
            && !self.playing_cards().any(|c| c.ability.forced_selection)
            && !matches!(active_boss, "The Hook" | "Crimson Heart" | "The Tooth");
        let undo_blind = self.gs.blind.as_ref().is_some_and(|b| {
            !b.disabled && matches!(active_boss, "The Eye" | "The Mouth" | "The Arm" | "The Ox")
        });
        let can_undo_base = can_score_only && !has_update_cards && can_undo_jokers;
        let standard_blind = self.gs.blind.as_ref().is_none_or(|b| {
            b.disabled
                || matches!(
                    b.key,
                    None | Some(jackdaw_data::blinds::BL_SMALL | jackdaw_data::blinds::BL_BIG)
                )
        });
        let readonly_base = can_score_only
            && jokers_ids.is_empty()
            && !consumables_affect_score
            && standard_blind
            && self.gs.back != jackdaw_data::centers::B_PLASMA;
        ScorePlan {
            hooks,
            four_fingers,
            shortcut,
            smeared,
            splash,
            has_update_cards,
            can_score_only,
            can_undo_jokers,
            can_undo_base,
            readonly_base,
            undo_jokers,
            undo_joker_len: undo_joker_len as u8,
            undo_played_perma,
            undo_queue,
            undo_blind,
            undo_needs_roll_bound,
            jokers_ids,
            consumables_ids,
        }
    }

    /// Run `update_cards()` once on this owned scoring board and build a [`ScorePlan`] where
    /// per-combo `update_cards()` is already satisfied (so tally-bearing jokers like Swashbuckler,
    /// Stencil, Throwback, Steel/Stone Joker still use the zero-clone undo fast path).
    pub fn score_plan_prepared(&mut self) -> ScorePlan {
        let mut plan = self.score_plan();
        if plan.has_update_cards {
            self.update_cards();
            plan.has_update_cards = false;
            plan.can_undo_base = plan.can_score_only && plan.can_undo_jokers;
        }
        plan
    }

    /// Zero-clone read-only scorer assuming `plan.readonly_base` is true and `sorted_pos` are
    /// validated ascending hand positions (`1..=5`).
    pub(crate) fn score_play_readonly_unchecked(&self, sorted_pos: &[usize]) -> Option<LastScore> {
        let n = sorted_pos.len();
        let hand = self.gs.areas.hand();
        let mut played: [&Card; 5] = [&hand[sorted_pos[0]]; 5];
        let mut play_mask = 0u64;
        for (i, &pos) in sorted_pos.iter().enumerate() {
            let c = &hand[pos];
            if !c.debuff && c.effect() == Some("Lucky Card") {
                return None;
            }
            played[i] = c;
            if pos < 64 {
                play_mask |= 1u64 << pos;
            }
        }
        let info = crate::hand_eval::get_poker_hand_summary_from_slice(
            &played[..n],
            false,
            EvalFlags {
                four_fingers: false,
                shortcut: false,
            },
        );
        let text = info.hand?;
        let mut score_mask = info.scoring_mask as u8;
        for (i, &c) in played[..n].iter().enumerate() {
            if c.is_stone() {
                score_mask |= 1u8 << i;
            }
        }
        let h = self.gs.hand(text);
        let mut mult = mod_mult(h.mult);
        let mut hand_chips = h.chips;
        let mut dollar_buffer = self.rt.dollar_buffer;

        for (i, &c) in played[..n].iter().enumerate() {
            if (score_mask & (1u8 << i)) == 0 || c.debuff {
                continue;
            }
            let reps = 1usize + usize::from(c.seal == Some(crate::card::Seal::Red));
            let chips = c.get_chip_bonus();
            let card_mult = if !c.is_joker() && c.ability.mult > 0.0 {
                c.ability.mult
            } else {
                0.0
            };
            let x_mult = c.get_chip_x_mult();
            let mut p_dollars = 0.0;
            if c.seal == Some(crate::card::Seal::Gold) {
                p_dollars += 3.0;
            }
            if c.ability.p_dollars > 0.0 {
                p_dollars += c.ability.p_dollars;
            }
            let ed = c.get_edition();
            for _ in 0..reps {
                if chips > 0.0 {
                    hand_chips = lua::add(hand_chips, chips);
                }
                if card_mult > 0.0 {
                    mult = mod_mult(lua::add(mult, card_mult));
                }
                if p_dollars > 0.0 {
                    dollar_buffer += p_dollars;
                }
                if x_mult > 0.0 {
                    mult = mod_mult(lua::mul(mult, x_mult));
                }
                if let Some(e) = ed {
                    hand_chips = lua::add(hand_chips, e.chips.get().unwrap_or(0.0));
                    mult = lua::add(mult, e.mult.get().unwrap_or(0.0));
                    mult = mod_mult(lua::mul(mult, e.x_mult.get().unwrap_or(1.0)));
                }
            }
        }

        let hand_len = hand.len();
        for pos in 0..hand_len {
            let played_here = if pos < 64 {
                (play_mask & (1u64 << pos)) != 0
            } else {
                sorted_pos.contains(&pos)
            };
            if played_here {
                continue;
            }
            let c = &hand[pos];
            let h_mult = c.get_chip_h_mult();
            let h_x_mult = c.get_chip_h_x_mult();
            if h_mult <= 0.0 && h_x_mult <= 0.0 {
                continue;
            }
            let reps = 1usize + usize::from(!c.debuff && c.seal == Some(crate::card::Seal::Red));
            for _ in 0..reps {
                if h_mult > 0.0 {
                    mult = mod_mult(lua::add(mult, h_mult));
                }
                if h_x_mult > 0.0 {
                    mult = mod_mult(lua::mul(mult, h_x_mult));
                }
            }
        }

        let total = lua::floor(lua::mul(hand_chips, mult));
        Some(LastScore {
            hand_type: text,
            chips: hand_chips,
            mult,
            total,
            dollars: dollar_buffer,
            debuffed: false,
        })
    }

    /// [`Game::evaluate_play_score_only`] using a precomputed [`ScorePlan`] and inline stack
    /// buffer for per-card joker effects (zero heap allocations for up to 8 triggering jokers).
    pub(crate) fn evaluate_play_score_only_plan(
        &mut self,
        plan: &ScorePlan,
        restore_hand_state: bool,
    ) -> Option<LastScore> {
        let full_hand = self.gs.areas.ids(AreaId::Play);
        let jokers_ids = &plan.jokers_ids;
        let consumables_ids = &plan.consumables_ids;
        let hooks = plan.hooks;
        let info = crate::hand_eval::get_poker_hand_summary_from_cards(
            self.gs.areas.play(),
            plan.smeared,
            EvalFlags {
                four_fingers: plan.four_fingers,
                shortcut: plan.shortcut,
            },
        );
        let text = info.hand?;
        let saved_hand_state = if restore_hand_state {
            Some((*self.gs.hand(text), self.gs.last_hand_played))
        } else {
            None
        };
        let h = self.gs.hand_mut(text);
        h.played += 1.0;
        h.played_this_round += 1.0;
        h.visible = true;
        self.gs.last_hand_played = Some(text);

        let mut scoring = Ids::from_slice(&[]);
        if plan.splash {
            scoring = full_hand.clone();
        } else {
            let mut mask = info.scoring_mask;
            for (i, c) in self.gs.areas.play().iter().enumerate() {
                if c.is_stone() {
                    mask |= 1u16 << i;
                }
            }
            for (i, &id) in full_hand.iter().enumerate() {
                if (mask & (1u16 << i)) != 0 {
                    scoring.push(id);
                }
            }
        }
        let s = Scoring {
            full_hand,
            scoring_hand: scoring,
            text,
            poker_hands_mask: info.mask,
        };
        let full_hand = &s.full_hand;
        let scoring = &s.scoring_hand;
        let mut eff_spill: Vec<Effect> = Vec::new();
        let has_ind_play = hooks & HOOK_IND_PLAY != 0;

        let mut mult;
        let mut hand_chips;
        let debuffed = self.blind_debuff_hand(full_hand.len(), info.mask, text, false);
        if !debuffed {
            if hooks & HOOK_BEFORE != 0 {
                for &j in jokers_ids {
                    let mut ctx = self.scoring_ctx(Kind::Before, &s);
                    ctx.cardarea = Some(AreaId::Jokers);
                    let Some(e) = self.eval_joker(j, &mut ctx) else {
                        continue;
                    };
                    if e.level_up {
                        self.level_up_hand(text, 1.0);
                    }
                }
            }
            mult = mod_mult(self.gs.hand(text).mult);
            hand_chips = self.mod_chips(self.gs.hand(text).chips);
            let (m, c, _changed) = self.blind_modify_hand(mult, hand_chips);
            mult = mod_mult(m);
            hand_chips = self.mod_chips(c);

            for &id in scoring {
                let (debuff, red_seal, is_lucky) = match self.gs.areas.card(id) {
                    Some(c) => (
                        c.debuff,
                        !c.debuff && c.seal == Some(crate::card::Seal::Red),
                        c.effect() == Some("Lucky Card"),
                    ),
                    None => continue,
                };
                if debuff {
                    if let Some(b) = self.gs.blind.as_mut() {
                        b.triggered = true;
                    }
                    continue;
                }
                let mut reps = 1usize + usize::from(red_seal);
                if hooks & HOOK_REP_PLAY != 0 {
                    for &j in jokers_ids {
                        let mut ctx = self.scoring_ctx(Kind::Repetition, &s);
                        ctx.cardarea = Some(AreaId::Play);
                        ctx.other_card = Some(id);
                        if let Some(e) = self.eval_joker(j, &mut ctx) {
                            reps += e.repetitions.unwrap_or(0.0) as usize;
                        }
                    }
                }
                if !has_ind_play && !is_lucky {
                    let c = self.gs.areas.card(id).expect("played card");
                    let chips = c.get_chip_bonus();
                    let card_mult = if !c.is_joker() && c.ability.mult > 0.0 {
                        c.ability.mult
                    } else {
                        0.0
                    };
                    let x_mult = c.get_chip_x_mult();
                    let mut p_dollars = 0.0;
                    if c.seal == Some(crate::card::Seal::Gold) {
                        p_dollars += 3.0;
                    }
                    if c.ability.p_dollars > 0.0 {
                        p_dollars += c.ability.p_dollars;
                    }
                    let ed = c.get_edition();
                    for _ in 0..reps {
                        if chips > 0.0 {
                            hand_chips = self.mod_chips(lua::add(hand_chips, chips));
                        }
                        if card_mult > 0.0 {
                            mult = mod_mult(lua::add(mult, card_mult));
                        }
                        if p_dollars > 0.0 {
                            self.rt.dollar_buffer += p_dollars;
                        }
                        if x_mult > 0.0 {
                            mult = mod_mult(lua::mul(mult, x_mult));
                        }
                        if let Some(e) = ed {
                            hand_chips =
                                self.mod_chips(lua::add(hand_chips, e.chips.get().unwrap_or(0.0)));
                            mult = lua::add(mult, e.mult.get().unwrap_or(0.0));
                            mult = mod_mult(lua::mul(mult, e.x_mult.get().unwrap_or(1.0)));
                        }
                    }
                    continue;
                }
                for _ in 0..reps {
                    eff_spill.clear();
                    let card_eff = self.eval_played_card_score_only(id);
                    if has_ind_play {
                        for &k in jokers_ids {
                            let mut ctx = self.scoring_ctx(Kind::Individual, &s);
                            ctx.cardarea = Some(AreaId::Play);
                            ctx.other_card = Some(id);
                            if let Some(e) = self.calculate_joker(k, &mut ctx) {
                                eff_spill.push(e);
                            }
                        }
                    }
                    if is_lucky
                        && self.gs.areas.card(id).is_some_and(|c| c.lucky_trigger)
                        && let Some(c) = self.gs.areas.card_mut(id)
                    {
                        c.lucky_trigger = false;
                    }
                    let apply_eff = |g: &Game, e: &Effect, hc: &mut f64, m: &mut f64| {
                        if let Some(x) = e.chips {
                            *hc = g.mod_chips(lua::add(*hc, x));
                        }
                        if let Some(x) = e.mult {
                            *m = mod_mult(lua::add(*m, x));
                        }
                        if let Some(x) = &e.extra {
                            if let Some(mm) = x.mult_mod {
                                *m = mod_mult(lua::add(*m, mm));
                            }
                            if let Some(cc) = x.chip_mod {
                                *hc = g.mod_chips(lua::add(*hc, cc));
                            }
                            if x.swap {
                                let old = *m;
                                *m = mod_mult(*hc);
                                *hc = g.mod_chips(old);
                            }
                        }
                        if let Some(x) = e.x_mult {
                            *m = mod_mult(lua::mul(*m, x));
                        }
                        if let Some(ed) = e.edition {
                            *hc = g.mod_chips(lua::add(*hc, ed.chip_mod.unwrap_or(0.0)));
                            *m = lua::add(*m, ed.mult_mod.unwrap_or(0.0));
                            *m = mod_mult(lua::mul(*m, ed.x_mult_mod.unwrap_or(1.0)));
                        }
                    };
                    apply_eff(self, &card_eff, &mut hand_chips, &mut mult);
                    for e in &eff_spill {
                        apply_eff(self, e, &mut hand_chips, &mut mult);
                    }
                }
            }

            let has_hand_ind = hooks & HOOK_IND_HAND != 0;
            let has_hand_rep = hooks & HOOK_REP_HAND != 0;
            // Fast scan of hand cards without building `Ids` unless a card actually triggers.
            let mut active_hand = Ids::from_slice(&[]);
            if has_hand_ind {
                active_hand = self.gs.areas.ids(AreaId::Hand);
            } else {
                for c in self.gs.areas.hand() {
                    if c.get_chip_h_mult() > 0.0 || c.get_chip_h_x_mult() > 0.0 {
                        active_hand.push(c.sort_id);
                    }
                }
            }
            for id in active_hand {
                let mut reps = 1usize;
                let mut j = 0;
                while j < reps {
                    eff_spill.clear();
                    let card_eff = self.eval_held_card(id);
                    if has_hand_ind {
                        for &k in jokers_ids {
                            let mut ctx = self.scoring_ctx(Kind::Individual, &s);
                            ctx.cardarea = Some(AreaId::Hand);
                            ctx.other_card = Some(id);
                            if let Some(e) = self.calculate_joker(k, &mut ctx) {
                                eff_spill.push(e);
                            }
                        }
                    }
                    if j == 0 {
                        let card_non_empty = !card_eff.is_empty();
                        let has_effect = card_non_empty || !eff_spill.is_empty();
                        if has_effect && let Some(n) = self.red_seal_repetitions(id) {
                            reps += n;
                        }
                        if has_hand_rep {
                            let total_eff = 1 + eff_spill.len();
                            let mut ce_inline = [false; 16];
                            let mut ce_spill = Vec::new();
                            let card_effects: &[bool] = if total_eff <= ce_inline.len() {
                                ce_inline[0] = card_non_empty;
                                for (idx, e) in eff_spill.iter().enumerate() {
                                    ce_inline[1 + idx] = !e.is_empty();
                                }
                                &ce_inline[..total_eff]
                            } else {
                                ce_spill.reserve(total_eff);
                                ce_spill.push(card_non_empty);
                                ce_spill.extend(eff_spill.iter().map(|e| !e.is_empty()));
                                &ce_spill
                            };
                            for &k in jokers_ids {
                                let mut ctx = self.scoring_ctx(Kind::Repetition, &s);
                                ctx.cardarea = Some(AreaId::Hand);
                                ctx.other_card = Some(id);
                                ctx.card_effects = card_effects;
                                if let Some(e) = self.eval_joker(k, &mut ctx) {
                                    reps += e.repetitions.unwrap_or(0.0) as usize;
                                }
                            }
                        }
                    }
                    if let Some(x) = card_eff.h_mult {
                        mult = mod_mult(lua::add(mult, x));
                    }
                    if let Some(x) = card_eff.x_mult {
                        mult = mod_mult(lua::mul(mult, x));
                    }
                    for e in &eff_spill {
                        if let Some(x) = e.h_mult {
                            mult = mod_mult(lua::add(mult, x));
                        }
                        if let Some(x) = e.x_mult {
                            mult = mod_mult(lua::mul(mult, x));
                        }
                    }
                    j += 1;
                }
            }

            let has_other_joker = hooks & HOOK_OTHER_JOKER != 0;
            for id in jokers_ids.iter().chain(consumables_ids.iter()).copied() {
                let edition = self.edition_mods(id);
                if let Some(ed) = edition {
                    if let Some(c) = ed.chip_mod {
                        hand_chips = self.mod_chips(lua::add(hand_chips, c));
                    }
                    if let Some(m) = ed.mult_mod {
                        mult = mod_mult(lua::add(mult, m));
                    }
                }
                let mut ctx = self.scoring_ctx(Kind::JokerMain, &s);
                ctx.cardarea = Some(AreaId::Jokers);
                if let Some(e) = self.eval_joker(id, &mut ctx) {
                    if let Some(m) = e.mult_mod {
                        mult = mod_mult(lua::add(mult, m));
                    }
                    if let Some(c) = e.chip_mod {
                        hand_chips = self.mod_chips(lua::add(hand_chips, c));
                    }
                    if let Some(x) = e.xmult_mod {
                        mult = mod_mult(lua::mul(mult, x));
                    }
                }
                if has_other_joker {
                    for &v in jokers_ids {
                        let mut ctx = self.scoring_ctx(Kind::OtherJoker, &s);
                        ctx.other_joker = Some(id);
                        if let Some(e) = self.calculate_joker(v, &mut ctx) {
                            if let Some(m) = e.mult_mod {
                                mult = mod_mult(lua::add(mult, m));
                            }
                            if let Some(c) = e.chip_mod {
                                hand_chips = self.mod_chips(lua::add(hand_chips, c));
                            }
                            if let Some(x) = e.xmult_mod {
                                mult = mod_mult(lua::mul(mult, x));
                            }
                        }
                    }
                }
                if let Some(x) = edition.and_then(|e| e.x_mult_mod) {
                    mult = mod_mult(lua::mul(mult, x));
                }
            }

            if let Some((c, m)) = self.back_final_scoring_step(hand_chips, mult) {
                mult = mod_mult(m);
                hand_chips = self.mod_chips(c);
            }
        } else {
            mult = mod_mult(0.0);
            hand_chips = self.mod_chips(0.0);
            if hooks & HOOK_DEBUFFED != 0 {
                for &j in jokers_ids {
                    let mut ctx = self.scoring_ctx(Kind::DebuffedHand, &s);
                    ctx.cardarea = Some(AreaId::Jokers);
                    let _ = self.eval_joker(j, &mut ctx);
                }
            }
        }

        let total = lua::floor(lua::mul(hand_chips, mult));
        let score = LastScore {
            hand_type: text,
            chips: hand_chips,
            mult,
            total,
            dollars: self.rt.dollar_buffer,
            debuffed,
        };
        if let Some((hs, last_hp)) = saved_hand_state {
            *self.gs.hand_mut(text) = hs;
            self.gs.last_hand_played = last_hp;
        } else {
            self.gs.sim.last_score = Some(score);
        }
        Some(score)
    }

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
        ctx.poker_hands_mask = s.poker_hands_mask;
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
        } else {
            let mut mask = info.scoring_mask;
            for (i, c) in self.gs.areas.play().iter().enumerate() {
                if c.is_stone() {
                    mask |= 1u16 << i;
                }
            }
            for (i, &id) in full_hand.iter().enumerate() {
                if (mask & (1u16 << i)) != 0 {
                    scoring.push(id);
                }
            }
        }
        let s = Scoring {
            full_hand,
            scoring_hand: scoring,
            text,
            poker_hands_mask: info.mask,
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

    /// `eval_played_card` variant for `evaluate_play_score_only`: updates `rt.dollar_buffer`
    /// (read by Bull/Bootstraps during scoring) without pushing `ClearDollarBuffer` onto `rt.queue`.
    fn eval_played_card_score_only(&mut self, id: u32) -> Effect {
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
                self.rt.dollar_buffer += p_dollars;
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
            self.rt.dollar_buffer += p_dollars;
        }
        ret
    }

    /// Zero-clone, zero-mutation read-only play scorer when no jokers, consumables, active boss
    /// blind, modifiers, Plasma Deck, or non-debuffed Lucky cards are present. Returns `None` if
    /// the general mutable path is required.
    pub(crate) fn score_play_readonly(&self, sorted_pos: &[usize]) -> Option<LastScore> {
        let n = sorted_pos.len();
        if n == 0
            || n > 5
            || !self.gs.areas.jokers().is_empty()
            || !self.gs.areas.consumables().is_empty()
            || !self.gs.modifiers.is_empty()
            || self.gs.back == jackdaw_data::centers::B_PLASMA
        {
            return None;
        }
        if let Some(b) = &self.gs.blind
            && !b.disabled
            && !matches!(
                b.key,
                None | Some(jackdaw_data::blinds::BL_SMALL | jackdaw_data::blinds::BL_BIG)
            )
        {
            return None;
        }
        self.score_play_readonly_unchecked(sorted_pos)
    }

    /// Whether `evaluate_play_score_only` can run in-place on `self` and undo its tiny scalar/list
    /// writes without cloning `Game` (no mutating jokers, no Lucky cards in play, no Eye/Mouth/Arm/Ox,
    /// and no per-frame tally update needed).
    pub(crate) fn can_score_with_undo(&self, sorted_pos: &[usize]) -> bool {
        if let Some(b) = &self.gs.blind
            && !b.disabled
            && matches!(
                self.blind_name(),
                "The Eye" | "The Mouth" | "The Arm" | "The Ox"
            )
        {
            return false;
        }
        for j in self.gs.areas.jokers() {
            if (crate::joker::center_score_hooks(j.center) & (HOOK_BEFORE | HOOK_MUTATES_SCORE))
                != 0
            {
                return false;
            }
        }
        for c in self.gs.areas.consumables() {
            if c.is_joker()
                && (crate::joker::center_score_hooks(c.center) & (HOOK_BEFORE | HOOK_MUTATES_SCORE))
                    != 0
            {
                return false;
            }
        }
        let hand = self.gs.areas.hand();
        for &pos in sorted_pos {
            let c = &hand[pos];
            if !c.debuff && c.effect() == Some("Lucky Card") {
                return false;
            }
        }
        !self.has_update_cards()
    }

    /// Score-only variant of [`Game::evaluate_play_inner`]: computes the exact `LastScore`
    /// (`hand_type`, `chips`, `mult`, `total`, `dollars`, `debuffed`) and stops before post-score
    /// card destruction (Glass shatter / `DestroyingCard` / `RemovePlayingCards`), `HOOK_AFTER`,
    /// `PermaDebuff`, and `SetChips`. When `restore_hand_state` is true, restores `gs.hands[text]`
    /// and `gs.last_hand_played` before returning.
    pub(crate) fn evaluate_play_score_only(
        &mut self,
        restore_hand_state: bool,
    ) -> Option<LastScore> {
        let plan = self.score_plan();
        self.evaluate_play_score_only_plan(&plan, restore_hand_state)
    }
}

/// The played hand as the scoring contexts see it.
struct Scoring {
    full_hand: Ids,
    scoring_hand: Ids,
    text: HandType,
    poker_hands_mask: u16,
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

    fn assert_last_score_bit_eq(got: &LastScore, want: &LastScore, ctx: &str) {
        assert_eq!(got.hand_type, want.hand_type, "{ctx}: hand_type");
        assert_eq!(got.chips.to_bits(), want.chips.to_bits(), "{ctx}: chips");
        assert_eq!(got.mult.to_bits(), want.mult.to_bits(), "{ctx}: mult");
        assert_eq!(got.total.to_bits(), want.total.to_bits(), "{ctx}: total");
        assert_eq!(
            got.dollars.to_bits(),
            want.dollars.to_bits(),
            "{ctx}: dollars"
        );
        assert_eq!(got.debuffed, want.debuffed, "{ctx}: debuffed");
    }

    fn verify_all_score_paths(g: &Game, combo: &[usize], label: &str) {
        let mut ref_g = g.clone();
        ref_g
            .step_in_place(&Action::PlayHand(combo.to_vec()))
            .unwrap();
        let want = ref_g.gs.sim.last_score.expect("ref last_score");

        let mut g_only = g.clone();
        let got_only = g_only.score_play_only(combo).unwrap();
        assert_last_score_bit_eq(&got_only, &want, &format!("{label} score_play_only"));

        if let Some(res) = g.score_play_readonly_direct(combo) {
            let got_ro = res.unwrap();
            assert_last_score_bit_eq(
                &got_ro,
                &want,
                &format!("{label} score_play_readonly_direct"),
            );
        }

        let mut g_undo = g.clone();
        let snap_before = g_undo.snapshot();
        if let Some(res) = g_undo.score_play_with_undo(combo) {
            let got_undo = res.unwrap();
            assert_last_score_bit_eq(&got_undo, &want, &format!("{label} score_play_with_undo"));
            assert_eq!(
                g_undo.snapshot(),
                snap_before,
                "{label}: score_play_with_undo mutated state"
            );
        }

        let mut g_plan = g.clone();
        let plan = g_plan.score_plan_prepared();
        let snap_plan = g_plan.snapshot();
        if let Some(res) = g_plan.score_play_with_plan(&plan, combo) {
            let got_plan = res.unwrap();
            assert_last_score_bit_eq(&got_plan, &want, &format!("{label} score_play_with_plan"));
            assert_eq!(
                g_plan.snapshot(),
                snap_plan,
                "{label}: score_play_with_plan mutated state"
            );
        }

        let mut g_plan_only = g.clone();
        let plan2 = g_plan_only.score_plan_prepared();
        let got_plan_only = g_plan_only
            .score_play_only_with_plan(&plan2, combo)
            .unwrap();
        assert_last_score_bit_eq(
            &got_plan_only,
            &want,
            &format!("{label} score_play_only_with_plan"),
        );
    }

    #[test]
    fn score_play_fast_paths_match_full_step_across_jokers_enhancements_and_bosses() {
        use crate::card::{EditionKind, Seal};
        use crate::rng::RollBound;

        // 1. Plain hand (readonly path) + Plasma Deck + enhancements/seals/editions.
        for back in [
            jackdaw_data::centers::B_RED,
            jackdaw_data::centers::B_PLASMA,
        ] {
            let spec = RunSpec {
                back,
                stake: 1,
                seed: "TURBO_BASE1".into(),
                challenge: None,
            };
            let mut g = Game::new_run(&spec).unwrap();
            g.step(&Action::SelectBlind).unwrap();
            // Add enhanced/sealed/editioned cards into hand.
            for (key, enh, ed, seal) in [
                (
                    "H_A",
                    Some(jackdaw_data::centers::M_GLASS),
                    Some(EditionKind::Polychrome),
                    Some(Seal::Red),
                ),
                (
                    "S_K",
                    Some(jackdaw_data::centers::M_STEEL),
                    Some(EditionKind::Holo),
                    Some(Seal::Gold),
                ),
                (
                    "D_Q",
                    Some(jackdaw_data::centers::M_STONE),
                    Some(EditionKind::Foil),
                    None,
                ),
                ("C_J", Some(jackdaw_data::centers::M_LUCKY), None, None),
                ("H_T", Some(jackdaw_data::centers::M_GOLD), None, None),
            ] {
                let mut add = AddSpec::new(AddKey::parse(key).unwrap());
                add.enhancement = enh;
                add.edition = ed;
                add.seal = seal;
                g.debug_add(&add).unwrap();
            }
            for bound in [None, Some(RollBound::Low), Some(RollBound::High)] {
                let mut gb = g.clone();
                gb.set_roll_bound(bound);
                let n = gb.gs.areas.hand().len();
                verify_all_score_paths(&gb, &[0], &format!("{back:?} {bound:?} [0]"));
                verify_all_score_paths(
                    &gb,
                    &[n - 5, n - 4, n - 3, n - 2, n - 1],
                    &format!("{back:?} {bound:?} enhanced5"),
                );
            }
        }

        // 2. Diverse jokers (passive, individual play/hand, retriggers, scaling/mutating,
        //    tally-bearing, Bull/Bootstraps, Blueprint/Brainstorm, Splash/FourFingers, plus
        //    held Tarots/Planets with and without Observatory).
        let joker_sets: &[&[&str]] = &[
            &["j_joker", "j_jolly", "j_sly"],
            &[
                "j_greedy_joker",
                "j_fibonacci",
                "j_photograph",
                "j_hanging_chad",
            ],
            &["j_baron", "j_raised_fist", "j_mime", "j_shoot_the_moon"],
            &["j_ride_the_bus", "j_green_joker", "j_square", "j_runner"],
            &["j_obelisk", "j_space", "j_misprint", "j_bloodstone"],
            &["j_swashbuckler", "j_stencil", "j_steel_joker", "j_stone"],
            &["j_bull", "j_bootstraps", "j_reserved_parking", "j_business"],
            &["j_blueprint", "j_brainstorm", "j_joker", "j_splash"],
            &["j_four_fingers", "j_shortcut", "j_smeared", "j_baseball"],
            &["j_8_ball", "j_superposition", "j_vagabond", "j_wee"],
        ];
        for (si, jokers) in joker_sets.iter().enumerate() {
            let spec = RunSpec {
                back: jackdaw_data::centers::B_RED,
                stake: 1,
                seed: format!("TURBO_J{si}"),
                challenge: None,
            };
            let mut g = Game::new_run(&spec).unwrap();
            g.step(&Action::SelectBlind).unwrap();
            g.debug_set(crate::debug::SetField::Money(40.0));
            for &jk in *jokers {
                let c = jackdaw_data::center_by_key(jk).unwrap();
                g.debug_add(&AddSpec::new(AddKey::Joker(c))).unwrap();
            }
            // Add a Tarot and a Planet to consumables (regression check for non-Joker DISPATCH).
            g.debug_add(&AddSpec::new(AddKey::Consumable(
                jackdaw_data::centers::C_HERMIT,
            )))
            .unwrap();
            g.debug_add(&AddSpec::new(AddKey::Consumable(
                jackdaw_data::centers::C_PLUTO,
            )))
            .unwrap();
            verify_all_score_paths(&g, &[0, 1], &format!("joker_set_{si} [0,1]"));
            verify_all_score_paths(&g, &[0, 1, 2, 3, 4], &format!("joker_set_{si} [0..5]"));
            // Also verify with Observatory voucher active.
            g.gs.sets
                .used_vouchers
                .insert(jackdaw_data::centers::V_OBSERVATORY);
            verify_all_score_paths(&g, &[0], &format!("joker_set_{si}_obs [0]"));
        }

        // 3. Boss blinds (including Tooth, Hook, Eye, Mouth, Arm, Ox, Flint, Psychic, Club, Plant,
        //    Needle, Serpent, Cerulean Bell, Wheel, House, Mark, Fish).
        for bk in [
            "bl_tooth",
            "bl_hook",
            "bl_eye",
            "bl_mouth",
            "bl_arm",
            "bl_ox",
            "bl_flint",
            "bl_psychic",
            "bl_club",
            "bl_plant",
            "bl_needle",
            "bl_serpent",
            "bl_final_bell",
            "bl_wheel",
            "bl_house",
            "bl_mark",
            "bl_fish",
        ] {
            let spec = RunSpec {
                back: jackdaw_data::centers::B_RED,
                stake: 1,
                seed: format!("TURBO_{bk}"),
                challenge: None,
            };
            let mut g = Game::new_run(&spec).unwrap();
            g.debug_force_boss(jackdaw_data::blind_by_key(bk).unwrap());
            g.step(&Action::SelectBlind).unwrap();
            g.debug_add(&AddSpec::new(AddKey::Joker(jackdaw_data::centers::J_BULL)))
                .unwrap();
            // Clear forced selection if Cerulean Bell so `[0, 1, 2, 3, 4]` is always legal.
            if bk == "bl_final_bell" {
                g.debug_clear_forced_selection();
            }
            verify_all_score_paths(&g, &[0, 1, 2, 3, 4], &format!("boss_{bk}"));
        }
    }

    #[test]
    fn debug_drop_face_down_hand_matches_snapshot_edit() {
        let spec = RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "TURBO_HOUSE1".into(),
            challenge: None,
        };
        let mut g = Game::new_run(&spec).unwrap();
        g.debug_force_boss(jackdaw_data::blind_by_key("bl_house").unwrap());
        g.step(&Action::SelectBlind).unwrap();
        // Flip two cards face up so some remain face down and some face up.
        g.gs.areas.hand_mut()[1].facing = crate::card::Facing::Front;
        g.gs.areas.hand_mut()[4].facing = crate::card::Facing::Front;

        let mut fast = g.clone();
        fast.debug_drop_face_down_hand();

        let mut snap = g.snapshot();
        let kept: Vec<serde_json::Value> = snap["areas"]["hand"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c.get("facing").and_then(|v| v.as_str()) != Some("back"))
            .cloned()
            .collect();
        snap["areas"]["hand"] = serde_json::Value::Array(kept);
        let slow = Game::from_snapshot(&snap).unwrap();

        assert_eq!(fast.snapshot(), slow.snapshot());
        verify_all_score_paths(&fast, &[0, 1], "drop_face_down");
    }

    #[test]
    fn forced_selection_in_deck_disables_undo_and_preserves_flag() {
        let spec = RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "TURBO_FORCED_DECK".into(),
            challenge: None,
        };
        let mut g = Game::new_run(&spec).unwrap();
        g.debug_force_boss(jackdaw_data::blind_by_key("bl_flint").unwrap());
        g.step(&Action::SelectBlind).unwrap();
        // Put a forced_selection flag on a deck card (Astra blocker #2 repro).
        g.gs.areas.deck_mut()[0].ability.forced_selection = true;
        let snap_before = g.snapshot();

        // Undo and plan fast paths must decline whenever any playing card has forced_selection.
        let plan = g.score_plan_prepared();
        assert!(!plan.can_score_only);
        assert!(!plan.can_undo_base);
        assert!(!plan.readonly_base);
        assert!(g.score_play_with_undo(&[0]).is_none());
        assert!(g.score_play_with_plan(&plan, &[0]).is_none());
        assert_eq!(
            g.snapshot(),
            snap_before,
            "declined undo must leave canonical snapshot unchanged"
        );
        assert!(g.gs.areas.deck()[0].ability.forced_selection);

        // Moving that forced deck card into hand must enforce Bell validation on score_play_only.
        let forced_id = g.gs.areas.deck()[0].sort_id;
        let other_id = g.gs.areas.hand()[0].sort_id;
        let mut drawn = g.clone();
        drawn.debug_set_hand(&[forced_id, other_id]).unwrap();
        let err = drawn.score_play_only(&[1]).unwrap_err();
        assert!(
            matches!(err, crate::game::StepError::Illegal(ref m) if m.contains("forced")),
            "expected forced-card refusal, got {err:?}"
        );
        let plan_drawn = drawn.score_plan_prepared();
        let err2 = drawn
            .score_play_only_with_plan(&plan_drawn, &[1])
            .unwrap_err();
        assert!(
            matches!(err2, crate::game::StepError::Illegal(ref m) if m.contains("forced")),
            "expected forced-card refusal via plan, got {err2:?}"
        );
    }
}
