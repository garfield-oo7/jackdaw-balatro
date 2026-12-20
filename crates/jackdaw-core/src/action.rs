//! Player actions and the step entry point.
//!
//! The actions and their JSON form follow the Python action types (`jackdaw.engine.actions`) and
//! the recorded tapes: `["PlayHand", [0, 2, 3]]`, `["SellCard", "jokers", 1]`, ...

use serde_json::Value;

use crate::area::AreaId;
use crate::card::Card;
use crate::event::Event;
use crate::flow::HAND_HIGHLIGHT_LIMIT;
use crate::game::{Game, LuaState, StepError};
use crate::state::{BlindSlot, HandSort, Phase};

/// A player decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    SelectBlind,
    SkipBlind,
    PlayHand(Vec<usize>),
    Discard(Vec<usize>),
    BuyCard(usize),
    SellCard {
        area: AreaId,
        index: usize,
    },
    UseConsumable {
        index: usize,
        targets: Option<Vec<usize>>,
    },
    RedeemVoucher(usize),
    OpenBooster(usize),
    Reroll,
    NextRound,
    PickPackCard {
        index: usize,
        targets: Option<Vec<usize>>,
    },
    SkipPack,
    CashOut,
    SortHand(HandSort),
    SwapHandLeft(usize),
    SwapHandRight(usize),
    SwapJokersLeft(usize),
    SwapJokersRight(usize),
    RerollBoss,
    BuyAndUse {
        index: usize,
        targets: Option<Vec<usize>>,
    },
}

fn index(v: Option<&Value>) -> Result<usize, String> {
    v.and_then(Value::as_u64)
        .map(|x| x as usize)
        .ok_or_else(|| format!("expected an index, got {v:?}"))
}

fn indices(v: Option<&Value>) -> Result<Vec<usize>, String> {
    v.and_then(Value::as_array)
        .ok_or_else(|| format!("expected a list of indices, got {v:?}"))?
        .iter()
        .map(|x| index(Some(x)))
        .collect()
}

fn opt_indices(v: Option<&Value>) -> Result<Option<Vec<usize>>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        some => indices(some).map(Some),
    }
}

impl Action {
    /// An action from its tape form (`encode_action`).
    pub fn from_json(v: &Value) -> Result<Action, String> {
        let parts = v.as_array().ok_or("an action is a JSON array")?;
        let name = parts
            .first()
            .and_then(Value::as_str)
            .ok_or("an action starts with its name")?;
        let arg = |i: usize| parts.get(i);
        Ok(match name {
            "SelectBlind" => Action::SelectBlind,
            "SkipBlind" => Action::SkipBlind,
            "PlayHand" => Action::PlayHand(indices(arg(1))?),
            "Discard" => Action::Discard(indices(arg(1))?),
            "BuyCard" => Action::BuyCard(index(arg(1))?),
            "SellCard" => {
                let area = match arg(1).and_then(Value::as_str) {
                    Some("jokers") => AreaId::Jokers,
                    Some("consumables") => AreaId::Consumables,
                    other => return Err(format!("SellCard area {other:?}")),
                };
                Action::SellCard {
                    area,
                    index: index(arg(2))?,
                }
            }
            "UseConsumable" => Action::UseConsumable {
                index: index(arg(1))?,
                targets: opt_indices(arg(2))?,
            },
            "RedeemVoucher" => Action::RedeemVoucher(index(arg(1))?),
            "OpenBooster" => Action::OpenBooster(index(arg(1))?),
            "Reroll" => Action::Reroll,
            "NextRound" => Action::NextRound,
            "PickPackCard" => Action::PickPackCard {
                index: index(arg(1))?,
                targets: opt_indices(arg(2))?,
            },
            "SkipPack" => Action::SkipPack,
            "CashOut" => Action::CashOut,
            "SortHand" => Action::SortHand(match arg(1).and_then(Value::as_str) {
                Some("rank") => HandSort::Desc,
                Some("suit") => HandSort::SuitDesc,
                other => return Err(format!("SortHand mode {other:?}")),
            }),
            "SwapHandLeft" => Action::SwapHandLeft(index(arg(1))?),
            "SwapHandRight" => Action::SwapHandRight(index(arg(1))?),
            "SwapJokersLeft" => Action::SwapJokersLeft(index(arg(1))?),
            "SwapJokersRight" => Action::SwapJokersRight(index(arg(1))?),
            "RerollBoss" => Action::RerollBoss,
            "BuyAndUse" => Action::BuyAndUse {
                index: index(arg(1))?,
                targets: opt_indices(arg(2))?,
            },
            other => return Err(format!("unknown action {other:?}")),
        })
    }
}

impl Action {
    /// The action's tape form (the inverse of [`Action::from_json`]).
    pub fn to_json(&self) -> Value {
        use serde_json::json;
        let targets = |t: &Option<Vec<usize>>| t.as_ref().map_or(Value::Null, |v| json!(v));
        match self {
            Action::SelectBlind => json!(["SelectBlind"]),
            Action::SkipBlind => json!(["SkipBlind"]),
            Action::PlayHand(c) => json!(["PlayHand", c]),
            Action::Discard(c) => json!(["Discard", c]),
            Action::BuyCard(i) => json!(["BuyCard", i]),
            Action::SellCard { area, index } => {
                let area = match area {
                    AreaId::Jokers => "jokers",
                    _ => "consumables",
                };
                json!(["SellCard", area, index])
            }
            Action::UseConsumable { index, targets: t } => {
                json!(["UseConsumable", index, targets(t)])
            }
            Action::RedeemVoucher(i) => json!(["RedeemVoucher", i]),
            Action::OpenBooster(i) => json!(["OpenBooster", i]),
            Action::Reroll => json!(["Reroll"]),
            Action::NextRound => json!(["NextRound"]),
            Action::PickPackCard { index, targets: t } => {
                json!(["PickPackCard", index, targets(t)])
            }
            Action::SkipPack => json!(["SkipPack"]),
            Action::CashOut => json!(["CashOut"]),
            Action::SortHand(mode) => json!([
                "SortHand",
                match mode {
                    HandSort::Desc => "rank",
                    HandSort::SuitDesc => "suit",
                }
            ]),
            Action::SwapHandLeft(i) => json!(["SwapHandLeft", i]),
            Action::SwapHandRight(i) => json!(["SwapHandRight", i]),
            Action::SwapJokersLeft(i) => json!(["SwapJokersLeft", i]),
            Action::SwapJokersRight(i) => json!(["SwapJokersRight", i]),
            Action::RerollBoss => json!(["RerollBoss"]),
            Action::BuyAndUse { index, targets: t } => json!(["BuyAndUse", index, targets(t)]),
        }
    }
}

