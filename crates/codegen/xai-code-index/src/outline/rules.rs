//! Which syntax nodes are declarations, for each grammar.

use tree_sitter::Node;

use super::SymbolKind as K;
use super::walk::{
    Cx, Decl, Scope, child_of_kind, children_by_field, named_children, strip_angles,
};
use crate::lang::Lang;

type Visit = for<'t> fn(&mut Cx<'_>, Node<'t>, &Scope, Option<Node<'t>>);

pub(super) fn grammar(lang: Lang) -> Option<tree_sitter::Language> {
    Some(match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::C => tree_sitter_c::LANGUAGE.into(),
        Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Lang::Java => tree_sitter_java::LANGUAGE.into(),
        Lang::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Lang::Bash => tree_sitter_bash::LANGUAGE.into(),
        Lang::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        Lang::Markdown | Lang::Other => return None,
    })
}

pub(super) fn visit_root(cx: &mut Cx<'_>, root: Node<'_>) {
    let visit: Visit = match cx.lang {
        Lang::Rust => visit_rust,
        Lang::Go => visit_go,
        Lang::Python => visit_python,
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => visit_script,
        Lang::C | Lang::Cpp => visit_c,
        Lang::Java => visit_java,
        Lang::CSharp => visit_csharp,
        Lang::Bash => visit_bash,
        Lang::Ruby => visit_ruby,
        Lang::Markdown | Lang::Other => return,
    };
    each_child(cx, root, &Scope::default(), visit);
}

fn each_child(cx: &mut Cx<'_>, node: Node<'_>, scope: &Scope, visit: Visit) {
    for child in named_children(node) {
        if child.is_error() {
            // The parser gave up here. The declarations it still read sit inside.
            each_child(cx, child, scope, visit);
        } else {
            visit(cx, child, scope, None);
        }
    }
}

/// Record `node` as a `kind` named by its `name` field. Returns the scope of its members.
fn named<'t>(
    cx: &mut Cx<'_>,
    scope: &Scope,
    kind: K,
    node: Node<'t>,
    outer: Option<Node<'t>>,
    body: Option<Node<'t>>,
) -> Option<Scope> {
    let name_node = node.child_by_field_name("name")?;
    let name = cx.text(name_node).to_owned();
    Some(cx.emit(
        scope,
        Decl {
            kind,
            name,
            node,
            outer: outer.unwrap_or(node),
            body,
            name_node: Some(name_node),
        },
    ))
}

/// Record `node` under the name `name`.
fn with_name<'t>(
    cx: &mut Cx<'_>,
    scope: &Scope,
    kind: K,
    name: &str,
    node: Node<'t>,
    outer: Option<Node<'t>>,
    body: Option<Node<'t>>,
    name_node: Option<Node<'t>>,
) -> Scope {
    cx.emit(
        scope,
        Decl {
            kind,
            name: name.to_owned(),
            node,
            outer: outer.unwrap_or(node),
            body,
            name_node,
        },
    )
}

// ── Rust ────────────────────────────────────────────────────────────────────

fn visit_rust<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    match node.kind() {
        "function_item" | "function_signature_item" => {
            if let Some(inner) = named(cx, scope, K::Function, node, outer, body)
                && let Some(body) = body
            {
                each_child(cx, body, &inner, visit_rust);
            }
        }
        "struct_item" | "union_item" => {
            let kind = if node.kind() == "union_item" {
                K::Union
            } else {
                K::Struct
            };
            if let Some(inner) = named(cx, scope, kind, node, outer, body)
                && let Some(body) = body
            {
                for field in named_children(body) {
                    if field.kind() == "field_declaration" {
                        named(cx, &inner, K::Field, field, None, None);
                    }
                }
            }
        }
        "enum_item" => {
            if let Some(inner) = named(cx, scope, K::Enum, node, outer, body)
                && let Some(body) = body
            {
                for variant in named_children(body) {
                    if variant.kind() == "enum_variant" {
                        named(cx, &inner, K::Variant, variant, None, None);
                    }
                }
            }
        }
        "trait_item" | "mod_item" => {
            let kind = if node.kind() == "trait_item" {
                K::Trait
            } else {
                K::Module
            };
            if let Some(inner) = named(cx, scope, kind, node, outer, body)
                && let Some(body) = body
            {
                each_child(cx, body, &inner, visit_rust);
            }
        }
        "impl_item" => {
            let Some(type_node) = node.child_by_field_name("type") else {
                return;
            };
            let name = strip_angles(cx.text(type_node))
                .trim_start_matches(['&', '*'])
                .trim_start_matches("dyn ")
                .to_owned();
            let inner = with_name(
                cx,
                scope,
                K::Impl,
                &name,
                node,
                outer,
                body,
                Some(type_node),
            );
            if let Some(body) = body {
                each_child(cx, body, &inner, visit_rust);
            }
        }
        "const_item" => {
            named(cx, scope, K::Const, node, outer, None);
        }
        "static_item" => {
            named(cx, scope, K::Static, node, outer, None);
        }
        "type_item" | "associated_type" => {
            named(cx, scope, K::Type, node, outer, None);
        }
        "macro_definition" => {
            named(cx, scope, K::Macro, node, outer, None);
        }
        "foreign_mod_item" | "declaration_list" => each_child(cx, node, scope, visit_rust),
        _ => {}
    }
}

