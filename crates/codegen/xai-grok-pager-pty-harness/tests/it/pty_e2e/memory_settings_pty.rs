// memory_settings_pty.rs holds open_memory_sheet.

use super::common::*;
use crate::pty_e2e_smoke::memory_recall_uses_a_local_embedding_model::{
    EMBEDDING_MODEL, LocalRuntime,
};

const TIMEOUT: Duration = Duration::from_secs(20);
/// The rows the Memory screen must never show. A provider gives the endpoint and the key.
/// The model gives the vector size.
const REMOVED_ROWS: [&str; 3] = [
    "Embedding key variable",
    "Embedding endpoint",
    "Embedding size",
];

fn saved_config(content: &ContentController) -> serde_json::Value {
    let path = content.sandbox().grok_home().join("config.json");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
}

/// Open `/settings` and the Memory sub-sheet.
fn open_memory_sheet(harness: &mut PtyHarness) {
    harness.inject_keys(keys::F2).expect("open settings");
    harness
        .wait_for_text("Appearance", TIMEOUT)
        .expect("settings shown");
    harness.inject_keys(b"/").expect("search settings");
    harness
        .wait_for_text_absent("/ to search", TIMEOUT)
        .expect("search focused");
    harness.inject_keys(b"memory recall").expect("type search");
    harness
        .wait_until("search leaves the Memory row", TIMEOUT, |harness| {
            let screen = harness.screen_contents();
            screen.contains("\u{25B8} Memory") && !screen.contains("Appearance")
        })
        .unwrap_or_else(|_| panic!("search finds the group\n{}", harness.screen_contents()));
    harness
        .inject_keys(keys::ENTER)
        .expect("commit settings search");
    harness.update(Duration::from_millis(300));
    harness.inject_keys(keys::ENTER).expect("open the group");
    harness
        .wait_for_text("Embedding model", TIMEOUT)
        .unwrap_or_else(|_| panic!("sub-sheet lists the rows\n{}", harness.screen_contents()));
}

fn close_settings(harness: &mut PtyHarness) {
    harness.inject_keys(keys::ESC).expect("close the sub-sheet");
    harness.update(Duration::from_millis(200));
    harness.inject_keys(keys::F2).expect("close settings");
    harness.update(Duration::from_millis(300));
}

fn wait_saved(
    harness: &mut PtyHarness,
    content: &ContentController,
    what: &str,
    saved: impl Fn(&serde_json::Value) -> bool,
) {
    harness
        .wait_until(what, TIMEOUT, |_| saved(&saved_config(content)))
        .unwrap_or_else(|_| {
            panic!(
                "{what}\nconfig.json:\n{:#}\nscreen:\n{}",
                saved_config(content),
                harness.screen_contents()
            )
        });
}

/// The Memory screen picks its embedding model from the models the configured providers list.
/// It has no row for an endpoint, a key variable or a vector size. A restarted pager shows
/// what the rows wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; requires a rebuilt pager binary"]
async fn memory_settings_pick_a_listed_embedding_model_and_show_it_after_a_restart() {
    let runtime = LocalRuntime::start();
    let content = ContentController::start().await.expect("mock server");
    content.set_response(format!("{MOCK_RESPONSE_SENTINEL} memory settings turn."));
    let grok_home = content.sandbox().grok_home();
    std::fs::create_dir_all(&grok_home).expect("create GROK_HOME");
    std::fs::write(
        grok_home.join("config.toml"),
        format!(
            "[model_providers.ollama]\nbase_url = \"{}\"\n",
            runtime.base_url
        ),
    )
    .expect("write config.toml");

    let binary = pager_binary().expect("pager binary");
    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &[])
            .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("turn rendered");
    harness.wait_for_turn_idle(TIMEOUT).expect("idle session");

    // The provider's listing arrives on its own. The row then names the automatic model.
    let automatic = format!("automatic \u{00B7} {EMBEDDING_MODEL}");
    let mut listed = false;
    for _ in 0..20 {
        open_memory_sheet(&mut harness);
        listed = harness
            .wait_for_text(&automatic, Duration::from_secs(2))
            .is_ok();
        if listed {
            break;
        }
        close_settings(&mut harness);
    }
    let sheet = harness.screen_contents();
    assert!(
        listed,
        "the row must name the embedding model of the provider\n{sheet}"
    );
    for row in REMOVED_ROWS {
        assert!(!sheet.contains(row), "`{row}` must not be a row\n{sheet}");
    }

    harness.inject_keys(b" ").expect("turn recall off");
    wait_saved(&mut harness, &content, "recall is saved as off", |config| {
        config["memory"]["v2"]["recall_enabled"] == false
    });

    // Enter on the model row opens a picker of the listed models, with no text field.
    harness.inject_keys(b"j").expect("next row");
    harness.update(Duration::from_millis(200));
    harness.inject_keys(keys::ENTER).expect("open the picker");
    harness
        .wait_until("the picker lists the models", TIMEOUT, |harness| {
            let screen = harness.screen_contents();
            screen.contains("Automatic") && screen.contains("ollama \u{00B7} 127.0.0.1")
        })
        .unwrap_or_else(|_| {
            panic!(
                "the picker lists the provider's embedding model\n{}",
                harness.screen_contents()
            )
        });
    harness.inject_keys(keys::DOWN).expect("move to the model");
    harness.update(Duration::from_millis(200));
    harness.inject_keys(keys::ENTER).expect("pick the model");
    let picked = format!("ollama/{EMBEDDING_MODEL}");
    wait_saved(&mut harness, &content, "the model is saved", |config| {
        config["memory"]["embedding"]["model"] == picked.as_str()
    });
    let embedding = saved_config(&content)["memory"]["embedding"].clone();
    for key in ["base_url", "api_key_env", "dimensions"] {
        assert!(
            embedding.get(key).is_none(),
            "the picker must write no `{key}`: {embedding}"
        );
    }

    close_settings(&mut harness);
    harness.quit().expect("stop first pager");

    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &["-c"])
            .expect("restart pager");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, RESUME_TIMEOUT)
        .expect("resumed session");
    open_memory_sheet(&mut harness);
    harness
        .wait_for_text(&picked, TIMEOUT)
        .unwrap_or_else(|_| panic!("the sheet shows `{picked}`\n{}", harness.screen_contents()));
    harness
        .wait_until("recall reads off", TIMEOUT, |harness| {
            harness.screen_contents().lines().any(|line| {
                line.contains("Memory recall") && line.split_whitespace().any(|word| word == "off")
            })
        })
        .unwrap_or_else(|_| panic!("recall reads off\n{}", harness.screen_contents()));

    harness.quit().expect("clean quit");
}