fn illegal<T>(msg: impl Into<String>) -> Result<T, StepError> {
    Err(StepError::Illegal(msg.into()))
}

fn unported<T>(msg: impl Into<String>) -> Result<T, StepError> {
    Err(StepError::Unported(msg.into()))
}

impl Game {
    /// Note that the step needs logic the port doesn't have yet; the step is refused.
    pub(crate) fn unported(&mut self, what: &str) {
        if self.rt.unported.is_none() {
            self.rt.unported = Some(what.to_owned());
        }
    }

    /// Apply an action and run the game until it waits for input again. On an error the
    /// game is unchanged.
    /// [`Game::step`] without its copy: an illegal action is still turned down before anything
    /// changes (`apply` checks before it acts), but a `NotPorted` refusal, which only a bug can
    /// raise now that every rule is ported, leaves the run mid-step, and so does a panic. For
    /// callers that drop the run then, like the envs' hot paths.
    pub fn step_in_place(&mut self, action: &Action) -> Result<(), StepError> {
        self.trace.clear();
        if !self.apply(action)? {
            self.settle();
        }
        if !self.gs.modifiers.is_empty() && self.poll_hand_size() {
            self.settle();
        }
        self.settle_juice();
        if let Some(what) = self.rt.unported.take() {
            return unported(what);
        }
        Ok(())
    }

    pub fn step(&mut self, action: &Action) -> Result<(), StepError> {
        let mut next = self.clone();
        next.trace.clear();
        if !next.apply(action)? {
            next.settle();
        }
        if !next.gs.modifiers.is_empty() && next.poll_hand_size() {
            next.settle();
        }
        next.settle_juice();
        if let Some(what) = next.rt.unported.take() {
            return unported(what);
        }
        *self = next;
        self.gs.areas.flush_if_unique();
        Ok(())
    }

    /// The game rests in a pack.
    fn require_pack(&self) -> Result<(), StepError> {
        match self.rt.state {
            LuaState::TarotPack
            | LuaState::PlanetPack
            | LuaState::SpectralPack
            | LuaState::StandardPack
            | LuaState::BuffoonPack => Ok(()),
            other => illegal(format!("no pack is open (now {other:?})")),
        }
    }

    /// Highlight the hand cards a consumable targets (`G.hand.highlighted`), in the given
    /// order. Cerulean Bell's card comes first: with nothing highlighted, `CardArea:update`
    /// highlights the first forced card of the hand (cardarea.lua:252-256), so a Cryptid copy
    /// of it, forced too, stays unhighlighted. Returns the previous highlight, for a caller
    /// that turns the action down afterwards.
    fn highlight_targets(&mut self, targets: Option<&[usize]>) -> Result<Vec<u32>, StepError> {
        let highlighted = self.consumable_highlight(targets.unwrap_or(&[]))?;
        Ok(std::mem::replace(
            &mut self.rt.highlighted,
            highlighted.to_vec(),
        ))
    }

    /// `G.hand.highlighted` for a consumable used on these hand indices: the first forced card,
    /// then the targets in order, repeats skipped.
    pub(crate) fn consumable_highlight(
        &self,
        targets: &[usize],
    ) -> Result<crate::area::Ids, StepError> {
        let hand = self.gs.areas.hand();
        let mut ids = crate::area::Ids::from_slice(&[]);
        if let Some(c) = hand.iter().find(|c| c.ability.forced_selection) {
            ids.push(c.sort_id);
        }
        for &i in targets {
            let Some(id) = hand.get(i).map(|c| c.sort_id) else {
                return illegal(format!("hand index {i} out of range"));
            };
            if ids.contains(&id) {
                continue;
            }
            ids.push(id);
        }
        if ids.len() > HAND_HIGHLIGHT_LIMIT {
            return illegal("select at most five cards");
        }
        Ok(ids)
    }

    /// Cards can be sold whenever the game waits for input with nothing being played: in a
    /// round, the shop, the blind-select screen, round evaluation and packs.
    fn require_sell_state(&self) -> Result<(), StepError> {
        match self.rt.state {
            LuaState::GameOver => illegal("the run is over"),
            _ => Ok(()),
        }
    }

    fn require(&self, state: LuaState) -> Result<(), StepError> {
        if self.rt.state != state {
            return illegal(format!("{state:?} only (now {:?})", self.rt.state));
        }
        Ok(())
    }

    /// A card in a shop area: its sort id and price.
    fn shop_card(&self, area: AreaId, i: usize) -> Result<&Card, StepError> {
        match self.gs.areas.get(area).get(i) {
            Some(c) => Ok(c),
            None => illegal(format!("{area:?} index {i} out of range")),
        }
    }

    /// `G.GAME.dollars - G.GAME.bankrupt_at`: what the player can spend.
    fn spendable(&self) -> f64 {
        self.gs.dollars - self.gs.bankrupt_at
    }

