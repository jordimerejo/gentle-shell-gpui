use std::time::{Duration, Instant};

use super::{Occasion, RUNNING_EVERY, SessionView, State, due, running_wait};

fn record(value: serde_json::Value) -> pi_rpc::UiRequest {
    use pi_rpc::desktop_rpc::WIDGET_KEY;
    use pi_rpc::{UiMethod, UiRequest};

    UiRequest {
        id: "ui".into(),
        timeout: None,
        method: UiMethod::SetWidget {
            key: WIDGET_KEY.into(),
            lines: Some(vec![value.to_string()]),
            placement: None,
        },
    }
}

fn provider_usage() -> serde_json::Value {
    use serde_json::json;
    json!({
        "provider": "claude",
        "status": "ok",
        "fetchedAt": 1762400000000u64,
        "plan": "pro",
        "limits": [{
            "name": "prompts",
            "limitReached": false,
            "windows": [
                {"label": "5h", "usedPercent": 42.0, "windowSeconds": 18000, "resetAt": null}
            ]
        }]
    })
}

/// A tab with a running backend link, a model and a Desktop channel whose
/// capabilities and snapshot are ready. `seed` issues and answers the
/// one-shot Get; `rate_limit` applies one advertised event instead.
fn plan_tab(
    cx: &mut gpui_kit::TestAppContext,
    seed: bool,
    rate_limit: Option<serde_json::Value>,
    suppress_auto_seed: bool,
) -> (
    gpui_kit::Entity<SessionView>,
    &mut gpui_kit::VisualTestContext,
) {
    plan_tab_from(cx, verified_model(), seed, rate_limit, suppress_auto_seed)
}

fn verified_model() -> Option<serde_json::Value> {
    Some(serde_json::json!({
        "id": "claude-sonnet-4",
        "name": "Claude",
        "provider": "anthropic",
        "contextWindow": 200000
    }))
}

fn verified_model_state() -> serde_json::Value {
    serde_json::json!({"model": verified_model().unwrap()})
}

fn config_failed_response(request_id: &str) -> pi_rpc::UiRequest {
    record(serde_json::json!({
        "schema": pi_rpc::desktop_rpc::SCHEMA,
        "kind": "response",
        "requestId": request_id,
        "ok": false,
        "error": {"code": "write_failed", "message": "nope"},
    }))
}

fn plan_tab_from(
    cx: &mut gpui_kit::TestAppContext,
    model: Option<serde_json::Value>,
    seed: bool,
    rate_limit: Option<serde_json::Value>,
    suppress_auto_seed: bool,
) -> (
    gpui_kit::Entity<SessionView>,
    &mut gpui_kit::VisualTestContext,
) {
    use pi_rpc::desktop_rpc::{PROMPT_COMMAND, SCHEMA, WIDGET_KEY};
    use serde_json::json;

    use crate::features::session::state::{BackendStatus, Link, ModelInfo};

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    cx.add_window_view(|window, cx| {
        let mut view = SessionView::new(std::env::temp_dir(), None, window, cx, false);
        view.backend.started = true;
        let (session, _incoming) = pi_rpc::remote::RemoteSession::new("plan-refresh");
        view.backend.status = BackendStatus::Ready(Link::Remote(session));
        view.models.current = model.as_ref().and_then(ModelInfo::parse);
        let _ = view.desktop.ready(true);
        view.desktop.ui(&record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": "desktop-1",
            "ok": true,
            "data": {
                "schema": SCHEMA,
                "command": PROMPT_COMMAND,
                "widget": WIDGET_KEY,
                "methods": [
                    "capabilities",
                    "get_snapshot",
                    "get_subscription_usage",
                    "refresh_subscription_usage",
                    "get_config",
                    "set_config",
                    "cancel_subagent",
                    "cancel_job"
                ],
                "events": ["rate_limit"],
            },
        })));
        view.desktop.ui(&record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": "desktop-2",
            "ok": true,
            "data": {"schema": SCHEMA, "sequence": 1, "state": {}},
        })));
        if seed {
            let seeded = view.desktop.subscription_seed();
            let id = seeded.sends[0].request.request_id().to_string();
            view.desktop.subscription_apply(&record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": id,
                "ok": true,
                "data": {"providers": []},
            })));
        }
        if let Some(snapshots) = rate_limit {
            view.desktop.subscription_apply(&record(json!({
                "schema": SCHEMA,
                "kind": "event",
                "seq": 2,
                "event": "rate_limit",
                "data": {"source": "response", "snapshots": snapshots},
            })));
        }
        if suppress_auto_seed {
            view.plan_seed_asked
                .set(Some(cx.background_executor().now()));
        }
        view
    })
}

