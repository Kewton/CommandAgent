//! Issue #1508: cold-start waiting is visible in TUI status/footer text and in
//! activity lines derived from the typed events.

use commandagent::tui::footer::build_live_footer_lines;
use commandagent::tui::presentation::render_activity_line;
use commandagent::tui::status::UiStatus;
use commandagent::tui::status_bus::{
    ColdStartStatus, ProviderTurnStatus, RuntimeStatus, StatusTime, channel, install_global,
    publish_eval_projection,
};
use serde_json::json;

#[test]
fn cold_start_wait_is_visible_in_status_footer_and_activity_text() {
    let (publisher, subscriber) = channel();
    let _guard = install_global(publisher);
    let wait_event = json!({
        "event": "provider_cold_start_wait",
        "provider": "openai-compatible",
        "status": 503,
        "waited_secs": 1,
        "attempt": 1,
        "ceiling_secs": 120,
    });
    assert!(publish_eval_projection(&wait_event));
    let snapshot = subscriber.snapshot();
    assert_eq!(
        snapshot.cold_start,
        Some(ColdStartStatus {
            attempt: 1,
            waited_secs: 1,
            ceiling_secs: 120,
        })
    );
    assert!(
        snapshot
            .stage
            .as_deref()
            .is_some_and(|stage| stage.contains("waiting for provider cold start")),
        "{:?}",
        snapshot.stage
    );

    let status = UiStatus {
        mode: "act".to_string(),
        provider: "openai-compatible".to_string(),
        model: "served".to_string(),
        context_budget: 8192,
        yes: true,
        prompt_tokens: None,
        completion_tokens: None,
    };
    let runtime = RuntimeStatus {
        provider: Some(ProviderTurnStatus {
            scope: "executor".to_string(),
            deadline_secs: 600,
            started_at: StatusTime::ZERO,
        }),
        cold_start: snapshot.cold_start.clone(),
        ..RuntimeStatus::default()
    };
    let lines = build_live_footer_lines(&status, &runtime, StatusTime::from_secs(5), 140, false);
    let footer = lines.join("\n");
    assert!(
        footer.contains("waiting for provider cold start"),
        "{footer}"
    );
    assert!(footer.contains("1/120s"), "{footer}");

    let activity = render_activity_line(&wait_event).expect("activity line");
    assert!(
        activity.contains("waiting for provider cold start"),
        "{activity}"
    );
    assert!(activity.contains("HTTP 503"), "{activity}");
    assert!(!activity.contains("127.0.0.1"), "{activity}");

    assert!(publish_eval_projection(&json!({
        "event": "provider_response",
        "provider": "openai-compatible",
        "model": "served",
    })));
    let cleared = subscriber.snapshot();
    assert_eq!(cleared.cold_start, None);
    assert_eq!(cleared.stage, None);
    let cleared_runtime = RuntimeStatus {
        provider: runtime.provider.clone(),
        cold_start: cleared.cold_start.clone(),
        ..RuntimeStatus::default()
    };
    let cleared_footer = build_live_footer_lines(
        &status,
        &cleared_runtime,
        StatusTime::from_secs(6),
        140,
        false,
    )
    .join("\n");
    assert!(
        !cleared_footer.contains("waiting for provider cold start"),
        "{cleared_footer}"
    );

    let exhausted = json!({
        "event": "provider_cold_start_exhausted",
        "provider": "openai-compatible",
        "status": 503,
        "waited_secs": 120,
        "attempt": 8,
        "ceiling_secs": 120,
    });
    assert!(publish_eval_projection(&exhausted));
    assert_eq!(subscriber.snapshot().cold_start, None);
    let activity = render_activity_line(&exhausted).expect("exhausted line");
    assert!(activity.contains("cold start timed out"), "{activity}");

    let permanent = json!({
        "event": "provider_cold_start_permanent_failure",
        "provider": "openai-compatible",
        "status": 401,
        "waited_secs": 0,
        "attempt": 1,
        "ceiling_secs": 120,
    });
    let activity = render_activity_line(&permanent).expect("permanent line");
    assert!(activity.contains("HTTP 401"), "{activity}");
    assert!(publish_eval_projection(&permanent));
}
