//! Renders slash command/arg suggestions as a scrollable list, following the same layout as the question/answer panel:
//! - Aligned label column (truncated with `…` when too long)
//! - Description text after a fixed gap, truncated to remaining width
//! - Selection highlight (bg_visual and bold on the selected row)
//! - Mouse hover highlight (25% blended bg)
//! - Scrollbar when results exceed visible height

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::render::SafeBuf;
use crate::render::line_utils::truncate_str;
use crate::render::scrollbar::render_scrollbar_styled;
use crate::slash::{MAX_VISIBLE_SUGGESTIONS, SlashSnapshot, SuggestionRow};
use crate::theme::Theme;

/// Maximum number of visible rows in the dropdown (excluding separator).
pub const MAX_DROPDOWN_ROWS: u16 = MAX_VISIBLE_SUGGESTIONS as u16;

/// Gap (in spaces) between the label column and the description.
const LABEL_DESC_GAP: usize = 2;

/// Prefix display width in columns (`"❯ "` or `"  "`).
const PREFIX_W: usize = 2;

/// Terminal rows needed to show every item at `items_width`, capped at [`MAX_DROPDOWN_ROWS`].
/// Items render as flat lines (the label line plus wrapped-description continuations).
/// An item-count height therefore starves wrapped items and can leave later matches entirely off-area.
pub fn desired_item_rows(items: &[SuggestionRow], items_width: u16) -> u16 {
    if items.is_empty() {
        return 0;
    }
    flat_line_count(items, items_width as usize, MAX_DROPDOWN_ROWS as usize) as u16
}

/// The rendered `" [tag]"` suffix for a row, or `None` when untagged.
fn tag_suffix(row: &SuggestionRow) -> Option<String> {
    row.tag.as_ref().map(|t| format!(" [{t}]"))
}

/// Rendered width of a row's `" [tag]"` suffix (0 when untagged).
/// Measured without allocating: space + `[` + tag + `]` = tag width + 3.
/// The tag shares the label column so descriptions stay aligned across tagged/untagged rows.
fn tag_suffix_width(row: &SuggestionRow) -> usize {
    row.tag.as_ref().map(|t| t.width() + 3).unwrap_or(0)
}

/// Compute the aligned label column width from all visible items.
fn compute_label_column_w(items: &[SuggestionRow], content_w: usize) -> usize {
    let budget = content_w * 3 / 5;
    let max_display_w = items
        .iter()
        .map(|r| r.display.width() + tag_suffix_width(r))
        .max()
        .unwrap_or(0);
    (max_display_w + dot_column_w(items) + star_column_w(items)).min(budget)
}

/// Columns reserved for the favorite star, for the WHOLE list.
fn star_column_w(items: &[SuggestionRow]) -> usize {
    usize::from(items.iter().any(|r| r.favorite)) * (DOT_W + DOT_GAP)
}

/// Columns reserved for the residency dot, for the WHOLE list.
fn dot_column_w(items: &[SuggestionRow]) -> usize {
    usize::from(items.iter().any(|r| r.loaded_in_vram.is_some())) * (DOT_W + DOT_GAP)
}

/// The dot and the space after it.
const DOT_W: usize = 1;
const DOT_GAP: usize = 1;

/// Build a flat list of styled lines for all visible items.
fn build_flat_lines(
    items: &[SuggestionRow],
    selected: usize,
    hovered: Option<usize>,
    label_col_w: usize,
    row_w: usize,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<usize>) {
    let hover_bg = theme.bg_hover;
    let dot_w = dot_column_w(items);
    let star_w = star_column_w(items);
    let mut flat: Vec<Line<'static>> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        starts.push(flat.len());

        let is_selected = idx == selected;
        let is_hovered = hovered == Some(idx) && !is_selected;
        let row_bg = match crate::views::modal_window::embedded_row_style(theme, is_selected) {
            Some(e) => e.bg,
            None if is_selected => theme.bg_visual,
            None if is_hovered => hover_bg,
            None => theme.bg_light,
        };

        let start = flat.len();
        build_item_lines(
            &mut flat,
            item,
            is_selected,
            label_col_w,
            dot_w,
            star_w,
            row_w,
            row_bg,
            theme,
        );
        // Terminal theme (Reset bands): reverse video via the line style;
        // no-op on RGB themes (band bg already baked).
        if crate::views::modal_window::embedded_row_style(theme, is_selected).is_none() {
            let overlay = if is_selected {
                Some(theme.selection_overlay())
            } else if is_hovered {
                Some(theme.hover_overlay())
            } else {
                None
            };
            if let Some(ov) = overlay {
                let Some(tail) = flat.get_mut(start..) else {
                    continue;
                };
                for line in tail {
                    line.style = line.style.patch(ov);
                }
            }
        }
    }

    (flat, starts)
}