fn subscribed_tab(
    cx: &mut gpui_kit::TestAppContext,
) -> (
    gpui_kit::Entity<SessionView>,
    &mut gpui_kit::VisualTestContext,
) {
    plan_tab(cx, true, None, false)
}

#[test]
fn automatic_refresh_schedule_matches_the_agreed_table() {
    let start = Instant::now();
    let now = start + Duration::from_secs(3600);
    let ago = |secs: u64| Some(start + Duration::from_secs(3600 - secs));

    // A turn's end refreshes only when 60 s passed since the last request.
    assert!(!due(Occasion::TurnEnded, ago(59), now, false, true));
    assert!(due(Occasion::TurnEnded, ago(60), now, false, true));
    assert!(due(Occasion::TurnEnded, None, now, false, true));

    // A running turn refreshes every 2 minutes.
    assert!(!due(Occasion::Running, ago(119), now, false, true));
    assert!(due(Occasion::Running, ago(120), now, false, true));

    // Opening the plan indicator uses the same 60 s rule.
    assert!(!due(Occasion::IndicatorOpened, ago(59), now, false, true));
    assert!(due(Occasion::IndicatorOpened, ago(60), now, false, true));

    // Manual refresh is immediate even right after another request.
    assert!(due(Occasion::Manual, ago(0), now, false, true));

    // An inactive session asks nothing automatically, however stale.
    assert!(!due(Occasion::Inactive, ago(3600), now, false, true));
    assert!(!due(Occasion::Inactive, None, now, false, true));
}

#[test]
fn pending_or_ineligible_session_never_queries_or_duplicates() {
    let now = Instant::now();
    for occasion in [
        Occasion::Running,
        Occasion::TurnEnded,
        Occasion::IndicatorOpened,
        Occasion::Manual,
    ] {
        assert!(
            !due(occasion, None, now, true, true),
            "{occasion:?} must not duplicate a pending request"
        );
        assert!(
            !due(occasion, None, now, false, false),
            "{occasion:?} must stay quiet when ineligible"
        );
    }
}

#[test]
fn running_wait_schedules_the_next_check_without_spinning() {
    let start = Instant::now();
    let now = start + Duration::from_secs(300);
    assert_eq!(running_wait(None, now), RUNNING_EVERY);
    assert_eq!(
        running_wait(Some(start + Duration::from_secs(270)), now),
        Duration::from_secs(90)
    );
    assert_eq!(
        running_wait(Some(start), now),
        RUNNING_EVERY,
        "overdue waits a full period instead of looping"
    );
}

#[test]
fn deferred_demand_coalesces_with_manual_priority_and_reset_clears() {
    let mut state = State::new();
    state.defer(Occasion::Running);
    assert_eq!(state.deferred(), Some(Occasion::Running));
    state.defer(Occasion::TurnEnded);
    assert_eq!(
        state.deferred(),
        Some(Occasion::Running),
        "one coalesced automatic demand"
    );
    state.defer(Occasion::Manual);
    assert_eq!(state.deferred(), Some(Occasion::Manual));
    state.defer(Occasion::Running);
    assert_eq!(
        state.deferred(),
        Some(Occasion::Manual),
        "automatic demand cannot lower manual priority"
    );
    state.reset();
    assert_eq!(state.deferred(), None);
}

#[test]
fn one_timer_runs_and_stale_callbacks_are_ignored() {
    let mut state = State::new();
    let first = state.start_running().expect("first turn starts a timer");
    assert!(state.start_running().is_none(), "no duplicate timer");
    state.stop_running();
    assert!(!state.is_running(first), "stopped timer is stale");
    let second = state.start_running().expect("next turn starts one");
    assert_ne!(second, first);
    assert!(state.is_running(second));
    assert!(!state.is_running(first), "old turn's timer cannot fire");
    state.finish_running(second);
    assert!(!state.is_running(second));
    let now = Instant::now();
    state.note_request(now);
    assert_eq!(state.last(), Some(now));
    state.reset();
    assert_eq!(state.last(), None, "reset forgets the old backend's clock");
}