// ── Go ──────────────────────────────────────────────────────────────────────

fn visit_go<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, _outer: Option<Node<'t>>) {
    match node.kind() {
        "function_declaration" => {
            named(
                cx,
                scope,
                K::Function,
                node,
                None,
                node.child_by_field_name("body"),
            );
        }
        "method_declaration" => {
            let receiver = node
                .child_by_field_name("receiver")
                .and_then(|r| first_descendant(r, &["type_identifier"]))
                .map(|n| cx.text(n).to_owned())
                .unwrap_or_default();
            let owner = Scope {
                prefix: receiver,
                kind: Some(K::Struct),
                depth: scope.depth,
            };
            named(
                cx,
                &owner,
                K::Function,
                node,
                None,
                node.child_by_field_name("body"),
            );
        }
        "type_declaration" => {
            let specs = named_children(node);
            // `type X struct {…}` starts at `type`. A member of a `type ( … )` group starts at its own name.
            let alone = specs.len() == 1
                && specs
                    .first()
                    .is_some_and(|s| s.start_position().row == node.start_position().row);
            for spec in specs {
                if !matches!(spec.kind(), "type_spec" | "type_alias") {
                    continue;
                }
                let outer = alone.then_some(node);
                let ty = spec.child_by_field_name("type");
                let at = cx.out.len();
                let spec_name = cx.field_text(spec, "name").unwrap_or("");
                match ty.map(|t| t.kind()) {
                    Some("struct_type") => {
                        let Some(inner) = named(cx, scope, K::Struct, spec, outer, ty) else {
                            continue;
                        };
                        cx.set_signature(at, &format!("type {spec_name} struct"));
                        let fields = ty.and_then(|t| child_of_kind(t, &["field_declaration_list"]));
                        for field in fields.map(named_children).unwrap_or_default() {
                            for name in children_by_field(field, "name") {
                                let text = cx.text(name).to_owned();
                                with_name(
                                    cx,
                                    &inner,
                                    K::Field,
                                    &text,
                                    field,
                                    None,
                                    None,
                                    Some(name),
                                );
                            }
                        }
                    }
                    Some("interface_type") => {
                        let Some(inner) = named(cx, scope, K::Interface, spec, outer, ty) else {
                            continue;
                        };
                        cx.set_signature(at, &format!("type {spec_name} interface"));
                        for method in ty.map(named_children).unwrap_or_default() {
                            if matches!(method.kind(), "method_elem" | "method_spec") {
                                named(cx, &inner, K::Function, method, None, None);
                            }
                        }
                    }
                    _ => {
                        named(cx, scope, K::Type, spec, outer, None);
                        cx.set_signature(at, &format!("type {}", cx.text(spec)));
                    }
                }
            }
        }
        "const_declaration" | "var_declaration" => {
            let kind = if node.kind() == "const_declaration" {
                K::Const
            } else {
                K::Var
            };
            let specs = go_specs(node);
            let alone = specs.len() == 1
                && specs
                    .first()
                    .is_some_and(|s| s.start_position().row == node.start_position().row);
            for spec in specs {
                for name in children_by_field(spec, "name") {
                    if name.kind() != "identifier" {
                        continue;
                    }
                    let text = cx.text(name).to_owned();
                    let at = cx.out.len();
                    with_name(
                        cx,
                        scope,
                        kind,
                        &text,
                        spec,
                        alone.then_some(node),
                        None,
                        Some(name),
                    );
                    cx.set_signature(at, &format!("{} {}", kind.label(), cx.text(spec)));
                }
            }
        }
        _ => {}
    }
}

