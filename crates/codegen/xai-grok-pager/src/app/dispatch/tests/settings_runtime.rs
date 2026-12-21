//! Every row of the Settings sheet takes a commit in a running app, through the keys of the sheet.
use super::*;
use crate::app::app_view::InputOutcome;
use crate::app::dispatch::settings::ui::build_pager_snapshot;
use crate::settings::{SettingKey, SettingKind, SettingMeta, SettingOwner, SettingValue};
use crate::views::modal::ActiveModal;
use crate::views::settings_modal::{SettingsModalMode, SettingsModalState};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use xai_grok_shell::config::settings_runtime::{RowRuntime, row_runtime, static_row_keys};

/// Turns on the process gates that hide a row, and puts them back on drop.
struct RowGates {
    voice: bool,
    kitty: crossterm::event::KeyboardEnhancementFlags,
}

impl RowGates {
    fn open() -> Self {
        let gates = Self {
            voice: crate::app::voice_mode_enabled(),
            kitty: crate::terminal::pushed_kitty_flags(),
        };
        crate::app::set_voice_mode_enabled_for_test(true);
        crate::terminal::set_pushed_kitty_flags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | crossterm::event::KeyboardEnhancementFlags::REPORT_EVENT_TYPES,
        );
        // The probe rows are listed only on a host that has the probe.
        crate::host::set_display_refresh_probe_supported_hook(Some(true));
        crate::clipboard::set_clipboard_probe_hook(crate::clipboard::ClipboardProbeHook {
            snapshot_supported: Some(true),
            ..Default::default()
        });
        gates
    }
}

impl Drop for RowGates {
    fn drop(&mut self) {
        crate::app::set_voice_mode_enabled_for_test(self.voice);
        crate::terminal::set_pushed_kitty_flags(self.kitty);
        crate::host::clear_display_refresh_probe_hook();
        crate::clipboard::clear_clipboard_probe_hook();
    }
}

/// A running app with one session, a model catalog and an embedding catalog.
fn running_app() -> AppView {
    let mut app = test_app_with_agent();
    let mut catalog = IndexMap::new();
    for (id, name) in [
        ("gw/alpha", "Alpha"),
        ("gw/beta", "Beta"),
        ("gw/gamma", "Gamma"),
    ] {
        let id = acp::ModelId::new(Arc::from(id));
        catalog.insert(id.clone(), acp::ModelInfo::new(id, name.to_string()));
    }
    let current = acp::ModelId::new(Arc::from("gw/alpha"));
    let embedding = xai_grok_shell::extensions::memory::EmbeddingCatalog {
        models: ["nomic-embed-text", "bge-m3"]
            .into_iter()
            .map(
                |model| xai_grok_shell::extensions::memory::EmbeddingModelChoice {
                    id: format!("ollama/{model}"),
                    model: model.into(),
                    provider: "ollama".into(),
                    endpoint: "ollama.test".into(),
                    local: true,
                },
            )
            .collect(),
        providers: vec![
            xai_grok_shell::extensions::memory::EmbeddingProviderChoice {
                id: "ollama".into(),
                endpoint: "ollama.test".into(),
                local: true,
            },
        ],
    };
    app.models.available = catalog.clone();
    app.models.set_current(current.clone(), None);
    app.models.embedding = embedding.clone();
    let agent = test_agent_mut(&mut app, AgentId(0));
    agent.session.models.available = catalog;
    agent.session.models.set_current(current, None);
    agent.session.models.embedding = embedding;
    app
}

fn settings_state(app: &AppView) -> &SettingsModalState {
    match &test_agent(app, AgentId(0)).active_modal {
        Some(ActiveModal::Settings { state }) => state,
        _ => panic!("the Settings sheet must be open"),
    }
}

fn settings_state_mut(app: &mut AppView) -> &mut SettingsModalState {
    match &mut test_agent_mut(app, AgentId(0)).active_modal {
        Some(ActiveModal::Settings { state }) => state,
        _ => panic!("the Settings sheet must be open"),
    }
}

/// Send one key to the app, as the event loop does, and dispatch what it asks for.
fn press(app: &mut AppView, code: KeyCode, effects: &mut Vec<Effect>) {
    let event = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    match app.handle_input(&event) {
        InputOutcome::Action(action) => effects.extend(dispatch(action, app)),
        InputOutcome::ActionPair(first, second) => {
            effects.extend(dispatch(first, app));
            effects.extend(dispatch(second, app));
        }
        InputOutcome::ActionThenForward(action) => {
            effects.extend(dispatch(action, app));
            press(app, code, effects);
        }
        InputOutcome::ArmPending { .. } | InputOutcome::Changed | InputOutcome::Unchanged => {}
    }
}