#[gpui_kit::test]
fn turn_end_refreshes_after_sixty_seconds(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::DesktopMethod;
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    let start = view.read_with(cx, |view, _| view.plan_refresh.last());

    cx.executor().advance_clock(Duration::from_secs(59));
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "59 s is not enough");
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        start
    );

    cx.executor().advance_clock(Duration::from_secs(1));
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "a settled turn refreshes once 60 s passed"
    );
}

#[gpui_kit::test]
fn opening_the_plan_indicator_refreshes_after_sixty_seconds(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::desktop_rpc::DesktopMethod;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });

    cx.executor().advance_clock(Duration::from_secs(59));
    let pending = view.update(cx, |view, cx| {
        view.plan_indicator_opened(cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "recent enough: opening only seeds");

    cx.executor().advance_clock(Duration::from_secs(1));
    let pending = view.update(cx, |view, cx| {
        view.plan_indicator_opened(cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "opening after 60 s refreshes"
    );
}

#[gpui_kit::test]
fn manual_refresh_is_immediate_and_never_duplicates_a_pending_request(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::time::Duration;

    use pi_rpc::desktop_rpc::DesktopMethod;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    let before = view.read_with(cx, |view, _| view.plan_refresh.last());
    cx.executor().advance_clock(Duration::from_secs(5));

    let first = view.update(cx, |view, cx| {
        view.refresh_plan_usage_manually(cx);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    let (id, method) = first.expect("manual refresh sent at once");
    assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);
    let refreshed = view.read_with(cx, |view, _| view.plan_refresh.last());
    assert_ne!(refreshed, before);

    let again = view.update(cx, |view, cx| {
        view.refresh_plan_usage_manually(cx);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    assert_eq!(
        again,
        Some((id, DesktopMethod::RefreshSubscriptionUsage)),
        "a pending refresh is not duplicated"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        refreshed
    );
}

#[gpui_kit::test]
fn inactive_session_never_polls_and_a_running_turn_refreshes_every_two_minutes(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    let start = view.read_with(cx, |view, _| view.plan_refresh.last());

    // Idle: no timer, no request, however long it waits.
    cx.executor().advance_clock(Duration::from_secs(300));
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| view.plan_refresh.ticking));
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        start
    );

    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
    });
    assert!(view.read_with(cx, |view, _| view.plan_refresh.ticking));

    cx.executor().advance_clock(Duration::from_secs(119));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        start
    );

    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let first = view.read_with(cx, |view, _| view.plan_refresh.last());
    assert_ne!(first, start, "two minutes into the turn refreshes");

    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
    });
    assert!(!view.read_with(cx, |view, _| view.plan_refresh.ticking));
    cx.executor().advance_clock(Duration::from_secs(300));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        first,
        "no refresh after the turn ends"
    );
}

#[gpui_kit::test]
fn settled_and_started_same_batch_resets_the_running_timer(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
    });
    cx.executor().advance_clock(Duration::from_secs(70));
    let last_at_70 = view.update(cx, |view, cx| {
        let now = cx.background_executor().now();
        view.plan_refresh.note_request(now);
        now
    });
    cx.executor().advance_clock(Duration::from_secs(49));
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [
                Incoming::Event(json!({"type": "agent_settled", "aborted": false})),
                Incoming::Event(json!({"type": "agent_start"})),
            ],
            window,
            cx,
        );
    });
    assert!(view.read_with(cx, |view, _| view.plan_refresh.ticking));

    cx.executor().advance_clock(Duration::from_secs(71));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        Some(last_at_70),
        "the old turn's timer does not fire at 190"
    );

    cx.executor().advance_clock(Duration::from_secs(49));
    let at_239 = view.update(cx, |_, cx| cx.background_executor().now());
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        Some(at_239),
        "the new turn becomes eligible at 239"
    );
}

