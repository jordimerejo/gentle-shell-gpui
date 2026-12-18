//! Selected open worker detail: live usage updates and the legacy fallback.

use super::{AgentsTab, SessionView, agents_host, drawn, open, response, widget};
use crate::features::session::agents::Helper;
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use pi_rpc::desktop_rpc::{DesktopAgentUsage, PROMPT_COMMAND, SCHEMA, WIDGET_KEY};
use serde_json::{Value, json};

const NOTE: &str = "Token breakdown has not been reported yet.";

fn shows(cx: &mut VisualTestContext, selector: &str) -> bool {
    let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
    drawn(cx, selector)
}

fn rows(cx: &mut VisualTestContext, expected: &[(&str, &str)]) {
    for (label, value) in expected {
        assert!(
            shows(cx, &format!("agent-usage:{label}={value}")),
            "detail shows {label}={value}"
        );
    }
}

fn rows_absent(cx: &mut VisualTestContext, expected: &[(&str, &str)]) {
    for (label, value) in expected {
        assert!(
            !shows(cx, &format!("agent-usage:{label}={value}")),
            "detail hides {label}={value}"
        );
    }
}

fn note_shown(cx: &mut VisualTestContext) -> bool {
    shows(cx, &format!("agent-usage-note:{NOTE}"))
}

fn cost_shown(cx: &mut VisualTestContext, expected: &str) -> bool {
    shows(cx, &format!("agent-detail-cost={expected}"))
}

fn selected_usage(view: &Entity<SessionView>, cx: &mut VisualTestContext) -> DesktopAgentUsage {
    view.read_with(cx, |view, _| {
        let Some(Helper::Structured(agent, _)) = view.selected_helper() else {
            panic!("a structured worker is selected");
        };
        agent.usage.clone()
    })
}

fn selected_status_and_step(
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
) -> (String, String) {
    view.read_with(cx, |view, _| {
        let Some(Helper::Structured(agent, _)) = view.selected_helper() else {
            panic!("a structured worker is selected");
        };
        (agent.status.clone(), agent.last_step.as_str().to_string())
    })
}

fn update(
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
    seq: u64,
    status: &str,
    step: &str,
    usage: Value,
) {
    let record = widget(json!({
        "schema": SCHEMA, "kind": "event", "seq": seq, "event": "agents_update",
        "data": {"agents": [{
            "id": "agent-1", "agent": "worker", "status": status,
            "model": "anthropic/claude-sonnet-4", "lastStep": step, "usage": usage,
        }]},
    }));
    view.update_in(cx, |view, window, cx| {
        view.handle_batch([pi_rpc::Incoming::Ui(record)], window, cx);
    });
}