/// This renders only the result rows (no borders or separators). Once a description wraps, rows and
/// items diverge, so callers must not use row arithmetic.
pub fn render_dropdown(
    buf: &mut Buffer,
    area: Rect,
    snap: &SlashSnapshot,
    hovered: Option<usize>,
    theme: &Theme,
) -> RenderedDropdown {
    if area.height == 0 || area.width < 4 || !snap.open {
        return RenderedDropdown::default();
    }

    let items = &snap.matches;
    let selected = snap.selected.min(items.len().saturating_sub(1));

    // Reserve 2 right columns when wrapped content overflows
    // The check runs at full width; narrowing generally adds lines
    // Dropping a badge can free width; the worst case is a spare gutter, never a missing scrollbar
    let content_w = area.width as usize;
    let visible_rows = area.height as usize;
    let needs_scrollbar = flat_line_count(items, content_w, visible_rows + 1) > visible_rows;
    let row_w = if needs_scrollbar {
        content_w.saturating_sub(2)
    } else {
        content_w
    };

    let label_col_w = compute_label_column_w(items, row_w.saturating_sub(PREFIX_W));

    // Build flat line list (multi-line descriptions produce multiple lines per item).
    let (flat_lines, item_starts) =
        build_flat_lines(items, selected, hovered, label_col_w, row_w, theme);

    // Compute scroll offset so the selected item's first line is visible.
    let selected_start = item_starts.get(selected).copied().unwrap_or(0);
    let total_lines = flat_lines.len();
    let scroll = if total_lines <= visible_rows || selected_start < visible_rows / 2 {
        0
    } else if selected_start + visible_rows / 2 >= total_lines {
        total_lines.saturating_sub(visible_rows)
    } else {
        selected_start.saturating_sub(visible_rows / 2)
    };

    // Render visible slice, recording which item each visible row shows.
    let mut row_items = Vec::with_capacity(visible_rows.min(flat_lines.len()));
    for vis_row in 0..visible_rows {
        let line_idx = scroll + vis_row;
        if line_idx >= flat_lines.len() {
            break;
        }
        row_items.push(
            item_starts
                .partition_point(|&s| s <= line_idx)
                .saturating_sub(1),
        );
        let y = area.y + vis_row as u16;
        let Some(line) = flat_lines.get(line_idx) else {
            break;
        };
        // Skip rows that fall outside the buffer (resize race).
        if y < buf.area.y || y >= buf.area.bottom() || area.x >= buf.area.right() {
            continue;
        }
        let clamped_w = row_w.min(buf.area.right().saturating_sub(area.x) as usize) as u16;
        let clamped = Rect {
            x: area.x,
            y,
            width: clamped_w,
            height: 1,
        };
        let mut row_style = line.style;
        if row_style.bg.is_none() {
            row_style = row_style.bg(theme.bg_light);
        }
        buf.set_style(clamped, row_style);
        buf.set_line_safe(area.x, y, line, row_w as u16);
    }

    let mut model_rows: Vec<(Rect, Option<&str>)> = Vec::new();
    let mut last_item = None;
    for (y, &item) in (area.y..).zip(&row_items) {
        match model_rows.last_mut().filter(|_| last_item == Some(item)) {
            Some((rect, _)) => rect.height += 1,
            None => {
                let id = items.get(item).and_then(|row| row.model_id.as_deref());
                model_rows.push((Rect::new(area.x, y, row_w as u16, 1), id));
            }
        }
        last_item = Some(item);
    }
    crate::views::tooltip::cover(area);
    crate::views::tooltip::register_model_rows(buf, model_rows);

    if needs_scrollbar {
        // Intersect with the frame buffer so a resize race cannot paint past `buf.area` (same failure mode as item rows)
        let sb_x = area.x + area.width.saturating_sub(1);
        let sb_y = area.y.max(buf.area.y);
        let sb_bottom = (area.y.saturating_add(area.height)).min(buf.area.bottom());
        if sb_x < buf.area.right() && sb_bottom > sb_y {
            let scrollbar_area = Rect {
                x: sb_x,
                y: sb_y,
                width: 1,
                height: sb_bottom - sb_y,
            };
            let track_style = Style::default().bg(theme.bg_dark);
            let thumb_style = Style::default().fg(theme.gray_dim).bg(theme.bg_dark);
            render_scrollbar_styled(
                buf,
                Some(scrollbar_area),
                total_lines as u16,
                scrollbar_area.height,
                scroll as u16,
                track_style,
                thumb_style,
            );
        }
    }

    RenderedDropdown {
        row_items,
        has_scrollbar: needs_scrollbar,
    }
}

/// Hit-test geometry produced by [`render_dropdown`].
#[derive(Debug, Clone, Default)]
pub struct RenderedDropdown {
    /// Item index shown on each visible row (top to bottom).
    /// The vec is shorter than the area height when the content ends early.
    pub row_items: Vec<usize>,
    /// Whether the right 2 columns of the area are the scrollbar gutter.
    pub has_scrollbar: bool,
}

/// Badge geometry shared by [`flat_line_count`] and [`build_item_lines`] so height estimation cannot diverge from what is drawn.
struct BadgeLayout {
    badge: Option<String>,
    desc_w: usize,
}

impl BadgeLayout {
    fn compute(item: &SuggestionRow, total_w: usize, desc_indent: usize) -> Self {
        let badge = item
            .provenance
            .as_ref()
            .map(|p| p.badge().into_owned())
            .filter(|badge| desc_indent + 1 + badge.width() < total_w);
        let reserve = badge.as_ref().map_or(0, |badge| 1 + badge.width());
        let desc_w = total_w
            .saturating_sub(desc_indent)
            .saturating_sub(reserve)
            .max(1);
        Self { badge, desc_w }
    }
}

