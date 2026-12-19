//! When the session refreshes subscription usage on its own, and the single
//! timer that does it while a turn runs.
//!
//! Every trigger goes through [`due`]: a turn's end and opening the plan card
//! share the 60 s freshness threshold, a running turn refreshes every 2 min,
//! and a manual refresh is immediate. Automatic triggers require the current
//! model (the plan chip and its usage scope are keyed to it), an awake session,
//! and data to refresh (seeded, or populated by an advertised `rate_limit`
//! event); manual refresh only requires a live backend whose Shell offers the
//! refresh method, even while the session sleeps, because the person asked for
//! it (it neither starts nor wakes the tab itself). An idle or sleeping session,
//! a legacy Shell and a busy Desktop slot never ask automatically or duplicate
//! a request. A refresh that is due while an unrelated request holds the shared
//! Desktop slot becomes one coalesced demand, retried once when an event frees
//! the slot; sleep cancels a demand queued before it. The timer belongs to the
//! current turn only: stopping it or resetting the backend invalidates any
//! older callback.

use std::time::{Duration, Instant};

use gpui_kit::*;

use super::SessionView;

/// Minimum age before a turn end or plan-card open refreshes the usage.
pub(super) const STALE_AFTER: Duration = Duration::from_secs(60);
/// Refresh cadence while the agent is running.
pub(super) const RUNNING_EVERY: Duration = Duration::from_secs(120);
/// How often the one-shot plan seed may be asked for a session.
pub(super) const PLAN_SEED_EVERY: Duration = Duration::from_secs(30);

/// What asked for a subscription refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Occasion {
    /// No automatic trigger: an idle session asks nothing.
    Inactive,
    /// The running-turn timer.
    Running,
    /// A turn just settled.
    TurnEnded,
    /// The plan card opened.
    IndicatorOpened,
    /// The person pressed the refresh control.
    Manual,
}

/// Whether `occasion` may issue `refresh_subscription_usage` now. `last` is
/// when a subscription request was last issued; `pending` covers the shared
/// Desktop slot; `eligible` covers the session and Shell conditions for that
/// occasion (awake, current model and data basis for automatic triggers,
/// offered by the peer). Manual ignores elapsed time but never a pending slot
/// or ineligible session.
pub(super) fn due(
    occasion: Occasion,
    last: Option<Instant>,
    now: Instant,
    pending: bool,
    eligible: bool,
) -> bool {
    if pending || !eligible {
        return false;
    }
    let interval = match occasion {
        Occasion::Inactive => return false,
        Occasion::Manual => return true,
        Occasion::Running => RUNNING_EVERY,
        Occasion::TurnEnded | Occasion::IndicatorOpened => STALE_AFTER,
    };
    last.is_none_or(|last| now.saturating_duration_since(last) >= interval)
}

/// How long the running timer waits before its next check. A missed check
/// waits a full period instead of spinning.
pub(super) fn running_wait(last: Option<Instant>, now: Instant) -> Duration {
    let Some(last) = last else {
        return RUNNING_EVERY;
    };
    let remaining = RUNNING_EVERY.saturating_sub(now.saturating_duration_since(last));
    if remaining.is_zero() {
        RUNNING_EVERY
    } else {
        remaining
    }
}

