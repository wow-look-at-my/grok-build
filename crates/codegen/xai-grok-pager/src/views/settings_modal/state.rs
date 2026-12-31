//! Settings modal state, types, and filter cache.

use std::sync::Arc;

use ratatui::layout::Rect;

use crate::acp::model_tree::TreePath;
use crate::app::actions::Action;
use crate::input::line_editor::LineEditor;
use crate::settings::context_limits::{self, ContextLimitTarget};
use crate::settings::{
    DynamicEnumSource, EnumChoice, OwnedEnumChoice, PagerLocalSnapshot, SettingCategory,
    SettingKey, SettingKind, SettingMeta, SettingValue, SettingsRegistry, StringValidator,
    current_value_for, dynamic_enum_choices, model_choices,
};
use crate::views::modal_window::ModalWindowState;

use xai_grok_shell::agent::config::UiConfig;

/// Public display title of the modal, also used by `views/modal.rs::ActiveModal::message` so renames stay in one place.
pub const MODAL_TITLE: &str = "Settings";

/// Width of the `"─ "` leading decoration before the title in the modal's top border.
/// Used to compute the breadcrumb hit-rect x offset.
pub(super) const TITLE_LEADING_DECORATION_W: u16 = 2; // `─ `: 1 cell box-drawing + 1 cell space.

// Descriptions are expand-on-demand via Right/Left arrows; see `render_expanded_description`

/// Below this width the row list is skipped (chrome renders empty).
pub(super) const CONTENT_MIN_WIDTH: u16 = 10;

/// Default max width for the modal. Keeps the row list compact on wide terminals.
pub(super) const STANDARD_MAX_WIDTH: u16 = 110;

/// Per-side margin when editing `max_thoughts_width` (modal widens to `terminal_width - 2*margin` so the wrap preview is useful).
pub(super) const MAX_THOUGHTS_WIDTH_WIDENED_MARGIN: u16 = 8;

/// Outcome of a key or mouse event.
/// Separate from `InputOutcome` because the modal doesn't own `agent.active_modal`; close is the caller's responsibility.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum SettingsKeyOutcome {
    /// Close the modal.
    Close,
    /// Forward to dispatch.
    Action(Action),
    /// Forward two actions in order (first must resolve before second).
    /// Used by `d`-reset-in-picker to revert preview before opening the reset-confirm overlay.
    ActionPair(Action, Action),
    /// Internal state mutation, no action.
    Changed,
    /// No-op.
    Unchanged,
}

/// One row in the visible flat list: either a category header (non-selectable) or a setting row (selectable, dispatchable).
#[derive(Debug, Clone)]
pub enum RowEntry {
    Header { category: SettingCategory },
    Setting { key: SettingKey, meta_index: usize },
}

/// Read-only projection of the modal's private discriminated state.
#[derive(Debug, Clone)]
pub enum SettingsModalMode {
    Browse,
    /// `/` was pressed; chars filter the visible rows.
    FilterFocused,
    /// Enum chooser sub-pane.
    /// `supports_preview` is cached at open time to avoid per-keystroke registry lookups.
    PickingEnum {
        key: SettingKey,
        choices_idx: usize,
        original_value: SettingValue,
        supports_preview: bool,
    },
    /// Group sub-sheet: a list of the group's children. `child_idx` is the
    /// focused child.
    PickingGroup {
        key: SettingKey,
        child_idx: usize,
    },
    /// Inline string/int editor. No live preview; Esc is a pure cancel.
    EditingValue {
        key: SettingKey,
    },
}

#[derive(Debug)]
pub(super) struct SettingsState {
    pub(super) filter: LineEditor,
    pub(super) mode: SettingsMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsModeKind {
    Browse,
    FilterFocused,
    PickingEnum,
    PickingGroup,
    EditingString,
    EditingInt,
}

impl SettingsState {
    pub(super) fn mode_kind(&self) -> SettingsModeKind {
        match &self.mode {
            SettingsMode::Browse => SettingsModeKind::Browse,
            SettingsMode::FilterFocused => SettingsModeKind::FilterFocused,
            SettingsMode::PickingEnum { .. } => SettingsModeKind::PickingEnum,
            SettingsMode::PickingGroup { .. } => SettingsModeKind::PickingGroup,
            SettingsMode::EditingString { .. } => SettingsModeKind::EditingString,
            SettingsMode::EditingInt { .. } => SettingsModeKind::EditingInt,
        }
    }
}

pub(super) enum SettingsMode {
    Browse,
    FilterFocused,
    PickingEnum {
        key: SettingKey,
        choices_idx: usize,
        original_value: SettingValue,
        supports_preview: bool,
    },
    PickingGroup {
        key: SettingKey,
        child_idx: usize,
    },
    EditingString {
        key: SettingKey,
        editor: LineEditor,
        validator: StringValidator,
        validation_error: Option<String>,
    },
    EditingInt {
        key: SettingKey,
        buffer: String,
        min: i64,
        max: i64,
    },
}

impl std::fmt::Debug for SettingsMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Browse => f.write_str("Browse"),
            Self::FilterFocused => f.write_str("FilterFocused"),
            Self::PickingEnum {
                key,
                choices_idx,
                original_value,
                supports_preview,
            } => f
                .debug_struct("PickingEnum")
                .field("key", key)
                .field("choices_idx", choices_idx)
                .field("original_value", original_value)
                .field("supports_preview", supports_preview)
                .finish(),
            Self::PickingGroup { key, child_idx } => f
                .debug_struct("PickingGroup")
                .field("key", key)
                .field("child_idx", child_idx)
                .finish(),
            Self::EditingString {
                key,
                editor,
                validator,
                validation_error,
            } => f
                .debug_struct("EditingString")
                .field("key", key)
                .field("buffer", &editor.text())
                .field("validator", validator)
                .field("validation_error", validation_error)
                .finish(),
            Self::EditingInt {
                key,
                buffer,
                min,
                max,
            } => f
                .debug_struct("EditingInt")
                .field("key", key)
                .field("buffer", buffer)
                .field("min", min)
                .field("max", max)
                .finish(),
        }
    }
}

/// Settings modal state. Boxed inside `ActiveModal::Settings` to avoid clippy `large_enum_variant`.
pub struct SettingsModalState {
    pub window: ModalWindowState,
    pub registry: Arc<SettingsRegistry>,
    /// `UiConfig` snapshot, refreshed by the dispatcher on mutations.
    pub ui_snapshot: UiConfig,
    pub pager_snapshot: PagerLocalSnapshot,
    /// Computed row layout (headers and settings, in render order).
    pub rows: Vec<RowEntry>,
    /// Index into `rows` of the focused row.
    pub selected: usize,
    /// Vertical scroll offset (line-granular).
    pub scroll_offset: usize,
    pub(super) state: SettingsState,
    /// Row indices matching `query`, recomputed per mutation (not per frame).
    pub(super) filtered_cache: Vec<usize>,

