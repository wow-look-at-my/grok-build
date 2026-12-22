use std::sync::Arc;

use agent_client_protocol as acp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use crate::actions::ActionRegistry;
use crate::app::agent_view::AgentPane;
use crate::app::agent_view::test_fixtures::make_agent;
use crate::views::modal::ActiveModal;

/// Ctrl+M, then Enter on a reasoning model: the effort sub-menu opens on the model's default effort row.
#[test]
fn arg_picker_effort_phase_opens_on_default_row() {
    let mut agent = make_agent();
    let id = acp::ModelId::new(Arc::from("reasoning-x"));
    agent.session.models.available.insert(
        id.clone(),
        acp::ModelInfo::new(id, "Reasoning X").meta(
            serde_json::json!({ "supportsReasoningEffort": true, "reasoningEffort": "high" })
                .as_object()
                .cloned(),
        ),
    );
    // Ctrl+M is the multiline toggle while the prompt is focused; the picker binding lives on the agent screen
    agent.set_active_pane(AgentPane::Scrollback, true);

    let registry = ActionRegistry::defaults();
    agent.handle_input(
        &Event::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)),
        &registry,
    );
    assert!(
        matches!(
            agent.active_modal.as_ref(),
            Some(ActiveModal::ArgPicker { command, args_query, .. })
                if command == "model" && args_query.is_empty()
        ),
        "Ctrl+M must open the /model picker in the model phase"
    );

    agent.handle_input(
        &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &registry,
    );
    let Some(ActiveModal::ArgPicker {
        args_query,
        items,
        state,
        ..
    }) = agent.active_modal.as_ref()
    else {
        panic!("expected the /model picker to chain into the effort phase");
    };
    assert_eq!("Reasoning X ", args_query);
    assert_eq!(1, state.selected);
    assert_eq!(
        Some("Reasoning X high"),
        items.get(1).map(|item| item.insert_text.as_str())
    );
}

/// Ctrl+M, then Enter twice on a multi-window reasoning model: model, then window, then the effort sub-menu.
#[test]
fn arg_picker_chains_through_the_window_phase_to_effort() {
    let mut agent = make_agent();
    let id = acp::ModelId::new(Arc::from("grok-4.7"));
    agent.session.models.available.insert(
        id.clone(),
        acp::ModelInfo::new(id, "Grok 4.7").meta(
            serde_json::json!({
                "supportsReasoningEffort": true,
                "totalContextTokens": 256_000,
                "contextWindows": [256_000, 500_000],
            })
            .as_object()
            .cloned(),
        ),
    );
    agent.set_active_pane(AgentPane::Scrollback, true);
    let registry = ActionRegistry::defaults();
    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    agent.handle_input(
        &Event::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)),
        &registry,
    );
    agent.handle_input(&enter, &registry);
    agent.handle_input(&enter, &registry);

    let Some(ActiveModal::ArgPicker {
        args_query, items, ..
    }) = agent.active_modal.as_ref()
    else {
        panic!("expected the /model picker to chain through the window phase");
    };
    assert_eq!("Grok 4.7 256k ", args_query);
    assert!(
        items
            .iter()
            .all(|item| item.insert_text.starts_with("Grok 4.7 256k ")),
        "got {items:?}"
    );
}

fn add_model(agent: &mut crate::app::agent_view::AgentView, id: &str, name: &str, provider: &str) {
    let id = acp::ModelId::new(Arc::from(id));
    let meta = serde_json::json!({ "provider": provider })
        .as_object()
        .cloned();
    let info = acp::ModelInfo::new(id.clone(), name.to_owned()).meta(meta);
    agent.session.models.available.insert(id, info);
}

/// The endpoint listing can arrive while the picker is open. The typed search
/// then finds the tier, and Enter picks it.
#[test]
fn an_open_picker_takes_endpoint_tiers_that_arrive_late() {
    use xai_grok_sampling_types::model_endpoint::{ModelEndpoint, ModelEndpointCatalog};

    let plain = "openrouter/deepseek/deepseek-v4.1-flash-1017";
    let mut agent = make_agent();
    add_model(&mut agent, plain, "DeepSeek V4.1 Flash 1017", "openrouter");
    agent.set_active_pane(AgentPane::Scrollback, true);
    let registry = ActionRegistry::defaults();
    let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    agent.handle_input(&key(KeyCode::Char('m'), KeyModifiers::CONTROL), &registry);
    for c in "fireworks superfast".chars() {
        agent.handle_input(&key(KeyCode::Char(c), KeyModifiers::NONE), &registry);
    }
    let rows = |agent: &crate::app::agent_view::AgentView| match agent.active_modal.as_ref() {
        Some(ActiveModal::ArgPicker { items, .. }) => items.len(),
        _ => panic!("the picker closed"),
    };
    assert_eq!(rows(&agent), 0);

    let endpoints = ["fireworks", "fireworks/ultrafast"].map(|tag| ModelEndpoint {
        tag: tag.into(),
        upstream: "Fireworks".into(),
        ..Default::default()
    });
    let mut catalog = ModelEndpointCatalog::default();
    catalog.endpoints.insert(plain.into(), endpoints.into());
    agent.session.models.endpoints = Arc::new(catalog);
    agent.refresh_model_picker();
    assert_eq!(rows(&agent), 1);

    let outcome = agent.handle_input(&key(KeyCode::Enter, KeyModifiers::NONE), &registry);
    assert!(
        format!("{outcome:?}").contains("deepseek-v4.1-flash-1017#fireworks/ultrafast"),
        "expected the tier to run, got {outcome:?}"
    );
}

/// Esc and Backspace each leave one level, and the model list is the last.
#[test]
fn the_model_picker_steps_back_one_level() {
    let mut agent = make_agent();
    add_model(&mut agent, "alpha/opus", "Opus", "alpha");
    add_model(&mut agent, "beta/opus", "Opus", "beta");
    agent.set_active_pane(AgentPane::Scrollback, true);
    let registry = ActionRegistry::defaults();
    let mut press = |code, modifiers| {
        agent.handle_input(&Event::Key(KeyEvent::new(code, modifiers)), &registry);
        match agent.active_modal.as_ref() {
            Some(ActiveModal::ArgPicker { args_query, .. }) => args_query.clone(),
            _ => panic!("the picker closed"),
        }
    };
    assert_eq!(press(KeyCode::Char('m'), KeyModifiers::CONTROL), "");
    for back in [KeyCode::Esc, KeyCode::Backspace] {
        assert_eq!(press(KeyCode::Enter, KeyModifiers::NONE), "Opus ");
        assert_eq!(press(back, KeyModifiers::NONE), "");
    }
}
