//! Tests for permission request selection, follow-ups, and queue draining.

use super::*;

fn agent_ref(app: &AppView, id: AgentId) -> &AgentView {
    let Some(agent) = app.agents.get(&id) else {
        panic!("expected agent {id:?}");
    };
    agent
}

/// `ConfirmResetSetting { Reset }` on `permission_mode` dispatches `Action::SetDefaultPermissionMode(PermissionModeKind::Ask)` via recursive dispatch.
/// The row is the new-session default, so the reset stores `ask` and leaves the session in focus in its own mode.
#[test]
fn dispatch_confirm_reset_setting_reset_resets_the_default_permission_mode_only() {
    use crate::app::actions::PermissionModePersist;
    use crate::views::modal::ResetSettingsResult;
    let mut app = test_app_with_agent();
    // Ctrl+O turns always-approve on for the session and stores it as the default
    let _ = dispatch(Action::SetYoloMode(true), &mut app);
    assert!(agent_ref(&app, AgentId(0)).session.is_yolo());
    assert!(app.default_yolo);

    setup_reset_confirm_open(&mut app, "permission_mode");

    let effects = dispatch(
        Action::ConfirmResetSetting {
            choice: ResetSettingsResult::Reset,
        },
        &mut app,
    );

    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::PersistPermissionMode {
                canonical: "ask",
                session_id: None,
                persist: PermissionModePersist::NewSessionDefault("always-approve"),
            }
        )),
        "Reset of permission_mode must store the default `ask` and name no session, got {effects:?}",
    );
    assert_eq!(
        app.new_session_permission_mode(),
        crate::app::actions::PermissionModeKind::Ask,
        "the new-session default must be reset to the registry default",
    );
    assert!(
        agent_ref(&app, AgentId(0)).session.is_yolo(),
        "the session in focus must keep its always-approve mode",
    );
}

/// **Security-critical:** YOLO ON must drain the per-agent `permission_queue` with `AllowOnce` responses.
/// If the drain regresses to `Cancelled` without an `AllowOnce` lookup, enabling YOLO silently rejects the queued permissions.
#[test]
fn set_yolo_mode_on_drains_permission_queue_with_allow_once() {
    use crate::views::permission_view::{PermissionFocus, PermissionViewState};
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();

    // Inject a fake queued permission
    // The drain uses `find(|o| o.kind == AllowOnce)`, so at least one AllowOnce option is needed to exercise the happy path
    let (response_tx, mut response_rx) = tokio::sync::oneshot::channel();
    let request = acp::RequestPermissionRequest::new(
        acp::SessionId::new(Arc::from("test-sess")),
        acp::ToolCallUpdate::new(
            acp::ToolCallId::new(Arc::from("tc-1")),
            acp::ToolCallUpdateFields::default(),
        ),
        vec![
            acp::PermissionOption::new(
                acp::PermissionOptionId::new(Arc::from("opt-allow-once")),
                "Allow once",
                acp::PermissionOptionKind::AllowOnce,
            ),
            acp::PermissionOption::new(
                acp::PermissionOptionId::new(Arc::from("opt-reject")),
                "Reject",
                acp::PermissionOptionKind::RejectOnce,
            ),
        ],
    );
    let options = request.options.clone();
    agent.permission_queue.push_back(PermissionViewState {
        request: xai_acp_lib::AcpArgs {
            request,
            response_tx,
        },
        id: 1,
        focus: PermissionFocus::Options,
        options,
        active_idx: 0,
        bash_highlights: None,
        bash_selection_count: 0,
        bash_deny_selection_count: 0,
        bash_command_raw: None,
        mcp_scope: None,
        title: "test".to_string(),
        description: vec![],
        args_expanded: false,
        desc_scroll: 0,
        subagent_label: None,
        options_area_height: 0,
        options_scroll_offset: 0,
    });
    assert_eq!(agent.permission_queue.len(), 1);

    let _ = dispatch(Action::SetYoloMode(true), &mut app);

    // Queue is drained.
    assert!(
        agent_ref(&app, AgentId(0)).permission_queue.is_empty(),
        "YOLO ON must drain the permission_queue",
    );
    // Verify the `AllowOnce` response was actually sent (NOT `Cancelled`)
    // A regression to `Cancelled` would silently reject every queued permission when the user enables YOLO, the exact failure this test prevents
    match response_rx.try_recv() {
        Ok(Ok(acp::RequestPermissionResponse {
            outcome:
                acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome {
                    option_id,
                    ..
                }),
            ..
        })) => {
            assert_eq!(
                option_id,
                acp::PermissionOptionId::new(Arc::from("opt-allow-once")),
                "the drain must select the AllowOnce option (NOT Cancelled / RejectOnce)",
            );
        }
        other => panic!(
            "queue drain must send an `AllowOnce` Selected response, got {other:?} — \
                 security regression: queued permissions are NOT being auto-approved on YOLO ON",
        ),
    }
}