    /// List viewport; mouse hit-test rects below are populated by render.
    pub list_area: Rect,
    /// Click-hit rect per row, parallel to `rows`.
    pub row_rects: Vec<Rect>,
    /// Click-hit rect for the value column on each row.
    /// Bool rows toggle on click; Enum/String/Int rows open the sub-pane.
    pub value_hit_rects: Vec<Rect>,
    /// `(decrement_rect, increment_rect)` for the Int stepper's `‹`/`›` glyphs.
    /// Zero-sized when not in Int editing mode.
    pub editor_adornment_rects: (Rect, Rect),
    /// Click-hit rect per choice in `PickingEnum`.
    /// Each rect spans the full height of a choice (including wrapped description lines).
    pub picker_choice_rects: Vec<Rect>,
    /// Hit-rect for the breadcrumb title in sub-pane modes (`PickingEnum`/`EditingValue`).
    /// Clicking anywhere on `Settings › <label>` cancels back to Browse.
    /// `None` in Browse/FilterFocused. Cleared on mode transitions.
    pub settings_breadcrumb_rect: Option<Rect>,
    /// Hover flag for the breadcrumb; hovering adds an underline.
    pub breadcrumb_hovered: bool,
    /// Keys whose description is expanded (Right/l to expand, Left/h to collapse).
    /// Multiple rows can be expanded simultaneously.
    pub expanded_keys: std::collections::HashSet<&'static str>,
    /// Row under the mouse cursor for hover highlighting.
    /// Indexes `rows` in Browse, `picker_choice_rects` in PickingEnum, always `None` in EditingValue.
    pub hover_row: Option<usize>,
    /// The group sheet and child index that opened the current editor or picker.
    pub(super) group_return: Option<(SettingKey, usize)>,
    /// Last left-click on a picker radio: `(choice index, when)`.
    pub(super) picker_last_click: Option<(usize, std::time::Instant)>,
    /// Type-to-filter query for the open enum picker. Empty shows every choice.
    pub(super) picker_query: String,
    /// The level of the model tree an open model picker shows. `None` is the model list.
    pub(super) picker_path: Option<TreePath>,
    /// True after `/` in an open picker. Keys then go to `picker_query`, in a static picker too.
    pub(super) picker_search_active: bool,
    /// The model the context limit editor writes to, while that editor is open.
    pub context_limit_target: Option<ContextLimitTarget>,
}

impl SettingsModalState {
    pub fn new(
        registry: Arc<SettingsRegistry>,
        ui_snapshot: UiConfig,
        pager_snapshot: PagerLocalSnapshot,
    ) -> Self {
        let rows = build_rows(&registry);
        // Start on the first selectable (non-header) row.
        let selected = rows
            .iter()
            .position(|r| matches!(r, RowEntry::Setting { .. }))
            .unwrap_or(0);
        let filtered_cache = compute_filtered(&rows, &registry, "");
        Self {
            window: ModalWindowState::new(),
            registry,
            ui_snapshot,
            pager_snapshot,
            rows,
            selected,
            scroll_offset: 0,
            state: SettingsState {
                filter: LineEditor::default(),
                mode: SettingsMode::Browse,
            },
            filtered_cache,
            list_area: Rect::default(),
            row_rects: Vec::new(),
            value_hit_rects: Vec::new(),
            editor_adornment_rects: (Rect::default(), Rect::default()),
            picker_choice_rects: Vec::new(),
            settings_breadcrumb_rect: None,
            breadcrumb_hovered: false,
            expanded_keys: std::collections::HashSet::new(),
            hover_row: None,
            group_return: None,
            picker_last_click: None,
            picker_query: String::new(),
            picker_path: None,
            picker_search_active: false,
            context_limit_target: None,
        }
    }

    /// The currently-focused setting row, if any.
    pub fn focused_setting(&self) -> Option<(SettingKey, &SettingMeta)> {
        match self.rows.get(self.selected)? {
            RowEntry::Setting { key, meta_index } => {
                let meta = self.registry.all().get(*meta_index)?;
                Some((*key, meta))
            }
            RowEntry::Header { .. } => None,
        }
    }

    /// The sub-sheet that holds `key`, with the position of its row among the listed rows.
    fn sheet_holding(&self, key: &str) -> Option<(SettingKey, usize)> {
        self.registry.all().iter().find_map(|meta| {
            matches!(meta.kind, SettingKind::Group { .. }).then_some(())?;
            let position = group_children(self, meta.key)
                .iter()
                .position(|child| *child == key)?;
            Some((meta.key, position))
        })
    }

    /// Focus a setting by registry key. A row of a sub-sheet opens that sheet.
    /// Returns whether the key was found.
    #[cfg(test)]
    pub fn focus_key(&mut self, key: &str) -> bool {
        if let Some((group, position)) = self.sheet_holding(key) {
            let found = self.focus_key(group);
            self.transition_to_picking_group(group, position);
            return found;
        }
        if let Some(idx) = self
            .rows
            .iter()
            .position(|r| matches!(r, RowEntry::Setting { key: k, .. } if *k == key))
        {
            self.selected = idx;
            self.clamp_selected_to_visible();
            return true;
        }
        false
    }

    /// Filtered row indices in render order.
    pub fn filtered_indices(&self) -> &[usize] {
        &self.filtered_cache
    }

    /// Rebuild rows from current process gates (voice / kitty).
    /// Keeps focus on the same key when possible; exits sub-panes if the key vanished.
    pub fn rebuild_rows(&mut self) {
        let prev_key = self.focused_setting().map(|(k, _)| k);
        let subpane_key = match &self.state.mode {
            SettingsMode::PickingEnum { key, .. }
            | SettingsMode::PickingGroup { key, .. }
            | SettingsMode::EditingString { key, .. }
            | SettingsMode::EditingInt { key, .. } => Some(*key),
            SettingsMode::Browse | SettingsMode::FilterFocused => None,
        };

        self.rows = build_rows(&self.registry);
        self.invalidate_filter();

        if let Some(key) = subpane_key {
            let listed = self.sheet_holding(key).map_or(key, |(group, _)| group);
            let still_visible = self
                .rows
                .iter()
                .any(|r| matches!(r, RowEntry::Setting { key: k, .. } if *k == listed));
            if !still_visible {
                self.transition_to_browse();
            }
        }

        if let Some(key) = prev_key {
            if let Some(idx) = self
                .rows
                .iter()
                .position(|r| matches!(r, RowEntry::Setting { key: k, .. } if *k == key))
            {
                self.selected = idx;
            } else {
                self.selected = self
                    .rows
                    .iter()
                    .position(|r| matches!(r, RowEntry::Setting { .. }))
                    .unwrap_or(0);
            }
        } else {
            self.clamp_selected_to_visible();
        }
    }

    pub fn mode(&self) -> SettingsModalMode {
        match &self.state.mode {
            SettingsMode::Browse => SettingsModalMode::Browse,
            SettingsMode::FilterFocused => SettingsModalMode::FilterFocused,
            SettingsMode::PickingEnum {
                key,
                choices_idx,
                original_value,
                supports_preview,
            } => SettingsModalMode::PickingEnum {
                key,
                choices_idx: *choices_idx,
                original_value: original_value.clone(),
                supports_preview: *supports_preview,
            },
            SettingsMode::PickingGroup { key, child_idx } => SettingsModalMode::PickingGroup {
                key,
                child_idx: *child_idx,
            },
            SettingsMode::EditingString { key, .. } | SettingsMode::EditingInt { key, .. } => {
                SettingsModalMode::EditingValue { key }
            }
        }
    }