    /// The hand's sort ids for a play or discard selection (BalatroBot highlights them).
    fn select(&mut self, cards: &[usize]) -> Result<crate::area::Ids, StepError> {
        let hand = self.gs.areas.hand();
        if cards.is_empty() {
            return illegal("select at least one card");
        }
        if cards.len() > HAND_HIGHLIGHT_LIMIT {
            return illegal("select at most five cards");
        }
        let mut ids = crate::area::Ids::from_slice(&[]);
        for &i in cards {
            let Some(c) = hand.get(i) else {
                return illegal(format!("hand index {i} out of range"));
            };
            if ids.contains(&c.sort_id) {
                return illegal(format!("hand index {i} selected twice"));
            }
            ids.push(c.sort_id);
        }
        // Cerulean Bell's card can't be unselected.
        if let Some(forced) = hand.iter().find(|c| c.ability.forced_selection)
            && !ids.contains(&forced.sort_id)
        {
            return illegal("the forced card (Cerulean Bell) must be selected");
        }
        Ok(ids)
    }

    /// Validate a play/discard selection and return the hand positions in ascending order.
    fn select_positions(
        &self,
        cards: &[usize],
    ) -> Result<([usize; HAND_HIGHLIGHT_LIMIT], usize), StepError> {
        let hand = self.gs.areas.hand();
        let n = cards.len();
        if n == 0 {
            return illegal("select at least one card");
        }
        if n > HAND_HIGHLIGHT_LIMIT {
            return illegal("select at most five cards");
        }
        let hlen = hand.len();
        let mut pos = [0usize; HAND_HIGHLIGHT_LIMIT];
        for (k, &i) in cards.iter().enumerate() {
            if i >= hlen {
                return illegal(format!("hand index {i} out of range"));
            }
            if pos[..k].contains(&i) {
                return illegal(format!("hand index {i} selected twice"));
            }
            pos[k] = i;
        }
        // Cerulean Bell's card can't be unselected.
        if let Some(fi) = hand.iter().position(|c| c.ability.forced_selection)
            && !pos[..n].contains(&fi)
        {
            return illegal("the forced card (Cerulean Bell) must be selected");
        }
        // Sort the <= 5 positions ascending.
        for i in 1..n {
            let v = pos[i];
            let mut j = i;
            while j > 0 && v < pos[j - 1] {
                pos[j] = pos[j - 1];
                j -= 1;
            }
            pos[j] = v;
        }
        Ok((pos, n))
    }

    fn can_fast_play_hand(&self) -> bool {
        self.gs.areas.play().is_empty()
            && self.gs.areas.discard().len() + 5 <= 500
            && self.rt.queue.is_empty()
            && self.rt.highlighted.is_empty()
            && self.gs.modifiers.is_empty()
            && self.gs.tags.is_empty()
            && self.gs.current_round.hands_played >= 0.0
            && self.hand_limit() >= 1.0
            && !matches!(
                self.active_boss_name(),
                "The Hook"
                    | "Crimson Heart"
                    | "The Fish"
                    | "The Tooth"
                    | "Cerulean Bell"
                    | "The Wheel"
                    | "The Mark"
                    | "The House"
                    | "The Serpent"
            )
    }

    #[inline]
    fn can_score_play_only(&self) -> bool {
        self.gs.areas.play().is_empty()
            && self.rt.queue.is_empty()
            && self.rt.highlighted.is_empty()
            && self.gs.modifiers.is_empty()
            && self.gs.tags.is_empty()
            && !self.trace.enabled
            && !self.playing_cards().any(|c| c.ability.forced_selection)
            && !matches!(
                self.active_boss_name(),
                "The Hook" | "Crimson Heart" | "The Tooth"
            )
    }

    /// Zero-clone read-only play scoring when no jokers, consumables, active boss blind,
    /// modifiers, Plasma Deck, or non-debuffed Lucky cards are present. Returns `None` if the
    /// caller should clone into a scratch `Game` and call [`Game::score_play_only`].
    pub fn score_play_readonly_direct(
        &self,
        cards: &[usize],
    ) -> Option<Result<crate::state::LastScore, StepError>> {
        if !self.can_score_play_only() {
            return None;
        }
        if let Err(e) = self.require(LuaState::SelectingHand) {
            return Some(Err(e));
        }
        if self.gs.current_round.hands_left <= 0.0 {
            return Some(Err(StepError::Illegal("no hands left".into())));
        }
        let (pos, n) = match self.select_positions(cards) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        self.score_play_readonly(&pos[..n]).map(Ok)
    }

