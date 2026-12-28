//! The symbols of one source file.

mod print;
mod rules;
mod text;
mod walk;

use std::cell::RefCell;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::lang::Lang;

pub use print::{BodyPrint, SKETCH_SIZE};

/// Bump when a change makes the stored outlines of older builds wrong.
pub const OUTLINE_VERSION: u32 = 2;

/// A signature longer than this is cut.
const MAX_SIGNATURE_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    Module,
    Class,
    Struct,
    Enum,
    Union,
    Trait,
    Interface,
    Impl,
    Function,
    Method,
    Const,
    Static,
    Var,
    Type,
    Macro,
    Field,
    Variant,
    Heading,
}

impl SymbolKind {
    /// The word an outline line starts with.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            SymbolKind::Module => "mod",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Union => "union",
            SymbolKind::Trait => "trait",
            SymbolKind::Interface => "interface",
            SymbolKind::Impl => "impl",
            SymbolKind::Function => "fn",
            SymbolKind::Method => "method",
            SymbolKind::Const => "const",
            SymbolKind::Static => "static",
            SymbolKind::Var => "var",
            SymbolKind::Type => "type",
            SymbolKind::Macro => "macro",
            SymbolKind::Field => "field",
            SymbolKind::Variant => "variant",
            SymbolKind::Heading => "heading",
        }
    }

    /// The kind a filter word names. Several words name one kind.
    #[must_use]
    pub fn from_label(word: &str) -> Option<SymbolKind> {
        Some(match word.to_ascii_lowercase().as_str() {
            "mod" | "module" | "namespace" | "package" => SymbolKind::Module,
            "class" => SymbolKind::Class,
            "struct" | "record" => SymbolKind::Struct,
            "enum" => SymbolKind::Enum,
            "union" => SymbolKind::Union,
            "trait" => SymbolKind::Trait,
            "interface" | "protocol" => SymbolKind::Interface,
            "impl" => SymbolKind::Impl,
            "fn" | "func" | "function" | "def" => SymbolKind::Function,
            "method" => SymbolKind::Method,
            "const" | "constant" => SymbolKind::Const,
            "static" => SymbolKind::Static,
            "var" | "variable" | "let" => SymbolKind::Var,
            "type" | "typedef" | "alias" => SymbolKind::Type,
            "macro" | "define" => SymbolKind::Macro,
            "field" | "property" | "member" => SymbolKind::Field,
            "variant" | "enumerator" => SymbolKind::Variant,
            "heading" | "section" => SymbolKind::Heading,
            _ => return None,
        })
    }

    /// True for a kind that holds members.
    #[must_use]
    pub fn is_container(self) -> bool {
        matches!(
            self,
            SymbolKind::Module
                | SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Union
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Impl
        )
    }

    /// True for a kind whose members are methods, not free functions.
    fn owns_methods(self) -> bool {
        self.is_container() && self != SymbolKind::Module
    }

    /// True for a function or a method.
    #[must_use]
    pub fn is_callable(self) -> bool {
        matches!(self, SymbolKind::Function | SymbolKind::Method)
    }

    /// True for a member an outline leaves out unless the caller asks for all of them.
    #[must_use]
    pub fn is_minor(self) -> bool {
        matches!(self, SymbolKind::Field | SymbolKind::Variant)
    }
}

/// One declaration. Lines are 1-based and inclusive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    pub kind: SymbolKind,
    /// The name alone, without its containers.
    pub name: String,
    /// The containers and the name, joined with the language's separator.
    pub qualified: String,
    /// The declaration up to its body, on one line.
    pub signature: String,
    /// The first line of the comments and attributes right above the declaration.
    pub doc_line: u32,
    pub start_line: u32,
    pub end_line: u32,
    /// The line that holds the name.
    pub name_line: u32,
    /// How many containers enclose it.
    pub depth: u8,
    /// False for a prototype, a signature in an interface, and every item with no braces.
    pub has_body: bool,
    /// The shape of a function body, for duplicate detection.
    pub print: Option<BodyPrint>,
}

impl Symbol {
    /// About how many bytes of memory this symbol holds, its own size included.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        let print = self.print.as_ref().map_or(0, |print| {
            ALLOC_OVERHEAD + print.sketch.capacity() * size_of::<u32>()
        });
        size_of::<Symbol>()
            + 3 * ALLOC_OVERHEAD
            + self.name.capacity()
            + self.qualified.capacity()
            + self.signature.capacity()
            + print
    }

    /// The number of lines from the declaration to its end.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.end_line
            .saturating_sub(self.start_line)
            .saturating_add(1)
    }
}

/// Every symbol of one file, in source order. A container comes before its members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outline {
    pub lang: Lang,
    pub lines: u32,
    pub symbols: Vec<Symbol>,
    /// The parser met text it could not read. The symbols around that text can be wrong.
    pub has_errors: bool,
}

/// What the allocator adds to one small allocation.
pub(crate) const ALLOC_OVERHEAD: usize = 16;

impl Outline {
    /// Give back the room the parse reserved and did not use. An outline is kept for hours.
    fn shrink(&mut self) {
        for symbol in &mut self.symbols {
            symbol.name.shrink_to_fit();
            symbol.qualified.shrink_to_fit();
            symbol.signature.shrink_to_fit();
            if let Some(print) = symbol.print.as_mut() {
                print.sketch.shrink_to_fit();
            }
        }
        self.symbols.shrink_to_fit();
    }

