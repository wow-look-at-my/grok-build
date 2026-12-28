//! The state one outline walk carries, shared by every language.

use tree_sitter::Node;

use super::print::body_print;
use super::{Symbol, SymbolKind, one_line};
use crate::lang::Lang;

/// A longer name is generated text, not a name anybody looks up.
const MAX_NAME_BYTES: usize = 1024;

pub(super) struct Cx<'s> {
    pub(super) src: &'s [u8],
    pub(super) lang: Lang,
    pub(super) out: Vec<Symbol>,
}

/// Where a declaration sits: the names around it and what kind holds it.
#[derive(Clone, Default)]
pub(super) struct Scope {
    pub(super) prefix: String,
    pub(super) kind: Option<SymbolKind>,
    pub(super) depth: u8,
}

impl Scope {
    /// True inside a function body, where only nested items count.
    pub(super) fn in_callable(&self) -> bool {
        self.kind.is_some_and(SymbolKind::is_callable)
    }
}

pub(super) struct Decl<'t> {
    pub(super) kind: SymbolKind,
    pub(super) name: String,
    /// The declaration itself. The signature starts here.
    pub(super) node: Node<'t>,
    /// The outermost wrapper (`export`, `template<>`, a decorator). The symbol starts here.
    pub(super) outer: Node<'t>,
    pub(super) body: Option<Node<'t>>,
    pub(super) name_node: Option<Node<'t>>,
}

impl<'s> Cx<'s> {
    pub(super) fn new(src: &'s [u8], lang: Lang) -> Self {
        Cx {
            src,
            lang,
            out: Vec::new(),
        }
    }

    pub(super) fn text(&self, node: Node<'_>) -> &'s str {
        self.src
            .get(node.byte_range())
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }

    /// The text of the field `field` of `node`.
    pub(super) fn field_text(&self, node: Node<'_>, field: &str) -> Option<&'s str> {
        node.child_by_field_name(field)
            .map(|n| self.text(n))
            .filter(|t| !t.is_empty())
    }

    /// Replace the signature of the symbol at `index`.
    pub(super) fn set_signature(&mut self, index: usize, signature: &str) {
        if let Some(symbol) = self.out.get_mut(index) {
            symbol.signature = one_line(signature);
        }
    }

    /// Record a declaration and return the scope its members live in.
    pub(super) fn emit(&mut self, scope: &Scope, decl: Decl<'_>) -> Scope {
        let Decl {
            mut kind,
            name,
            node,
            outer,
            body,
            name_node,
        } = decl;
        let name = name.trim().to_owned();
        // Every member repeats the names around it, so one huge name in generated code costs its square.
        if name.is_empty() || name.len() > MAX_NAME_BYTES {
            return scope.clone();
        }
        if kind == SymbolKind::Function && scope.kind.is_some_and(SymbolKind::owns_methods) {
            kind = SymbolKind::Method;
        }
        let sep = self.lang.separator();
        let qualified = join(&scope.prefix, &name, sep);
        let short = short_name(&name).to_owned();
        // A method written as `Type::name` outside its type is a method too.
        if kind == SymbolKind::Function && short != name {
            kind = SymbolKind::Method;
        }
        let header_end = body.map_or(node.end_byte(), |b| b.start_byte());
        let header = self
            .src
            .get(node.start_byte()..header_end.max(node.start_byte()))
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        let signature = one_line(header.trim_end_matches(['{', ':', ' ', '\n', '\t', '=']));
        let print = if kind.is_callable() {
            body.and_then(|b| body_print(b, self.src))
        } else {
            None
        };
        self.out.push(Symbol {
            kind,
            name: short,
            qualified: qualified.clone(),
            signature,
            doc_line: line(doc_start_row(outer)),
            start_line: line(outer.start_position().row),
            end_line: line(end_row(outer)),
            name_line: line(name_node.unwrap_or(node).start_position().row),
            depth: scope.depth,
            has_body: body.is_some(),
            print,
        });
        Scope {
            prefix: qualified,
            kind: Some(kind),
            depth: scope.depth.saturating_add(1),
        }
    }
}

/// `prefix` and `name` joined with `sep`.
pub(super) fn join(prefix: &str, name: &str, sep: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}{sep}{name}")
    }
}

/// The part of `name` after its last `::` or `.`. A name with a call, an operator or a quote stays whole.
pub(super) fn short_name(name: &str) -> &str {
    if name.contains(['(', ' ', '"', '\'', '<']) || name.starts_with("operator") {
        return name;
    }
    let after_colons = name.rsplit("::").next().unwrap_or(name);
    after_colons.rsplit('.').next().unwrap_or(after_colons)
}

/// 0-based row to 1-based line.
fn line(row: usize) -> u32 {
    u32::try_from(row.saturating_add(1)).unwrap_or(u32::MAX)
}

/// The last row a node covers. A node that ends at the ends of the first column on the row before.
fn end_row(node: Node<'_>) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row {
        end.row - 1
    } else {
        end.row
    }
}

/// The row of the first comment or attribute that sits directly above `node`.
fn doc_start_row(node: Node<'_>) -> usize {
    let mut first = node.start_position().row;
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if !is_leading_kind(p.kind()) {
            break;
        }
        let p_end = end_row(p);
        // A blank line between them ends the run.
        if p_end.saturating_add(1) < first {
            break;
        }
        // A comment after code on the same line belongs to that code.
        if p.prev_sibling()
            .is_some_and(|before| end_row(before) == p.start_position().row)
        {
            break;
        }
        first = p.start_position().row;
        prev = p.prev_sibling();
    }
    first
}

fn is_leading_kind(kind: &str) -> bool {
    kind.contains("comment")
        || matches!(
            kind,
            "attribute_item"
                | "attribute"
                | "attribute_list"
                | "decorator"
                | "annotation"
                | "marker_annotation"
        )
}

/// The named children of `node`.
pub(super) fn named_children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// Every child of `node` that the grammar puts in the field `field`.
pub(super) fn children_by_field<'t>(node: Node<'t>, field: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(field, &mut cursor).collect()
}

/// The first named child of `node` whose kind is one of `kinds`.
pub(super) fn child_of_kind<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    named_children(node)
        .into_iter()
        .find(|n| kinds.contains(&n.kind()))
}

/// `text` without its `<...>` template or generic arguments.
pub(super) fn strip_angles(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