    /// Fast-path [`Game::score_play_with_undo`] using a precomputed [`crate::scoring::ScorePlan`]
    /// and already-sorted distinct in-bounds hand positions `sorted_pos` (`1..=5`, no forced
    /// selection on `self`). Leaves `self` bit-for-bit unchanged; returns `None` when a mutating
    /// joker/Lucky card/boss requires cloning into a scratch `Game`.
    pub fn score_play_with_plan(
        &mut self,
        plan: &crate::scoring::ScorePlan,
        sorted_pos: &[usize],
    ) -> Option<Result<crate::state::LastScore, StepError>> {
        if !plan.can_score_only {
            return None;
        }
        if self.rt.state != LuaState::SelectingHand {
            return Some(illegal(format!(
                "SelectingHand only (now {:?})",
                self.rt.state
            )));
        }
        if self.gs.current_round.hands_left <= 0.0 {
            return Some(illegal("no hands left"));
        }
        if plan.readonly_base {
            if let Some(score) = self.score_play_readonly_unchecked(sorted_pos) {
                return Some(Ok(score));
            }
            return None;
        }
        if !plan.can_undo_base {
            return None;
        }
        if plan.undo_needs_roll_bound && self.gs.rng.bound().is_none() {
            return None;
        }
        let mut has_lucky = false;
        let hand = self.gs.areas.hand();
        for &pos in sorted_pos {
            let c = &hand[pos];
            if !c.debuff && c.effect() == Some("Lucky Card") {
                if self.gs.rng.bound().is_none() {
                    return None;
                }
                has_lucky = true;
            }
        }
        let old_hands_left = self.gs.current_round.hands_left;
        let old_triggered = self.gs.blind.as_ref().map(|b| b.triggered);
        let old_dollar_buf = self.rt.dollar_buffer;
        let old_cons_buf = self.rt.consumeable_buffer;
        let old_state = (self.rt.state, self.rt.state_complete);
        let saved_hand = self.gs.areas.save_hand_list();

        // Tiny stack undo buffer for reversible scaling jokers, played card perma/lucky flags, and boss blinds.
        let n_undo = usize::from(plan.undo_joker_len);
        let mut saved_joker_f64 = [0.0f64; crate::scoring::MAX_UNDO_JOKERS];
        let mut saved_loyalty = [(crate::card::OptF64::default(), false); crate::scoring::MAX_UNDO_JOKERS];
        for i in 0..n_undo {
            let (jid, kind) = plan.undo_jokers[i];
            match kind {
                crate::joker::UndoKind::Mult => {
                    if let Some(c) = self.gs.areas.card(jid) {
                        saved_joker_f64[i] = c.ability.mult;
                    }
                }
                crate::joker::UndoKind::XMult => {
                    if let Some(c) = self.gs.areas.card(jid) {
                        saved_joker_f64[i] = c.ability.x_mult;
                    }
                }
                crate::joker::UndoKind::ExtraChips => {
                    saved_joker_f64[i] = self.extra_num(jid, "chips");
                }
                crate::joker::UndoKind::Loyalty => {
                    if let Some(c) = self.gs.areas.card(jid) {
                        saved_loyalty[i] = (c.ability.loyalty_remaining, c.juice);
                    }
                }
                _ => {}
            }
        }
        let save_played = plan.undo_played_perma || has_lucky;
        let mut saved_played_ids = [0u32; 5];
        let mut saved_played_perma = [0.0f64; 5];
        let mut saved_played_lucky = [false; 5];
        let n_played = sorted_pos.len();
        if save_played {
            let hand = self.gs.areas.hand();
            for (i, &pos) in sorted_pos.iter().enumerate() {
                let c = &hand[pos];
                saved_played_ids[i] = c.sort_id;
                saved_played_perma[i] = c.ability.perma_bonus;
                saved_played_lucky[i] = c.lucky_trigger;
            }
        }
        let old_dollars = if plan.undo_blind { self.gs.dollars } else { 0.0 };
        let (old_eye_len, old_mouth) = if plan.undo_blind {
            match self.gs.blind.as_ref() {
                Some(b) => (b.eye_hands.len(), b.mouth_hand),
                None => (0, None),
            }
        } else {
            (0, None)
        };

        if let Some(b) = self.gs.blind.as_mut() {
            b.triggered = false;
        }
        // `plan.can_score_only` already verified no playing card carries `forced_selection`.
        self.rt.state = LuaState::HandPlayed;
        self.rt.state_complete = true;
        self.gs.current_round.hands_left += -1.0;
        self.gs
            .areas
            .play_from_hand_positions_score_only(sorted_pos);
        let res = match self.evaluate_play_score_only_plan(plan, true) {
            Some(score) => match self.rt.unported.take() {
                Some(what) => Err(StepError::Unported(what)),
                None => Ok(score),
            },
            None => Err(StepError::Illegal("a play recorded no last_score".into())),
        };

        // Restore all temporary writes to leave `self` bit-for-bit identical.
        // Read-only diff check before `card_mut` avoids Arc COW when a joker/card did not mutate.
        if save_played {
            for i in 0..n_played {
                let pid = saved_played_ids[i];
                let changed = self.gs.areas.card(pid).is_some_and(|c| {
                    (plan.undo_played_perma
                        && c.ability.perma_bonus.to_bits() != saved_played_perma[i].to_bits())
                        || (has_lucky && c.lucky_trigger != saved_played_lucky[i])
                });
                if changed && let Some(c) = self.gs.areas.card_mut(pid) {
                    if plan.undo_played_perma {
                        c.ability.perma_bonus = saved_played_perma[i];
                    }
                    if has_lucky {
                        c.lucky_trigger = saved_played_lucky[i];
                    }
                }
            }
        }
        for i in 0..n_undo {
            let (jid, kind) = plan.undo_jokers[i];
            match kind {
                crate::joker::UndoKind::Mult => {
                    if self
                        .gs
                        .areas
                        .card(jid)
                        .is_some_and(|c| c.ability.mult.to_bits() != saved_joker_f64[i].to_bits())
                        && let Some(c) = self.gs.areas.card_mut(jid)
                    {
                        c.ability.mult = saved_joker_f64[i];
                    }
                }
                crate::joker::UndoKind::XMult => {
                    if self
                        .gs
                        .areas
                        .card(jid)
                        .is_some_and(|c| c.ability.x_mult.to_bits() != saved_joker_f64[i].to_bits())
                        && let Some(c) = self.gs.areas.card_mut(jid)
                    {
                        c.ability.x_mult = saved_joker_f64[i];
                    }
                }
                crate::joker::UndoKind::ExtraChips => {
                    if self.extra_num(jid, "chips").to_bits() != saved_joker_f64[i].to_bits() {
                        self.set_extra_num(jid, "chips", saved_joker_f64[i]);
                    }
                }
                crate::joker::UndoKind::Loyalty => {
                    if self.gs.areas.card(jid).is_some_and(|c| {
                        c.ability.loyalty_remaining != saved_loyalty[i].0
                            || c.juice != saved_loyalty[i].1
                    }) && let Some(c) = self.gs.areas.card_mut(jid)
                    {
                        c.ability.loyalty_remaining = saved_loyalty[i].0;
                        c.juice = saved_loyalty[i].1;
                    }
                }
                _ => {}
            }
        }
        if plan.undo_blind {
            self.gs.dollars = old_dollars;
            if let Some(b) = self.gs.blind.as_mut() {
                b.eye_hands.truncate(old_eye_len);
                b.mouth_hand = old_mouth;
            }
        }
        if plan.undo_queue {
            self.rt.consumeable_buffer = old_cons_buf;
        }
        if !self.rt.queue.is_empty() {
            self.rt.queue.clear();
        }
        self.gs.areas.restore_hand_from_play(saved_hand);
        self.gs.current_round.hands_left = old_hands_left;
        if let (Some(b), Some(tr)) = (self.gs.blind.as_mut(), old_triggered) {
            b.triggered = tr;
        }
        self.rt.dollar_buffer = old_dollar_buf;
        self.rt.state = old_state.0;
        self.rt.state_complete = old_state.1;
        Some(res)
    }