/// Flat line count of `items` at `row_w`, mirroring [`build_item_lines`] (the label line plus wrapped-description continuation lines).
/// Saturates at `cap`.
/// The empty-query dropdown lists every command; without the cap it would wrap hundreds of descriptions to compare against a single-digit height.
fn flat_line_count(items: &[SuggestionRow], row_w: usize, cap: usize) -> usize {
    let label_col_w = compute_label_column_w(items, row_w.saturating_sub(PREFIX_W));
    let desc_indent = PREFIX_W + label_col_w + LABEL_DESC_GAP;
    let mut lines = 0usize;
    for item in items {
        let desc_w = BadgeLayout::compute(item, row_w, desc_indent).desc_w;
        lines += if item.description.is_empty() {
            1
        } else {
            simple_word_wrap(&item.description, desc_w).len()
        };
        if lines >= cap {
            return cap;
        }
    }
    lines
}

/// Build lines for a single dropdown item and append them to `out`. Layout (same as question view).
/// First line: `❯ /command-name First line of description`. Continuation: ` Wrapped description
/// text`. ^indent aligned to description column.
#[allow(clippy::too_many_arguments)]
fn build_item_lines(
    out: &mut Vec<Line<'static>>,
    item: &SuggestionRow,
    is_selected: bool,
    label_col_w: usize,
    dot_w: usize,
    star_w: usize,
    total_w: usize,
    row_bg: ratatui::style::Color,
    theme: &Theme,
) {
    let bold = if is_selected {
        Modifier::BOLD
    } else {
        Modifier::empty()
    };

    let embed = crate::views::modal_window::embedded_row_style(theme, is_selected);
    let primary_fg = embed.map_or(theme.text_primary, |e| e.fg(theme.text_primary));
    let match_fg = embed.map_or(theme.fuzzy_accent, |e| e.fg(theme.fuzzy_accent));
    let normal_style = Style::default()
        .fg(primary_fg)
        .bg(row_bg)
        .add_modifier(bold);
    let match_style = Style::default().fg(match_fg).bg(row_bg).add_modifier(bold);
    // muted(): DIM on the terminal theme, where `gray` is Reset and the
    // description would render as heavy as the label.
    let desc_style = match embed {
        Some(e) => Style::default().fg(e.fg(theme.gray)).bg(row_bg),
        None => theme.muted().bg(row_bg),
    };
    let bg_style = Style::default().bg(row_bg);
    let tag_style = Style::default().fg(theme.accent_system).bg(row_bg);

    // 1. Build prefix and label spans with fuzzy match highlighting.
    let prefix = if is_selected {
        crate::glyphs::prompt_arrow()
    } else {
        "  "
    };
    let prefix_span = Span::styled(
        prefix.to_string(),
        if is_selected { normal_style } else { bg_style },
    );

    // Optional " [tag]" suffix, right-aligned at the end of the label column (just left of the description)
    // The tag is truncated and its width reserved so the name never overruns it at narrow widths
    // The suffix's leading space separates label and tag when padding is 0 (the row whose command plus tag is longest)
    let tag_text = tag_suffix(item).map(|s| truncate_str(&s, label_col_w));
    let tag_w = tag_text.as_deref().map(|s| s.width()).unwrap_or(0);

    let marker_w = dot_w + star_w;
    let label = truncate_str(&item.display, label_col_w.saturating_sub(tag_w + marker_w));
    let label_w = label.width();
    let padding = label_col_w.saturating_sub(label_w + tag_w + marker_w);

    // Favorite star, in the column reserved for the whole list.
    let star_spans: Vec<Span<'static>> = if star_w == 0 {
        Vec::new()
    } else if item.favorite {
        vec![
            Span::styled(
                crate::glyphs::star().to_string(),
                Style::default().fg(theme.accent_plan).bg(row_bg),
            ),
            Span::styled(" ".repeat(DOT_GAP), bg_style),
        ]
    } else {
        vec![Span::styled(" ".repeat(star_w), bg_style)]
    };

    // Residency dot, in the column reserved for the whole list. A row that
    // reports nothing draws spaces there so every label still lines up.
    let dot_spans: Vec<Span<'static>> = if dot_w == 0 {
        Vec::new()
    } else {
        match item.loaded_in_vram {
            Some(loaded) => {
                let style = Style::default()
                    .fg(if loaded {
                        theme.accent_success
                    } else {
                        theme.gray_dim
                    })
                    .bg(row_bg);
                vec![
                    Span::styled(crate::glyphs::filled_dot().to_string(), style),
                    Span::styled(" ".repeat(DOT_GAP), bg_style),
                ]
            }
            None => vec![Span::styled(" ".repeat(dot_w), bg_style)],
        }
    };

    let label_spans = build_highlighted_spans(&label, &item.indices, normal_style, match_style);

    // `label_col_w` already includes the tag suffix, so descriptions align across tagged/untagged rows
    let desc_indent = PREFIX_W + label_col_w + LABEL_DESC_GAP;
    let layout = BadgeLayout::compute(item, total_w, desc_indent);

    let desc_lines = if item.description.is_empty() {
        Vec::new()
    } else {
        simple_word_wrap(&item.description, layout.desc_w)
    };

    // 2. First line: prefix, label, padding, [tag], gap, first desc, then the right badge.
    {
        let mut spans = vec![prefix_span];
        spans.extend(star_spans);
        spans.extend(dot_spans);
        spans.extend(label_spans);
        if padding > 0 {
            spans.push(Span::styled(" ".repeat(padding), bg_style));
        }
        if let Some(tag_text) = tag_text {
            spans.push(Span::styled(tag_text, tag_style));
        }
        let first_desc = desc_lines.first().map(String::as_str).unwrap_or("");
        if !first_desc.is_empty() {
            spans.push(Span::styled(" ".to_string(), bg_style));
            spans.push(Span::styled(first_desc.to_string(), desc_style));
        }
        if let Some(badge) = &layout.badge {
            // Align to the first line's used width, not wrap `desc_indent`.
            let desc_gap = if first_desc.is_empty() { 0 } else { 1 };
            let used = PREFIX_W + label_col_w + desc_gap + first_desc.width();
            let gap = total_w.saturating_sub(used).saturating_sub(badge.width());
            if gap > 0 {
                spans.push(Span::styled(" ".repeat(gap), bg_style));
            }
            spans.push(Span::styled(badge.clone(), desc_style));
        }
        out.push(Line::from(spans).style(bg_style));
    }

    // 3. Continuation lines: indented to description column.
    for desc_line in desc_lines.iter().skip(1) {
        let spans = vec![
            Span::styled(" ".repeat(desc_indent), bg_style),
            Span::styled(desc_line.clone(), desc_style),
        ];
        out.push(Line::from(spans).style(bg_style));
    }
}