    pub fn query(&self) -> &str {
        self.state.filter.text()
    }

    pub fn query_cursor(&self) -> usize {
        self.state.filter.cursor_byte()
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.state.filter.set_text(query);
        self.invalidate_filter();
        self.clamp_selected_to_visible();
    }

    pub fn editing_buffer(&self) -> Option<&str> {
        match &self.state.mode {
            SettingsMode::EditingString { editor, .. } => Some(editor.text()),
            SettingsMode::EditingInt { buffer, .. } => Some(buffer),
            _ => None,
        }
    }

    pub fn editing_cursor_byte(&self) -> Option<usize> {
        match &self.state.mode {
            SettingsMode::EditingString { editor, .. } => Some(editor.cursor_byte()),
            _ => None,
        }
    }

    pub fn editing_validation_error(&self) -> Option<&str> {
        match &self.state.mode {
            SettingsMode::EditingString {
                validation_error, ..
            } => validation_error.as_deref(),
            _ => None,
        }
    }

    /// Recompute `filtered_cache` from the current `query`.
    pub(super) fn invalidate_filter(&mut self) {
        self.filtered_cache =
            compute_filtered(&self.rows, &self.registry, self.state.filter.text());
    }

    /// Snap `selected` to the first visible setting if filtered out.
    pub(super) fn clamp_selected_to_visible(&mut self) {
        if self.filtered_cache.is_empty() {
            return;
        }
        if self.filtered_cache.contains(&self.selected) {
            return;
        }
        // Snap to first selectable row in the visible filter.
        for &row_idx in &self.filtered_cache {
            if self
                .rows
                .get(row_idx)
                .is_some_and(|r| matches!(r, RowEntry::Setting { .. }))
            {
                self.selected = row_idx;
                return;
            }
        }
    }

    /// Read the current value for a setting key.
    pub fn value_for(&self, key: SettingKey) -> Option<SettingValue> {
        current_value_for(key, &self.ui_snapshot, &self.pager_snapshot)
    }

    /// Move `selected` forward, skipping headers and filtered-out rows.
    pub(super) fn advance_next(&mut self) -> bool {
        let cur_pos = self.filtered_cache.iter().position(|&i| i == self.selected);
        let mut next = match cur_pos {
            Some(p) => p + 1,
            // Defensive: resume from top if `selected` is hidden.
            None => 0,
        };
        while next < self.filtered_cache.len() {
            let Some(&row_idx) = self.filtered_cache.get(next) else {
                break;
            };
            if self
                .rows
                .get(row_idx)
                .is_some_and(|r| matches!(r, RowEntry::Setting { .. }))
            {
                self.selected = row_idx;
                return true;
            }
            next += 1;
        }
        false
    }

    /// Move `selected` backward, skipping headers and filtered-out rows.
    pub(super) fn advance_prev(&mut self) -> bool {
        if self.filtered_cache.is_empty() {
            return false;
        }
        let cur_pos = self.filtered_cache.iter().position(|&i| i == self.selected);
        let mut prev = match cur_pos {
            Some(p) if p > 0 => p - 1,
            Some(_) => return false,
            // Defensive: resume from bottom if `selected` is hidden.
            None => self.filtered_cache.len() - 1,
        };
        loop {
            let Some(&row_idx) = self.filtered_cache.get(prev) else {
                break;
            };
            if self
                .rows
                .get(row_idx)
                .is_some_and(|r| matches!(r, RowEntry::Setting { .. }))
            {
                self.selected = row_idx;
                return true;
            }
            if prev == 0 {
                break;
            }
            prev -= 1;
        }
        false
    }

    /// Set selection to `idx` if it's a selectable row.
    pub fn select_at(&mut self, idx: usize) -> bool {
        if idx >= self.rows.len() {
            return false;
        }
        if !self
            .rows
            .get(idx)
            .is_some_and(|r| matches!(r, RowEntry::Setting { .. }))
        {
            return false;
        }
        if self.selected == idx {
            return false;
        }
        self.selected = idx;
        true
    }

    /// Reset hit-test geometry so mouse handlers degrade gracefully when render is aborted.
    /// Does not clear `hover_row`; that's cleared on mode transitions instead to avoid per-frame flicker.
    pub(crate) fn reset_hit_rects(&mut self) {
        self.list_area = Rect::default();
        self.row_rects.clear();
        self.value_hit_rects.clear();
        self.editor_adornment_rects = (Rect::default(), Rect::default());
        self.picker_choice_rects.clear();
        self.settings_breadcrumb_rect = None;
        self.breadcrumb_hovered = false;
    }

    /// Transition to Browse, clearing sub-pane hover/breadcrumb state to
    /// prevent stale hit-rects across mode changes. A child editor or picker
    /// opened from a group sheet returns to that sheet instead.
    pub(crate) fn transition_to_browse(&mut self) {
        self.state.mode = match self.group_return.take() {
            Some((key, child_idx)) => SettingsMode::PickingGroup { key, child_idx },
            None => SettingsMode::Browse,
        };
        self.hover_row = None;
        self.settings_breadcrumb_rect = None;
        self.breadcrumb_hovered = false;
        self.picker_last_click = None;
        self.picker_query.clear();
        self.picker_path = None;
        self.picker_search_active = false;
        self.context_limit_target = None;
    }

    /// Open the editor or picker of a non-Bool group child. Returns `false`
    /// when the child has neither, and the sheet stays open.
    pub(super) fn open_group_child(
        &mut self,
        group_key: SettingKey,
        child_idx: usize,
        child_key: SettingKey,
    ) -> bool {
        let opened = self.try_enter_editing_value_for(child_key)
            || self.try_enter_picking_enum_for(child_key);
        if opened {
            self.group_return = Some((group_key, child_idx));
            self.hover_row = None;
        }
        opened
    }

    pub fn focus_filter(&mut self) {
        self.state.mode = SettingsMode::FilterFocused;
    }

    pub(super) fn transition_to_picking_enum(
        &mut self,
        key: SettingKey,
        choices_idx: usize,
        original_value: SettingValue,
        supports_preview: bool,
    ) {
        self.state.mode = SettingsMode::PickingEnum {
            key,
            choices_idx,
            original_value,
            supports_preview,
        };
    }

    pub(super) fn transition_to_picking_group(&mut self, key: SettingKey, child_idx: usize) {
        self.state.mode = SettingsMode::PickingGroup { key, child_idx };
    }

    pub(super) fn transition_to_editing_string(
        &mut self,
        key: SettingKey,
        editor: LineEditor,
        validator: StringValidator,
        validation_error: Option<String>,
    ) {
        self.state.mode = SettingsMode::EditingString {
            key,
            editor,
            validator,
            validation_error,
        };
    }

