//! The one-line summary a "Sent to the model" row gains from the shell's side call.

use super::*;
use crate::appearance::AppearanceConfig;
use crate::scrollback::block::BlockContent;
use crate::scrollback::types::{BlockContext, DisplayMode};

/// One shell update on the wire, built through the typed payload so the shape cannot drift from what the shell sends.
fn notif(session_id: &str, update: XaiSessionUpdate) -> acp::ExtNotification {
    let payload = SessionNotification {
        session_id: acp::SessionId::new(session_id),
        update,
        meta: Some(serde_json::json!({ "isReplay": false })),
    };
    acp::ExtNotification::new(
        "example.invalid/session/update",
        std::sync::Arc::from(serde_json::value::to_raw_value(&payload).unwrap()),
    )
}

/// The collapsed text of every "Sent to the model" row, bullet included, in transcript order.
fn collapsed_model_input_rows(app: &mut AppView) -> Vec<String> {
    let ctx = BlockContext {
        mode: DisplayMode::Collapsed,
        is_running: false,
        width: 120,
        raw: false,
        max_lines: None,
        appearance: AppearanceConfig::default(),
        is_selected: false,
        cwd: None,
    };
    app.agents
        .get_mut(&AgentId(0))
        .unwrap()
        .scrollback
        .entries_mut()
        .filter(|e| e.block.is_model_input())
        .map(|e| {
            let out = e.block.output(&ctx);
            crate::scrollback::types::line_plain_text(&out.lines[0].content)
        })
        .collect()
}

#[test]
fn a_summary_lands_on_the_row_with_its_id() {
    let mut app = make_app_with_agent("sess-mi");
    for (id, text) in [
        ("row-a", "Task a finished.\nexit 0"),
        ("row-b", "Task b finished.\nexit 1"),
    ] {
        let _ = handle_ext_notification(
            &notif(
                "sess-mi",
                XaiSessionUpdate::ModelInput {
                    source: "background task".into(),
                    text: text.into(),
                    id: Some(id.into()),
                },
            ),
            &mut app,
        );
    }
    assert_eq!(
        collapsed_model_input_rows(&mut app),
        [
            "◆ Sent to the model · background task · Task a finished.",
            "◆ Sent to the model · background task · Task b finished.",
        ],
        "before a summary lands, the first line stands in for it"
    );

    let changed = handle_ext_notification(
        &notif(
            "sess-mi",
            XaiSessionUpdate::ModelInputSummary {
                id: "row-b".into(),
                summary: Some("task b failed with exit 1".into()),
                failed: None,
                session_cost_usd_ticks: None,
            },
        ),
        &mut app,
    );
    assert!(
        changed,
        "a row that gained a summary must report a screen change"
    );

    let changed = handle_ext_notification(
        &notif(
            "sess-mi",
            XaiSessionUpdate::ModelInputSummary {
                id: "row-a".into(),
                summary: None,
                failed: Some("model call failed".into()),
                session_cost_usd_ticks: None,
            },
        ),
        &mut app,
    );
    assert!(changed, "a failed summary must report a screen change");

    assert_eq!(
        collapsed_model_input_rows(&mut app),
        [
            "◆ Sent to the model · background task · no summary: model call failed",
            "◆ Sent to the model · background task · task b failed with exit 1",
        ]
    );
}

#[test]
fn a_summary_for_an_unknown_row_changes_nothing() {
    let mut app = make_app_with_agent("sess-mi-none");
    let changed = handle_ext_notification(
        &notif(
            "sess-mi-none",
            XaiSessionUpdate::ModelInputSummary {
                id: "missing".into(),
                summary: Some("x".into()),
                failed: None,
                session_cost_usd_ticks: None,
            },
        ),
        &mut app,
    );
    assert!(!changed);
}
