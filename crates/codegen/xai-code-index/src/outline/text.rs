//! Outlines for text no grammar parses: Markdown headings, and declaration-shaped lines.

use std::sync::LazyLock;

use regex::Regex;

use super::{Symbol, SymbolKind, one_line};

/// The headings of a Markdown file. A heading ends where the next one of its level or above starts.
pub(super) fn markdown(text: &[u8]) -> Vec<Symbol> {
    let text = String::from_utf8_lossy(text);
    let mut headings: Vec<(u32, u8, String)> = Vec::new();
    let mut fence: Option<&str> = None;
    let mut last_line = 0u32;
    for (index, line) in text.lines().enumerate() {
        let line_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
        last_line = line_no;
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let rest = trimmed.trim_start_matches('#');
        if (1..=6).contains(&hashes) && rest.starts_with(' ') {
            let level = u8::try_from(hashes).unwrap_or(6);
            headings.push((
                line_no,
                level,
                rest.trim().trim_end_matches('#').trim().to_owned(),
            ));
        }
    }
    let mut symbols = Vec::with_capacity(headings.len());
    let mut path: Vec<(u8, String)> = Vec::new();
    for (index, (line_no, level, title)) in headings.iter().enumerate() {
        let end = headings
            .iter()
            .skip(index + 1)
            .find(|(_, l, _)| l <= level)
            .map_or(last_line, |(next, _, _)| next.saturating_sub(1));
        path.retain(|(l, _)| l < level);
        let qualified = path
            .iter()
            .map(|(_, t)| t.as_str())
            .chain(std::iter::once(title.as_str()))
            .collect::<Vec<_>>()
            .join(" > ");
        path.push((*level, title.clone()));
        symbols.push(Symbol {
            kind: SymbolKind::Heading,
            name: title.clone(),
            qualified,
            signature: format!("{} {title}", "#".repeat(usize::from(*level))),
            doc_line: *line_no,
            start_line: *line_no,
            end_line: end.max(*line_no),
            name_line: *line_no,
            depth: level.saturating_sub(1),
            has_body: true,
            print: None,
        });
    }
    symbols
}

/// A line that starts a declaration in most languages: optional modifiers, a keyword, a name.
static DECLARATION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"^(?P<indent>[ \t]*)(?:(?:pub(?:\([a-z]+\))?|export|default|public|private|protected|internal|open|static|final|abstract|sealed|override|async|inline|suspend|data|local|extern|unsafe|virtual|partial|declare)\s+)*(?P<kw>fn|func|fun|function|def|defp|defmodule|class|interface|struct|enum|trait|protocol|extension|object|module|namespace|type|typealias|impl|sub|proc|macro|message|service|rpc|resource|variable|table|CREATE\s+(?:OR\s+REPLACE\s+)?(?:TABLE|VIEW|FUNCTION|PROCEDURE|INDEX))\s+(?:\([^)]*\)\s*)?(?P<name>[A-Za-z_$][\w$.:\-]*|`[^`]+`|"[^"]+")"#,
    )
    .ok()
});

/// Symbols guessed from the shape of each line. Used for a language with no grammar.
pub(super) fn heuristic(text: &[u8]) -> Vec<Symbol> {
    let Some(pattern) = DECLARATION.as_ref() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut found: Vec<(usize, usize, SymbolKind, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        // A very long line is data, not a declaration.
        if line.len() > 400 {
            continue;
        }
        let Some(caps) = pattern.captures(line) else {
            continue;
        };
        let indent = caps.name("indent").map_or(0, |m| indent_width(m.as_str()));
        let keyword = caps.name("kw").map_or("", |m| m.as_str());
        let name = caps
            .name("name")
            .map_or("", |m| m.as_str())
            .trim_matches(['`', '"'])
            .trim_end_matches([':', '.'])
            .to_owned();
        if name.is_empty() {
            continue;
        }
        found.push((index, indent, heuristic_kind(keyword), name));
    }
    let mut symbols = Vec::with_capacity(found.len());
    let mut parents: Vec<(usize, String)> = Vec::new();
    for (position, (index, indent, kind, name)) in found.iter().enumerate() {
        // It ends before the next declaration at its depth or above.
        let stop = found
            .iter()
            .skip(position + 1)
            .find(|(_, other, _, _)| other <= indent)
            .map_or(lines.len(), |(next, _, _, _)| *next);
        let mut end = stop;
        while end > index + 1 && lines.get(end - 1).is_some_and(|l| l.trim().is_empty()) {
            end -= 1;
        }
        parents.retain(|(parent_indent, _)| parent_indent < indent);
        let qualified = parents
            .iter()
            .map(|(_, n)| n.as_str())
            .chain(std::iter::once(name.as_str()))
            .collect::<Vec<_>>()
            .join(".");
        let depth = u8::try_from(parents.len()).unwrap_or(u8::MAX);
        if kind.is_container() {
            parents.push((*indent, name.clone()));
        }
        let line_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
        symbols.push(Symbol {
            kind: *kind,
            name: name.clone(),
            qualified,
            signature: one_line(
                lines
                    .get(*index)
                    .copied()
                    .unwrap_or("")
                    .trim_end_matches(['{', ':', ' ']),
            ),
            doc_line: line_no,
            start_line: line_no,
            end_line: u32::try_from(end).unwrap_or(u32::MAX).max(line_no),
            name_line: line_no,
            depth,
            has_body: end > index + 1,
            print: None,
        });
    }
    symbols
}

fn indent_width(indent: &str) -> usize {
    indent.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn heuristic_kind(keyword: &str) -> SymbolKind {
    match keyword {
        "fn" | "func" | "fun" | "function" | "def" | "defp" | "sub" | "proc" | "rpc" => {
            SymbolKind::Function
        }
        "class" | "object" => SymbolKind::Class,
        "interface" | "protocol" => SymbolKind::Interface,
        "struct" | "message" | "resource" | "table" => SymbolKind::Struct,
        "enum" => SymbolKind::Enum,
        "trait" => SymbolKind::Trait,
        "module" | "namespace" | "defmodule" | "service" => SymbolKind::Module,
        "type" | "typealias" => SymbolKind::Type,
        "impl" | "extension" => SymbolKind::Impl,
        "macro" => SymbolKind::Macro,
        "variable" => SymbolKind::Var,
        _ if keyword.starts_with("CREATE") => SymbolKind::Struct,
        _ => SymbolKind::Function,
    }
}