/// The `const_spec` and `var_spec` nodes of a declaration, through a `var ( … )` list.
fn go_specs(node: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    for child in named_children(node) {
        match child.kind() {
            "const_spec" | "var_spec" => out.push(child),
            "var_spec_list" | "const_spec_list" => out.extend(
                named_children(child)
                    .into_iter()
                    .filter(|n| matches!(n.kind(), "const_spec" | "var_spec")),
            ),
            _ => {}
        }
    }
    out
}

// ── Python ──────────────────────────────────────────────────────────────────

fn visit_python<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    match node.kind() {
        "decorated_definition" => {
            if let Some(def) = node.child_by_field_name("definition") {
                visit_python(cx, def, scope, Some(node));
            }
        }
        "function_definition" | "class_definition" => {
            let kind = if node.kind() == "class_definition" {
                K::Class
            } else {
                K::Function
            };
            if let Some(inner) = named(cx, scope, kind, node, outer, body)
                && let Some(body) = body
            {
                each_child(cx, body, &inner, visit_python);
            }
        }
        // A plain assignment is a symbol in a module or a class, and not in a function.
        "expression_statement" if !scope.in_callable() => {
            let Some(assign) = child_of_kind(node, &["assignment"]) else {
                return;
            };
            let Some(left) = assign.child_by_field_name("left") else {
                return;
            };
            if left.kind() != "identifier" {
                return;
            }
            let name = cx.text(left).to_owned();
            let kind = if scope.kind == Some(K::Class) {
                K::Field
            } else if name.chars().all(|c| !c.is_lowercase()) {
                K::Const
            } else {
                K::Var
            };
            with_name(cx, scope, kind, &name, node, None, None, Some(left));
        }
        // A definition under `if TYPE_CHECKING:` or `try:` belongs to the scope around it.
        "if_statement" | "try_statement" | "with_statement" | "else_clause" | "elif_clause"
        | "except_clause" | "finally_clause" | "block" => each_child(cx, node, scope, visit_python),
        _ => {}
    }
}

// ── TypeScript and JavaScript ───────────────────────────────────────────────