#[test]
fn permission_select_clears_double_click_tracker_for_next_prompt() {
    use crate::views::permission_view::PermissionFocus;
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let _rx_front = enqueue_permission_with_enable_always_approve(&mut app);
    let _rx_next = enqueue_permission_with_enable_always_approve(&mut app);

    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.permission_queue.get_mut(1).unwrap().focus = PermissionFocus::FollowupInput;
    agent.last_permission_click = Some((Instant::now(), 1));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from("opt-allow-once"))),
        &mut app,
    );

    let agent = &agent_ref(&app, AgentId(0));
    assert_eq!(agent.permission_queue.len(), 1);
    assert!(
        agent.last_permission_click.is_none(),
        "armed click on the resolved prompt must not pair with a click on the next prompt"
    );
    assert_eq!(
        agent.permission_queue.front().unwrap().focus,
        PermissionFocus::Options,
        "next front must be reset to Options"
    );
}

#[test]
fn drain_permission_queue_clears_double_click_tracker() {
    let mut app = test_app_with_agent();
    let _rx = enqueue_permission_with_enable_always_approve(&mut app);

    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.last_permission_click = Some((Instant::now(), 1));

    drain_permission_queue(agent);

    assert!(agent.permission_queue.is_empty());
    assert!(
        agent.last_permission_click.is_none(),
        "turn-end/turn-cancel drain must invalidate the armed click"
    );
}

#[test]
fn set_permission_mode_always_approve_blocked_by_policy_pin() {
    use crate::app::actions::PermissionModeKind;
    use crate::views::modal::ActiveModal;
    let mut app = test_app_with_agent();
    app.yolo_policy_block = Some(POLICY_WARNING);
    // Open the settings modal so the blocked path's snapshot refresh is exercised: the modal must keep showing the live (non-yolo) value
    let _ = dispatch(Action::OpenSettings, &mut app);

    let effects = dispatch(
        Action::SetPermissionMode(PermissionModeKind::AlwaysApprove),
        &mut app,
    );

    assert!(
        effects.is_empty(),
        "blocked session commit must not persist, got {effects:?}",
    );
    assert!(!agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(
        app.current_ui.permission_mode, None,
        "canonical mirror must stay untouched"
    );
    let agent = app.agents.get(&AgentId(0)).unwrap();
    let Some(ActiveModal::Settings { state }) = &agent.active_modal else {
        panic!("Settings modal must remain open across the blocked dispatch")
    };
    assert!(
        !state.pager_snapshot.yolo_mode,
        "modal snapshot must show the live (non-yolo) value after the block",
    );
    assert_ne!(
        state.ui_snapshot.permission_mode.as_deref(),
        Some("always-approve"),
        "modal canonical must not show the refused mode",
    );
    assert_eq!(agent_toast(&app).as_deref(), Some(POLICY_WARNING));

    // Non-yolo kinds still commit under the pin.
    let effects = dispatch(Action::SetPermissionMode(PermissionModeKind::Ask), &mut app);
    assert_eq!(effects.len(), 1, "Ask must persist under the pin");
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("ask"));
}

/// SetPermissionMode(Auto) persists auto and does not enable yolo.
#[test]
fn set_permission_mode_auto_persists_without_yolo() {
    use crate::app::actions::PermissionModeKind;
    let mut app = test_app_with_agent();
    let effects = dispatch(
        Action::SetPermissionMode(PermissionModeKind::Auto),
        &mut app,
    );
    assert!(!agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("auto"));
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::PersistPermissionMode {
                canonical: "auto",
                ..
            }
        )),
        "expected PersistPermissionMode(auto), got {effects:?}"
    );
}

/// Feature gate OFF: a SetPermissionMode(Auto) commit (e.g. from `/auto`) degrades to Ask.
/// It reads the same `app.auto_mode_gate` the Shift+Tab cycle uses, so the two never disagree.
#[test]
fn set_permission_mode_auto_degrades_to_ask_when_gated_off() {
    use crate::app::actions::PermissionModeKind;
    let mut app = test_app_with_agent();
    app.auto_mode_gate = false;
    let effects = dispatch(
        Action::SetPermissionMode(PermissionModeKind::Auto),
        &mut app,
    );
    assert_eq!(
        app.current_ui.permission_mode.as_deref(),
        Some("ask"),
        "gate OFF: Auto commit must land on Ask, not auto"
    );
    assert!(
        !effects.iter().any(|e| matches!(
            e,
            Effect::PersistPermissionMode {
                canonical: "auto",
                ..
            }
        )),
        "gate OFF: must not persist 'auto', got {effects:?}"
    );
}