#[gpui::test]
fn selected_worker_detail_follows_partial_usage_updates(cx: &mut TestAppContext) {
    let (view, cx) = open(&[], cx);
    view.update(cx, |view, cx| view.open_agents_panel(AgentsTab::Agents, cx));
    assert!(drawn(cx, "agents-overlay") && drawn(cx, "agents-detail"));

    // list_subagents seeded the running worker with total only.
    let usage = selected_usage(&view, cx);
    assert_eq!(usage.total, 100);
    assert!((usage.cost - 0.01).abs() < 1e-9);
    assert!(cost_shown(cx, "$0.0100"));
    assert_eq!(
        [usage.input, usage.output, usage.cache, usage.reasoning],
        [None; 4]
    );
    rows(cx, &[("Tokens", "100")]);
    assert!(note_shown(cx), "one missing-breakdown note");
    rows_absent(
        cx,
        &[
            ("Input", "unavailable"),
            ("Output", "unavailable"),
            ("Cache read", "unavailable"),
            ("Reasoning", "unavailable"),
        ],
    );

    // Usage-only update: same status and step, changed total and partial fields.
    let before = selected_status_and_step(&view, cx);
    update(
        &view,
        cx,
        2,
        "running",
        "writing",
        json!({"total": 350, "cost": 0.02, "input": 200, "output": 150, "reasoning": 0}),
    );
    assert_eq!(selected_status_and_step(&view, cx), before);
    let usage = selected_usage(&view, cx);
    assert_eq!(usage.total, 350);
    assert!((usage.cost - 0.02).abs() < 1e-9);
    assert!(cost_shown(cx, "$0.0200"));
    assert!(!cost_shown(cx, "$0.0100"));
    assert_eq!(
        [usage.input, usage.output, usage.cache, usage.reasoning],
        [Some(200), Some(150), None, Some(0)]
    );
    rows(
        cx,
        &[
            ("Tokens", "350"),
            ("Input", "200"),
            ("Output", "150"),
            ("Reasoning", "0"),
        ],
    );
    rows_absent(
        cx,
        &[
            ("Tokens", "100"),
            ("Input", "unavailable"),
            ("Output", "unavailable"),
            ("Cache read", "unavailable"),
            ("Reasoning", "unavailable"),
        ],
    );
    assert!(note_shown(cx), "note remains while cache is missing");

    // Partial-to-full: the last missing field arrives and the note goes away.
    update(
        &view,
        cx,
        3,
        "running",
        "writing",
        json!({"total": 420, "cost": 0.03, "input": 200, "output": 150,
               "cache": 50, "reasoning": 20}),
    );
    let usage = selected_usage(&view, cx);
    assert_eq!(
        [usage.input, usage.output, usage.cache, usage.reasoning],
        [Some(200), Some(150), Some(50), Some(20)]
    );
    rows(
        cx,
        &[
            ("Tokens", "420"),
            ("Input", "200"),
            ("Output", "150"),
            ("Cache read", "50"),
            ("Reasoning", "20"),
        ],
    );
    assert!(!note_shown(cx), "full breakdown removes the note");
    assert_eq!(selected_status_and_step(&view, cx).0, "running");
    assert!(cost_shown(cx, "$0.0300"));

    // Terminal complete breakdown, including an explicit zero, stays complete.
    update(
        &view,
        cx,
        4,
        "completed",
        "answered",
        json!({"total": 520, "cost": 0.04, "input": 300, "output": 200,
               "cache": 20, "reasoning": 0}),
    );
    assert_eq!(selected_status_and_step(&view, cx).0, "completed");
    assert!(cost_shown(cx, "$0.0400"));
    let usage = selected_usage(&view, cx);
    assert_eq!(usage.reasoning, Some(0));
    rows(
        cx,
        &[
            ("Tokens", "520"),
            ("Input", "300"),
            ("Output", "200"),
            ("Cache read", "20"),
            ("Reasoning", "0"),
        ],
    );
    assert!(!note_shown(cx));

    // A terminal run whose breakdown was never recorded stays honest: total
    // only, one note, and no stale fields.
    update(
        &view,
        cx,
        5,
        "completed",
        "answered",
        json!({"total": 600, "cost": 0.05}),
    );
    let usage = selected_usage(&view, cx);
    assert_eq!(
        [usage.input, usage.output, usage.cache, usage.reasoning],
        [None; 4]
    );
    rows(cx, &[("Tokens", "600")]);
    rows_absent(
        cx,
        &[
            ("Input", "300"),
            ("Output", "200"),
            ("Cache read", "20"),
            ("Reasoning", "0"),
        ],
    );
    assert!(note_shown(cx));
}

#[gpui::test]
fn legacy_helpers_stay_without_structured_usage(cx: &mut TestAppContext) {
    let (view, cx) = agents_host(cx);
    view.update(cx, |view, _| {
        let desktop = &mut view.desktop;
        let probe = desktop.ready(true).sends.remove(0);
        let snapshot = desktop
            .ui(&response(
                probe.request.request_id(),
                json!({
                    "schema": SCHEMA, "command": PROMPT_COMMAND, "widget": WIDGET_KEY,
                    "methods": ["capabilities", "get_snapshot"], "events": [],
                }),
            ))
            .sends
            .remove(0);
        desktop.ui(&response(
            snapshot.request.request_id(),
            json!({"schema": SCHEMA, "sequence": 1, "state": {}}),
        ));
    });
    let activity = json!({
        "schema": gentle_core::activity::SCHEMA,
        "tasks": [{
            "summary": {"id": "legacy-1", "agent": "worker", "status": "running"},
            "thread": {"items": []},
        }],
    });
    view.update(cx, |view, cx| {
        view.activity.agents = gentle_core::activity::parse(&[activity.to_string()]);
        view.open_agents_panel(AgentsTab::Agents, cx);
    });
    assert!(drawn(cx, "agents-overlay") && drawn(cx, "agents-detail"));
    view.read_with(cx, |view, _| {
        assert!(!view.desktop.subagents_ready());
        assert!(matches!(
            view.selected_helper(),
            Some(Helper::Legacy(task)) if task.summary.id == "legacy-1"
        ));
    });
    assert!(!note_shown(cx));
    rows_absent(cx, &[("Tokens", "100")]);
}