/// Build spans for a text string with fuzzy match character highlighting. Characters at positions
/// listed in `indices` get `match_style` (accent color), all others get `normal_style`. Adjacent
/// characters with the same style are coalesced into a single `Span` to keep the span count low.
fn build_highlighted_spans(
    text: &str,
    indices: &[u32],
    normal_style: Style,
    match_style: Style,
) -> Vec<Span<'static>> {
    if indices.is_empty() {
        return vec![Span::styled(text.to_string(), normal_style)];
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current = String::new();
    let mut current_is_match = false;
    let mut idx_iter = indices.iter().copied().peekable();

    for (char_idx, ch) in text.chars().enumerate() {
        let is_match = idx_iter.peek() == Some(&(char_idx as u32));
        if is_match {
            idx_iter.next();
        }

        if char_idx == 0 {
            current_is_match = is_match;
            current.push(ch);
        } else if is_match == current_is_match {
            current.push(ch);
        } else {
            // Style transition: flush the current run
            let style = if current_is_match {
                match_style
            } else {
                normal_style
            };
            spans.push(Span::styled(std::mem::take(&mut current), style));
            current_is_match = is_match;
            current.push(ch);
        }
    }

    if !current.is_empty() {
        let style = if current_is_match {
            match_style
        } else {
            normal_style
        };
        spans.push(Span::styled(current, style));
    }

    spans
}