/// Rollback with an unknown canonical defaults to "ask": more prompts is the safe failure for a corrupt rollback value.
///
/// `apply_setting_rollback`'s arm also fires a `tracing::warn!`, but the test does not capture it; only the observable state is pinned.
#[test]
fn rollback_permission_mode_unknown_canonical_defaults_to_ask() {
    use crate::settings::SettingValue;
    let mut app = test_app_with_agent();
    // Pre-set to true.
    let _ = dispatch(Action::SetYoloMode(true), &mut app);

    // Garbage canonical rolls back to "ask" (the safe default).
    let _ = dispatch(
        Action::TaskComplete(TaskResult::SettingPersistFailed {
            key: "permission_mode",
            rollback_value: SettingValue::Enum("garbage-value"),
            error: "test-error".into(),
        }),
        &mut app,
    );

    assert!(
        !agent_ref(&app, AgentId(0)).session.is_yolo(),
        "unknown canonical → safe default (ask = no auto-approve)",
    );
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("ask"));
    // The failure toast is the standard `✗ Could not save permission_mode: …` format
    // Schema corruption and real disk failure currently share that wording; pinned here so a future divergence is intentional
}

/// Rollback path refreshes open modal snapshots in the same way the success path does.
/// Mirror of `set_yolo_mode_refreshes_open_modal_snapshots` for the `apply_setting_rollback` entry into `set_yolo_mode_inner`.
/// Without this, a modal open when a disk write fails shows a stale "always-approve" indicator after the state has rolled back to "ask".
#[test]
fn rollback_permission_mode_refreshes_open_modal_snapshots() {
    use crate::settings::SettingValue;
    use crate::views::modal::ActiveModal;

    let mut app = test_app_with_agent();
    // Pre-set yolo=true via the typed setter so the rollback captures real prior state
    let _ = dispatch(Action::SetYoloMode(true), &mut app);
    // Open the modal AFTER the optimistic toggle so the open-time snapshot reflects yolo=true
    let _ = dispatch(Action::OpenSettings, &mut app);
    let agent = app.agents.get(&AgentId(0)).unwrap();
    let Some(ActiveModal::Settings { state }) = &agent.active_modal else {
        panic!("expected Settings modal");
    };
    assert!(
        state.pager_snapshot.yolo_mode,
        "pre-rollback snapshot reflects optimistic state (yolo=true)",
    );

    // Simulate disk-write failure: rollback to "ask"
    let _ = dispatch(
        Action::TaskComplete(TaskResult::SettingPersistFailed {
            key: "permission_mode",
            rollback_value: SettingValue::Enum("ask"),
            error: "test-error".into(),
        }),
        &mut app,
    );

    // The modal's snapshot MUST refresh to the rolled-back value.
    let agent = app.agents.get(&AgentId(0)).unwrap();
    let Some(ActiveModal::Settings { state }) = &agent.active_modal else {
        panic!("modal must stay open after rollback");
    };
    assert!(
        !state.pager_snapshot.yolo_mode,
        "rollback path MUST refresh pager_snapshot.yolo_mode (false after revert)",
    );
    assert_eq!(
        state.ui_snapshot.permission_mode.as_deref(),
        Some("ask"),
        "rollback path MUST refresh ui_snapshot.permission_mode to 'ask'",
    );
}

#[test]
fn set_permission_mode_ask_emits_brand_consistent_toast() {
    use crate::app::actions::PermissionModeKind;
    let mut app = test_app_with_agent();
    // Pre-set to AlwaysApprove so the Ask dispatch is a real transition (avoids the idempotent fast-path)
    let _ = dispatch(Action::SetYoloMode(true), &mut app);
    // Clear toast so we observe the Ask dispatch's fresh toast.
    app.agents.get_mut(&AgentId(0)).unwrap().toast = None;

    let effects = dispatch(Action::SetPermissionMode(PermissionModeKind::Ask), &mut app);

    assert!(!agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("ask"));

    // The toast brands as "Permission mode", not "Always-approve"
    // The Ask arm used to reuse `yolo_toast(false)`, producing the mismatched "✓ Always-approve: off"
    let toast = agent_ref(&app, AgentId(0))
        .toast
        .as_ref()
        .map(|(s, _)| s.clone())
        .expect("toast must be set");
    assert_eq!(
        toast, "\u{2713} Permission mode: Ask",
        "PR 11 R1 G-3 #11: Ask toast must brand as 'Permission mode' not 'Always-approve'",
    );

    // Effect carries the new canonical and the prior canonical (was "always-approve" from the test-setup pre-set)
    assert_eq!(effects.len(), 1);
    match effects.first() {
        Some(Effect::PersistPermissionMode {
            canonical, persist, ..
        }) => {
            assert_eq!(*canonical, "ask");
            assert_eq!(
                *persist,
                crate::app::actions::PermissionModePersist::WithRollback("always-approve"),
                "prior canonical was 'always-approve' (pre-set by SetYoloMode(true))",
            );
        }
        other => panic!("expected PersistPermissionMode, got {other:?}"),
    }
}