#[gpui_kit::test]
fn rate_limit_before_get_allows_stale_settle_and_two_minute_refresh(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = plan_tab(cx, false, Some(json!([provider_usage()])), false);
    view.read_with(cx, |view, cx| {
        assert!(!view.desktop.subscription_seeded(), "no Get was issued");
        assert_eq!(
            view.subscription_snapshot(cx).providers.len(),
            1,
            "the rate_limit event populated the chip"
        );
    });

    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    cx.executor().advance_clock(Duration::from_secs(60));
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "a stale settled turn refreshes from the event-populated data"
    );
    view.update(cx, |view, _| {
        let id = view.desktop.session().pending().unwrap().0.to_string();
        view.desktop.subscription_apply(&record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": id,
            "ok": true,
            "data": {"providers": [provider_usage()]},
        })));
    });

    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
    });
    let before_tick = view.read_with(cx, |view, _| view.plan_refresh.last());
    cx.executor().advance_clock(Duration::from_secs(120));
    cx.run_until_parked();
    let after_tick = view.read_with(cx, |view, _| view.plan_refresh.last());
    assert!(
        after_tick.is_some() && after_tick != before_tick,
        "a running turn's two-minute tick refreshes without a Get seed"
    );
}

#[gpui_kit::test]
fn refused_refresh_stays_suppressed_after_a_rate_limit_event(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::SCHEMA;
    use serde_json::json;

    let (view, cx) = plan_tab(cx, false, Some(json!([provider_usage()])), false);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    cx.executor().advance_clock(Duration::from_secs(60));
    let id = view
        .update_in(cx, |view, window, cx| {
            view.handle_batch(
                [Incoming::Event(
                    json!({"type": "agent_settled", "aborted": false}),
                )],
                window,
                cx,
            );
            view.desktop
                .session()
                .pending()
                .map(|(id, _)| id.to_string())
        })
        .expect("the stale settle sent a refresh");
    view.update(cx, |view, _| {
        view.desktop.subscription_apply(&record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": id,
            "ok": false,
            "error": {"code": "unsupported_method", "message": "nope"},
        })));
        view.desktop.subscription_apply(&record(json!({
            "schema": SCHEMA,
            "kind": "event",
            "seq": 3,
            "event": "rate_limit",
            "data": {"source": "response", "snapshots": [provider_usage()]},
        })));
    });
    view.read_with(cx, |view, cx| {
        let snapshot = view.subscription_snapshot(cx);
        assert!(snapshot.legacy, "the refusal survives the event");
        assert!(!snapshot.can_refresh);
    });

    cx.executor().advance_clock(Duration::from_secs(120));
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "no automatic retry after the refusal");
}

#[gpui_kit::test]
fn busy_desktop_slot_coalesces_one_deferred_refresh_until_free(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{ConfigStore, DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    let (config_id, method) = view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        (request.request_id().to_string(), request.method())
    });
    assert_eq!(method, DesktopMethod::GetConfig);

    // Advancing the fake clock while the slot stays busy must not poll or
    // send anything on its own.
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |view, _| view
            .desktop
            .session()
            .pending()
            .map(|(_, method)| method)),
        Some(DesktopMethod::GetConfig),
        "no idle polling while busy"
    );

    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::GetConfig),
        "the busy slot is left alone"
    );

    // Automatic demand is queued first; a manual trigger upgrades it and
    // also survives the model disappearing while the slot stays busy.
    let pending = view.update(cx, |view, cx| {
        view.models.current = None;
        view.refresh_plan_usage_manually(cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, Some(DesktopMethod::GetConfig));

    let free_at = view.update(cx, |_, cx| cx.background_executor().now());
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": config_id,
                "ok": false,
                "error": {"code": "write_failed", "message": "nope"},
            })))],
            window,
            cx,
        );
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    let (refresh_id, method) = pending.expect("the deferred refresh runs when free");
    assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        Some(free_at),
        "the deferred retry notes the fake-clock time"
    );

    // Answering the refresh must not replay the coalesced demand.
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": refresh_id,
                "ok": true,
                "data": {"providers": [provider_usage()]},
            })))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "the deferred demand fired only once");
}