    /// Score a `PlayHand(cards)` in place and undo every temporary write, leaving `self`
    /// bit-for-bit unchanged (zero `Game::clone_from`, zero heap allocations). Returns `None` if
    /// the state holds a mutating scoring joker, Lucky card, active Eye/Mouth/Arm/Ox/Hook/Heart/
    /// Tooth boss, or pending tally update, in which case the caller should clone into a scratch
    /// `Game` and call [`Game::score_play_only`].
    pub fn score_play_with_undo(
        &mut self,
        cards: &[usize],
    ) -> Option<Result<crate::state::LastScore, StepError>> {
        if !self.can_score_play_only() {
            return None;
        }
        if let Err(e) = self.require(LuaState::SelectingHand) {
            return Some(Err(e));
        }
        if self.gs.current_round.hands_left <= 0.0 {
            return Some(Err(StepError::Illegal("no hands left".into())));
        }
        let (pos, n) = match self.select_positions(cards) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if let Some(score) = self.score_play_readonly(&pos[..n]) {
            return Some(Ok(score));
        }
        if !self.can_score_with_undo(&pos[..n]) {
            return None;
        }
        // Save the tiny set of fields touched during non-mutating scoring.
        let old_hands_left = self.gs.current_round.hands_left;
        let old_triggered = self.gs.blind.as_ref().map(|b| b.triggered);
        let old_dollar_buf = self.rt.dollar_buffer;
        let old_state = (self.rt.state, self.rt.state_complete);
        let saved_hand = self.gs.areas.save_hand_list();

        if let Some(b) = self.gs.blind.as_mut() {
            b.triggered = false;
        }
        self.clear_forced_selection();
        self.rt.state = LuaState::HandPlayed;
        self.rt.state_complete = true;
        self.gs.current_round.hands_left += -1.0;
        self.gs.areas.play_from_hand_positions_score_only(&pos[..n]);
        let res = match self.evaluate_play_score_only(true) {
            Some(score) => match self.rt.unported.take() {
                Some(what) => Err(StepError::Unported(what)),
                None => Ok(score),
            },
            None => Err(StepError::Illegal("a play recorded no last_score".into())),
        };

        // Restore `self` to its exact pre-call state.
        self.gs.areas.restore_hand_from_play(saved_hand);
        self.gs.current_round.hands_left = old_hands_left;
        if let (Some(b), Some(tr)) = (self.gs.blind.as_mut(), old_triggered) {
            b.triggered = tr;
        }
        self.rt.dollar_buffer = old_dollar_buf;
        self.rt.state = old_state.0;
        self.rt.state_complete = old_state.1;
        Some(res)
    }

    /// Mutable [`Game::score_play_only`] using a precomputed [`crate::scoring::ScorePlan`] and
    /// validated ascending `sorted_pos` (`1..=5`, no forced selection).
    pub fn score_play_only_with_plan(
        &mut self,
        plan: &crate::scoring::ScorePlan,
        sorted_pos: &[usize],
    ) -> Result<crate::state::LastScore, StepError> {
        if plan.can_score_only {
            self.require(LuaState::SelectingHand)?;
            if self.gs.current_round.hands_left <= 0.0 {
                return illegal("no hands left");
            }
            if plan.readonly_base
                && let Some(score) = self.score_play_readonly_unchecked(sorted_pos)
            {
                self.gs.sim.last_score = Some(score);
                return Ok(score);
            }
            if let Some(b) = self.gs.blind.as_mut() {
                b.triggered = false;
            }
            // `plan.can_score_only` already verified no playing card carries `forced_selection`.
            self.rt.state = LuaState::HandPlayed;
            self.rt.state_complete = true;
            self.gs.current_round.hands_left += -1.0;
            self.gs
                .areas
                .play_from_hand_positions_score_only(sorted_pos);
            if plan.has_update_cards {
                self.update_cards();
            }
            let score = self
                .evaluate_play_score_only_plan(plan, false)
                .ok_or_else(|| StepError::Illegal("a play recorded no last_score".into()))?;
            if let Some(what) = self.rt.unported.take() {
                return unported(what);
            }
            return Ok(score);
        }
        self.score_play_only(sorted_pos)
    }

    /// Restore `Hand`, `Deck`, and `home` from `base` (sharing the same card arena) without
    /// cloning the full `GameState`. Used by discard rollouts between simulated draws.
    pub fn restore_hand_deck_from(&mut self, base: &Game) {
        self.gs.areas.restore_hand_deck_from(&base.gs.areas);
        self.rt.highlighted.clear();
        self.rt.highlighted.extend_from_slice(&base.rt.highlighted);
    }