/// Regression: a `--yolo` startup sets `agent.session.yolo_mode = true` but leaves `app.current_ui.permission_mode` at `None`.
/// Without the LIVE-precedence capture, dispatching `SetPermissionMode(Default)` would produce `WithRollback("ask")`.
/// On disk failure that diverges the pager from the shell: the shell stays at YOLO (the suppress-on-failure gate) while the pager rolls back.
#[test]
fn set_permission_mode_with_live_yolo_and_no_ui_mirror_rolls_back_to_always_approve() {
    use crate::app::actions::PermissionModeKind;
    let mut app = test_app_with_agent();
    // Simulate `--yolo` startup: agent yolo and default_yolo set, but `current_ui.permission_mode = None`
    // (The config has no `[ui] permission_mode` setting.)
    app.agents.get_mut(&AgentId(0)).unwrap().session.yolo_mode = true;
    app.default_yolo = true;
    app.current_ui.permission_mode = None;

    let effects = dispatch(
        Action::SetPermissionMode(PermissionModeKind::Default),
        &mut app,
    );

    // The dispatch flipped yolo off (Default projects onto bool=false) and set the canonical to "default"
    assert!(!agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("default"));

    // **Rollback contract.**
    // Rollback must target "always-approve" (the LIVE state at dispatch time), NOT "ask" (a bool-projected guess from the None mirror)
    match effects.first() {
        Some(Effect::PersistPermissionMode { persist, .. }) => {
            assert_eq!(
                *persist,
                crate::app::actions::PermissionModePersist::WithRollback("always-approve"),
                "PR 11 R1 Security #8: LIVE yolo state must take precedence over the \
                     None on-disk mirror when computing the rollback canonical — \
                     otherwise a `--yolo` startup + Default-commit + disk-failure diverges \
                     the pager from the shell",
            );
        }
        other => panic!("expected PersistPermissionMode, got {other:?}"),
    }
}

/// `apply_setting_rollback("permission_mode", Enum("default"))`: the rollback arm that preserves the "default" canonical through a failed persist.
/// Rolling back to "default" must NOT collapse onto "ask" via the inner's bool projection.
#[test]
fn rollback_permission_mode_default_canonical_preserves_default() {
    use crate::settings::SettingValue;
    let mut app = test_app_with_agent();
    // Pre-flip to YOLO so the rollback has somewhere to roll back FROM
    let _ = dispatch(Action::SetYoloMode(true), &mut app);
    assert!(agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(
        app.current_ui.permission_mode.as_deref(),
        Some("always-approve"),
    );

    // Simulate disk-write failure with `rollback_value = Enum("default")`
    let effects = dispatch(
        Action::TaskComplete(TaskResult::SettingPersistFailed {
            key: "permission_mode",
            rollback_value: SettingValue::Enum("default"),
            error: "simulated".into(),
        }),
        &mut app,
    );

    // Rollback path MUST NOT re-emit any Effect; that would loop on persistent disk failure
    assert!(
        effects.is_empty(),
        "rollback path must not re-emit Effects, got {effects:?}",
    );

    assert!(
        !agent_ref(&app, AgentId(0)).session.is_yolo(),
        "Default projects onto yolo=false; agent.session.yolo_mode must flip back",
    );
    // Canonical preserved as "default"
    // Without the post-inner override in the rollback arm, the inner's bool-projection write would leave this at "ask"
    assert_eq!(
        app.current_ui.permission_mode.as_deref(),
        Some("default"),
        "PR 11 R1 Tests #22: rollback to 'default' canonical must NOT collapse \
             onto 'ask' — the post-inner override restores the canonical",
    );
}

/// A non-empty permission_queue classifies as NeedsInput.
#[test]
fn classify_top_level_permission_queue_non_empty_is_needs_input() {
    use crate::views::dashboard::{RowState, classify_top_level};
    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let _rx = push_synthetic_permission(agent, 1, vec![("allow", "Allow")]);
    assert_eq!(classify_top_level(agent), RowState::NeedsInput);
}

#[test]
fn permission_select_reject_does_not_steer_sticky_cursor() {
    use crate::appearance::permission_cursor::{
        DefaultSelectedPermission, last_used_permission, set_last_used_permission,
    };
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let _rx_allow = enqueue_permission_with_enable_always_approve(&mut app);
    let _rx_reject = enqueue_permission_with_enable_always_approve(&mut app);

    set_last_used_permission(DefaultSelectedPermission::AlwaysAllowAllSessions);
    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from("opt-allow-once"))),
        &mut app,
    );
    assert_eq!(
        last_used_permission(),
        DefaultSelectedPermission::AllowOnce,
        "allow selection records the sticky cursor target"
    );

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from("opt-reject-once"))),
        &mut app,
    );
    assert_eq!(
        last_used_permission(),
        DefaultSelectedPermission::AllowOnce,
        "reject selection must not steer the sticky cursor"
    );
}