#[gpui_kit::test]
fn deferred_refresh_is_cancelled_by_sleep_and_reset(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{ConfigStore, DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    let snapshot_response = |id: &str| {
        record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": id,
            "ok": false,
            "error": {"code": "write_failed", "message": "nope"},
        }))
    };
    let busy_and_defer = |view: &mut SessionView, cx: &mut gpui_kit::Context<SessionView>| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
        view.desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        let id = view
            .desktop
            .session()
            .pending()
            .expect("slot busy")
            .0
            .to_string();
        (id,)
    };

    // Sleep cancels a queued deferred demand before the slot frees.
    let (config_id,) = view.update(cx, busy_and_defer);
    cx.executor().advance_clock(Duration::from_secs(60));
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |view, _| view
            .desktop
            .session()
            .pending()
            .map(|(_, method)| method)),
        Some(DesktopMethod::GetConfig),
        "no refresh while waiting on the busy slot"
    );
    view.update(cx, |view, _| view.asleep = true);
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch([Incoming::Ui(snapshot_response(&config_id))], window, cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "sleep cancels the deferred refresh");
    view.update(cx, |view, _| view.asleep = false);
    let (config_id,) = view.update(cx, busy_and_defer);
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch([Incoming::Ui(snapshot_response(&config_id))], window, cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending, None,
        "the cancelled demand does not revive on wake"
    );

    // Reset (backend/conversation change) cancels it too.
    let (config_id,) = view.update(cx, busy_and_defer);
    cx.executor().advance_clock(Duration::from_secs(60));
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
    });
    view.update(cx, |view, _| view.reset_plan_refresh());
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch([Incoming::Ui(snapshot_response(&config_id))], window, cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "reset cancels the deferred refresh");
}

#[gpui_kit::test]
fn without_seed_or_data_automatic_refresh_keeps_the_seed_path(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use serde_json::json;

    let (view, cx) = plan_tab(cx, false, None, true);
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
    });
    cx.executor().advance_clock(Duration::from_secs(120));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        None,
        "no data and no seed: automatic refresh stays off"
    );
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None);
}

#[gpui_kit::test]
fn manual_refresh_works_while_asleep_without_waking_or_starting(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::desktop_rpc::DesktopMethod;

    let (view, cx) = subscribed_tab(cx);
    let (last, before) = view.update(cx, |view, cx| {
        let now = cx.background_executor().now();
        view.plan_refresh.note_request(now);
        view.models.current = None;
        view.asleep = true;
        (now, (view.backend.started, view.waking, view.sleep()))
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    let pending = view.update(cx, |view, cx| {
        view.refresh_plan_usage_manually(cx);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    let (id, method) = pending.expect("manual refresh works on a sleeping session");
    assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.backend.started,
            view.waking,
            view.sleep()
        )),
        before,
        "the manual request neither starts nor wakes the session"
    );
    assert_ne!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        Some(last)
    );

    let again = view.update(cx, |view, cx| {
        view.refresh_plan_usage_manually(cx);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    assert_eq!(
        again,
        Some((id, DesktopMethod::RefreshSubscriptionUsage)),
        "the pending refresh is not duplicated"
    );
}

#[gpui_kit::test]
fn manual_refresh_queued_while_asleep_runs_once_the_slot_frees(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{ConfigStore, DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    let config_id = view.update(cx, |view, cx| {
        view.asleep = true;
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        view.refresh_plan_usage_manually(cx);
        assert_eq!(
            view.desktop.session().pending().map(|(_, method)| method),
            Some(DesktopMethod::GetConfig),
            "the busy slot is left alone"
        );
        request.request_id().to_string()
    });
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": config_id,
                "ok": false,
                "error": {"code": "write_failed", "message": "nope"},
            })))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "the deferred manual refresh runs when the slot frees"
    );
    assert_eq!(
        view.read_with(cx, |view, _| (view.asleep, view.waking)),
        (true, None),
        "the queued manual refresh does not wake or start the session"
    );
}

#[gpui_kit::test]
fn automatic_refreshes_stay_off_while_the_session_sleeps(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.asleep = true;
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(json!({"type": "agent_start"}))],
            window,
            cx,
        );
    });
    assert!(
        view.read_with(cx, |view, _| view.plan_refresh.ticking),
        "the running turn has a timer"
    );
    cx.executor().advance_clock(Duration::from_secs(120));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| (view.sleep(), view.plan_refresh.ticking)),
        (gentle_core::hibernation::Sleep::Asleep, true),
        "the running timer keeps waiting instead of asking"
    );
    let pending = view.update_in(cx, |view, window, cx| {
        view.plan_indicator_opened(cx);
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending, None,
        "no automatic refresh or seed while the session sleeps"
    );
}