    /// About how many bytes of memory this outline holds.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        size_of::<Outline>()
            + ALLOC_OVERHEAD
            + self.symbols.iter().map(Symbol::heap_bytes).sum::<usize>()
    }

    /// The innermost symbol that holds `line`. A field or a variant never counts.
    #[must_use]
    pub fn enclosing(&self, line: u32) -> Option<&Symbol> {
        self.symbols
            .iter()
            .filter(|s| !s.kind.is_minor() && s.start_line <= line && line <= s.end_line)
            .min_by_key(|s| s.line_count())
    }

    /// The index of the innermost symbol that holds `line`.
    #[must_use]
    pub fn enclosing_index(&self, line: u32) -> Option<usize> {
        self.symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.kind.is_minor() && s.start_line <= line && line <= s.end_line)
            .min_by_key(|(_, s)| s.line_count())
            .map(|(i, _)| i)
    }
}

thread_local! {
    /// One parser per language on each thread. A parser is cheap to keep and slow to build.
    static PARSERS: RefCell<HashMap<Lang, tree_sitter::Parser>> = RefCell::new(HashMap::new());
}

/// Parse `text` and list its symbols. A language with no grammar gets a line heuristic.
#[must_use]
pub fn outline(lang: Lang, text: &[u8]) -> Outline {
    let lines = count_lines(text);
    let (symbols, has_errors) = match lang {
        Lang::Markdown => (text::markdown(text), false),
        Lang::Other => (text::heuristic(text), false),
        _ => parse_with_grammar(lang, text).unwrap_or_else(|| (text::heuristic(text), true)),
    };
    let mut outline = Outline {
        lang,
        lines,
        symbols,
        has_errors,
    };
    outline.shrink();
    outline
}

/// What sits at a position of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Code,
    Comment,
    /// A string or character literal.
    Text,
}

/// The role of each `(line, byte column)` of `text`. Lines are 1-based.
/// A language with no grammar reads as code everywhere.
#[must_use]
pub fn roles(lang: Lang, text: &[u8], points: &[(u32, u32)]) -> Vec<Role> {
    let all_code = || vec![Role::Code; points.len()];
    if points.is_empty() || !lang.has_grammar() {
        return all_code();
    }
    with_tree(lang, text, |tree| {
        let root = tree.root_node();
        points
            .iter()
            .map(|(line, column)| {
                let point = tree_sitter::Point {
                    row: usize::try_from(line.saturating_sub(1)).unwrap_or(0),
                    column: usize::try_from(*column).unwrap_or(0),
                };
                let mut node = root.descendant_for_point_range(point, point);
                // The literal can sit a few levels above the token.
                for _ in 0..4 {
                    let Some(current) = node else { break };
                    let kind = current.kind();
                    if kind.contains("comment") {
                        return Role::Comment;
                    }
                    if kind.contains("string")
                        || kind.contains("char_literal")
                        || kind == "heredoc_body"
                    {
                        return Role::Text;
                    }
                    node = current.parent();
                }
                Role::Code
            })
            .collect()
    })
    .unwrap_or_else(all_code)
}

/// The syntax tree of `text` as an S-expression, for the debugging command.
#[must_use]
pub fn syntax_tree(lang: Lang, text: &[u8]) -> Option<String> {
    with_tree(lang, text, |tree| tree.root_node().to_sexp())
}

fn parse_with_grammar(lang: Lang, text: &[u8]) -> Option<(Vec<Symbol>, bool)> {
    with_tree(lang, text, |tree| {
        let root = tree.root_node();
        let mut cx = walk::Cx::new(text, lang);
        rules::visit_root(&mut cx, root);
        (cx.out, root.has_error())
    })
}

fn with_tree<R>(lang: Lang, text: &[u8], f: impl FnOnce(&tree_sitter::Tree) -> R) -> Option<R> {
    let grammar = rules::grammar(lang)?;
    PARSERS.with(|parsers| {
        let mut parsers = parsers.borrow_mut();
        let parser = match parsers.entry(lang) {
            std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                let mut parser = tree_sitter::Parser::new();
                if let Err(error) = parser.set_language(&grammar) {
                    tracing::warn!(%error, lang = lang.name(), "grammar does not load");
                    return None;
                }
                slot.insert(parser)
            }
        };
        let tree = parser.parse(text, None)?;
        Some(f(&tree))
    })
}

/// The number of lines in `text`. A last line with no newline counts.
#[must_use]
pub fn count_lines(text: &[u8]) -> u32 {
    let newlines = memchr::memchr_iter(b'\n', text).count();
    let last = usize::from(text.last().is_some_and(|b| *b != b'\n'));
    u32::try_from(newlines + last).unwrap_or(u32::MAX)
}

/// `text` on one line, cut at [`MAX_SIGNATURE_CHARS`].
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_SIGNATURE_CHARS));
    let mut count = 0usize;
    for word in text.split_whitespace() {
        if count > 0 {
            out.push(' ');
            count += 1;
        }
        for c in word.chars() {
            if count >= MAX_SIGNATURE_CHARS {
                out.push('…');
                return out;
            }
            out.push(c);
            count += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests;