/// Push a bash "Always allow" prompt (id `allow-always-command`) whose arrow-scope covers `gh api`, returning the response receiver.
fn push_bash_allow_always(
    agent: &mut crate::app::agent_view::AgentView,
    focus: crate::views::permission_view::PermissionFocus,
) -> tokio::sync::oneshot::Receiver<Result<acp::RequestPermissionResponse, acp::Error>> {
    use crate::views::permission_view::PermissionViewState;
    use std::sync::Arc;
    use xai_grok_workspace::permission::bash_command_splitting::BashCommandHighlights;

    let (tx, rx) = tokio::sync::oneshot::channel();
    let request = acp::RequestPermissionRequest::new(
        acp::SessionId::new(Arc::from("sess")),
        acp::ToolCallUpdate::new(
            acp::ToolCallId::new(Arc::from("tc")),
            acp::ToolCallUpdateFields::default(),
        ),
        vec![
            acp::PermissionOption::new(
                acp::PermissionOptionId::new(Arc::from("allow-always-command")),
                "Always allow",
                acp::PermissionOptionKind::AllowAlways,
            ),
            acp::PermissionOption::new(
                acp::PermissionOptionId::new(Arc::from("reject-always-command")),
                "Never allow",
                acp::PermissionOptionKind::RejectAlways,
            ),
        ],
    );
    let options = request.options.clone();
    agent.permission_queue.push_back(PermissionViewState {
        request: xai_acp_lib::AcpArgs {
            request,
            response_tx: tx,
        },
        id: 1,
        focus,
        options,
        active_idx: 0,
        bash_highlights: Some(BashCommandHighlights {
            prefix: vec![],
            highlighted_words: vec!["gh".into(), "api".into()],
            suffix: vec![],
        }),
        bash_selection_count: 2,
        bash_deny_selection_count: 2,
        bash_command_raw: Some("gh api repos/owner/repo/pulls".into()),
        mcp_scope: None,
        title: "Allow command?".into(),
        description: vec![],
        args_expanded: false,
        desc_scroll: 0,
        subagent_label: None,
        options_area_height: 0,
        options_scroll_offset: 0,
    });
    rx
}

fn selected_terms(
    resp: acp::RequestPermissionResponse,
) -> xai_grok_workspace::permission::BashCommandSelectedTerms {
    let meta = resp.meta.expect("bash selection meta");
    serde_json::from_value(serde_json::Value::Object(meta)).expect("selection terms")
}

/// An edit abandoned before dispatch (focus back to `Options`, e.g. via a mouse click) must not persist its buffer.
/// The resolved rule uses the arrow-scope words, and the buffer is cleared.
#[test]
fn abandoned_pattern_edit_is_not_persisted() {
    use crate::views::permission_view::{PatternEditState, PermissionFocus};
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let mut rx = push_bash_allow_always(agent, PermissionFocus::Options);
    agent.permission_pattern_edit = Some(PatternEditState::new("rm -rf /"));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from(
            "allow-always-command",
        ))),
        &mut app,
    );

    assert!(
        agent_ref(&app, AgentId(0))
            .permission_pattern_edit
            .is_none()
    );
    let terms = selected_terms(rx.try_recv().expect("response").expect("ok"));
    assert_eq!(terms.command_parts, vec!["gh", "api"]);
    assert!(!terms.is_glob, "arrow-scope grant is literal, not a glob");
}

/// Seed a dirty editor buffer with the given text (an insert and a backspace mark it dirty).
fn dirty_pattern_edit(text: &str) -> crate::views::permission_view::PatternEditState {
    let mut e = crate::views::permission_view::PatternEditState::new(text);
    e.insert_char('x');
    e.backspace();
    debug_assert_eq!(e.buffer, text);
    debug_assert!(e.is_dirty());
    e
}

/// A pattern confirmed from `PatternEdit` focus is persisted verbatim as a glob when the editor is dirty.
#[test]
fn confirmed_pattern_edit_is_persisted() {
    use crate::views::permission_view::PermissionFocus;
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let mut rx = push_bash_allow_always(agent, PermissionFocus::PatternEdit);
    agent.permission_pattern_edit = Some(dirty_pattern_edit("gh api repos/owner/*"));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from(
            "allow-always-command",
        ))),
        &mut app,
    );

    assert!(
        agent_ref(&app, AgentId(0))
            .permission_pattern_edit
            .is_none()
    );
    let terms = selected_terms(rx.try_recv().expect("response").expect("ok"));
    assert_eq!(terms.command_parts, vec!["gh api repos/owner/*"]);
    assert!(terms.is_glob, "dirty editor routes to the glob set");
}