    /// Score a `PlayHand(cards)` action without running post-scoring discard, deck draw, hand
    /// sort, card destruction, or end-of-round cleanup. Bit-for-bit identical `LastScore` (and
    /// `StepError`) to `step_in_place(&Action::PlayHand(cards.to_vec()))` followed by reading
    /// `self.gs.sim.last_score`.
    ///
    /// Leaves `self` mid-play; callers must drop or `clone_from` over `self` afterwards.
    pub fn score_play_only(
        &mut self,
        cards: &[usize],
    ) -> Result<crate::state::LastScore, StepError> {
        self.require(LuaState::SelectingHand)?;
        if self.gs.current_round.hands_left <= 0.0 {
            return illegal("no hands left");
        }
        let (pos, n) = self.select_positions(cards)?;
        if self.can_score_play_only() {
            if let Some(score) = self.score_play_readonly(&pos[..n]) {
                self.gs.sim.last_score = Some(score);
                return Ok(score);
            }
            if let Some(b) = self.gs.blind.as_mut() {
                b.triggered = false;
            }
            self.clear_forced_selection();
            self.set_state(LuaState::HandPlayed, true);
            self.gs.current_round.hands_left += -1.0;
            self.gs.areas.play_from_hand_positions_score_only(&pos[..n]);
            if self.has_update_cards() {
                self.update_cards();
            }
            let score = self
                .evaluate_play_score_only(false)
                .ok_or_else(|| StepError::Illegal("a play recorded no last_score".into()))?;
            if let Some(what) = self.rt.unported.take() {
                return unported(what);
            }
            return Ok(score);
        }
        self.step_in_place(&Action::PlayHand(cards.to_vec()))?;
        self.gs
            .sim
            .last_score
            .ok_or_else(|| StepError::Illegal("a play recorded no last_score".into()))
    }

    fn can_fast_discard(&self, sorted_pos: &[usize]) -> bool {
        if !self.gs.areas.play().is_empty()
            || self.gs.areas.discard().len() + sorted_pos.len() > 500
            || !self.rt.queue.is_empty()
            || !self.rt.highlighted.is_empty()
            || !self.gs.modifiers.is_empty()
            || !self.gs.tags.is_empty()
            || self.gs.current_round.discards_used.is_nan()
            || self.gs.current_round.discards_used < 0.0
            || self.gs.current_round.hands_played.is_nan()
            || self.gs.current_round.hands_played < 0.0
            || self.hand_limit().is_nan()
            || self.hand_limit() < 1.0
        {
            return false;
        }
        if self.gs.blind.as_ref().is_some_and(|b| {
            !b.disabled
                && !matches!(
                    b.key,
                    None | Some(jackdaw_data::blinds::BL_SMALL | jackdaw_data::blinds::BL_BIG)
                )
        }) {
            return false;
        }
        for j in self.gs.areas.jokers() {
            if (crate::joker::center_score_hooks(j.center) & crate::joker::HOOK_DISCARD) != 0 {
                return false;
            }
        }
        let hand = self.gs.areas.hand();
        for &pos in sorted_pos {
            let c = &hand[pos];
            if c.seal == Some(crate::card::Seal::Purple) || c.base.is_none() {
                return false;
            }
        }
        true
    }