    pub(super) fn transition_to_editing_int(
        &mut self,
        key: SettingKey,
        buffer: String,
        min: i64,
        max: i64,
    ) {
        self.state.mode = SettingsMode::EditingInt {
            key,
            buffer,
            min,
            max,
        };
    }

    /// Transition to `PickingEnum` if the focused row is Enum/DynamicEnum.
    /// Returns `false` if the focused row is another kind.
    pub fn try_enter_picking_enum(&mut self) -> bool {
        let Some((key, _)) = self.focused_setting() else {
            return false;
        };
        self.try_enter_picking_enum_for(key)
    }

    /// Transition to `PickingEnum` for a specific setting key (used both by
    /// the focused-row path and by the group sub-sheet when its focused child
    /// is an Enum). Returns `false` if the key isn't a registered
    /// Enum/DynamicEnum.
    pub(super) fn try_enter_picking_enum_for(&mut self, key: SettingKey) -> bool {
        self.picker_query.clear();
        self.picker_path = None;
        self.picker_search_active = false;
        if matches!(
            self.registry.find(key).map(|m| &m.kind),
            Some(SettingKind::ModelContextLimits)
        ) {
            self.enter_context_limit_chooser(key);
            return true;
        }
        let (first_canonical, current_value, supports_preview, resolved_choices) = {
            let Some(meta) = self.registry.find(key) else {
                return false;
            };
            // Handles both static `Enum` and `DynamicEnum` catalogs.
            let (supports_preview, resolved): (bool, Vec<OwnedEnumChoice>) = match &meta.kind {
                SettingKind::Enum {
                    choices,
                    supports_preview,
                    ..
                } => (
                    *supports_preview,
                    effective_enum_choices(key, choices, &self.pager_snapshot)
                        .into_iter()
                        .map(|c| OwnedEnumChoice {
                            canonical: c.canonical.to_string(),
                            display: c.display.to_string(),
                            description: c.description.to_string(),
                            search_extra: String::new(),
                            model_id: None,
                            opens: None,
                        })
                        .collect(),
                ),
                SettingKind::DynamicEnum {
                    source,
                    supports_preview,
                    ..
                } => (
                    *supports_preview,
                    dynamic_enum_choices(*source, &self.pager_snapshot),
                ),
                _ => return false,
            };
            // Soft-fail if a static catalog exceeds the product cap
            // DynamicEnum (e.g. models) is exempt: those lists are runtime-sized and always scroll.
            // The chooser itself scrolls static lists too; this assert is a design guard, not a render requirement
            debug_assert!(
                resolved.len() <= MAX_PICKER_CHOICES
                    || matches!(meta.kind, SettingKind::DynamicEnum { .. }),
                "Static Enum setting `{}` has {} choices, exceeds MAX_PICKER_CHOICES ({}). \
                 Raise the cap deliberately if a larger curated catalog is required.",
                key,
                resolved.len(),
                MAX_PICKER_CHOICES,
            );
            let first = resolved
                .first()
                .map(|c| c.canonical.clone())
                .unwrap_or_default();
            let cur = self.value_for(key);
            (first, cur, supports_preview, resolved)
        };

        // Resolve choices_idx from current value
        // For DynamicEnum, a current value that no longer exists in the catalog falls back to index 1 (the first real entry past the sentinel)
        // This avoids accidentally wiping the user's preference
        let is_dynamic_enum = matches!(
            self.registry.find(key).map(|m| &m.kind),
            Some(SettingKind::DynamicEnum { .. })
        );
        let unknown_dynamic_fallback_idx = if is_dynamic_enum && resolved_choices.len() > 1 {
            1
        } else {
            0
        };
        let choices_idx = match &current_value {
            Some(SettingValue::Enum(cur)) => resolved_choices
                .iter()
                .position(|c| c.canonical == *cur)
                .unwrap_or(0),
            Some(SettingValue::String(cur)) if !cur.is_empty() => resolved_choices
                .iter()
                .position(|c| self.choice_holds(c, cur))
                .unwrap_or(unknown_dynamic_fallback_idx),
            Some(SettingValue::String(_)) => 0,
            _ => 0,
        };
        if is_dynamic_enum
            && choices_idx == unknown_dynamic_fallback_idx
            && unknown_dynamic_fallback_idx != 0
        {
            // Telemetry: log when a DynamicEnum value is stale.
            tracing::warn!(
                target: "settings",
                key = key,
                ?current_value,
                "DynamicEnum picker entered with a current value that no longer resolves \
                 in the live catalog — focusing first real choice instead of the \
                 (no override) sentinel to defend against accidental destructive Enter",
            );
        }
        let original_value = current_value.unwrap_or_else(|| {
            // Fallback to first choice, using the right value carrier.
            match self.registry.find(key).map(|m| &m.kind) {
                Some(SettingKind::DynamicEnum { .. }) => SettingValue::String(first_canonical),
                Some(SettingKind::Enum { choices, .. }) => {
                    let first_static = choices.first().map(|c| c.canonical).unwrap_or("");
                    SettingValue::Enum(first_static)
                }
                _ => SettingValue::Enum(""),
            }
        });
        self.transition_to_picking_enum(key, choices_idx, original_value, supports_preview);
        self.hover_row = None;
        true
    }

    /// Whether `choice` is `value`, or opens a level that `value` sits below.
    pub(super) fn choice_holds(&self, choice: &OwnedEnumChoice, value: &str) -> bool {
        match &choice.opens {
            Some(path) => self.pager_snapshot.tree().is_below(path, value),
            None => choice.canonical == value,
        }
    }

    /// Open the model chooser of the context limit row on the current model.
    pub(super) fn enter_context_limit_chooser(&mut self, key: SettingKey) {
        let choices = context_limits::choices(&self.pager_snapshot, None, "");
        let current_id = self
            .pager_snapshot
            .current_model_id
            .clone()
            .or_else(|| {
                self.pager_snapshot
                    .current_model_name
                    .as_deref()
                    .and_then(|name| self.pager_snapshot.resolve_model_name(name))
                    .map(|id| id.0.to_string())
            })
            .unwrap_or_default();
        let choices_idx = choices
            .iter()
            .position(|c| self.choice_holds(c, &current_id))
            .unwrap_or(0);
        self.context_limit_target = None;
        self.transition_to_picking_enum(key, choices_idx, SettingValue::String(current_id), false);
        self.hover_row = None;
    }

    /// Open the limit editor for `model_id`, chosen in the context limit chooser.
    pub(super) fn enter_context_limit_editor(&mut self, key: SettingKey, model_id: String) {
        let label = context_limits::row_label(&self.pager_snapshot, &model_id);
        let limit = self.pager_snapshot.context_limits.get(&model_id).copied();
        let target = ContextLimitTarget {
            window: self.pager_snapshot.model_windows.get(&model_id).copied(),
            limit,
            label,
            model_id,
        };
        let mut editor = LineEditor::default();
        editor.set_text_replace_on_type(context_limits::editor_text(limit));
        self.picker_query.clear();
        self.picker_path = None;
        self.picker_search_active = false;
        self.context_limit_target = Some(target);
        self.transition_to_editing_string(key, editor, StringValidator::TokenAmount, None);
        self.hover_row = None;
    }