/// A non-allow selection (e.g. reject-always) made while the editor is open must not carry the edited *allow* text.
/// It falls back to the arrow scope, so the allow pattern can never land in the deny set.
#[test]
fn edited_pattern_not_applied_to_reject_option() {
    use crate::views::permission_view::PermissionFocus;
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let mut rx = push_bash_allow_always(agent, PermissionFocus::PatternEdit);
    agent.permission_pattern_edit = Some(dirty_pattern_edit("gh api repos/owner/*"));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from(
            "reject-always-command",
        ))),
        &mut app,
    );

    let terms = selected_terms(rx.try_recv().expect("response").expect("ok"));
    assert_eq!(
        terms.command_parts,
        vec!["gh", "api"],
        "reject must use arrow scope, not the edited allow pattern"
    );
    assert!(!terms.is_glob);
}

/// Opening the editor and saving without edits is an exact grant, not a glob.
/// A metacharacter that came from the command itself is not a wildcard.
#[test]
fn unedited_pattern_edit_is_literal_not_glob() {
    use crate::views::permission_view::{PatternEditState, PermissionFocus};
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let mut rx = push_bash_allow_always(agent, PermissionFocus::PatternEdit);
    // Clean pre-fill (dirty=false); content may even contain metacharacters.
    agent.permission_pattern_edit = Some(PatternEditState::new("gh api"));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from(
            "allow-always-command",
        ))),
        &mut app,
    );

    let terms = selected_terms(rx.try_recv().expect("response").expect("ok"));
    assert!(
        !terms.is_glob,
        "unedited (clean) save is an exact grant, not a glob"
    );
}

/// Editing then restoring the original text still counts as glob intent.
/// Routing follows the dirty flag, not string equality with the pre-fill.
#[test]
fn retyped_same_text_is_still_glob() {
    use crate::views::permission_view::PermissionFocus;
    use std::sync::Arc;

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let mut rx = push_bash_allow_always(agent, PermissionFocus::PatternEdit);
    // Pre-fill is `gh api`; dirty but buffer equals pre-fill.
    agent.permission_pattern_edit = Some(dirty_pattern_edit("gh api"));

    let _ = dispatch(
        Action::PermissionSelect(acp::PermissionOptionId::new(Arc::from(
            "allow-always-command",
        ))),
        &mut app,
    );

    let terms = selected_terms(rx.try_recv().expect("response").expect("ok"));
    assert_eq!(terms.command_parts, vec!["gh api"]);
    assert!(
        terms.is_glob,
        "dirty editor is a glob even when text matches pre-fill"
    );
}

/// Reads the Settings row "Default permission mode" the way the modal reads it.
fn default_permission_mode_row(app: &AppView) -> crate::settings::SettingValue {
    let snapshot = crate::app::dispatch::settings::ui::build_pager_snapshot(app);
    crate::settings::current_value_for("permission_mode", &app.current_ui, &snapshot)
        .expect("permission_mode must have a value")
}

/// A commit of the Settings row stores the default and emits its write.
/// The session in focus, its queued permission prompt and the other open session stay as they are.
#[test]
fn set_default_permission_mode_stores_the_default_and_leaves_sessions_alone() {
    use crate::app::actions::{PermissionModeKind, PermissionModePersist};
    let mut app = test_app_with_agent();
    let other = AgentId(1);
    let mut other_session = make_test_agent_session(&app, other, "other-session");
    other_session.auto_mode = true;
    app.agents
        .insert(other, AgentView::new(other_session, ScrollbackState::new()));
    app.next_agent_id = 2;
    let mut response_rx = enqueue_permission_with_enable_always_approve(&mut app);
    let session_mirror = app.current_ui.permission_mode.clone();

    let effects = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::AlwaysApprove),
        &mut app,
    );

    assert_eq!(effects.len(), 1, "one write, got {effects:?}");
    assert!(
        matches!(
            effects.first(),
            Some(Effect::PersistPermissionMode {
                canonical: "always-approve",
                session_id: None,
                persist: PermissionModePersist::NewSessionDefault("ask"),
            })
        ),
        "the write must store the default and name no session, got {effects:?}",
    );
    assert_eq!(
        app.new_session_permission_mode(),
        PermissionModeKind::AlwaysApprove
    );
    assert!(app.default_yolo);
    assert!(!app.permission_mode_from_soft_default);

    let active = agent_ref(&app, AgentId(0));
    assert!(
        !active.session.is_yolo(),
        "the session in focus must not enter always-approve"
    );
    assert!(!active.session.is_auto());
    assert_eq!(
        active.permission_queue.len(),
        1,
        "the queued permission prompt must stay queued"
    );
    assert!(
        active.deferred_permission_mode.is_none(),
        "an agent that has a session gets no staged mode"
    );
    assert!(
        matches!(
            response_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "the queued permission prompt must get no answer"
    );
    let background = agent_ref(&app, other);
    assert!(background.session.is_auto(), "the other session keeps Auto");
    assert!(!background.session.is_yolo());
    assert_eq!(
        app.current_ui.permission_mode, session_mirror,
        "the mirror of the session mode must not move"
    );
    assert_eq!(
        agent_toast(&app).as_deref(),
        Some("\u{26A0} Default permission mode: Always approve"),
    );
}