/// The refresh policy's clock and single running-turn timer.
pub(super) struct State {
    last: Option<Instant>,
    /// One demand that hit an unrelated busy slot; manual outranks automatic.
    deferred: Option<Occasion>,
    /// Whether the deferred demand arrived while the session asked on its own:
    /// sleep cancels those, but not an explicit manual click made while asleep.
    deferred_awake: bool,
    /// One coalesced one-shot seed demand that has not been sent yet because
    /// an unrelated request held the shared Desktop slot or the capabilities
    /// probe had not answered.
    deferred_seed: bool,
    /// The last verified model whose seed eligibility view sync checked, so a
    /// model that becomes known triggers the seed once without polling render.
    seed_model: Option<(String, String)>,
    epoch: u64,
    ticking: bool,
    _ticker: Option<Task<()>>,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            last: None,
            deferred: None,
            deferred_awake: false,
            deferred_seed: false,
            seed_model: None,
            epoch: 0,
            ticking: false,
            _ticker: None,
        }
    }

    pub(super) fn last(&self) -> Option<Instant> {
        self.last
    }

    pub(super) fn note_request(&mut self, now: Instant) {
        self.last = Some(now);
    }

    #[cfg(test)]
    pub(super) fn defer(&mut self, occasion: Occasion) {
        self.defer_from(occasion, true);
    }

    /// Record a demand and whether the session asked on its own when it
    /// arrived. Manual upgrades priority; an automatic demand never lowers it.
    pub(super) fn defer_from(&mut self, occasion: Occasion, awake: bool) {
        if matches!(occasion, Occasion::Manual) || self.deferred.is_none() {
            self.deferred = Some(occasion);
            self.deferred_awake = awake;
        }
    }

    pub(super) fn deferred(&self) -> Option<Occasion> {
        self.deferred
    }

    pub(super) fn deferred_was_awake(&self) -> bool {
        self.deferred_awake
    }

    pub(super) fn clear_deferred(&mut self) {
        self.deferred = None;
        self.deferred_awake = false;
    }

    pub(super) fn defer_seed(&mut self) {
        self.deferred_seed = true;
    }

    pub(super) fn seed_deferred(&self) -> bool {
        self.deferred_seed
    }

    pub(super) fn clear_deferred_seed(&mut self) {
        self.deferred_seed = false;
    }

    pub(super) fn seed_model(&self) -> Option<(&str, &str)> {
        self.seed_model
            .as_ref()
            .map(|(provider, id)| (provider.as_str(), id.as_str()))
    }

    pub(super) fn note_seed_model(&mut self, model: Option<(String, String)>) {
        self.seed_model = model;
    }

    /// The backend was replaced or the conversation switched: nothing the old
    /// one told us applies. The view-sync model marker stays: it only dedupes
    /// view sync triggers, while model verification triggers the seed directly.
    pub(super) fn reset(&mut self) {
        self.last = None;
        self.deferred = None;
        self.deferred_awake = false;
        self.deferred_seed = false;
        self.ticking = false;
        self.epoch = self.epoch.wrapping_add(1);
        self._ticker = None;
    }

    /// Start the running timer unless one is already ticking. The epoch makes
    /// callbacks from an older timer stale.
    pub(super) fn start_running(&mut self) -> Option<u64> {
        if self.ticking {
            return None;
        }
        self.ticking = true;
        self.epoch = self.epoch.wrapping_add(1);
        Some(self.epoch)
    }

    pub(super) fn stop_running(&mut self) {
        if !self.ticking {
            return;
        }
        self.ticking = false;
        self.epoch = self.epoch.wrapping_add(1);
        self._ticker = None;
    }

    pub(super) fn is_running(&self, epoch: u64) -> bool {
        self.ticking && self.epoch == epoch
    }

    pub(super) fn finish_running(&mut self, epoch: u64) {
        if self.is_running(epoch) {
            self.ticking = false;
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    pub(super) fn set_ticker(&mut self, task: Task<()>) {
        self._ticker = Some(task);
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionView {
    /// Whether a trigger may ask for subscription usage.
    ///
    /// `Manual` needs only the live backend link and a Shell that advertises
    /// both subscription methods and has not refused them; it deliberately
    /// does not require a current model, existing data or an awake session
    /// (`asks_on_its_own`), because the person asked for it and the delivered
    /// request is what wakes a sleeping session on the server. A manual demand
    /// queued behind a busy slot keeps its priority even if the model changes.
    ///
    /// `Running`, `TurnEnded` and `IndicatorOpened` additionally require the
    /// current model (`models.current`), because the plan chip and its usage
    /// scope are keyed to that model/provider; an awake session
    /// (`asks_on_its_own`); and a data basis (`seeded` or providers populated by
    /// an advertised `rate_limit` event) so a Shell with no data keeps its
    /// existing seed path. `Inactive` never asks.
    fn plan_refresh_eligible(&self, occasion: Occasion) -> bool {
        let base = self.link().is_some() && self.desktop.subscription_can_refresh();
        match occasion {
            Occasion::Inactive => false,
            Occasion::Manual => base,
            Occasion::Running | Occasion::TurnEnded | Occasion::IndicatorOpened => {
                base && self.models.current.is_some()
                    && self.asks_on_its_own()
                    && (self.desktop.subscription_seeded()
                        || self.desktop.subscription_has_providers())
            }
        }
    }

    /// Cancel a demand queued before the session went to sleep. A manual
    /// click made while already asleep carries its own priority and stays.
    fn cancel_deferred_from_before_sleep(&mut self) {
        if !self.asks_on_its_own() {
            self.plan_refresh.clear_deferred_seed();
            if self.plan_refresh.deferred_was_awake() {
                self.plan_refresh.clear_deferred();
            }
        }
    }

    /// Whether the one-shot seed is wanted now: an awake session with a known
    /// verified model and scope, still unseeded, whose plan chip has nothing
    /// to show.
    fn plan_seed_wanted(&self, cx: &App) -> bool {
        self.link().is_some()
            && self.asks_on_its_own()
            && self.models.current.is_some()
            && !self.usage_scope().is_empty()
            && !self.desktop.subscription_seeded()
            && self.plan_chip_hidden(cx)
    }

    /// Remember the verified model view sync last checked, without allocating
    /// while it stays the same.
    fn note_seed_model(&mut self) {
        let current = self
            .models
            .current
            .as_ref()
            .map(|model| (model.provider.as_str(), model.id.as_str()));
        if self.plan_refresh.seed_model() == current {
            return;
        }
        let model = current.map(|(provider, id)| (provider.to_string(), id.to_string()));
        self.plan_refresh.note_seed_model(model);
    }

    /// Trigger the one-shot seed when the verified model became known or
    /// changed, independent of render.
    pub(super) fn sync_plan_seed_for_model(&mut self, cx: &mut Context<Self>) -> bool {
        let current = self
            .models
            .current
            .as_ref()
            .map(|model| (model.provider.as_str(), model.id.as_str()));
        if self.plan_refresh.seed_model() == current {
            return false;
        }
        self.sync_plan_seed(cx)
    }

    /// Issue the one-shot seed when eligible and the shared Desktop slot is
    /// free. An unrelated busy slot leaves one coalesced demand and never
    /// marks the seed timestamp; a pending subscription request is never
    /// duplicated, and a known legacy/unsupported refusal ends the demand.
    pub(super) fn sync_plan_seed(&mut self, cx: &mut Context<Self>) -> bool {
        self.note_seed_model();
        self.cancel_deferred_from_before_sleep();
        if !self.plan_seed_wanted(cx) {
            self.plan_refresh.clear_deferred_seed();
            return false;
        }
        let now = cx.background_executor().now();
        if self
            .plan_seed_asked
            .get()
            .is_some_and(|last| now.duration_since(last) < PLAN_SEED_EVERY)
        {
            return false;
        }
        if self.desktop.subscription_request_busy() {
            self.plan_refresh.clear_deferred_seed();
            return false;
        }
        if self.desktop.subscription_slot_busy() {
            if self.desktop.subscription_slot_unrelated_busy() {
                self.plan_refresh.defer_seed();
            }
            return false;
        }
        if !self.desktop.subscription_can_seed() {
            if self.desktop.subscription_not_ready() {
                self.plan_refresh.defer_seed();
            } else {
                self.plan_refresh.clear_deferred_seed();
            }
            return false;
        }
        self.plan_refresh.clear_deferred_seed();
        let sent = self.subscription_seed(cx);
        if sent {
            self.plan_seed_asked.set(Some(now));
        }
        sent
    }

    /// Retry the one coalesced seed demand once the shared slot is free. Called
    /// from the existing Desktop record, timeout and disposition reconciliation
    /// paths, so it neither polls nor spins; a reset or sleep that cleared the
    /// demand leaves nothing to revive.
    pub(super) fn sync_plan_seed_deferred(&mut self, cx: &mut Context<Self>) -> bool {
        self.cancel_deferred_from_before_sleep();
        if !self.plan_refresh.seed_deferred() {
            return false;
        }
        self.sync_plan_seed(cx)
    }

    /// Ask for a refresh when the policy says it is due, without reporting a
    /// conflict when the shared Desktop slot is busy. An unrelated busy slot
    /// leaves one coalesced demand; an existing subscription request is never
    /// duplicated.
    pub(super) fn maybe_refresh_plan_usage(
        &mut self,
        occasion: Occasion,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_deferred_from_before_sleep();
        let now = cx.background_executor().now();
        if !due(
            occasion,
            self.plan_refresh.last(),
            now,
            false,
            self.plan_refresh_eligible(occasion),
        ) {
            return false;
        }
        if self.desktop.subscription_slot_busy() {
            if self.desktop.subscription_slot_unrelated_busy() {
                self.plan_refresh
                    .defer_from(occasion, self.asks_on_its_own());
            }
            return false;
        }
        self.plan_refresh.clear_deferred();
        self.subscription_refresh_if_slot_free(cx)
    }

    /// Retry the one deferred refresh once the shared slot is free. Called
    /// from the existing Desktop record, timeout and disposition reconciliation
    /// paths, so it neither polls nor spins.
    pub(super) fn sync_plan_refresh_deferred(&mut self, cx: &mut Context<Self>) -> bool {
        self.cancel_deferred_from_before_sleep();
        let Some(occasion) = self.plan_refresh.deferred() else {
            return false;
        };
        if !self.plan_refresh_eligible(occasion) || self.desktop.subscription_request_busy() {
            self.plan_refresh.clear_deferred();
            return false;
        }
        if self.desktop.subscription_slot_busy() {
            return false;
        }
        self.plan_refresh.clear_deferred();
        self.subscription_refresh_if_slot_free(cx)
    }

    /// The plan card opened: keep the existing one-shot seed, and otherwise
    /// refresh when the data is older than 60 s.
    pub(super) fn plan_indicator_opened(&mut self, cx: &mut Context<Self>) {
        // A sleeping session is woken only by showing its tab, not by this
        // request (`sleep.rs`).
        if !self.asks_on_its_own() {
            self.cancel_deferred_from_before_sleep();
            return;
        }
        if self.subscription_seed(cx) {
            cx.notify();
            return;
        }
        self.maybe_refresh_plan_usage(Occasion::IndicatorOpened, cx);
    }

    /// A turn settled: stop its running timer first, so a turn started in the
    /// same batch gets a fresh timer instead of inheriting the old epoch.
    pub(super) fn plan_refresh_turn_ended(&mut self, cx: &mut Context<Self>) {
        self.plan_refresh.stop_running();
        self.maybe_refresh_plan_usage(Occasion::TurnEnded, cx);
    }

    /// The person pressed the plan card's refresh control.
    pub(super) fn refresh_plan_usage_manually(&mut self, cx: &mut Context<Self>) {
        self.maybe_refresh_plan_usage(Occasion::Manual, cx);
    }

    /// Keep exactly one periodic refresh timer while the agent runs; stop it
    /// as soon as the turn ends.
    pub(super) fn sync_plan_refresh(&mut self, cx: &mut Context<Self>) {
        self.cancel_deferred_from_before_sleep();
        if !self.transcript.running {
            self.plan_refresh.stop_running();
            let _ = self.maybe_refresh_plan_usage(Occasion::Inactive, cx);
            return;
        }
        let Some(epoch) = self.plan_refresh.start_running() else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            let mut wait = RUNNING_EVERY;
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |this, cx| {
                    if !this.plan_refresh.is_running(epoch) || !this.transcript.running {
                        this.plan_refresh.finish_running(epoch);
                        return None;
                    }
                    this.maybe_refresh_plan_usage(Occasion::Running, cx);
                    let now = cx.background_executor().now();
                    Some(running_wait(this.plan_refresh.last(), now))
                });
                match next {
                    Ok(Some(next)) => wait = next,
                    _ => break,
                }
            }
        });
        self.plan_refresh.set_ticker(task);
    }

    /// The backend went away or switched conversations: drop the old policy
    /// clock, deferred demands and timer, and clear the seed throttle.
    pub(super) fn reset_plan_refresh(&mut self) {
        self.plan_refresh.reset();
        self.plan_seed_asked.set(None);
    }
}

#[cfg(test)]
mod tests;