fn visit_script<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    match node.kind() {
        "export_statement" => {
            let wrapper = Some(outer.unwrap_or(node));
            if let Some(decl) = node.child_by_field_name("declaration") {
                visit_script(cx, decl, scope, wrapper);
            } else if let Some(value) = node.child_by_field_name("value") {
                // `export default <expression>`
                script_value(cx, scope, "default", value, node, wrapper, None);
            }
        }
        "ambient_declaration" => {
            let wrapper = Some(outer.unwrap_or(node));
            for child in named_children(node) {
                if child.kind() == "statement_block" {
                    // `declare global { … }`
                    each_child(cx, child, scope, visit_script);
                } else {
                    visit_script(cx, child, scope, wrapper);
                }
            }
        }
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            let name = cx.field_text(node, "name").unwrap_or("default").to_owned();
            let name_node = node.child_by_field_name("name");
            let inner = with_name(cx, scope, K::Function, &name, node, outer, body, name_node);
            if let Some(body) = body {
                script_nested(cx, body, &inner);
            }
        }
        "class_declaration" | "abstract_class_declaration" | "class" => {
            let name = cx.field_text(node, "name").unwrap_or("default").to_owned();
            let name_node = node.child_by_field_name("name");
            let inner = with_name(cx, scope, K::Class, &name, node, outer, body, name_node);
            if let Some(body) = body {
                script_members(cx, body, &inner);
            }
        }
        "interface_declaration" => {
            if let Some(inner) = named(cx, scope, K::Interface, node, outer, body)
                && let Some(body) = body
            {
                script_members(cx, body, &inner);
            }
        }
        "type_alias_declaration" => {
            named(cx, scope, K::Type, node, outer, None);
        }
        "enum_declaration" => {
            if let Some(inner) = named(cx, scope, K::Enum, node, outer, body)
                && let Some(body) = body
            {
                for member in named_children(body) {
                    match member.kind() {
                        "enum_assignment" => {
                            named(cx, &inner, K::Variant, member, None, None);
                        }
                        "property_identifier" | "string" => {
                            let name = cx.text(member).to_owned();
                            with_name(
                                cx,
                                &inner,
                                K::Variant,
                                &name,
                                member,
                                None,
                                None,
                                Some(member),
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        "internal_module" | "module" => {
            let Some(name_node) = node.child_by_field_name("name") else {
                return;
            };
            let name = cx.text(name_node).trim_matches(['"', '\'']).to_owned();
            let inner = with_name(
                cx,
                scope,
                K::Module,
                &name,
                node,
                outer,
                body,
                Some(name_node),
            );
            if let Some(body) = body {
                each_child(cx, body, &inner, visit_script);
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let declarators: Vec<_> = named_children(node)
                .into_iter()
                .filter(|n| n.kind() == "variable_declarator")
                .collect();
            let alone = declarators.len() == 1;
            let is_const = cx.text(node).starts_with("const");
            for declarator in declarators {
                let Some(name_node) = declarator.child_by_field_name("name") else {
                    continue;
                };
                if name_node.kind() != "identifier" {
                    continue;
                }
                let name = cx.text(name_node).to_owned();
                // One declarator takes the whole statement, so `export const f = () => {…}` reads whole.
                let (decl_node, wrapper) = if alone {
                    (node, Some(outer.unwrap_or(node)))
                } else {
                    (declarator, None)
                };
                match declarator.child_by_field_name("value") {
                    Some(value)
                        if script_value(
                            cx,
                            scope,
                            &name,
                            value,
                            decl_node,
                            wrapper,
                            Some(name_node),
                        ) => {}
                    // A plain value is a symbol at the top of a file or a namespace only.
                    _ if !scope.in_callable() => {
                        let kind = if is_const { K::Const } else { K::Var };
                        with_name(
                            cx,
                            scope,
                            kind,
                            &name,
                            decl_node,
                            wrapper,
                            None,
                            Some(name_node),
                        );
                    }
                    _ => {}
                }
            }
        }
        // `exports.name = function …`, `Type.prototype.name = function …`
        "expression_statement" if !scope.in_callable() => {
            // `namespace N { … }` with no `export` parses as an expression.
            if let Some(module) = child_of_kind(node, &["internal_module"]) {
                visit_script(cx, module, scope, Some(outer.unwrap_or(node)));
                return;
            }
            let Some(assign) = child_of_kind(node, &["assignment_expression"]) else {
                return;
            };
            let (Some(left), Some(right)) = (
                assign.child_by_field_name("left"),
                assign.child_by_field_name("right"),
            ) else {
                return;
            };
            if left.kind() != "member_expression" {
                return;
            }
            let path = cx.text(left);
            let name = path
                .trim_start_matches("module.exports.")
                .trim_start_matches("exports.")
                .replace(".prototype.", ".");
            if name == "module.exports" || name.contains(['[', '(', ' ']) {
                return;
            }
            script_value(cx, scope, &name, right, node, Some(node), Some(left));
        }
        _ => {}
    }
}

/// Record `value` under `name` when it is a function, a class or an object of functions.
/// Returns false for any other value.
fn script_value<'t>(
    cx: &mut Cx<'_>,
    scope: &Scope,
    name: &str,
    value: Node<'t>,
    node: Node<'t>,
    outer: Option<Node<'t>>,
    name_node: Option<Node<'t>>,
) -> bool {
    let body = value.child_by_field_name("body");
    match value.kind() {
        "arrow_function" | "function_expression" | "function" | "generator_function" => {
            let inner = with_name(cx, scope, K::Function, name, node, outer, body, name_node);
            if let Some(body) = body.filter(|b| b.kind() == "statement_block") {
                script_nested(cx, body, &inner);
            }
            true
        }
        "class" => {
            let inner = with_name(cx, scope, K::Class, name, node, outer, body, name_node);
            if let Some(body) = body {
                script_members(cx, body, &inner);
            }
            true
        }
        "object" if !scope.in_callable() => {
            let members: Vec<_> = named_children(value)
                .into_iter()
                .filter(|m| match m.kind() {
                    "method_definition" => true,
                    "pair" => m.child_by_field_name("value").is_some_and(|v| {
                        matches!(
                            v.kind(),
                            "arrow_function" | "function_expression" | "function"
                        )
                    }),
                    _ => false,
                })
                .collect();
            if members.is_empty() {
                return false;
            }
            let inner = with_name(cx, scope, K::Const, name, node, outer, None, name_node);
            // The members of a plain object are functions that hang off its name.
            let owner = Scope {
                kind: Some(K::Class),
                ..inner
            };
            for member in members {
                if member.kind() == "method_definition" {
                    script_member(cx, member, &owner);
                } else if let (Some(key), Some(v)) = (
                    member.child_by_field_name("key"),
                    member.child_by_field_name("value"),
                ) {
                    let key_text = cx.text(key).to_owned();
                    script_value(cx, &owner, &key_text, v, member, None, Some(key));
                }
            }
            true
        }
        _ => false,
    }
}

/// The functions and classes declared directly in a function body.
fn script_nested(cx: &mut Cx<'_>, body: Node<'_>, scope: &Scope) {
    for child in named_children(body) {
        if matches!(
            child.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "lexical_declaration"
                | "variable_declaration"
        ) {
            visit_script(cx, child, scope, None);
        }
    }
}

fn script_members(cx: &mut Cx<'_>, body: Node<'_>, scope: &Scope) {
    for member in named_children(body) {
        script_member(cx, member, scope);
    }
}

fn script_member(cx: &mut Cx<'_>, member: Node<'_>, scope: &Scope) {
    let name_node = member
        .child_by_field_name("name")
        .or_else(|| member.child_by_field_name("property"));
    let Some(name_node) = name_node else {
        return;
    };
    let name = cx.text(name_node).trim_matches(['"', '\'']).to_owned();
    let body = member.child_by_field_name("body");
    match member.kind() {
        "method_definition" | "method_signature" | "abstract_method_signature" => {
            let inner = with_name(
                cx,
                scope,
                K::Function,
                &name,
                member,
                None,
                body,
                Some(name_node),
            );
            if let Some(body) = body {
                script_nested(cx, body, &inner);
            }
        }
        "public_field_definition" | "field_definition" | "property_signature" => {
            let is_function = member.child_by_field_name("value").is_some_and(|v| {
                matches!(
                    v.kind(),
                    "arrow_function" | "function_expression" | "function"
                )
            });
            if is_function {
                let value_body = member
                    .child_by_field_name("value")
                    .and_then(|v| v.child_by_field_name("body"));
                with_name(
                    cx,
                    scope,
                    K::Function,
                    &name,
                    member,
                    None,
                    value_body,
                    Some(name_node),
                );
            } else {
                with_name(
                    cx,
                    scope,
                    K::Field,
                    &name,
                    member,
                    None,
                    None,
                    Some(name_node),
                );
            }
        }
        _ => {}
    }
}

// ── C and C++ ───────────────────────────────────────────────────────────────

fn visit_c<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    match node.kind() {
        "template_declaration" | "linkage_specification" | "export_declaration" => {
            let wrapper = (node.kind() == "template_declaration").then(|| outer.unwrap_or(node));
            for child in named_children(node) {
                visit_c(cx, child, scope, wrapper.or(outer));
            }
        }
        "declaration_list" | "preproc_ifdef" | "preproc_if" | "preproc_else" | "preproc_elif"
        | "preproc_elifdef" => each_child(cx, node, scope, visit_c),
        "namespace_definition" => {
            let name = cx.field_text(node, "name");
            match (name, body) {
                (Some(name), _) => {
                    let name = name.to_owned();
                    let name_node = node.child_by_field_name("name");
                    let inner =
                        with_name(cx, scope, K::Module, &name, node, outer, body, name_node);
                    if let Some(body) = body {
                        each_child(cx, body, &inner, visit_c);
                    }
                }
                // An anonymous namespace adds no name.
                (None, Some(body)) => each_child(cx, body, scope, visit_c),
                (None, None) => {}
            }
        }
        "function_definition" => {
            let Some((name_node, _)) = node
                .child_by_field_name("declarator")
                .and_then(c_declarator_name)
            else {
                return;
            };
            let mut name = strip_angles(cx.text(name_node));
            // `class EXPORT Name { … };` reads as a function whose return type is `class EXPORT`.
            let type_kind = node
                .child_by_field_name("type")
                .filter(|t| t.child_by_field_name("body").is_none())
                .and_then(|t| match t.kind() {
                    "class_specifier" => Some(K::Class),
                    "struct_specifier" => Some(K::Struct),
                    "union_specifier" => Some(K::Union),
                    _ => None,
                });
            if let Some(kind) = type_kind
                && name_node.kind() == "identifier"
            {
                let inner = with_name(cx, scope, kind, &name, node, outer, body, Some(name_node));
                if let Some(body) = body {
                    each_child(cx, body, &inner, visit_c);
                }
                return;
            }
            // `TEST(Suite, Case) { … }`: a macro that makes a function. The arguments name it.
            if node.child_by_field_name("type").is_none()
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
                && let Some(declarator) = node.child_by_field_name("declarator")
            {
                name = cx
                    .text(declarator)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            let inner = with_name(
                cx,
                scope,
                K::Function,
                &name,
                node,
                outer,
                body,
                Some(name_node),
            );
            // A type declared in a function body is still a type.
            if let Some(body) = body {
                for child in named_children(body) {
                    if matches!(
                        child.kind(),
                        "struct_specifier"
                            | "class_specifier"
                            | "enum_specifier"
                            | "union_specifier"
                    ) {
                        visit_c(cx, child, &inner, None);
                    }
                }
            }
        }
        "class_specifier" | "struct_specifier" | "union_specifier" => {
            c_type(cx, node, scope, outer, None);
        }
        "enum_specifier" => {
            c_enum(cx, node, scope, outer, None);
        }
        "type_definition" => {
            // `typedef struct { … } Name;` names the struct. Any other typedef is an alias.
            let alias = children_by_field(node, "declarator")
                .into_iter()
                .find_map(c_declarator_name)
                .map(|(n, _)| n);
            let ty = node.child_by_field_name("type");
            let has_body = ty.is_some_and(|t| t.child_by_field_name("body").is_some());
            match (ty, alias) {
                (Some(ty), alias) if has_body => {
                    let alias_text = alias.map(|a| cx.text(a).to_owned());
                    let wrapper = Some(outer.unwrap_or(node));
                    let at = cx.out.len();
                    if ty.kind() == "enum_specifier" {
                        c_enum(cx, ty, scope, wrapper, alias_text.as_deref());
                    } else {
                        c_type(cx, ty, scope, wrapper, alias_text.as_deref());
                    }
                    if ty.child_by_field_name("name").is_none() {
                        let keyword = cx.text(ty).split_whitespace().next().unwrap_or("struct");
                        cx.set_signature(at, &format!("typedef {keyword}"));
                    }
                }
                (_, Some(alias)) => {
                    let name = cx.text(alias).to_owned();
                    with_name(cx, scope, K::Type, &name, node, outer, None, Some(alias));
                }
                _ => {}
            }
        }
        "alias_declaration" | "concept_definition" => {
            named(cx, scope, K::Type, node, outer, None);
        }
        "preproc_def" | "preproc_function_def" => {
            named(cx, scope, K::Macro, node, outer, None);
        }
        "declaration" | "field_declaration" if !scope.in_callable() => {
            // A type defined in the declaration: `struct P { … } origin;`
            if let Some(ty) = node.child_by_field_name("type")
                && ty.child_by_field_name("body").is_some()
            {
                visit_c(cx, ty, scope, None);
            }
            let in_type = scope.kind.is_some_and(|k| k != K::Module);
            for declarator in children_by_field(node, "declarator") {
                let Some((name_node, is_function)) = c_declarator_name(declarator) else {
                    continue;
                };
                let name = strip_angles(cx.text(name_node));
                let kind = match (is_function, in_type) {
                    (true, _) => K::Function,
                    (false, true) => K::Field,
                    (false, false) => K::Var,
                };
                with_name(cx, scope, kind, &name, node, outer, None, Some(name_node));
            }
        }
        _ => {}
    }
}

fn c_type<'t>(
    cx: &mut Cx<'_>,
    node: Node<'t>,
    scope: &Scope,
    outer: Option<Node<'t>>,
    alias: Option<&str>,
) {
    // A forward declaration or a use of the type has no body.
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let kind = match node.kind() {
        "class_specifier" => K::Class,
        "union_specifier" => K::Union,
        _ => K::Struct,
    };
    let name_node = node.child_by_field_name("name");
    let name = name_node
        .map(|n| strip_angles(cx.text(n)))
        .or_else(|| alias.map(str::to_owned));
    let inner = match name {
        Some(name) => with_name(cx, scope, kind, &name, node, outer, Some(body), name_node),
        // A struct with no name gives its members to the scope around it.
        None => scope.clone(),
    };
    for member in named_children(body) {
        visit_c(cx, member, &inner, None);
    }
}

fn c_enum<'t>(
    cx: &mut Cx<'_>,
    node: Node<'t>,
    scope: &Scope,
    outer: Option<Node<'t>>,
    alias: Option<&str>,
) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let name_node = node.child_by_field_name("name");
    let name = name_node
        .map(|n| cx.text(n).to_owned())
        .or_else(|| alias.map(str::to_owned));
    let inner = match name {
        Some(name) => with_name(
            cx,
            scope,
            K::Enum,
            &name,
            node,
            outer,
            Some(body),
            name_node,
        ),
        None => scope.clone(),
    };
    for member in named_children(body) {
        if member.kind() == "enumerator" {
            named(cx, &inner, K::Variant, member, None, None);
        }
    }
}

/// The name a declarator declares, and whether it declares a function.
fn c_declarator_name(mut node: Node<'_>) -> Option<(Node<'_>, bool)> {
    let mut is_function = false;
    // A declarator nests: `*(*name)(int)[3]`. Each step goes one level in.
    for _ in 0..16 {
        match node.kind() {
            "function_declarator" => {
                is_function = true;
                node = node.child_by_field_name("declarator")?;
            }
            // `(*name)(int)` declares a pointer to a function, which is a variable.
            "parenthesized_declarator" => {
                is_function = false;
                node = named_children(node).into_iter().next()?;
            }
            "identifier"
            | "field_identifier"
            | "type_identifier"
            | "qualified_identifier"
            | "destructor_name"
            | "operator_name"
            | "operator_cast"
            | "template_function" => {
                return Some((node, is_function));
            }
            _ => {
                node = node
                    .child_by_field_name("declarator")
                    .or_else(|| named_children(node).into_iter().next_back())?;
            }
        }
    }
    None
}

// ── Java ────────────────────────────────────────────────────────────────────

fn visit_java<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, _outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    let kind = match node.kind() {
        "class_declaration" => K::Class,
        "record_declaration" => K::Struct,
        "interface_declaration" | "annotation_type_declaration" => K::Interface,
        "enum_declaration" => K::Enum,
        "method_declaration"
        | "constructor_declaration"
        | "compact_constructor_declaration"
        | "annotation_type_element_declaration" => {
            named(cx, scope, K::Function, node, None, body);
            return;
        }
        "field_declaration" | "constant_declaration" => {
            for declarator in children_by_field(node, "declarator") {
                if let Some(name) = declarator.child_by_field_name("name") {
                    let text = cx.text(name).to_owned();
                    with_name(cx, scope, K::Field, &text, node, None, None, Some(name));
                }
            }
            return;
        }
        "enum_constant" => {
            named(cx, scope, K::Variant, node, None, None);
            return;
        }
        "enum_body_declarations" => {
            each_child(cx, node, scope, visit_java);
            return;
        }
        _ => return,
    };
    if let Some(inner) = named(cx, scope, kind, node, None, body)
        && let Some(body) = body
    {
        each_child(cx, body, &inner, visit_java);
    }
}