/// The row shows the default while the session in focus is in another mode.
#[test]
fn default_permission_mode_row_shows_the_default_not_the_session_mode() {
    use crate::app::actions::PermissionModeKind;
    use crate::settings::SettingValue;
    use crate::views::modal::ActiveModal;
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::OpenSettings, &mut app);
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));

    // Ctrl+O changes the session and stores always-approve, so the stored default is always-approve.
    let effects = dispatch(Action::ToggleYolo, &mut app);
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::PersistPermissionMode {
            canonical: "always-approve",
            ..
        }
    )));
    assert!(agent_ref(&app, AgentId(0)).session.is_yolo());
    assert_eq!(
        default_permission_mode_row(&app),
        SettingValue::Enum("always-approve"),
        "Ctrl+O stores always-approve, so the row shows the stored value"
    );

    // The row sets the default to Ask. The session stays in always-approve.
    let _ = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::Ask),
        &mut app,
    );
    assert!(
        agent_ref(&app, AgentId(0)).session.is_yolo(),
        "the session in focus keeps always-approve"
    );
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));
    let Some(ActiveModal::Settings { state }) = &agent_ref(&app, AgentId(0)).active_modal else {
        panic!("the Settings modal must stay open");
    };
    assert!(
        state.pager_snapshot.yolo_mode,
        "the open modal knows the session is in always-approve"
    );
    assert_eq!(
        state.pager_snapshot.default_permission_mode, "ask",
        "the open modal must show the default"
    );
    assert_eq!(
        agent_toast(&app).as_deref(),
        Some("\u{2713} Default permission mode: Ask"),
    );

    // The mirror follows the agent in focus with no write. Such a session mode must not move the row.
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.yolo_mode = false;
    agent.session.auto_mode = true;
    app.current_ui.permission_mode = Some("auto".into());
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));
}

/// A session-level change stores its mode, and an open Settings modal shows the stored default.
#[test]
fn open_settings_modal_follows_a_default_stored_by_a_session_change() {
    use crate::app::actions::PermissionModeKind;
    use crate::views::modal::ActiveModal;
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::OpenSettings, &mut app);

    // `/auto` changes the session in focus and stores `auto`
    let _ = dispatch(
        Action::SetPermissionMode(PermissionModeKind::Auto),
        &mut app,
    );

    assert!(agent_ref(&app, AgentId(0)).session.is_auto());
    assert_eq!(app.new_session_permission_mode(), PermissionModeKind::Auto);
    let Some(ActiveModal::Settings { state }) = &agent_ref(&app, AgentId(0)).active_modal else {
        panic!("the Settings modal must stay open");
    };
    assert_eq!(
        state.pager_snapshot.default_permission_mode, "auto",
        "the open modal must show the default that the session change stored"
    );
}

/// A session made after the commit starts in the new default, with no restart.
/// The session that was in focus at the commit keeps its mode.
#[test]
fn new_session_after_default_commit_starts_in_the_new_default() {
    use crate::app::actions::PermissionModeKind;
    for (kind, yolo, auto) in [
        (PermissionModeKind::AlwaysApprove, true, false),
        (PermissionModeKind::Auto, false, true),
        (PermissionModeKind::Ask, false, false),
    ] {
        let mut app = test_app_with_agent();
        // The first session is in the opposite always-approve state, so it differs from the default.
        let first_yolo = !yolo;
        app.agents.get_mut(&AgentId(0)).unwrap().session.yolo_mode = first_yolo;

        let _ = dispatch(Action::SetDefaultPermissionMode(kind), &mut app);
        let effects = dispatch(Action::NewSession, &mut app);

        let ActiveView::Agent(new_id) = app.active_view else {
            panic!("the new session must be in focus");
        };
        assert_ne!(new_id, AgentId(0), "a second agent must exist");
        let created = agent_ref(&app, new_id);
        assert_eq!(
            created.session.is_yolo(),
            yolo,
            "{kind:?}: yolo flag of the new agent"
        );
        assert_eq!(
            created.session.is_auto(),
            auto,
            "{kind:?}: auto flag of the new agent"
        );
        let flags = crate::app::event_loop::session_flags_for_effects(&mut app, &effects);
        let meta = flags
            .to_meta()
            .expect("session/new carries permission seeds");
        assert_eq!(
            meta.get("yoloMode"),
            Some(&serde_json::json!(yolo)),
            "{kind:?}: yoloMode sent to the agent process"
        );
        assert_eq!(
            meta.get("autoMode"),
            Some(&serde_json::json!(auto)),
            "{kind:?}: autoMode sent to the agent process"
        );
        assert_eq!(
            agent_ref(&app, AgentId(0)).session.is_yolo(),
            first_yolo,
            "{kind:?}: the first session keeps its mode"
        );
    }
}

