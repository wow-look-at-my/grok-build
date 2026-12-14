use super::*;

fn crashed_notif(params: &serde_json::Value) -> acp::ExtNotification {
    acp::ExtNotification::new(
        xai_grok_shell::session::SESSION_CRASHED_METHOD,
        std::sync::Arc::from(serde_json::value::to_raw_value(params).unwrap()),
    )
}

#[test]
fn a_crash_of_a_shown_session_queues_a_reload_of_its_tab_only() {
    let mut app = make_app_two_agents();
    let handled = handle_ext_notification(
        &crashed_notif(&serde_json::json!({
            "sessionId": "sess-owner",
            "message": "This session's agent crashed.",
        })),
        &mut app,
    );
    assert!(handled);
    assert_eq!(
        app.crashed_session_reloads,
        vec![AgentId(0)],
        "only the tab that shows the crashed session reloads"
    );
}

#[test]
fn a_repeated_crash_notice_queues_the_tab_one_time() {
    let mut app = make_app_two_agents();
    let notif = crashed_notif(&serde_json::json!({ "sessionId": "sess-active" }));
    assert!(handle_ext_notification(&notif, &mut app));
    assert!(handle_ext_notification(&notif, &mut app));
    assert_eq!(app.crashed_session_reloads, vec![AgentId(1)]);
}

#[test]
fn a_crash_of_a_session_no_tab_shows_queues_nothing() {
    let mut app = make_app_two_agents();
    let handled = handle_ext_notification(
        &crashed_notif(&serde_json::json!({ "sessionId": "sess-elsewhere" })),
        &mut app,
    );
    assert!(!handled);
    assert!(app.crashed_session_reloads.is_empty());
}

#[test]
fn a_crash_notice_with_no_session_id_is_ignored() {
    let mut app = make_app_two_agents();
    let handled = handle_ext_notification(
        &crashed_notif(&serde_json::json!({ "message": "no id" })),
        &mut app,
    );
    assert!(!handled);
    assert!(app.crashed_session_reloads.is_empty());
}
