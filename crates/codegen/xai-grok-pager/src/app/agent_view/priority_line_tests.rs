//! The priority on the line under the prompt, after the model, its effort and its provider.
use super::{AgentView, AppRenderParams, BannerSlotParams, RequestPriorities, test_fixtures};
use crate::actions::ActionRegistry;
use crate::scrollback::render::ScratchBuffer;
use agent_client_protocol as acp;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use xai_grok_sampling_types::{ReasoningEffort, RequestPriority};

fn agent() -> AgentView {
    let mut agent = test_fixtures::make_agent();
    let id = acp::ModelId::new("opus");
    let meta = serde_json::json!({ "provider": "openrouter" });
    let info = acp::ModelInfo::new(id.clone(), "Opus".to_owned()).meta(meta.as_object().cloned());
    let models = &mut agent.session.models;
    models.available.insert(id.clone(), info);
    models.current = Some(id);
    models.reasoning_effort = Some(ReasoningEffort::High);
    agent
}

/// The row that names the model.
fn model_row(agent: &mut AgentView, main: RequestPriority, background: RequestPriority) -> String {
    let area = Rect::new(0, 0, 120, 30);
    let mut buf = Buffer::empty(area);
    agent.draw(
        area,
        &mut buf,
        &ActionRegistry::defaults(),
        &mut ScratchBuffer::new(),
        None,
        false,
        BannerSlotParams::none(),
        false,
        &mut Vec::new(),
        AppRenderParams {
            request_priorities: RequestPriorities { main, background },
            ..AppRenderParams::default()
        },
    );
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .filter_map(|x| buf.cell((x, y)).map(|cell| cell.symbol().to_owned()))
                .collect::<String>()
        })
        .find(|row| row.contains("Opus (high) [openrouter]"))
        .expect("a row names the model")
}

#[test]
fn the_priority_follows_the_model_effort_and_provider() {
    let _theme = crate::theme::cache::pin_theme();
    let mut agent = agent();
    let row = model_row(&mut agent, RequestPriority::Priority, RequestPriority::Flex);
    assert!(
        row.contains("Opus (high) [openrouter] \u{b7} priority tier"),
        "{row:?}"
    );
    let row = model_row(&mut agent, RequestPriority::Auto, RequestPriority::Flex);
    assert!(!row.contains("tier"), "auto asks for nothing: {row:?}");
}

#[test]
fn a_subagent_view_shows_the_background_priority() {
    let _theme = crate::theme::cache::pin_theme();
    let mut parent = agent();
    let child = "child-sid".to_owned();
    parent.insert_test_child(child.clone(), Box::new(agent()));
    parent.active_subagent = Some(child);
    let row = model_row(
        &mut parent,
        RequestPriority::Priority,
        RequestPriority::Flex,
    );
    assert!(
        row.contains("[openrouter] \u{b7} flex tier"),
        "a subagent sends at the background priority: {row:?}"
    );
}