// ── C# ──────────────────────────────────────────────────────────────────────

fn visit_csharp<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, _outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    let kind = match node.kind() {
        "namespace_declaration" => K::Module,
        "class_declaration" => K::Class,
        "struct_declaration" | "record_declaration" | "record_struct_declaration" => K::Struct,
        "interface_declaration" => K::Interface,
        "enum_declaration" => K::Enum,
        // `namespace A.B;` holds the rest of the file.
        "file_scoped_namespace_declaration" => {
            if let Some(inner) = named(cx, scope, K::Module, node, None, None) {
                each_child(cx, node, &inner, visit_csharp);
            }
            return;
        }
        "method_declaration"
        | "constructor_declaration"
        | "destructor_declaration"
        | "local_function_statement" => {
            if let Some(inner) = named(cx, scope, K::Function, node, None, body)
                && let Some(body) = body
            {
                for child in named_children(body) {
                    if child.kind() == "local_function_statement" {
                        visit_csharp(cx, child, &inner, None);
                    }
                }
            }
            return;
        }
        "operator_declaration" => {
            let name = format!("operator{}", cx.field_text(node, "operator").unwrap_or(""));
            with_name(cx, scope, K::Function, &name, node, None, body, None);
            return;
        }
        "property_declaration" | "indexer_declaration" | "event_declaration" => {
            named(cx, scope, K::Field, node, None, None);
            return;
        }
        "field_declaration" | "event_field_declaration" => {
            let declarators = child_of_kind(node, &["variable_declaration"])
                .map(named_children)
                .unwrap_or_default();
            for declarator in declarators {
                if declarator.kind() == "variable_declarator"
                    && let Some(name) = declarator.child_by_field_name("name")
                {
                    let text = cx.text(name).to_owned();
                    with_name(cx, scope, K::Field, &text, node, None, None, Some(name));
                }
            }
            return;
        }
        "enum_member_declaration" => {
            named(cx, scope, K::Variant, node, None, None);
            return;
        }
        "delegate_declaration" => {
            named(cx, scope, K::Type, node, None, None);
            return;
        }
        _ => return,
    };
    if let Some(inner) = named(cx, scope, kind, node, None, body)
        && let Some(body) = body
    {
        each_child(cx, body, &inner, visit_csharp);
    }
}