#[gpui_kit::test]
fn sleep_cancels_a_preexisting_deferred_manual_refresh(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{ConfigStore, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    let config_id = view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        view.refresh_plan_usage_manually(cx);
        request.request_id().to_string()
    });
    view.update(cx, |view, _| view.asleep = true);
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": config_id,
                "ok": false,
                "error": {"code": "write_failed", "message": "nope"},
            })))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending, None,
        "sleep cancels a manual demand queued before sleeping"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.deferred()),
        None
    );
}

#[gpui_kit::test]
fn manual_refresh_on_a_refused_backend_stays_off_even_when_asleep(
    cx: &mut gpui_kit::TestAppContext,
) {
    use pi_rpc::desktop_rpc::{DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    let id = view.update(cx, |view, cx| {
        view.refresh_plan_usage_manually(cx);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| {
                assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);
                id.to_string()
            })
            .expect("awake manual refresh sent")
    });
    view.update(cx, |view, _| {
        view.desktop.subscription_apply(&record(json!({
            "schema": SCHEMA,
            "kind": "response",
            "requestId": id,
            "ok": false,
            "error": {"code": "unsupported_method", "message": "nope"},
        })));
    });
    let before = view.read_with(cx, |view, _| view.plan_refresh.last());
    let pending = view.update(cx, |view, cx| {
        view.asleep = true;
        view.refresh_plan_usage_manually(cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "a refused backend is not asked again");
    assert_eq!(
        view.read_with(cx, |view, _| view.plan_refresh.last()),
        before,
        "the refused manual click did not note a request"
    );
}

#[gpui_kit::test]
fn cancel_job_during_pending_automatic_refresh_retries_when_refresh_answers(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = subscribed_tab(cx);
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    cx.executor().advance_clock(Duration::from_secs(60));
    let refresh = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
    });
    let (refresh_id, method) = refresh.expect("the stale settle sent a refresh");
    assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);

    let notices = |view: &gpui_kit::Entity<SessionView>, cx: &mut gpui_kit::VisualTestContext| {
        view.read_with(cx, |view, _| view.transcript.items.len())
    };
    let before_cancel = notices(&view, cx);
    let pending = view.update(cx, |view, cx| {
        view.cancel_running_job("job-1".into(), cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "the pending automatic refresh keeps the shared slot"
    );
    assert_eq!(
        notices(&view, cx),
        before_cancel,
        "the cancel waits without a RequestInFlight warning"
    );

    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": refresh_id,
                "ok": true,
                "data": {"providers": [provider_usage()]},
            })))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::CancelJob),
        "the cancel is retried once the refresh settles"
    );
}

#[gpui_kit::test]
fn cancel_subagent_during_pending_automatic_refresh_retries_when_refresh_times_out(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::time::Duration;

    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::DesktopMethod;
    use serde_json::json;

    use crate::features::session::state::{BackendStatus, Link};
    use pi_rpc::remote::{Connection, Stream};

    let (view, cx) = subscribed_tab(cx);
    // Keep the remote link attached to a loopback peer that never answers,
    // so a retried cancel actually stays pending instead of failing its
    // outer prompt immediately.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (host, _) = listener.accept().unwrap();
    let app = Connection::plain(Stream::Tcp(app), "plan-refresh".into()).unwrap();
    let _host = Connection::plain(Stream::Tcp(host), "tab".into()).unwrap();
    view.update(cx, |view, _| {
        if let BackendStatus::Ready(Link::Remote(session)) = &view.backend.status {
            session.attach(std::sync::Arc::new(app));
        }
    });
    view.update(cx, |view, cx| {
        view.plan_refresh
            .note_request(cx.background_executor().now());
    });
    cx.executor().advance_clock(Duration::from_secs(60));
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Event(
                json!({"type": "agent_settled", "aborted": false}),
            )],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, Some(DesktopMethod::RefreshSubscriptionUsage));

    let pending = view.update(cx, |view, cx| {
        view.stop_agent("agent-1", cx);
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::RefreshSubscriptionUsage),
        "the helper cancel waits behind the refresh"
    );

    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    let pending = view.update(cx, |view, _| {
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(
        pending,
        Some(DesktopMethod::CancelSubagent),
        "the cancel is retried when the refresh times out"
    );
}

#[gpui_kit::test]
fn model_verification_triggers_eligible_seed_when_slot_free(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = plan_tab_from(cx, None, false, None, false);
    view.read_with(cx, |view, _| {
        assert!(view.models.current.is_none());
        assert!(
            !view.desktop.subscription_seeded(),
            "a new session with an unknown model does not seed"
        );
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "no desktop request before the model is verified"
    );

    let verified_at = view.update(cx, |view, cx| {
        let now = cx.background_executor().now();
        view.apply_state(&verified_model_state());
        view.sync_view(cx);
        now
    });
    let (seed_id, method) = view
        .update(cx, |view, _| {
            view.desktop
                .session()
                .pending()
                .map(|(id, method)| (id.to_string(), method))
        })
        .expect("the verified model seeds immediately when the slot is free");
    assert_eq!(method, DesktopMethod::GetSubscriptionUsage);
    view.read_with(cx, |view, _| {
        assert!(view.desktop.subscription_seeded());
        assert_eq!(
            view.plan_seed_asked.get(),
            Some(verified_at),
            "only a sent seed marks the throttle timestamp"
        );
        assert_eq!(
            view.usage_scope(),
            vec!["anthropic".to_string()],
            "the verified model provider drives the scope"
        );
    });

    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": seed_id,
                "ok": true,
                "data": {"providers": []},
            })))],
            window,
            cx,
        );
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "the seed Get stays one-shot"
    );
}