/// The value of `key` that the running app holds now.
fn live_value(app: &AppView, key: SettingKey) -> Option<SettingValue> {
    crate::settings::current_value_for(key, &app.current_ui, &build_pager_snapshot(app))
}

/// The group whose sheet holds `key`, with the position of `key` in it.
fn parent_group(app: &AppView, key: SettingKey) -> Option<(SettingKey, usize)> {
    app.settings_registry.all().iter().find_map(|meta| {
        let SettingKind::Group { children } = &meta.kind else {
            return None;
        };
        let position = children.iter().position(|child| *child == key)?;
        Some((meta.key, position))
    })
}

/// Put the open sheet on the row `key`, in the mode the sheet has before a commit key.
/// A top-level row is in focus in the list. A child row is in focus in the sheet of its group.
fn focus_row(app: &mut AppView, key: SettingKey) {
    let open = matches!(
        test_agent(app, AgentId(0)).active_modal,
        Some(ActiveModal::Settings { .. })
    );
    if !open {
        let _ = dispatch(Action::OpenSettings, app);
    }
    let mut ignored = Vec::new();
    for _ in 0..4 {
        if matches!(settings_state(app).mode(), SettingsModalMode::Browse) {
            break;
        }
        press(app, KeyCode::Esc, &mut ignored);
    }
    assert!(
        matches!(settings_state(app).mode(), SettingsModalMode::Browse),
        "`{key}`: the sheet did not return to its list"
    );
    match parent_group(app, key) {
        None => assert!(
            settings_state_mut(app).focus_key(key),
            "`{key}` is a registered row that the Settings sheet does not list, so nobody can change it"
        ),
        Some((group, position)) => {
            assert!(
                settings_state_mut(app).focus_key(group),
                "`{key}`: its group `{group}` is not in the Settings list"
            );
            press(app, KeyCode::Enter, &mut ignored);
            for _ in 0..position {
                press(app, KeyCode::Down, &mut ignored);
            }
            assert!(
                matches!(
                    settings_state(app).mode(),
                    SettingsModalMode::PickingGroup { child_idx, .. } if child_idx == position
                ),
                "`{key}`: the sheet of `{group}` did not reach the row"
            );
        }
    }
}

fn picker_index(app: &AppView, key: SettingKey) -> usize {
    match settings_state(app).mode() {
        SettingsModalMode::PickingEnum {
            key: open,
            choices_idx,
            ..
        } if open == key => choices_idx,
        other => panic!("`{key}`: Enter did not open its picker, the sheet is in {other:?}"),
    }
}