/// Simple word-wrap for plain text. Returns lines of at most `width` chars.
///
/// Breaks at word boundaries when possible, hard-breaks at `width` otherwise.
fn simple_word_wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let normalized = text.replace('\n', " ");
    let mut remaining = normalized.as_str();
    while !remaining.is_empty() {
        if remaining.width() <= width {
            lines.push(remaining.to_string());
            break;
        }
        // Find break point: last space within width, or hard break.
        let break_at = {
            let mut last_space = None;
            let mut w = 0;
            for (i, ch) in remaining.char_indices() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if w + cw > width {
                    break;
                }
                w += cw;
                if ch == ' ' {
                    last_space = Some(i);
                }
            }
            last_space.map(|i| i + 1).unwrap_or_else(|| {
                remaining
                    .char_indices()
                    .scan(0usize, |w, (i, ch)| {
                        *w += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                        if *w > width {
                            None
                        } else {
                            Some(i + ch.len_utf8())
                        }
                    })
                    .last()
                    .unwrap_or(remaining.len())
            })
        };
        let (chunk, rest) = remaining.split_at(break_at);
        lines.push(chunk.trim_end().to_string());
        remaining = rest.trim_start();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slash::CommandProvenance;

    #[test]
    fn desired_item_rows_caps_many_short_items() {
        let matches: Vec<SuggestionRow> = (0..20)
            .map(|i| SuggestionRow {
                display: format!("/cmd{i}"),
                description: String::new(),
                insert_text: format!("/cmd{i}"),
                indices: vec![],
                tag: None,
                provenance: None,
                loaded_in_vram: None,
                favorite: false,
                model_id: None,
            })
            .collect();
        assert_eq!(desired_item_rows(&matches, 80), MAX_DROPDOWN_ROWS);
        assert_eq!(desired_item_rows(&[], 80), 0);
    }

    /// During terminal resize the computed items area can extend past the frame buffer.
    /// Item paint must not panic via ratatui `set_line`.
    #[test]
    fn render_dropdown_past_buffer_bottom_does_not_panic() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let matches: Vec<SuggestionRow> = (0..12)
            .map(|i| SuggestionRow {
                display: format!("/cmd{i}"),
                description: format!("description for command {i}"),
                insert_text: format!("/cmd{i}"),
                indices: vec![],
                tag: None,
                provenance: None,
                loaded_in_vram: None,
                favorite: false,
                model_id: None,
            })
            .collect();
        let snap = SlashSnapshot {
            open: true,
            matches,
            selected: 0,
            ..Default::default()
        };

        // 80×10 buffer; the items area starts at y=8 with height 8, so its rows span y=8..15, past the buffer bottom (y=10)
        // This mimics a resize race where layout still thinks the terminal is taller than the buffer
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 10));
        let area = Rect::new(2, 8, 76, 8);
        render_dropdown(&mut buf, area, &snap, Some(1), &theme);
    }

    fn model_row(name: &str, loaded: Option<bool>) -> SuggestionRow {
        SuggestionRow {
            display: name.to_string(),
            description: String::new(),
            insert_text: name.to_string(),
            indices: vec![],
            tag: None,
            provenance: None,
            loaded_in_vram: loaded,
            favorite: false,
            model_id: None,
        }
    }

    /// The dot's column belongs to the whole list, so a cloud model and a
    /// local one start their names in the same place.
    #[test]
    fn the_residency_dot_reserves_one_column_for_every_row() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let rows = vec![
            model_row("qwen3-coder", Some(true)),
            model_row("llama3.2", Some(false)),
            model_row("grok-4", None),
        ];
        let label_col_w = compute_label_column_w(&rows, 76 - PREFIX_W);
        let (lines, starts) = build_flat_lines(&rows, 0, None, label_col_w, 76, &theme);

        let mut buf = Buffer::empty(Rect::new(0, 0, 76, lines.len() as u16));
        for (y, line) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, line, 76);
        }

        let dot = crate::glyphs::filled_dot();
        let loaded_row = starts[0] as u16;
        let cold_row = starts[1] as u16;
        let remote_row = starts[2] as u16;

        let cell = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
        assert_eq!(cell(PREFIX_W as u16, loaded_row), dot);
        assert_eq!(cell(PREFIX_W as u16, cold_row), dot);
        assert_eq!(
            cell(PREFIX_W as u16, remote_row),
            " ",
            "a model nobody can report on draws no dot"
        );

        let name_col = PREFIX_W as u16 + (DOT_W + DOT_GAP) as u16;
        for (row, first) in [(loaded_row, "q"), (cold_row, "l"), (remote_row, "g")] {
            assert_eq!(
                cell(name_col, row),
                first,
                "every name starts in the same column whether or not its row has a dot"
            );
        }
    }

    #[test]
    fn a_loaded_model_is_green_and_an_unloaded_one_is_dim() {
        let theme = Theme::current();
        let rows = vec![
            model_row("loaded-one", Some(true)),
            model_row("cold-one", Some(false)),
        ];
        let mut out = Vec::new();
        let dot_w = dot_column_w(&rows);
        for row in &rows {
            build_item_lines(
                &mut out,
                row,
                false,
                20,
                dot_w,
                0,
                76,
                theme.bg_light,
                &theme,
            );
        }

        let dot_fg = |line: &Line<'static>| {
            line.spans
                .iter()
                .find(|s| s.content.as_ref() == crate::glyphs::filled_dot())
                .and_then(|s| s.style.fg)
        };
        assert_eq!(dot_fg(&out[0]), Some(theme.accent_success));
        assert_eq!(dot_fg(&out[1]), Some(theme.gray_dim));
        assert_ne!(
            theme.accent_success, theme.gray_dim,
            "the two states have to be distinguishable at a glance"
        );
    }

    #[test]
    fn a_favorite_draws_a_gold_star_and_names_stay_aligned() {
        let theme = Theme::current();
        let rows = vec![
            SuggestionRow {
                favorite: true,
                model_id: None,
                ..model_row("kept", None)
            },
            model_row("other", None),
        ];
        assert_eq!(star_column_w(&rows), DOT_W + DOT_GAP);
        let (lines, _) = build_flat_lines(&rows, 1, None, 20, 80, &theme);

        let star = |line: &Line<'static>| {
            line.spans
                .iter()
                .find(|s| s.content.as_ref() == crate::glyphs::star())
                .and_then(|s| s.style.fg)
        };
        assert_eq!(star(&lines[0]), Some(theme.accent_plan));
        assert_eq!(star(&lines[1]), None);

        let name_col = |line: &Line<'static>, name: &str| {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            text.find(name)
                .map(|at| text[..at].chars().count())
                .expect("the row names its model")
        };
        assert_eq!(name_col(&lines[0], "kept"), name_col(&lines[1], "other"));
    }

    /// A list with no local models in it must look exactly as it did before
    /// the dot existed.
    #[test]
    fn each_model_row_has_a_tooltip_and_a_command_row_has_none() {
        use crate::views::tooltip::{TooltipSource, take_targets_for_test};
        let mut model = model_row("Opus", None);
        model.model_id = Some("gw/opus".into());
        let mut command = model_row("route", None);
        command.model_id = None;
        let snap = SlashSnapshot {
            open: true,
            matches: vec![model, command],
            ..Default::default()
        };
        let area = Rect::new(0, 0, 40, 4);
        let mut buf = Buffer::empty(area);
        let _ = take_targets_for_test(&buf);
        render_dropdown(&mut buf, area, &snap, None, &Theme::current());
        let targets = take_targets_for_test(&buf);
        assert_eq!(targets.len(), 1, "{targets:?}");
        assert!(targets[0].0.contains("Opus"));
        assert_eq!(targets[0].1, TooltipSource::Model("gw/opus".into()));
    }

    #[test]
    fn a_list_with_no_local_models_reserves_nothing() {
        let rows = vec![model_row("grok-4", None), model_row("claude", None)];
        assert_eq!(dot_column_w(&rows), 0);
        let with_dots = vec![model_row("grok-4", None), model_row("local", Some(false))];
        assert_eq!(dot_column_w(&with_dots), DOT_W + DOT_GAP);
    }

    #[test]
    fn fuzzy_indices_render_with_theme_accent() {
        let theme = Theme::default();
        let normal = Style::default().fg(theme.text_primary);
        let matched = Style::default().fg(theme.fuzzy_accent);
        let spans = build_highlighted_spans("ssh-wrap", &[0, 1, 2], normal, matched);
        let [ssh, rest, ..] = spans.as_slice() else {
            panic!("expected two spans: {spans:?}");
        };
        assert_eq!(ssh.content.as_ref(), "ssh");
        assert_eq!(ssh.style.fg, Some(theme.fuzzy_accent));
        assert_eq!(rest.style.fg, Some(theme.text_primary));
    }

    #[test]
    fn provenance_badge_is_right_aligned() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let matches = vec![
            SuggestionRow {
                display: "/login".into(),
                description: "Log in or re-authenticate with your account".into(),
                insert_text: "/login".into(),
                indices: vec![],
                tag: None,
                provenance: Some(CommandProvenance::Builtin),
                loaded_in_vram: None,
                favorite: false,
                model_id: None,
            },
            SuggestionRow {
                display: "/acme:login".into(),
                description: "Acme account login".into(),
                insert_text: "/acme:login ".into(),
                indices: vec![],
                tag: None,
                provenance: Some(CommandProvenance::Skill {
                    source: "acme".to_string(),
                }),
                loaded_in_vram: None,
                favorite: false,
                model_id: None,
            },
        ];
        let snap = SlashSnapshot {
            open: true,
            matches,
            selected: 0,
            ..Default::default()
        };
        let area = Rect::new(0, 0, 80, 4);
        let mut buf = Buffer::empty(area);
        render_dropdown(&mut buf, area, &snap, None, &theme);

        let line0: String = (0..80)
            .filter_map(|x| buf.cell((x, 0)).map(|c| c.symbol().to_string()))
            .collect();
        let line1: String = (0..80)
            .filter_map(|x| buf.cell((x, 1)).map(|c| c.symbol().to_string()))
            .collect();
        assert!(line0.contains("Log in or re-authenticate"));
        assert!(line1.contains("Acme account login"));
        assert!(!line0.contains(" · built-in"));
        // Flush right: the badge's last glyph sits in the final column.
        assert!(line0.ends_with("built-in"), "not right-aligned: {line0:?}");
        assert!(
            line1.ends_with("skill · acme"),
            "not right-aligned: {line1:?}"
        );
    }

    fn row(display: &str, description: &str) -> SuggestionRow {
        SuggestionRow {
            display: display.into(),
            description: description.into(),
            insert_text: display.into(),
            indices: vec![],
            tag: None,
            provenance: None,
            loaded_in_vram: None,
            favorite: false,
            model_id: None,
        }
    }

    /// Degenerate geometry sweep: tiny/zero widths and heights, over-wide glyphs, and unbreakable words.
    /// These must neither panic (debug arithmetic, non-char-boundary splits) nor loop (zero-progress wrap).
    #[test]
    fn tiny_geometry_never_panics_or_hangs() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let nasty = vec![
            row(
                "/a",
                "one-unbreakable-word-ที่ยาวมาก-🦀🦀🦀-with-no-spaces-at-all",
            ),
            row(
                "/日本語コマンド",
                "全角文字だけで構成された説明文です、スペースなし。",
            ),
            row("/b", ""),
        ];
        for width in 0..=8u16 {
            assert!(desired_item_rows(&nasty, width) <= MAX_DROPDOWN_ROWS);
            for height in 0..=3u16 {
                let snap = SlashSnapshot {
                    open: true,
                    matches: nasty.clone(),
                    selected: 2,
                    ..Default::default()
                };
                let mut buf = Buffer::empty(Rect::new(0, 0, width.max(1), height.max(1)));
                let area = Rect::new(0, 0, width, height);
                let rendered = render_dropdown(&mut buf, area, &snap, Some(0), &theme);
                assert!(rendered.row_items.len() <= height as usize);
            }
        }
    }

    /// Two matches, first description wraps: sizing must count wrapped lines or the sibling lands off-area.
    #[test]
    fn desired_item_rows_counts_wrapped_description_lines() {
        let long = "Apply the Japandi visual design system - a warm, earthy, calm aesthetic \
                    that merges Japanese restraint with Scandinavian comfort - when building \
                    HTML artifacts, web pages, UI mockups, components.";
        let items = vec![
            row("/japandi", long),
            row("/japandi2", "Japandi v2 system."),
        ];
        let rows = desired_item_rows(&items, 60);
        assert!(
            rows > items.len() as u16,
            "wrapped lines must exceed item count, got {rows}"
        );
        assert!(rows <= MAX_DROPDOWN_ROWS);

        // All-short descriptions keep the one-row-per-item sizing.
        let short = vec![row("/exit", "Quit"), row("/model", "Switch model")];
        assert_eq!(desired_item_rows(&short, 60), 2);
    }

    /// Every item is on screen (present in the hit map) when the area is sized via `desired_item_rows`.
    #[test]
    fn render_dropdown_row_map_covers_all_items_at_desired_height() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let long = "Apply the Japandi visual design system - a warm, earthy, calm aesthetic \
                    that merges Japanese restraint with Scandinavian comfort.";
        let matches = vec![
            row("/japandi", long),
            row("/japandi2", "Japandi v2 system."),
        ];
        let width: u16 = 60;
        let rows = desired_item_rows(&matches, width);
        let snap = SlashSnapshot {
            open: true,
            matches,
            selected: 0,
            ..Default::default()
        };

        let mut buf = Buffer::empty(Rect::new(0, 0, width, rows + 2));
        let area = Rect::new(0, 0, width, rows);
        let rendered = render_dropdown(&mut buf, area, &snap, None, &theme);

        assert_eq!(rendered.row_items.len(), rows as usize);
        assert!(
            rendered.row_items.contains(&0) && rendered.row_items.contains(&1),
            "both items must be on screen at scroll 0: {:?}",
            rendered.row_items
        );
        assert!(!rendered.has_scrollbar, "content fits; no scrollbar");
        // Rows are monotone and grouped: item 1 starts after item 0's lines.
        assert!(
            rendered
                .row_items
                .windows(2)
                .all(|w| matches!(w, [a, b] if a <= b))
        );
    }

    /// Scrollbar and row map when content exceeds the capped height.
    #[test]
    fn render_dropdown_scrollbar_on_line_overflow() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let long = "A deliberately verbose description that will wrap across several \
                    lines at sixty columns to overflow the capped dropdown height.";
        let matches: Vec<SuggestionRow> = (0..4).map(|i| row(&format!("/cmd{i}"), long)).collect();
        let width: u16 = 60;
        let rows = desired_item_rows(&matches, width);
        assert_eq!(rows, MAX_DROPDOWN_ROWS, "content must exceed the cap");

        let snap = SlashSnapshot {
            open: true,
            matches,
            selected: 0,
            ..Default::default()
        };
        let mut buf = Buffer::empty(Rect::new(0, 0, width, rows + 2));
        let area = Rect::new(0, 0, width, rows);
        let rendered = render_dropdown(&mut buf, area, &snap, None, &theme);
        assert!(rendered.has_scrollbar, "overflowing lines need a scrollbar");
        assert_eq!(rendered.row_items.len(), rows as usize);
        assert_eq!(
            rendered.row_items.first().copied(),
            Some(0),
            "scroll starts at the top"
        );
    }

    /// A tagged row renders "[tag]" (system-accent) between the command name and the description; untagged rows and arg rows render no bracket.
    #[test]
    fn tagged_command_row_renders_bracketed_tag() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::default();
        let mut tagged = row("/tagged", "does work");
        tagged.tag = Some("new".to_string());
        let untagged = row("/plain", "no tag here");
        let arg = row("argrow", "an argument"); // arg rows always have tag = None

        let width: u16 = 60;
        let snap = SlashSnapshot {
            open: true,
            // Select row 1 so the tagged and arg rows stay unselected
            matches: vec![tagged, untagged, arg],
            selected: 1,
            ..Default::default()
        };
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 3));
        let area = Rect::new(0, 0, width, 3);
        render_dropdown(&mut buf, area, &snap, None, &theme);

        let row_text = |y: u16| -> String {
            (0..width)
                .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                .collect()
        };

        // True buffer column of `needle`'s first cell
        // Do not use `str::find` on `row_text`: the selected-row prefix is multi-byte (`❯`)
        // Byte offsets drift from display columns and falsely report misalignment
        let desc_col = |y: u16, needle: &str| -> u16 {
            let needle_chars: Vec<char> = needle.chars().collect();
            (0..width)
                .find(|&start| {
                    needle_chars.iter().enumerate().all(|(i, ch)| {
                        let x = start + i as u16;
                        x < width
                            && buf
                                .cell((x, y))
                                .is_some_and(|c| c.symbol() == ch.to_string())
                    })
                })
                .unwrap_or_else(|| panic!("row {y} missing {needle:?}: {}", row_text(y)))
        };

        // Row 0 (tagged): "[new]" present, and the open-bracket cell uses accent.
        assert!(
            row_text(0).contains("[new]"),
            "tagged row shows [new]: {}",
            row_text(0)
        );
        let bracket_x = (0..width)
            .find(|&x| buf.cell((x, 0)).map(|c| c.symbol()) == Some("["))
            .expect("open bracket in tagged row");
        assert_eq!(
            buf.cell((bracket_x, 0)).unwrap().fg,
            theme.accent_system,
            "tag renders in the system accent"
        );

        // Row 1 (untagged) and row 2 (arg): no bracket
        assert!(
            !row_text(1).contains('['),
            "untagged row has no bracket: {}",
            row_text(1)
        );
        assert!(
            !row_text(2).contains('['),
            "arg row has no bracket: {}",
            row_text(2)
        );

        // Shared-column invariant: the description starts at the same buffer column on the tagged row and the untagged row
        // The tag folds into the label column, so it never shifts the description
        let desc0_x = desc_col(0, "does work");
        let desc1_x = desc_col(1, "no tag here");
        assert_eq!(
            desc0_x,
            desc1_x,
            "tagged and untagged descriptions must share the same column (row0={}, row1={})",
            row_text(0),
            row_text(1)
        );

        // Tag is right-aligned: closing `]` sits at the label-column right edge, just before the first-line gap space and then the description
        // First-line gap is one space (see build_item_lines), so `]` column == desc_col - 1 - 1
        // (Do not use str::find: the selected prefix is multi-byte.)
        let close_bracket_x = (0..width)
            .rev()
            .find(|&x| buf.cell((x, 0)).map(|c| c.symbol()) == Some("]"))
            .expect("closing ] on tagged row");
        assert_eq!(
            close_bracket_x,
            desc0_x - 1 - 1,
            "tag right-aligned: ] should sit just left of the desc gap (row0={})",
            row_text(0)
        );

        // A long tag at narrow widths must truncate without panicking (zero-width or non-char-boundary math)
        // This includes the width < 4 early-return path
        let mut long_tagged = row("/x", "d");
        long_tagged.tag = Some("superlongtagname".to_string());
        let narrow = SlashSnapshot {
            open: true,
            matches: vec![long_tagged],
            selected: 0,
            ..Default::default()
        };
        for w in 0..=12u16 {
            let mut nb = Buffer::empty(Rect::new(0, 0, w.max(1), 1));
            let na = Rect::new(0, 0, w, 1);
            let _ = render_dropdown(&mut nb, na, &narrow, None, &theme);
        }
    }

    #[test]
    fn overlong_untagged_command_renders_ellipsized_label() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::current();
        let display = "/principles-redesign-from-first-principles";
        let snap = SlashSnapshot {
            open: true,
            matches: vec![row(display, "short desc")],
            selected: 0,
            ..Default::default()
        };
        let area = Rect::new(0, 0, 69, 1);
        let mut buf = Buffer::empty(area);
        render_dropdown(&mut buf, area, &snap, None, &theme);

        let line0: String = (0..69)
            .filter_map(|x| buf.cell((x, 0)).map(|c| c.symbol().to_string()))
            .collect();
        let ellipsized = "/principles-redesign-from-first-princip\u{2026}";
        assert!(
            line0.contains(ellipsized),
            "missing ellipsized label: {line0:?}"
        );
        assert!(
            !line0.contains(display),
            "full 42-col name must not render: {line0:?}"
        );
    }

    #[test]
    fn mixed_short_and_overlong_keeps_long_names_readable() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let theme = Theme::default();
        let short = "/cache";
        let long_display = "/principles-redesign-from-first-principles";
        let width: u16 = 69;
        let snap = SlashSnapshot {
            open: true,
            matches: vec![row(short, "cache help"), row(long_display, "long name")],
            selected: 0,
            ..Default::default()
        };
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 2));
        let area = Rect::new(0, 0, width, 2);
        render_dropdown(&mut buf, area, &snap, None, &theme);

        let row_text = |y: u16| -> String {
            (0..width)
                .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                .collect()
        };
        let desc_col = |y: u16, needle: &str| -> u16 {
            let needle_chars: Vec<char> = needle.chars().collect();
            (0..width)
                .find(|&start| {
                    needle_chars.iter().enumerate().all(|(i, ch)| {
                        let x = start + i as u16;
                        x < width
                            && buf
                                .cell((x, y))
                                .is_some_and(|c| c.symbol() == ch.to_string())
                    })
                })
                .unwrap_or_else(|| panic!("row {y} missing {needle:?}: {}", row_text(y)))
        };

        assert!(row_text(0).contains(short), "{}", row_text(0));
        assert!(
            row_text(1).contains("/principles-redesign-from-first-princip\u{2026}"),
            "{}",
            row_text(1)
        );
        assert!(!row_text(1).contains(long_display), "{}", row_text(1));

        // First-line gap is one column, not LABEL_DESC_GAP.
        let desc_x = (PREFIX_W + 40 + 1) as u16;
        assert_eq!(desc_col(0, "cache help"), desc_x, "{}", row_text(0));
        assert_eq!(desc_col(1, "long name"), desc_x, "{}", row_text(1));
    }
}