// ── Bash ────────────────────────────────────────────────────────────────────

fn visit_bash<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, _outer: Option<Node<'t>>) {
    if node.kind() == "function_definition" {
        named(
            cx,
            scope,
            K::Function,
            node,
            None,
            node.child_by_field_name("body"),
        );
    }
}

// ── Ruby ────────────────────────────────────────────────────────────────────

fn visit_ruby<'t>(cx: &mut Cx<'_>, node: Node<'t>, scope: &Scope, _outer: Option<Node<'t>>) {
    let body = node.child_by_field_name("body");
    match node.kind() {
        "module" | "class" => {
            let kind = if node.kind() == "module" {
                K::Module
            } else {
                K::Class
            };
            if let Some(inner) = named(cx, scope, kind, node, None, body)
                && let Some(body) = body
            {
                each_child(cx, body, &inner, visit_ruby);
            }
        }
        "method" => {
            named(cx, scope, K::Function, node, None, body);
        }
        "singleton_method" => {
            let name = format!("self.{}", cx.field_text(node, "name").unwrap_or(""));
            with_name(
                cx,
                scope,
                K::Function,
                &name,
                node,
                None,
                body,
                node.child_by_field_name("name"),
            );
        }
        // `class << self` holds class methods of the class around it.
        "singleton_class" | "body_statement" => {
            let inner = body.unwrap_or(node);
            each_child(cx, inner, scope, visit_ruby);
        }
        "assignment" if !scope.in_callable() => {
            if let Some(left) = node.child_by_field_name("left")
                && left.kind() == "constant"
            {
                let name = cx.text(left).to_owned();
                with_name(cx, scope, K::Const, &name, node, None, None, Some(left));
            }
        }
        _ => {}
    }
}

/// The first node under `node`, in source order, whose kind is one of `kinds`.
fn first_descendant<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    if kinds.contains(&node.kind()) {
        return Some(node);
    }
    named_children(node)
        .into_iter()
        .find_map(|child| first_descendant(child, kinds))
}