    /// Transition to `PickingGroup` if the focused row is a `Group`.
    /// Returns `false` for any other kind so the caller can fall through to the enum/editor entry points.
    pub fn try_enter_picking_group(&mut self) -> bool {
        let Some((key, meta)) = self.focused_setting() else {
            return false;
        };
        if !matches!(meta.kind, SettingKind::Group { .. }) {
            return false;
        }
        self.transition_to_picking_group(key, 0);
        self.hover_row = None;
        true
    }

    /// Transition to `EditingValue` if the focused row is String or Int.
    pub fn try_enter_editing_value(&mut self) -> bool {
        let Some((key, _)) = self.focused_setting() else {
            return false;
        };
        self.try_enter_editing_value_for(key)
    }

    /// Transition to `EditingValue` for a specific setting key (used both by
    /// the focused-row path and by the group sub-sheet when its focused child
    /// is a String or Int). Returns `false` for any other kind.
    pub(super) fn try_enter_editing_value_for(&mut self, key: SettingKey) -> bool {
        let Some(meta) = self.registry.find(key) else {
            return false;
        };
        let kind = meta.kind.clone();
        let value = self.value_for(key);
        match kind {
            SettingKind::String {
                default, validator, ..
            } => {
                let text = match value {
                    Some(SettingValue::String(text)) => text,
                    _ => default.to_string(),
                };
                let mut editor = LineEditor::default();
                editor.set_text(text);
                let validation_error = validate_string(
                    validator,
                    editor.text(),
                    &self.pager_snapshot.available_models,
                );
                self.transition_to_editing_string(key, editor, validator, validation_error);
            }
            SettingKind::Int {
                default, min, max, ..
            } => {
                let buffer = match value {
                    Some(SettingValue::Int(value)) => value.to_string(),
                    _ => default.to_string(),
                };
                self.transition_to_editing_int(key, buffer, min, max);
            }
            _ => return false,
        }
        self.hover_row = None;
        true
    }

    /// Build the Action that toggles the focused Bool row.
    /// Returns `None` with an error log on registry skew (caught by CI tests).
    pub fn toggle_focused_bool(&self) -> Option<Action> {
        let (key, meta) = self.focused_setting()?;
        if !matches!(meta.kind, SettingKind::Bool { .. }) {
            return None;
        }
        let cur = match self.value_for(key) {
            Some(SettingValue::Bool(b)) => b,
            Some(other) => {
                tracing::error!(
                    target: "settings",
                    ?key,
                    ?other,
                    "Bool-kind setting resolved to non-Bool value — registry skew",
                );
                return None;
            }
            None => {
                tracing::error!(
                    target: "settings",
                    ?key,
                    "Bool-kind setting has no current_value_for arm — registry skew",
                );
                return None;
            }
        };
        let action = action_for_bool(key, !cur);
        if action.is_none() {
            tracing::error!(
                target: "settings",
                ?key,
                "Bool-kind setting has no action_for_bool arm — registry skew",
            );
        }
        action
    }
}

/// Compute filtered row indices for a query.
/// Headers are emitted only when at least one setting in their section matches.
/// Returns all indices when `query` is empty.
pub(super) fn compute_filtered(
    rows: &[RowEntry],
    registry: &SettingsRegistry,
    query: &str,
) -> Vec<usize> {
    if query.is_empty() {
        return (0..rows.len()).collect();
    }
    let mut matched_keys: Vec<SettingKey> = registry.search(query).iter().map(|m| m.key).collect();
    // A child row lives only inside its group's sheet, so a match on a listed child shows the group.
    let gates = RowGates::current();
    for meta in registry.all() {
        if let SettingKind::Group { children } = &meta.kind
            && visible_children(children, gates)
                .iter()
                .any(|c| matched_keys.contains(c))
            && !matched_keys.contains(&meta.key)
        {
            matched_keys.push(meta.key);
        }
    }
    let mut result = Vec::new();
    let mut pending_header: Option<usize> = None;
    for (i, row) in rows.iter().enumerate() {
        match row {
            RowEntry::Header { .. } => {
                // Emit header only when section has a match.
                pending_header = Some(i);
            }
            RowEntry::Setting { key, .. } => {
                if matched_keys.contains(key) {
                    if let Some(h) = pending_header.take() {
                        result.push(h);
                    }
                    result.push(i);
                }
            }
        }
    }
    result
}

/// The process and host gates that can hide a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RowGates {
    pub kitty_releases: bool,
    pub voice_mode: bool,
    /// The display refresh probe read a rate.
    pub display_refresh_probe: bool,
    /// The env cadence knobs leave at least one paint clock to auto-cadence.
    pub auto_cadence_clock_free: bool,
    /// The clipboard image probe works: on Linux, the clipboard watch found its protocol or extension.
    pub clipboard_image_probe: bool,
}

impl RowGates {
    pub(super) fn current() -> Self {
        Self {
            kitty_releases: crate::app::kitty_releases_reported(),
            voice_mode: crate::app::voice_mode_enabled(),
            display_refresh_probe: crate::host::display_refresh_probe_supported(),
            auto_cadence_clock_free: crate::app::display_refresh_startup::auto_cadence_has_a_clock(
            ),
            clipboard_image_probe: crate::clipboard::clipboard_image_probe_supported(),
        }
    }
}

pub(super) fn setting_row_visible(meta: &SettingMeta, gates: RowGates) -> bool {
    key_visible(meta.key, gates)
}

/// Row visibility: voice rows need the voice gate; capture needs key releases.
/// A row that acts through a host probe needs that probe.
/// The cadence row also needs a paint clock that env does not pin.
/// Pure for unit tests.
fn key_visible(key: &str, gates: RowGates) -> bool {
    if !gates.voice_mode
        && (matches!(
            key,
            "voice_keybind_enabled" | "voice_capture_mode" | "voice_stt_language" | "voice_details"
        ) || key.starts_with("voice."))
    {
        return false;
    }
    if key == "voice_capture_mode" && !gates.kitty_releases {
        return false;
    }
    if key == "display_refresh_auto_cadence"
        && !(gates.display_refresh_probe && gates.auto_cadence_clock_free)
    {
        return false;
    }
    if key == "contextual_hints.image_input" && !gates.clipboard_image_probe {
        return false;
    }
    true
}