#[cfg(test)]
mod label_column_width_tests {
    use super::*;

    fn row(display: &str) -> SuggestionRow {
        SuggestionRow {
            display: display.to_string(),
            description: String::new(),
            insert_text: display.to_string(),
            indices: vec![],
            tag: None,
            provenance: None,
            loaded_in_vram: None,
            favorite: false,
            model_id: None,
        }
    }

    /// `/model` on a gateway: every row is a long `provider/vendor:family:size`
    /// id, and the selected one carries " (current)" as well. Deriving the
    /// column by discarding long labels discards all of them here, and the
    /// zero-width column that follows truncates every label to nothing. Rows
    /// that draw, highlight and switch models while showing nothing at all.
    #[test]
    fn a_list_where_every_label_is_long_still_shows_its_labels() {
        let items = [
            row("Synthetic_Anthropic/syn:small:text (current)"),
            row("Synthetic_Anthropic/hf:zai-org/GLM-4.7-Flash"),
            row("Synthetic_Anthropic/hf:moonshotai/Kimi-K2-Instruct"),
            row("Synthetic_Anthropic/hf:deepseek-ai/DeepSeek-V3.2"),
        ];
        let longest = items.iter().map(|r| r.display.width()).max().unwrap();

        let width = compute_label_column_w(&items, 173 - PREFIX_W);
        assert_eq!(
            width, longest,
            "a 173-column terminal has the room; show the whole id"
        );
        for r in &items {
            assert_eq!(truncate_str(&r.display, width), r.display);
        }
    }

    /// The column tracks the terminal rather than a fixed number: the same list
    /// gets more label room as the terminal grows.
    #[test]
    fn the_column_grows_with_the_terminal() {
        let items = [row("Synthetic_Anthropic/hf:moonshotai/Kimi-K2-Instruct")];
        let narrow = compute_label_column_w(&items, 60);
        let wide = compute_label_column_w(&items, 173);
        assert!(
            wide > narrow,
            "label room must follow the available width: {narrow} -> {wide}"
        );
        assert!(narrow > 0, "even a narrow terminal renders a label");
    }

    /// A tagged row still shares the description column with untagged rows.
    #[test]
    fn a_tag_is_folded_into_the_label_column() {
        let mut tagged = row("/mcp");
        tagged.tag = Some("server".to_string());
        let items = [row("/model"), tagged];
        let width = compute_label_column_w(&items, 173 - PREFIX_W);
        assert_eq!(
            width,
            "/mcp".width() + " [server]".width(),
            "the tag suffix has to fit inside the label column"
        );
    }
}