/// Open the picker of `key` and commit the choice at `target`. Answers false when the picker has no such choice.
fn commit_choice(
    app: &mut AppView,
    key: SettingKey,
    target: usize,
    effects: &mut Vec<Effect>,
) -> bool {
    focus_row(app, key);
    press(app, KeyCode::Enter, effects);
    let mut index = picker_index(app, key);
    while index != target {
        let step = if index < target {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        press(app, step, effects);
        let moved = picker_index(app, key);
        if moved == index {
            return false;
        }
        index = moved;
    }
    press(app, KeyCode::Enter, effects);
    true
}

/// Commit a choice of the picker of `key` that changes the value: each choice after the current one, then each before it.
fn commit_picker(app: &mut AppView, key: SettingKey, effects: &mut Vec<Effect>) {
    let before = live_value(app, key);
    focus_row(app, key);
    let mut ignored = Vec::new();
    press(app, KeyCode::Enter, &mut ignored);
    let current = picker_index(app, key);
    let mut tried = 0;
    let mut target = current + 1;
    let mut wrapped = false;
    loop {
        if wrapped && target >= current {
            break;
        }
        effects.clear();
        if !commit_choice(app, key, target, effects) {
            if wrapped {
                break;
            }
            wrapped = true;
            target = 0;
            continue;
        }
        tried += 1;
        if live_value(app, key) != before {
            return;
        }
        target += 1;
    }
    panic!(
        "`{key}`: none of the {tried} other choices of its picker changed the value in the running app"
    );
}

/// Commit a new value of the row through the keys of the sheet. Answers the value the sheet showed at the commit, when it shows one.
fn commit_row(
    app: &mut AppView,
    meta: &SettingMeta,
    effects: &mut Vec<Effect>,
) -> Option<SettingValue> {
    let key = meta.key;
    match &meta.kind {
        SettingKind::Bool { .. } => {
            let Some(SettingValue::Bool(before)) = live_value(app, key) else {
                panic!("`{key}`: a Bool row must read as a Bool");
            };
            focus_row(app, key);
            press(app, KeyCode::Char(' '), effects);
            Some(SettingValue::Bool(!before))
        }
        SettingKind::Int { .. } => {
            focus_row(app, key);
            press(app, KeyCode::Enter, effects);
            let start = settings_state(app).editing_buffer().map(str::to_owned);
            assert!(
                start.is_some(),
                "`{key}`: Enter did not open its number editor"
            );
            press(app, KeyCode::Up, effects);
            if settings_state(app).editing_buffer().map(str::to_owned) == start {
                press(app, KeyCode::Down, effects);
            }
            let stepped = settings_state(app)
                .editing_buffer()
                .and_then(|buffer| buffer.parse::<i64>().ok())
                .unwrap_or_else(|| panic!("`{key}`: the number editor holds no number"));
            press(app, KeyCode::Enter, effects);
            Some(SettingValue::Int(stepped))
        }
        SettingKind::Enum { .. } | SettingKind::DynamicEnum { .. } => {
            commit_picker(app, key, effects);
            None
        }
        SettingKind::ModelContextLimits => {
            focus_row(app, key);
            // The model chooser, then the limit editor of the model in focus.
            press(app, KeyCode::Enter, effects);
            press(app, KeyCode::Enter, effects);
            assert!(
                settings_state(app).editing_buffer().is_some(),
                "`{key}`: the model chooser did not open the limit editor"
            );
            for digit in "64000".chars() {
                press(app, KeyCode::Char(digit), effects);
            }
            press(app, KeyCode::Enter, effects);
            None
        }
        SettingKind::String { .. } => {
            focus_row(app, key);
            press(app, KeyCode::Enter, effects);
            press(app, KeyCode::Char('x'), effects);
            let typed = settings_state(app)
                .editing_buffer()
                .map(str::to_owned)
                .unwrap_or_else(|| panic!("`{key}`: Enter did not open its text editor"));
            assert_eq!(
                settings_state(app).editing_validation_error(),
                None,
                "`{key}`: the walk has no text that its validator takes. Give the fixture one."
            );
            press(app, KeyCode::Enter, effects);
            Some(SettingValue::String(typed))
        }
        SettingKind::Group { .. } => unreachable!("a group row holds no value"),
        // No catch-all arm: a new kind does not compile until it has a commit path here.
    }
}

fn is_persist(effect: &Effect) -> bool {
    format!("{effect:?}").starts_with("Persist")
}

/// Every row of the registry is committed through the open Settings sheet of one running app. The app then reads the new value, the open sheet
/// shows it, and the commit left a runtime result. A write of the value for a row the agent reads from the config. A request for a row the
/// agent is sent, and changed pager state for the rest.
#[test]
fn every_settings_row_commits_through_the_sheet_and_applies_in_the_running_app() {
    with_theme_test_env(|| {
        let _gates = RowGates::open();
        let mut app = running_app();
        let rows: Vec<SettingMeta> = app.settings_registry.all().to_vec();
        let mut value_rows = 0;
        let mut groups = 0;
        for meta in &rows {
            match walk_row(&mut app, meta) {
                Walked::Value => value_rows += 1,
                Walked::Group => groups += 1,
            }
        }
        assert_eq!(value_rows + groups, rows.len());
        assert!(
            value_rows > groups && groups > 0,
            "the walk must commit value rows and open groups, it saw {value_rows} and {groups}"
        );
    });
}

enum Walked {
    Value,
    Group,
}

/// Walk one row in the running `app`: open a group, or commit a value row and check what the commit left.
fn walk_row(app: &mut AppView, meta: &SettingMeta) -> Walked {
    let key = meta.key;
    if let SettingKind::Group { children } = &meta.kind {
        assert_eq!(
            live_value(app, key),
            None,
            "`{key}` is a group and holds no value"
        );
        assert!(!children.is_empty(), "`{key}` is a group with no row");
        for child in *children {
            assert!(
                app.settings_registry
                    .find(child)
                    .is_some_and(|row| !matches!(row.kind, SettingKind::Group { .. })),
                "`{key}`: its row `{child}` is not a registered value row"
            );
        }
        focus_row(app, key);
        let mut effects = Vec::new();
        press(app, KeyCode::Enter, &mut effects);
        assert!(
            matches!(
                settings_state(app).mode(),
                SettingsModalMode::PickingGroup { key: open, .. } if open == key
            ),
            "`{key}`: Enter must open the sheet of the group"
        );
        assert!(
            effects.is_empty(),
            "`{key}`: opening a group changes nothing"
        );
        return Walked::Group;
    }

    let before = live_value(app, key)
        .unwrap_or_else(|| panic!("`{key}`: the running app holds no value for the row"));
    let mut effects = Vec::new();
    let shown = commit_row(app, meta, &mut effects);
    let after = live_value(app, key)
        .unwrap_or_else(|| panic!("`{key}`: the value is gone after the commit"));
    assert_ne!(
        before, after,
        "`{key}`: the commit did not change the value that the running app reads"
    );
    if let Some(shown) = shown {
        assert_eq!(
            shown, after,
            "`{key}`: the running app reads another value than the one committed"
        );
    }
    assert_eq!(
        settings_state(app).value_for(key),
        Some(after.clone()),
        "`{key}`: the open sheet does not show the new value"
    );
    for effect in &effects {
        if let Effect::PersistSetting {
            key: written,
            value,
            ..
        } = effect
            && *written == key
            && !matches!(value, SettingValue::String(_))
        {
            assert_eq!(
                *value, after,
                "`{key}`: the write carries another value than the app reads"
            );
        }
    }

    let persisted = effects.iter().any(is_persist);
    let runtime = row_runtime(key).unwrap_or_else(|| {
        panic!(
            "`{key}` has no entry in `xai_grok_shell::config::settings_runtime`. Name how a running agent takes the row, so that its path is tested."
        )
    });
    match runtime {
        RowRuntime::Watched { .. } | RowRuntime::ReadAtUse { .. } => assert!(
            persisted,
            "`{key}`: the agent reads the row from the config, so the commit must write it. Effects: {effects:?}"
        ),
        RowRuntime::Sent { method } => assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::NotifyHunkTrackerMode { .. } | Effect::PersistPermissionMode { .. }
            )),
            "`{key}`: the commit must send the value to the agent ({method}). Effects: {effects:?}"
        ),
        RowRuntime::Pager => assert!(
            persisted || meta.owner == SettingOwner::Pager,
            "`{key}`: a row that is not pager-only state must write its value. Effects: {effects:?}"
        ),
    }
    if key == "permission_mode" {
        let flags = crate::app::event_loop::session_flags_for_effects(app, &[]);
        assert_eq!(
            (flags.yolo_mode, flags.auto_mode),
            (
                after == SettingValue::Enum("always-approve"),
                after == SettingValue::Enum("auto")
            ),
            "the next `session/new` must carry the new default mode {after:?}"
        );
    }
    Walked::Value
}