fn build_rows(registry: &SettingsRegistry) -> Vec<RowEntry> {
    let gates = RowGates::current();
    // Keys that belong to a group sub-sheet are rendered only inside that sheet, never as their own top-level rows
    let group_children: std::collections::HashSet<SettingKey> = registry
        .all()
        .iter()
        .filter_map(|m| match &m.kind {
            SettingKind::Group { children } => Some(*children),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let mut rows = Vec::new();
    for cat in SettingCategory::ALL {
        let mut emitted_header = false;
        for (meta_index, meta) in registry.all().iter().enumerate() {
            if meta.category != *cat {
                continue;
            }
            if !setting_row_visible(meta, gates) {
                continue;
            }
            if group_children.contains(meta.key) {
                continue;
            }
            if !emitted_header {
                rows.push(RowEntry::Header { category: *cat });
                emitted_header = true;
            }
            rows.push(RowEntry::Setting {
                key: meta.key,
                meta_index,
            });
        }
    }
    rows
}

/// Construct the typed `Action::Set*` for a Bool setting.
pub(super) fn action_for_bool(key: SettingKey, new: bool) -> Option<Action> {
    match key {
        "compact_mode" => Some(Action::SetCompactMode(new)),
        "show_timestamps" => Some(Action::SetTimestamps(new)),
        "show_timeline" => Some(Action::SetTimeline(new)),
        "contextual_hints.undo" => Some(Action::SetContextualHintUndo(new)),
        "contextual_hints.plan_mode" => Some(Action::SetContextualHintPlanMode(new)),
        "contextual_hints.image_input" => Some(Action::SetContextualHintImageInput(new)),
        "contextual_hints.send_now" => Some(Action::SetContextualHintSendNow(new)),
        "contextual_hints.small_screen" => Some(Action::SetContextualHintSmallScreen(new)),
        "contextual_hints.word_select" => Some(Action::SetContextualHintWordSelect(new)),
        "contextual_hints.export_copy" => Some(Action::SetContextualHintExportCopy(new)),
        "contextual_hints.ssh_wrap" => Some(Action::SetContextualHintSshWrap(new)),
        "multiline_mode" => Some(Action::SetMultilineMode(new)),
        "voice_keybind_enabled" => Some(Action::SetVoiceKeybindEnabled(new)),
        "remember_tool_approvals" => Some(Action::SetRememberToolApprovals(new)),
        "toolset.ask_user_question.timeout_enabled" => {
            Some(Action::SetAskUserQuestionTimeoutEnabled(new))
        }
        "subagent_model_inheritance" => Some(Action::SetSubagentModelInheritance(new)),
        "two_pass_compaction" => Some(Action::SetTwoPassCompaction(new)),
        "compact_on_model_switch" => Some(Action::SetCompactOnModelSwitch(new)),
        "session_recap" => Some(Action::SetSessionRecap(new)),
        "show_thinking_blocks" => Some(Action::SetShowThinkingBlocks(new)),
        "thinking_summaries" => Some(Action::SetThinkingSummaries(new)),
        "group_tool_verbs" => Some(Action::SetGroupToolVerbs(new)),
        "collapsed_edit_blocks" => Some(Action::SetCollapsedEditBlocks(new)),
        "prompt_suggestions" => Some(Action::SetPromptSuggestions(new)),
        "respect_manual_folds" => Some(Action::SetRespectManualFolds(new)),
        "page_flip_on_send" => Some(Action::SetPageFlipOnSend(new)),
        "dashboard_preview" => Some(Action::SetDashboardPreview(new)),
        "confirm_before_rewind" => Some(Action::SetConfirmBeforeRewind(new)),
        "stop_gate_unfinished_todos" => Some(Action::SetStopGateUnfinishedTodos(new)),
        "stop_gate_ci_failing" => Some(Action::SetStopGateCiFailing(new)),
        "required_answer" => Some(Action::SetRequiredAnswer(new)),
        "todo_structure" => Some(Action::SetTodoStructure(new)),
        "peer_messaging" => Some(Action::SetPeerMessaging(new)),
        "split_and_tee_commands" => Some(Action::SetSplitAndTeeCommands(new)),
        "combine_queued_prompts" => Some(Action::SetCombineQueuedPrompts(new)),

        "invert_scroll" => Some(Action::SetInvertScroll(new)),
        "show_tips" => Some(Action::SetShowTips(new)),
        "display_refresh_auto_cadence" => Some(Action::SetDisplayRefreshAutoCadence(new)),
        _ => {
            let def = crate::settings::config_rows::row_def(key)?;
            if !matches!(
                def.kind,
                crate::settings::config_rows::RowKindDef::Bool { .. }
            ) {
                return None;
            }
            Some(Action::SetConfigValue {
                key,
                value: SettingValue::Bool(new),
            })
        }
    }
}

/// Construct `Action::Preview*` for an Enum setting, used by the picker's Up/Down (live preview) and Esc (revert).
/// Preview actions never persist; they only mutate the live visual.
pub(super) fn action_for_enum(key: SettingKey, choice: &'static str) -> Option<Action> {
    match key {
        "theme" => Some(Action::PreviewTheme(choice.to_string())),
        "auto_dark_theme" => Some(Action::PreviewAutoDarkTheme(choice.to_string())),
        "auto_light_theme" => Some(Action::PreviewAutoLightTheme(choice.to_string())),
        // No preview for settings with irreversible side effects.
        "permission_mode" => None,
        "render_mermaid" => None,
        "model_input_display" => None,
        "keep_text_selection" => None,
        "copy_format" => None,
        "scroll_mode" => None,
        _ => None,
    }
}

/// Construct `Action::Set*` commit variant for an Enum setting.
/// Commit actions persist to disk and fire a toast.
pub(super) fn action_for_enum_commit(key: SettingKey, choice: &'static str) -> Option<Action> {
    match key {
        "theme" => Some(Action::SetTheme(choice.to_string())),
        "auto_dark_theme" => Some(Action::SetAutoDarkTheme(choice.to_string())),
        "auto_light_theme" => Some(Action::SetAutoLightTheme(choice.to_string())),
        "request_priority" | "background_request_priority" => Some(Action::SetRequestPriority(
            xai_grok_sampling_types::RequestLane::from_setting_key(key)?,
            xai_grok_sampling_types::RequestPriority::from_canonical(choice)?,
        )),
        // Canonical strings from settings/defs.rs are the source of truth.
        "permission_mode" => match choice {
            "always-approve" => Some(Action::SetDefaultPermissionMode(
                crate::app::actions::PermissionModeKind::AlwaysApprove,
            )),
            // Auto's feature gate is enforced in `set_default_permission_mode` (via `app.auto_mode_gate`, the same source the Shift+Tab cycle uses)
            // The modal and the cycle thus never disagree; committing Auto when the gate is off degrades to Ask there
            "auto" => Some(Action::SetDefaultPermissionMode(
                crate::app::actions::PermissionModeKind::Auto,
            )),
            "ask" => Some(Action::SetDefaultPermissionMode(
                crate::app::actions::PermissionModeKind::Ask,
            )),
            "default" => Some(Action::SetDefaultPermissionMode(
                crate::app::actions::PermissionModeKind::Default,
            )),
            _ => None,
        },
        "hunk_tracker_mode" => Some(Action::SetHunkTrackerMode(choice.to_string())),
        "keep_awake" => {
            crate::notifications::KeepAwake::from_canonical(choice).map(Action::SetKeepAwake)
        }
        "voice_capture_mode" => Some(Action::SetVoiceCaptureMode(choice.to_string())),
        "voice_stt_language" => Some(Action::SetVoiceSttLanguage(choice.to_string())),
        "render_mermaid" => {
            crate::appearance::RenderMermaid::from_canonical(choice).map(Action::SetRenderMermaid)
        }
        "model_input_display" => crate::appearance::ModelInputDisplay::from_canonical(choice)
            .map(Action::SetModelInputDisplay),
        "keep_text_selection" => crate::appearance::TextSelection::from_canonical(choice)
            .map(Action::SetKeepTextSelection),
        "copy_format" => {
            crate::appearance::CopyFormat::from_canonical(choice).map(Action::SetCopyFormat)
        }
        // Junk canonicals fold to None, so Enter no-ops instead of mis-mapping
        "scroll_mode" => {
            crate::appearance::ScrollMode::from_canonical(choice).map(Action::SetScrollMode)
        }
        "follow_up_behavior" => crate::appearance::FollowUpBehavior::from_canonical(choice)
            .map(Action::SetFollowUpBehavior),
        "default_selected_permission" => {
            Some(Action::SetDefaultSelectedPermission(choice.to_string()))
        }
        _ => {
            let def = crate::settings::config_rows::row_def(key)?;
            if !matches!(
                def.kind,
                crate::settings::config_rows::RowKindDef::Enum { .. }
                    | crate::settings::config_rows::RowKindDef::NullableBool { .. }
            ) {
                return None;
            }
            Some(Action::SetConfigValue {
                key,
                value: SettingValue::Enum(choice),
            })
        }
    }
}

/// Construct `Action::Set*` commit variant for a String setting.
/// Resolves model names via the snapshot before producing the action.
/// Empty buffer maps to `Action::Clear*` for model settings.
pub(super) fn action_for_string(
    key: SettingKey,
    value: String,
    snapshot: &PagerLocalSnapshot,
) -> Option<Action> {
    match key {
        // The picker's canonical is `<provider id>/<slug>`. Empty is the automatic choice.
        "memory.embedding.model" => Some(Action::SetMemorySetting {
            key,
            value: crate::settings::SettingValue::String(value),
        }),
        "default_model" => {
            if value.is_empty() {
                Some(Action::ClearDefaultModel)
            } else {
                snapshot
                    .resolve_model_name(&value)
                    .map(Action::SetDefaultModel)
            }
        }
        // Harness model slots. One action carries the slot id, so a new
        // slot needs no arm here. An empty buffer clears the slot rather
        // than taking a separate Clear action.
        key if xai_grok_models::slot_for_setting_key(key).is_some() => {
            let slot = xai_grok_models::slot_for_setting_key(key)?;
            if value.is_empty() {
                Some(Action::SetHarnessModel(slot.id, String::new()))
            } else {
                snapshot
                    .resolve_model_name(&value)
                    .map(|id| Action::SetHarnessModel(slot.id, id.0.to_string()))
            }
        }
        key if crate::settings::model_groups::group_for_setting_key(key).is_some() => {
            let group = crate::settings::model_groups::group_for_setting_key(key)?;
            if value.is_empty() {
                Some(Action::SetModelGroupModel(group.id, String::new()))
            } else {
                snapshot
                    .resolve_model_name(&value)
                    .map(|id| Action::SetModelGroupModel(group.id, id.0.to_string()))
            }
        }
        key if crate::settings::subagent_models::type_for_setting_key(key).is_some() => {
            let agent_type = crate::settings::subagent_models::type_for_setting_key(key)?;
            let row = crate::settings::subagent_models::row_for_name(agent_type)?;
            if value.is_empty() {
                Some(Action::SetSubagentModel(row.name, String::new()))
            } else {
                snapshot
                    .resolve_model_name(&value)
                    .map(|id| Action::SetSubagentModel(row.name, id.0.to_string()))
            }
        }
        _ => {
            let def = crate::settings::config_rows::row_def(key)?;
            if !matches!(
                def.kind,
                crate::settings::config_rows::RowKindDef::Text { .. }
                    | crate::settings::config_rows::RowKindDef::Number { .. }
                    | crate::settings::config_rows::RowKindDef::OptionalInt { .. }
            ) {
                return None;
            }
            let _ = snapshot;
            Some(Action::SetConfigValue {
                key,
                value: SettingValue::String(value),
            })
        }
    }
}

/// Construct `Action::Set*` commit variant for an Int setting.
pub(super) fn action_for_int(key: SettingKey, value: i64) -> Option<Action> {
    match key {
        "max_thoughts_width" => Some(Action::SetMaxThoughtsWidth(value)),
        "scroll_speed" => Some(Action::SetScrollSpeed(value)),
        "scroll_lines" => Some(Action::SetScrollLines(value)),
        "min_output_tokens_per_sec" => Some(Action::SetMinOutputTokensPerSec(value)),
        "output_rate_sustained_secs" => Some(Action::SetOutputRateSustainedSecs(value)),
        "output_rate_window_secs" => Some(Action::SetOutputRateWindowSecs(value)),
        "output_rate_max_retries" => Some(Action::SetOutputRateMaxRetries(value)),
        "ttft_timeout_secs" => Some(Action::SetTtftTimeoutSecs(value)),
        "thinking_summary_history_window_secs" => {
            Some(Action::SetThinkingSummaryHistoryWindowSecs(value))
        }
        "thinking_summary_history_min_count" => {
            Some(Action::SetThinkingSummaryHistoryMinCount(value))
        }
        _ => {
            let def = crate::settings::config_rows::row_def(key)?;
            if !matches!(
                def.kind,
                crate::settings::config_rows::RowKindDef::Int { .. }
            ) {
                return None;
            }
            Some(Action::SetConfigValue {
                key,
                value: SettingValue::Int(value),
            })
        }
    }
}

/// Validate a String buffer against the registered `StringValidator`.
/// Returns `Some(error_message)` on failure, `None` on success.
pub(super) fn validate_string(
    validator: StringValidator,
    buffer: &str,
    available_models: &[(String, agent_client_protocol::ModelId)],
) -> Option<String> {
    match validator {
        StringValidator::Any => None,
        StringValidator::Number => {
            if buffer.trim().is_empty() {
                return None;
            }
            match buffer.trim().parse::<f64>() {
                Ok(value) if value.is_finite() => None,
                _ => Some("Enter a number".to_string()),
            }
        }
        StringValidator::TokenAmount => context_limits::parse_token_amount(buffer).err(),
        StringValidator::NonEmptyToken => {
            if buffer.is_empty() {
                Some("Value cannot be empty".to_string())
            } else if buffer.chars().any(|c| c.is_whitespace()) {
                Some("Value cannot contain whitespace".to_string())
            } else {
                None
            }
        }
        StringValidator::KnownModel => {
            // Empty is the "clear default" sentinel
            if buffer.is_empty() {
                return None;
            }
            // Reject if the model catalog hasn't loaded yet.
            if available_models.is_empty() {
                return Some("Model catalog still loading, try again".to_string());
            }
            let matched = available_models
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(buffer));
            if matched {
                None
            } else {
                Some(format!("Unknown model: \"{buffer}\""))
            }
        }
        StringValidator::HttpUrlOrEmpty => {
            if buffer.is_empty() {
                return None;
            }
            match url::Url::parse(buffer) {
                Ok(url)
                    if matches!(url.scheme(), "http" | "https")
                        && url.query().is_none()
                        && url.fragment().is_none() =>
                {
                    None
                }
                _ => Some(
                    "Use an absolute http:// or https:// URL without a query or fragment"
                        .to_owned(),
                ),
            }
        }
    }
}

/// Soft product cap on static Enum choices (settings unit tests enforce it). This limit exists so
/// catalogs stay intentionally curated rather than unbounded. Sized to fit the full Grok STT
/// language list (25 codes + client-only `auto` = 26) with headroom.
pub(crate) const MAX_PICKER_CHOICES: usize = 32;

/// The children of a group setting that this host lists. Empty if `key` is not a group.
pub(super) fn group_children(state: &SettingsModalState, key: SettingKey) -> Vec<SettingKey> {
    match state.registry.find(key).map(|m| &m.kind) {
        Some(SettingKind::Group { children }) => visible_children(children, RowGates::current()),
        _ => Vec::new(),
    }
}

/// The children that `gates` leave in a group sub-sheet, in registry order.
pub(super) fn visible_children(children: &[SettingKey], gates: RowGates) -> Vec<SettingKey> {
    children
        .iter()
        .copied()
        .filter(|child| key_visible(child, gates))
        .collect()
}

/// The runtime gates that can hide an Enum choice, gathered once per picker query.
#[derive(Clone, Copy)]
pub(super) struct EnumChoiceGates {
    pub auto_mode: bool,
    pub kitty_releases: bool,
    pub terminal_theme: bool,
}

/// Whether `(key, canonical)` is gated off and must not be offered as a choice.
/// The gated pairs: `permission_mode`'s "auto" when the auto gate is off, `voice_capture_mode`'s "hold" without key-release reporting, and the theme keys' "terminal" while its rollout gate is off.
/// Pure (gates passed as a value) so it's unit-testable without touching process globals.
pub(super) fn enum_choice_gated_off(
    key: SettingKey,
    canonical: &str,
    gates: EnumChoiceGates,
) -> bool {
    (key == "permission_mode" && canonical == "auto" && !gates.auto_mode)
        || (key == "voice_capture_mode" && canonical == "hold" && !gates.kitty_releases)
        || ((key == "theme" || key == "auto_dark_theme" || key == "auto_light_theme")
            && canonical == "terminal"
            && !gates.terminal_theme)
}

/// Whether the choices of this picker are levels of the model tree. Such a
/// picker ranks its own search.
pub(super) fn picker_is_model_tree(state: &SettingsModalState, key: SettingKey) -> bool {
    matches!(
        state.registry.find(key).map(|meta| &meta.kind),
        Some(
            SettingKind::DynamicEnum {
                source: DynamicEnumSource::ActiveModelCatalog,
                ..
            } | SettingKind::ModelContextLimits
        )
    )
}

/// Every choice an open picker offers. A model picker applies its query here,
/// and every other picker offers its choices before the query. Static Enums pass through their runtime gates; catalog-backed
/// rows are rebuilt from the live model list.
pub(super) fn picker_choices(state: &SettingsModalState, key: SettingKey) -> Vec<OwnedEnumChoice> {
    let Some(meta) = state.registry.find(key) else {
        return Vec::new();
    };
    match &meta.kind {
        SettingKind::Enum { choices, .. } => {
            effective_enum_choices(key, choices, &state.pager_snapshot)
                .into_iter()
                .map(|choice| OwnedEnumChoice {
                    canonical: choice.canonical.to_string(),
                    display: choice.display.to_string(),
                    description: match state
                        .pager_snapshot
                        .model_tiers
                        .as_ref()
                        .filter(|_| {
                            xai_grok_sampling_types::RequestLane::from_setting_key(key).is_some()
                        })
                        .and_then(|tiers| tiers.missing_note(choice.canonical))
                    {
                        Some(note) => format!("{note} {}", choice.description),
                        None => choice.description.to_string(),
                    },
                    search_extra: String::new(),
                    model_id: None,
                    opens: None,
                })
                .collect()
        }
        SettingKind::DynamicEnum {
            source: DynamicEnumSource::ActiveModelCatalog,
            ..
        } => model_choices(
            &state.pager_snapshot,
            state.picker_path.as_ref(),
            &state.picker_query,
        ),
        SettingKind::DynamicEnum { source, .. } => {
            dynamic_enum_choices(*source, &state.pager_snapshot)
        }
        SettingKind::ModelContextLimits => context_limits::choices(
            &state.pager_snapshot,
            state.picker_path.as_ref(),
            &state.picker_query,
        ),
        _ => Vec::new(),
    }
}

/// Whether this picker's choices come from the live catalog.
pub(super) fn picker_is_dynamic(state: &SettingsModalState, key: SettingKey) -> bool {
    matches!(
        state.registry.find(key).map(|meta| &meta.kind),
        Some(SettingKind::DynamicEnum { .. } | SettingKind::ModelContextLimits)
    )
}

/// Whether the open picker sends typed keys to its filter query.
/// A model picker always does. A static picker does after `/`.
pub(super) fn picker_takes_text(state: &SettingsModalState, key: SettingKey) -> bool {
    state.picker_search_active || picker_is_dynamic(state, key)
}

/// Whether a choice's label or canonical contains `query`, case-insensitively.
/// An empty query keeps every choice.
pub fn query_keeps_choice(display: &str, canonical: &str, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    needle.is_empty()
        || display.to_lowercase().contains(&needle)
        || canonical.to_lowercase().contains(&needle)
}

/// The choices an open picker shows after its type-to-filter query.
pub(super) fn picker_choices_for_query(
    state: &SettingsModalState,
    key: SettingKey,
) -> Vec<OwnedEnumChoice> {
    if picker_is_model_tree(state, key) {
        return picker_choices(state, key);
    }
    let mut choices: Vec<OwnedEnumChoice> = picker_choices(state, key)
        .into_iter()
        .filter(|choice| {
            query_keeps_choice(&choice.display, &choice.canonical, &state.picker_query)
                || query_keeps_choice(&choice.search_extra, "", &state.picker_query)
        })
        .collect();
    // A typed name that no listing carries can still go to a provider.
    if matches!(
        state.registry.find(key).map(|meta| &meta.kind),
        Some(SettingKind::DynamicEnum {
            source: crate::settings::DynamicEnumSource::EmbeddingModels,
            ..
        })
    ) {
        choices.extend(crate::settings::registry::typed_embedding_model_choices(
            &state.picker_query,
            &state.pager_snapshot,
        ));
    }
    choices
}

/// The effective static Enum choices for a picker, hiding gated-off options so the modal never offers a choice the setter would silently no-op.
/// Every index-based picker path (len / at / render / seed) routes through this.
pub(super) fn effective_enum_choices<'a>(
    key: SettingKey,
    choices: &'a [EnumChoice],
    snapshot: &PagerLocalSnapshot,
) -> Vec<&'a EnumChoice> {
    let gates = EnumChoiceGates {
        auto_mode: snapshot.auto_mode_gate,
        kitty_releases: crate::app::kitty_releases_reported(),
        terminal_theme: crate::theme::cache::terminal_theme_enabled(),
    };
    choices
        .iter()
        .filter(|c| !enum_choice_gated_off(key, c.canonical, gates))
        .collect()
}