    /// Apply `action`. Returns `Ok(true)` when the action already settled completely.
    fn apply(&mut self, action: &Action) -> Result<bool, StepError> {
        match action {
            Action::SelectBlind => {
                self.require(LuaState::BlindSelect)?;
                self.select_blind();
            }
            Action::PlayHand(cards) => {
                self.require(LuaState::SelectingHand)?;
                if self.gs.current_round.hands_left <= 0.0 {
                    return illegal("no hands left");
                }
                if self.can_fast_play_hand() {
                    let (pos, n) = self.select_positions(cards)?;
                    return Ok(self.play_hand_fast(&pos[..n]));
                }
                let ids = self.select(cards)?;
                self.rt.highlighted.clear();
                self.rt.highlighted.extend_from_slice(&ids);
                self.play_cards_from_highlighted();
            }
            Action::Discard(cards) => {
                self.require(LuaState::SelectingHand)?;
                if self.gs.current_round.discards_left <= 0.0 {
                    return illegal("no discards left");
                }
                let (pos, n) = self.select_positions(cards)?;
                if self.can_fast_discard(&pos[..n]) {
                    return Ok(self.discard_fast(&pos[..n]));
                }
                let ids = self.select(cards)?;
                self.rt.highlighted.clear();
                self.rt.highlighted.extend_from_slice(&ids);
                self.parse_highlighted();
                self.discard_cards_from_highlighted(false);
            }
            Action::SortHand(mode) => {
                self.require(LuaState::SelectingHand)?;
                self.gs.hand_sort = *mode;
                self.sort_hand();
            }
            Action::SwapHandLeft(i) | Action::SwapHandRight(i) => {
                // A drag reorders the hand whenever it holds cards: while choosing a hand, and in
                // an Arcana or Spectral pack once its hand is dealt (cardarea.lua:436-465; G206).
                if !matches!(
                    self.rt.state.phase(),
                    Some(Phase::SelectingHand | Phase::PackOpening)
                ) {
                    return illegal(format!(
                        "the hand moves while choosing a hand or in a pack (now {:?})",
                        self.rt.state
                    ));
                }
                let other = match action {
                    Action::SwapHandLeft(_) => i.checked_sub(1),
                    _ => Some(i + 1),
                };
                let len = self.gs.areas.hand().len();
                match other {
                    Some(o) if *i < len && o < len => self.gs.areas.swap(AreaId::Hand, *i, o),
                    _ => return illegal("swap index out of range"),
                }
            }
            Action::SwapJokersLeft(i) | Action::SwapJokersRight(i) => {
                // A drag reorders the jokers at every decision point (cardarea.lua:214-227,
                // 509-529; G206).
                if matches!(self.rt.state.phase(), None | Some(Phase::GameOver)) {
                    return illegal(format!(
                        "jokers move at a decision point (now {:?})",
                        self.rt.state
                    ));
                }
                let other = match action {
                    Action::SwapJokersLeft(_) => i.checked_sub(1),
                    _ => Some(i + 1),
                };
                let jokers = self.gs.areas.jokers();
                match other {
                    Some(o) if *i < jokers.len() && o < jokers.len() => {
                        if jokers[*i].pinned || jokers[o].pinned {
                            return illegal("a pinned joker can't move");
                        }
                        self.gs.areas.swap(AreaId::Jokers, *i, o);
                    }
                    _ => return illegal("swap index out of range"),
                }
            }
            Action::SkipBlind => {
                self.require(LuaState::BlindSelect)?;
                // Only the Small and Big blinds have a tag to skip for (UI_definitions.lua:1519-1523).
                let slot = match self.gs.blind_on_deck {
                    Some(s @ (BlindSlot::Small | BlindSlot::Big)) => s,
                    _ => return illegal("only the Small and Big blinds can be skipped"),
                };
                self.skip_blind(slot);
            }
            Action::CashOut => {
                self.require(LuaState::RoundEval)?;
                self.cash_out();
            }
            Action::NextRound => {
                self.require(LuaState::Shop)?;
                self.toggle_shop();
            }
            Action::Reroll => {
                self.require(LuaState::Shop)?;
                // G.FUNCS.can_reroll (button_callbacks.lua:2076-2090).
                let cost = self.gs.current_round.reroll_cost;
                if self.spendable() - cost < 0.0 && cost != 0.0 {
                    return illegal("can't afford the reroll");
                }
                self.reroll_shop();
            }
            Action::BuyCard(i) => {
                self.require(LuaState::Shop)?;
                let card = self.shop_card(AreaId::ShopJokers, *i)?;
                // G.FUNCS.can_buy and check_for_buy_space (button_callbacks.lua:55-60, 2392).
                if card.cost > self.spendable() && card.cost > 0.0 {
                    return illegal("can't afford the card");
                }
                if !self.check_for_buy_space(card) {
                    return illegal("no room for the card");
                }
                let id = card.sort_id;
                self.queue(Event::BuyFromShop(id));
            }
            Action::SellCard { area, index } => {
                self.require_sell_state()?;
                let card = match self.gs.areas.get(*area).get(*index) {
                    Some(c) => c,
                    None => return illegal(format!("{area:?} index {index} out of range")),
                };
                // Card:can_sell_card (card.lua:1653-1665).
                if !self.gs.areas.play().is_empty() {
                    return illegal("cards are being played");
                }
                if card.ability.eternal {
                    return illegal("an eternal card can't be sold");
                }
                let id = card.sort_id;
                self.sell_card(id);
            }
            Action::RerollBoss => {
                self.require(LuaState::BlindSelect)?;
                if !self.can_reroll_boss() {
                    return illegal("the boss can't be rerolled");
                }
                self.reroll_boss(false);
            }
            Action::BuyAndUse { index, targets } => {
                self.require(LuaState::Shop)?;
                let card = self.shop_card(AreaId::ShopJokers, *index)?;
                let id = card.sort_id;
                if !card.center().consumeable {
                    return illegal("only a consumable can be bought and used");
                }
                // G.FUNCS.can_buy_and_use (button_callbacks.lua:77-89).
                let cost = card.cost;
                let prev = self.highlight_targets(targets.as_deref())?;
                if (cost > self.spendable() && cost > 0.0) || !self.can_use_consumeable(id) {
                    self.rt.highlighted = prev;
                    return illegal("the card can't be bought and used now");
                }
                self.queue(Event::BuyAndUse(id));
            }
            Action::RedeemVoucher(i) => {
                self.require(LuaState::Shop)?;
                let card = self.shop_card(AreaId::ShopVouchers, *i)?;
                // G.FUNCS.can_redeem: no free-item exemption (button_callbacks.lua:96-104).
                if card.cost > self.spendable() {
                    return illegal("can't afford the voucher");
                }
                let id = card.sort_id;
                self.redeem_voucher(id);
            }
            Action::OpenBooster(i) => {
                self.require(LuaState::Shop)?;
                let card = self.shop_card(AreaId::ShopBooster, *i)?;
                // G.FUNCS.can_open (button_callbacks.lua:111-119).
                if card.cost > 0.0 && card.cost > self.spendable() {
                    return illegal("can't afford the pack");
                }
                let id = card.sort_id;
                self.open_booster(id);
            }
            Action::PickPackCard { index, targets } => {
                self.require_pack()?;
                let card = self.shop_card(AreaId::PackCards, *index)?;
                let id = card.sort_id;
                if card.center().consumeable {
                    let prev = self.highlight_targets(targets.as_deref())?;
                    if !self.can_use_consumeable(id) || self.check_use(id) {
                        self.rt.highlighted = prev;
                        return illegal("the card can't be used now");
                    }
                } else if card.set() == jackdaw_data::CenterSet::Joker {
                    // G.FUNCS.can_select_card (button_callbacks.lua:2112-2120).
                    let negative = card
                        .edition
                        .is_some_and(|e| e.kind == crate::card::EditionKind::Negative);
                    if !negative && (self.gs.areas.jokers().len() as f64) >= self.gs.joker_slots {
                        return illegal("no room for the joker");
                    }
                }
                self.pick_pack_card(id);
            }
            Action::SkipPack => {
                self.require_pack()?;
                if !self.can_skip_booster() {
                    return illegal("the pack can't be skipped now");
                }
                self.skip_booster();
            }
            Action::UseConsumable { index, targets } => {
                let card = match self.gs.areas.consumables().get(*index) {
                    Some(c) => c,
                    None => return illegal(format!("consumable index {index} out of range")),
                };
                let id = card.sort_id;
                let prev = self.highlight_targets(targets.as_deref())?;
                if !self.can_use_consumeable(id) || self.check_use(id) {
                    self.rt.highlighted = prev;
                    return illegal("the consumable can't be used now");
                }
                self.use_consumable_card(id, AreaId::Consumables);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon;
    use crate::run::RunSpec;

    #[test]
    fn fast_play_and_discard_match_queued_path_and_edited_boss_snapshot() {
        let spec = RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "FASTPATH1".into(),
            challenge: None,
        };
        let mut g = Game::new_run(&spec).unwrap();
        g.step(&Action::SelectBlind).unwrap();
        assert!(g.can_fast_play_hand());
        assert!(g.can_fast_discard(&[0, 1, 2]));

        // Compare fast PlayHand against queued PlayHand (forced via a no-op modifier key).
        let mut fast = g.clone();
        fast.step(&Action::PlayHand(vec![0, 1, 2, 3, 4])).unwrap();
        let mut slow = g.clone();
        slow.gs
            .modifiers
            .insert("__force_slow".into(), crate::state::LuaValue::Bool(false));
        assert!(!slow.can_fast_play_hand());
        slow.step(&Action::PlayHand(vec![0, 1, 2, 3, 4])).unwrap();
        slow.gs.modifiers.remove("__force_slow");
        assert_eq!(
            canon::digest(&fast.snapshot()),
            canon::digest(&slow.snapshot())
        );

        // Compare fast Discard against queued Discard.
        let mut fast_d = g.clone();
        fast_d.step(&Action::Discard(vec![0, 1, 2])).unwrap();
        let mut slow_d = g.clone();
        slow_d
            .gs
            .modifiers
            .insert("__force_slow".into(), crate::state::LuaValue::Bool(false));
        assert!(!slow_d.can_fast_discard(&[0, 1, 2]));
        slow_d.step(&Action::Discard(vec![0, 1, 2])).unwrap();
        slow_d.gs.modifiers.remove("__force_slow");
        assert_eq!(
            canon::digest(&fast_d.snapshot()),
            canon::digest(&slow_d.snapshot())
        );

        // Snapshot with a Boss Blind key (`bl_eye`) whose `boss` flag was edited to `false`:
        // `blind_debuff_hand` and `can_fast_discard` must still treat it as The Eye.
        let mut snap = g.snapshot();
        snap["blind"]["key"] = serde_json::json!("bl_eye");
        snap["blind"]["boss"] = serde_json::json!(false);
        let mut edited = Game::from_snapshot(&snap).unwrap();
        assert!(!edited.can_fast_discard(&[0, 1]));
        edited.step(&Action::PlayHand(vec![0])).unwrap(); // High Card recorded in eye_hands
        let chips_before = edited.gs.chips;
        edited.step(&Action::PlayHand(vec![0])).unwrap(); // Repeat High Card -> debuffed by The Eye
        assert_eq!(edited.gs.chips, chips_before);
        assert!(edited.gs.sim.last_score.unwrap().debuffed);

        // Deck limit refresh before draw after `replace_state`: deck > old deck_limit.
        let mut bigger = g.clone();
        let mut extra_card = bigger.gs.areas.deck()[0];
        extra_card.sort_id = bigger.gs.next_sort_id();
        bigger.gs.areas.push(AreaId::Deck, extra_card);
        let deck_len = bigger.gs.areas.deck().len() as f64;
        let bigger_snap = bigger.snapshot();
        let mut fast_lim = g.clone();
        fast_lim.rt.areas.deck_limit = deck_len - 1.0;
        fast_lim.replace_state(&bigger_snap).unwrap();
        let mut slow_lim = fast_lim.clone();
        slow_lim
            .gs
            .modifiers
            .insert("__force_slow".into(), crate::state::LuaValue::Bool(false));
        fast_lim.step(&Action::Discard(vec![0])).unwrap();
        slow_lim.step(&Action::Discard(vec![0])).unwrap();
        assert_eq!(fast_lim.rt.areas.deck_limit, deck_len);
        assert_eq!(fast_lim.rt.areas.deck_limit, slow_lim.rt.areas.deck_limit);

        let mut fast_lim_p = g.clone();
        fast_lim_p.rt.areas.deck_limit = deck_len - 1.0;
        fast_lim_p.replace_state(&bigger_snap).unwrap();
        let mut slow_lim_p = fast_lim_p.clone();
        slow_lim_p
            .gs
            .modifiers
            .insert("__force_slow".into(), crate::state::LuaValue::Bool(false));
        fast_lim_p.step(&Action::PlayHand(vec![0])).unwrap();
        slow_lim_p.step(&Action::PlayHand(vec![0])).unwrap();
        assert_eq!(fast_lim_p.rt.areas.deck_limit, deck_len);
        assert_eq!(
            fast_lim_p.rt.areas.deck_limit,
            slow_lim_p.rt.areas.deck_limit
        );

        // Fractional hand_size < 1.0 must bypass both fast paths.
        let mut frac = g.clone();
        frac.gs.hand_size = 0.5;
        assert!(!frac.can_fast_play_hand());
        assert!(!frac.can_fast_discard(&[0]));

        // Card with missing base must bypass fast discard.
        let mut nobase = g.clone();
        nobase.gs.areas.hand_mut()[0].base = None;
        assert!(!nobase.can_fast_discard(&[0]));
    }
}