#[gpui_kit::test]
fn provisional_default_does_not_seed_before_model_verification(cx: &mut gpui_kit::TestAppContext) {
    use gentle_core::agent_settings::DefaultModel;
    use pi_rpc::desktop_rpc::DesktopMethod;
    use serde_json::json;

    use crate::features::session::state::Provisional;

    let (view, cx) = plan_tab_from(cx, None, false, None, false);
    view.update(cx, |view, cx| {
        view.models.provisional = Provisional::Shown(DefaultModel {
            provider: Some("openai".into()),
            model: "gpt-5".into(),
        });
        view.sync_view(cx);
        assert!(view.usage_scope().is_empty());
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "a provisional default is not a verified model or provider scope"
    );

    // An unverified answer still seeds nothing.
    view.update(cx, |view, cx| {
        view.apply_state(&json!({"model": {"id": "unknown"}}));
        view.sync_view(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None
    );

    view.update(cx, |view, cx| {
        view.apply_state(&verified_model_state());
        view.sync_view(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        Some(DesktopMethod::GetSubscriptionUsage),
        "verification seeds for the verified model"
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.usage_scope(), vec!["anthropic".to_string()]);
    });
}

#[gpui_kit::test]
fn hidden_chip_seed_waits_for_unrelated_slot_and_sends_once_when_free(
    cx: &mut gpui_kit::TestAppContext,
) {
    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::{ConfigStore, DesktopMethod, SCHEMA};
    use serde_json::json;

    let (view, cx) = plan_tab_from(cx, None, false, None, false);
    let config_id = view.update(cx, |view, _| {
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        request.request_id().to_string()
    });
    view.update(cx, |view, cx| {
        view.apply_state(&verified_model_state());
        view.sync_view(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        Some(DesktopMethod::GetConfig),
        "the unrelated request keeps the slot"
    );
    view.read_with(cx, |view, _| {
        assert!(!view.desktop.subscription_seeded());
        assert_eq!(
            view.plan_seed_asked.get(),
            None,
            "a busy slot does not mark the seed timestamp"
        );
        assert!(view.plan_refresh.seed_deferred(), "one coalesced demand");
    });

    // No idle polling or busy spin while the slot stays occupied.
    cx.executor().advance_clock(Duration::from_secs(45));
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        Some(DesktopMethod::GetConfig)
    );

    let free_at = view.update(cx, |_, cx| cx.background_executor().now());
    let (seed_id, method) = view
        .update_in(cx, |view, window, cx| {
            view.handle_batch(
                [Incoming::Ui(config_failed_response(&config_id))],
                window,
                cx,
            );
            view.desktop
                .session()
                .pending()
                .map(|(id, method)| (id.to_string(), method))
        })
        .expect("the deferred seed runs when the slot frees");
    assert_eq!(method, DesktopMethod::GetSubscriptionUsage);
    view.read_with(cx, |view, _| {
        assert!(view.desktop.subscription_seeded());
        assert!(!view.plan_refresh.seed_deferred());
        assert_eq!(
            view.plan_seed_asked.get(),
            Some(free_at),
            "the deferred retry marks the fake-clock timestamp on send"
        );
    });

    view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(record(json!({
                "schema": SCHEMA,
                "kind": "response",
                "requestId": seed_id,
                "ok": true,
                "data": {"providers": []},
            })))],
            window,
            cx,
        );
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "the seed Get is sent exactly once"
    );

    cx.executor().advance_clock(Duration::from_secs(60));
    view.update(cx, |view, cx| {
        view.sync_view(cx);
        view.sync_plan_seed(cx);
        view.sync_plan_seed_deferred(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "no duplicate Get later"
    );
}

#[gpui_kit::test]
fn deferred_seed_is_cancelled_by_sleep_and_reset(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::Incoming;
    use pi_rpc::desktop_rpc::ConfigStore;

    let (view, cx) = plan_tab_from(cx, None, false, None, false);
    let config_id = view.update(cx, |view, _| {
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        request.request_id().to_string()
    });
    view.update(cx, |view, cx| {
        view.apply_state(&verified_model_state());
        view.sync_view(cx);
    });
    assert!(view.read_with(cx, |view, _| view.plan_refresh.seed_deferred()));

    // Sleep cancels the queued demand before the slot frees.
    view.update(cx, |view, _| view.asleep = true);
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(config_failed_response(&config_id))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "sleep cancels the deferred seed");
    view.read_with(cx, |view, _| {
        assert!(!view.plan_refresh.seed_deferred());
        assert_eq!(view.plan_seed_asked.get(), None);
    });
    view.update(cx, |view, cx| {
        view.asleep = false;
        view.sync_view(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop.session().pending().map(|(_, method)| method)
        }),
        None,
        "the cancelled demand does not revive on wake"
    );

    // Reset (backend/conversation change) cancels the demand and throttle.
    let config_id = view.update(cx, |view, _| {
        let request = view
            .desktop
            .session()
            .issue_get_config(ConfigStore::Profiles)
            .expect("config request queued");
        request.request_id().to_string()
    });
    view.update(cx, |view, cx| {
        view.sync_plan_seed(cx);
        assert!(view.plan_refresh.seed_deferred());
        let now = cx.background_executor().now();
        view.plan_seed_asked.set(Some(now));
    });
    view.update(cx, |view, _| view.reset_plan_refresh());
    view.read_with(cx, |view, _| {
        assert!(!view.plan_refresh.seed_deferred());
        assert_eq!(
            view.plan_seed_asked.get(),
            None,
            "reset clears the seed throttle"
        );
    });
    let pending = view.update_in(cx, |view, window, cx| {
        view.handle_batch(
            [Incoming::Ui(config_failed_response(&config_id))],
            window,
            cx,
        );
        view.desktop.session().pending().map(|(_, method)| method)
    });
    assert_eq!(pending, None, "reset cancels the deferred seed");
}

#[gpui_kit::test]
fn pending_subscription_request_is_not_duplicated_by_seed(cx: &mut gpui_kit::TestAppContext) {
    use pi_rpc::desktop_rpc::DesktopMethod;

    let (view, cx) = plan_tab_from(cx, None, false, None, false);
    let (refresh_id, method) = view.update(cx, |view, _| {
        let applied = view.desktop.subscription_refresh();
        assert_eq!(applied.sends.len(), 1);
        view.desktop
            .session()
            .pending()
            .map(|(id, method)| (id.to_string(), method))
            .expect("the refresh request occupies the slot")
    });
    assert_eq!(method, DesktopMethod::RefreshSubscriptionUsage);

    view.update(cx, |view, cx| {
        view.apply_state(&verified_model_state());
        view.sync_view(cx);
        view.sync_plan_seed(cx);
    });
    assert_eq!(
        view.update(cx, |view, _| {
            view.desktop
                .session()
                .pending()
                .map(|(id, method)| (id.to_string(), method))
        }),
        Some((refresh_id, DesktopMethod::RefreshSubscriptionUsage)),
        "a pending subscription request is never duplicated"
    );
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.plan_seed_asked.get(),
            None,
            "no seed timestamp was marked"
        );
        assert!(
            !view.plan_refresh.seed_deferred(),
            "no seed demand queued behind a subscription request"
        );
    });
}