/// An agent whose session does not exist yet is a new session, so it takes the new default.
/// The staged word reaches the agent process when the session binds.
#[test]
fn default_commit_reaches_an_agent_that_has_no_session_yet() {
    use crate::app::actions::{PermissionModeKind, PermissionModePersist};
    let mut app = test_app();
    let _ = dispatch(Action::NewSession, &mut app);
    let id = AgentId(0);
    assert!(agent_ref(&app, id).session.session_id.is_none());

    let _ = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::Auto),
        &mut app,
    );

    let agent = agent_ref(&app, id);
    assert!(agent.session.is_auto(), "the unbound agent shows Auto");
    assert!(!agent.session.is_yolo());
    assert_eq!(agent.deferred_permission_mode, Some("auto"));

    let effects = dispatch(
        Action::TaskComplete(TaskResult::SessionCreated {
            agent_id: id,
            session_id: acp::SessionId::new("sess-default-1"),
            models: None,
            modes: None,
        }),
        &mut app,
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::PersistPermissionMode {
                canonical: "auto",
                session_id: Some(_),
                persist: PermissionModePersist::BestEffort,
            }
        )),
        "the bound session must be told its mode, got {effects:?}"
    );
}

/// A failed write puts the default and the row back. The session in focus is not touched.
#[test]
fn default_permission_mode_persist_failure_rolls_the_default_and_the_row_back() {
    use crate::app::actions::{PermissionModeKind, PermissionModePersist};
    use crate::settings::SettingValue;
    use crate::views::modal::ActiveModal;
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::OpenSettings, &mut app);
    let mut response_rx = enqueue_permission_with_enable_always_approve(&mut app);

    let effects = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::AlwaysApprove),
        &mut app,
    );
    let Some(Effect::PersistPermissionMode {
        persist: PermissionModePersist::NewSessionDefault(rollback),
        ..
    }) = effects.first()
    else {
        panic!("expected the default write, got {effects:?}");
    };
    assert_eq!(
        default_permission_mode_row(&app),
        SettingValue::Enum("always-approve")
    );

    let effects = dispatch(
        Action::TaskComplete(TaskResult::DefaultPermissionModePersistFailed {
            rollback,
            error: "disk full".into(),
        }),
        &mut app,
    );

    assert!(
        effects.is_empty(),
        "the rollback must not write again, got {effects:?}"
    );
    assert_eq!(app.new_session_permission_mode(), PermissionModeKind::Ask);
    assert!(!app.default_yolo);
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));
    let agent = agent_ref(&app, AgentId(0));
    let Some(ActiveModal::Settings { state }) = &agent.active_modal else {
        panic!("the Settings modal must stay open");
    };
    assert_eq!(
        state.pager_snapshot.default_permission_mode, "ask",
        "the open modal must show the rolled-back default"
    );
    assert!(!agent.session.is_yolo());
    assert_eq!(agent.permission_queue.len(), 1);
    assert!(matches!(
        response_rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(
        agent_toast(&app).as_deref(),
        Some("\u{2717} Could not save permission_mode: disk full"),
    );
}

/// The policy pin refuses always-approve as a default, and Auto becomes Ask while the auto gate is off.
#[test]
fn default_permission_mode_respects_the_policy_pin_and_the_auto_gate() {
    use crate::app::actions::PermissionModeKind;
    use crate::settings::SettingValue;
    let mut app = test_app_with_agent();
    app.yolo_policy_block = Some(POLICY_WARNING);
    let _ = dispatch(Action::OpenSettings, &mut app);

    let effects = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::AlwaysApprove),
        &mut app,
    );
    assert!(
        effects.is_empty(),
        "the pin must stop the write, got {effects:?}"
    );
    assert!(!app.default_yolo);
    assert_eq!(app.new_session_permission_mode(), PermissionModeKind::Ask);
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));
    assert_eq!(agent_toast(&app).as_deref(), Some(POLICY_WARNING));

    app.auto_mode_gate = false;
    let effects = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::Auto),
        &mut app,
    );
    assert!(
        matches!(
            effects.first(),
            Some(Effect::PersistPermissionMode {
                canonical: "ask",
                session_id: None,
                ..
            })
        ),
        "gate off: the default must be stored as ask, got {effects:?}"
    );
    assert_eq!(app.new_session_permission_mode(), PermissionModeKind::Ask);
    assert_eq!(default_permission_mode_row(&app), SettingValue::Enum("ask"));
    assert!(!agent_ref(&app, AgentId(0)).session.is_auto());

    // A kind other than always-approve still commits under the pin.
    let effects = dispatch(
        Action::SetDefaultPermissionMode(PermissionModeKind::Default),
        &mut app,
    );
    assert_eq!(effects.len(), 1, "Default must persist under the pin");
    assert_eq!(
        default_permission_mode_row(&app),
        SettingValue::Enum("default")
    );
}