/// A registry with one more row, in a running app.
fn running_app_with_row(row: SettingMeta) -> AppView {
    let mut app = running_app();
    let mut rows = app.settings_registry.all().to_vec();
    rows.retain(|known| known.key != row.key);
    rows.push(row);
    app.settings_registry = Arc::new(crate::settings::SettingsRegistry::from_entries(rows));
    app
}

fn walk_panic(row: SettingMeta) -> String {
    let outcome = std::panic::catch_unwind(|| {
        let mut app = running_app_with_row(row.clone());
        let _ = walk_row(&mut app, &row);
    });
    let payload = outcome.expect_err("the walk must fail on this row");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_default()
}

/// The walk fails on a row that the running app cannot take: a row no reader knows, and a row whose commit has no action.
#[test]
fn the_walk_fails_on_a_row_with_no_runtime_support() {
    with_theme_test_env(|| {
        let _gates = RowGates::open();
        let row = |key, kind| SettingMeta {
            key,
            category: crate::settings::SettingCategory::Advanced,
            owner: SettingOwner::Shell,
            label: "A row with no support",
            description: "A row that nothing applies.",
            keywords: &["none"],
            kind,
        };
        let unread = walk_panic(row(
            "a_row_nothing_reads",
            SettingKind::Bool { default: false },
        ));
        assert!(
            unread.contains("the running app holds no value for the row"),
            "{unread}"
        );
        // The key is a real Bool row. As a number row its commit finds no action, so nothing changes.
        let no_action = walk_panic(row(
            "show_timestamps",
            SettingKind::Int {
                default: 1,
                min: 0,
                max: 9,
            },
        ));
        assert!(
            no_action.contains("the commit did not change the value"),
            "{no_action}"
        );
    });
}

/// The agent-side table and the registry name the same rows: a row cannot ship without a runtime entry, and no entry outlives its row.
#[test]
fn every_value_row_has_an_agent_runtime_entry_and_no_entry_is_stale() {
    let registry = crate::settings::SettingsRegistry::defaults();
    for meta in registry.all() {
        if matches!(meta.kind, SettingKind::Group { .. }) {
            assert!(
                row_runtime(meta.key).is_none(),
                "`{}` is a group and holds no value for an agent to take",
                meta.key
            );
            continue;
        }
        assert!(
            row_runtime(meta.key).is_some(),
            "`{}` has no entry in `xai_grok_shell::config::settings_runtime`",
            meta.key
        );
    }
    for key in static_row_keys() {
        assert!(
            registry.find(key).is_some(),
            "`settings_runtime` names `{key}`, which is not a Settings row"
        );
    }
}
