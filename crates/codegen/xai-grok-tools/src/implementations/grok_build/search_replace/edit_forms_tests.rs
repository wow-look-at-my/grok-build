//! Tests of the block edit, the line hints, the several-edit call and the result text.

use super::*;
use crate::computer::local::LocalFs;
use crate::types::resources::Resources;
use crate::types::tool_metadata::{ToolMetadata, test_ctx};
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;

const SOURCE: &str = "fn alpha() {\n    one();\n}\n\nfn beta() {\n    if ready {\n        two();\n    }\n    if steady {\n        three();\n    }\n}\n\nfn gamma() {\n    four();\n}\n";

const EVERY_PARAM: [&str; 7] = [
    "old_string",
    "new_string",
    "replace_all",
    "old_string_end",
    "start_line",
    "end_line",
    "more_edits",
];

fn renderer(params: &[&str], with_shell: bool) -> TemplateRenderer {
    let mut tools = HashMap::from([(ToolKind::Read, "read_file".to_string())]);
    if with_shell {
        tools.insert(ToolKind::Execute, "run_terminal_cmd".to_string());
    }
    let params: HashMap<String, String> = params
        .iter()
        .map(|param| (param.to_string(), param.to_string()))
        .collect();
    TemplateRenderer::new(tools, HashMap::from([(ToolKind::Edit, params)]))
}

fn resources(cwd: &std::path::Path) -> Resources {
    let mut resources = Resources::new();
    resources.insert(Cwd(cwd.to_path_buf()));
    resources.insert(FileSystem(Arc::new(LocalFs)));
    resources.insert(NotificationHandle(ToolNotificationHandle::noop()));
    resources.insert(renderer(&EVERY_PARAM, true));
    resources
}

struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new(content: &str) -> Self {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.rs"), content).unwrap();
        Self { dir }
    }

    fn content(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("a.rs")).unwrap()
    }

    async fn run(&self, input: SearchReplaceInput) -> SearchReplaceOutput {
        let ctx = test_ctx(resources(self.dir.path()).into_shared());
        xai_tool_runtime::Tool::run(&SearchReplaceTool, ctx, input)
            .await
            .unwrap()
    }
}

fn edit(old_string: &str, new_string: &str) -> SearchReplaceInput {
    SearchReplaceInput {
        file_path: "a.rs".to_string(),
        old_string: old_string.to_string(),
        new_string: new_string.to_string(),
        ..Default::default()
    }
}

fn more(old_string: &str, new_string: &str) -> SearchReplaceEdit {
    SearchReplaceEdit {
        old_string: old_string.to_string(),
        new_string: new_string.to_string(),
        ..Default::default()
    }
}

fn applied(output: SearchReplaceOutput) -> SearchReplaceEditsApplied {
    match output {
        SearchReplaceOutput::EditsApplied(applied) => applied,
        other => panic!("expected EditsApplied, got {other:?}"),
    }
}

fn numbered(lines: std::ops::Range<usize>) -> String {
    lines
        .map(|line| format!("    let value_{line} = compute_something({line});\n"))
        .collect()
}

#[tokio::test]
async fn a_plain_edit_reports_the_line_it_changed() {
    let fixture = Fixture::new(SOURCE);
    let applied = applied(fixture.run(edit("four();", "cuatro();")).await);
    assert_eq!(applied.tool_output_for_prompt, "Updated line 15.");
    assert_eq!(
        applied.tool_output_for_prompt_concise.as_deref(),
        Some("Updated line 15.")
    );
    assert_eq!(applied.old_string, "four();");
    assert_eq!(applied.new_string, "cuatro();");
}

#[tokio::test]
async fn a_block_edit_replaces_from_the_first_line_through_the_last_line() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        old_string_end: Some("}".to_string()),
        ..edit("fn beta() {", "fn beta() {}")
    };
    let applied = applied(fixture.run(input).await);
    assert_eq!(
        fixture.content(),
        "fn alpha() {\n    one();\n}\n\nfn beta() {}\n\nfn gamma() {\n    four();\n}\n"
    );
    assert_eq!(applied.tool_output_for_prompt, "Updated line 5 (was 5-12).");
    assert!(
        applied
            .old_string
            .starts_with("fn beta() {\n    if ready {")
            && applied.old_string.ends_with("    }\n}"),
        "the output holds the whole replaced block: {:?}",
        applied.old_string
    );
    let [detail] = applied.edits.details.as_slice() else {
        panic!("one detail for one block: {:?}", applied.edits.details)
    };
    assert_eq!((detail.old_line, detail.new_line), (5, 5));
    assert_eq!(detail.old_string, applied.old_string);
}

#[tokio::test]
async fn the_line_hints_choose_the_end_of_a_block_that_spans_two_siblings() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        old_string_end: Some("    }\n".to_string()),
        start_line: Some(6),
        end_line: Some(11),
        ..edit("    if ready {", "")
    };
    let applied = applied(fixture.run(input).await);
    assert_eq!(
        fixture.content(),
        "fn alpha() {\n    one();\n}\n\nfn beta() {\n}\n\nfn gamma() {\n    four();\n}\n"
    );
    assert_eq!(applied.tool_output_for_prompt, "Deleted lines 6-11.");
}

#[tokio::test]
async fn a_block_end_that_does_not_fit_the_line_hints_changes_nothing() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        old_string_end: Some("}".to_string()),
        start_line: Some(5),
        end_line: Some(7),
        ..edit("fn beta() {", "")
    };
    match fixture.run(input).await {
        SearchReplaceOutput::MultipleMatchesFound(message) => {
            assert!(
                message.contains("old_string_end ends at lines 12, 16")
                    && message.contains("expected line 7"),
                "{message}"
            );
        }
        other => panic!("expected MultipleMatchesFound, got {other:?}"),
    }
    assert_eq!(fixture.content(), SOURCE);
}

#[tokio::test]
async fn a_start_line_chooses_one_of_several_occurrences() {
    let fixture = Fixture::new(SOURCE);
    let near_second = SearchReplaceInput {
        start_line: Some(12),
        ..edit("    }", "    } // steady")
    };
    let applied = applied(fixture.run(near_second).await);
    assert_eq!(applied.tool_output_for_prompt, "Updated line 11.");
    assert!(fixture.content().contains("three();\n    } // steady\n}"));
}

#[tokio::test]
async fn a_repeated_string_lists_its_lines_and_names_the_start_line() {
    let fixture = Fixture::new(SOURCE);
    match fixture.run(edit("    }", "    } // x")).await {
        SearchReplaceOutput::MultipleMatchesFound(message) => {
            assert!(
                message.contains("at lines 8, 11") && message.contains("set start_line"),
                "{message}"
            );
        }
        other => panic!("expected MultipleMatchesFound, got {other:?}"),
    }
    let between = SearchReplaceInput {
        start_line: Some(10),
        ..edit("    }", "    } // x")
    };
    match fixture.run(between).await {
        SearchReplaceOutput::MultipleMatchesFound(message) => {
            assert!(message.contains("starts at lines 8, 11"), "{message}");
        }
        other => panic!("expected MultipleMatchesFound, got {other:?}"),
    }
    assert_eq!(fixture.content(), SOURCE);
}

#[tokio::test]
async fn one_call_applies_several_edits_against_the_file_before_the_call() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        more_edits: vec![
            more("four();", "cuatro();"),
            SearchReplaceEdit {
                old_string_end: Some("    }".to_string()),
                start_line: Some(9),
                end_line: Some(11),
                ..more("    if steady {", "    go();")
            },
        ],
        ..edit("    one();", "    uno();\n    eins();\n    un();")
    };
    let applied = applied(fixture.run(input).await);
    assert_eq!(
        fixture.content(),
        "fn alpha() {\n    uno();\n    eins();\n    un();\n}\n\nfn beta() {\n    if ready {\n        two();\n    }\n    go();\n}\n\nfn gamma() {\n    cuatro();\n}\n"
    );
    assert_eq!(
        applied.tool_output_for_prompt,
        "Updated lines 2-4, 11 (was 9-11), 15."
    );
    let lines: Vec<(usize, usize)> = applied
        .edits
        .details
        .iter()
        .map(|detail| (detail.old_line, detail.new_line))
        .collect();
    assert_eq!(lines, [(2, 2), (9, 11), (15, 15)]);
    assert!(
        applied.old_string.starts_with("    one();") && applied.old_string.ends_with("four();"),
        "the output spans the first edit through the last: {:?}",
        applied.old_string
    );
}

#[tokio::test]
async fn an_edit_that_fails_does_not_stop_the_other_edits_of_the_call() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        more_edits: vec![
            more("no such text", "x"),
            more("four();", "cuatro();"),
            more("    one();\n}", "    uno();\n}"),
            more("", "x"),
        ],
        ..edit("one();", "uno();")
    };
    let applied = applied(fixture.run(input).await);
    assert!(fixture.content().contains("uno();") && fixture.content().contains("cuatro();"));
    let text = &applied.tool_output_for_prompt;
    assert!(text.starts_with("Updated lines 2, 15.\n"), "{text}");
    assert!(
        text.contains("Edit 2 was NOT applied: The string to replace was not found in the file"),
        "{text}"
    );
    assert!(
        text.contains("Edit 4 was NOT applied: It overlaps edit 1 of this call."),
        "{text}"
    );
    assert!(
        text.contains("Edit 5 was NOT applied: old_string is empty."),
        "{text}"
    );
}

#[tokio::test]
async fn a_call_where_every_edit_fails_names_each_edit_and_changes_nothing() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        more_edits: vec![more("    }", "    } // x")],
        ..edit("no such text", "x")
    };
    match fixture.run(input).await {
        SearchReplaceOutput::NoMatchesFound(error) => {
            assert!(
                error
                    .message
                    .starts_with("Edit 1: The string to replace was not found"),
                "{}",
                error.message
            );
            assert!(
                error
                    .message
                    .contains("\nEdit 2: The string to replace was found multiple times"),
                "{}",
                error.message
            );
        }
        other => panic!("expected NoMatchesFound, got {other:?}"),
    }
    assert_eq!(fixture.content(), SOURCE);
}

#[tokio::test]
async fn an_empty_old_string_with_more_edits_creates_nothing() {
    let fixture = Fixture::new(SOURCE);
    let input = SearchReplaceInput {
        file_path: "new.rs".to_string(),
        more_edits: vec![more("a", "b")],
        ..edit("", "fn main() {}\n")
    };
    match fixture.run(input).await {
        SearchReplaceOutput::InvalidInput(message) => {
            assert!(message.contains("old_string is empty"), "{message}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
    assert!(!fixture.dir.path().join("new.rs").exists());
}

#[tokio::test]
async fn replace_all_reports_how_many_occurrences_it_replaced() {
    let fixture = Fixture::new("x = a;\ny = a;\nz = a;\n");
    let input = SearchReplaceInput {
        replace_all: true,
        ..edit("a;", "b;")
    };
    let applied = applied(fixture.run(input).await);
    assert_eq!(
        applied.tool_output_for_prompt,
        "Replaced all 3 occurrences."
    );
    assert_eq!(fixture.content(), "x = b;\ny = b;\nz = b;\n");
}

#[tokio::test]
async fn an_edit_that_resends_unchanged_lines_is_told_to_send_small_edits() {
    let old = numbered(0..10);
    let fixture = Fixture::new(&format!("fn f() {{\n{old}}}\n"));
    let new = old.replace("value_4", "renamed");
    let applied = applied(fixture.run(edit(&old, &new)).await);
    let text = &applied.tool_output_for_prompt;
    assert!(text.starts_with("Updated lines 2-11.\n"), "{text}");
    assert!(
        text.contains("9 of the 10 lines in old_string did not change")
            && text.contains("more_edits"),
        "{text}"
    );
    assert!(fixture.content().contains("renamed"));
}

#[tokio::test]
async fn a_long_old_text_sent_whole_is_told_to_name_the_block_by_its_ends() {
    let old = numbered(0..14);
    let fixture = Fixture::new(&format!("fn f() {{\n{old}}}\n"));
    let applied = applied(fixture.run(edit(&old, "")).await);
    let text = &applied.tool_output_for_prompt;
    assert!(text.starts_with("Deleted lines 2-15.\n"), "{text}");
    assert!(
        text.contains("old_string held 14 lines") && text.contains("old_string_end"),
        "{text}"
    );
    assert_eq!(fixture.content(), "fn f() {\n}\n");
}

#[tokio::test]
async fn a_small_edit_and_a_block_edit_get_no_note() {
    let fixture = Fixture::new(&format!("fn f() {{\n{}}}\n", numbered(0..14)));
    let block = SearchReplaceInput {
        old_string_end: Some("}".to_string()),
        ..edit("fn f() {", "fn f() {}")
    };
    let applied = applied(fixture.run(block).await);
    assert_eq!(applied.tool_output_for_prompt, "Updated line 1 (was 1-16).");
}

#[tokio::test]
async fn spaces_at_a_line_end_in_the_file_do_not_stop_an_edit() {
    let fixture = Fixture::new("alpha  \nbeta\t\ngamma\n");
    let applied = applied(fixture.run(edit("alpha\nbeta", "one\ntwo")).await);
    assert_eq!(fixture.content(), "one\ntwo\ngamma\n");
    assert_eq!(applied.old_string, "alpha  \nbeta\t");
}

#[tokio::test]
async fn a_block_edit_keeps_the_line_ends_of_a_crlf_file() {
    let fixture = Fixture::new("a {\r\n  b\r\n}\r\nc\r\n");
    let input = SearchReplaceInput {
        old_string_end: Some("}".to_string()),
        ..edit("a {", "a {\n  d\n  e\n}")
    };
    applied(fixture.run(input).await);
    assert_eq!(fixture.content(), "a {\r\n  d\r\n  e\r\n}\r\nc\r\n");
}

#[test]
fn the_input_reads_numbers_as_strings_and_reads_more_edits() {
    let input: SearchReplaceInput = serde_json::from_value(serde_json::json!({
        "file_path": "a.rs",
        "old_string": "x",
        "new_string": "y",
        "start_line": "12",
        "end_line": 14.0,
        "more_edits": [{ "old_string": "a", "new_string": "b", "replace_all": "true" }],
    }))
    .unwrap();
    assert_eq!((input.start_line, input.end_line), (Some(12), Some(14)));
    let [extra] = input.more_edits.as_slice() else {
        panic!("one more edit: {:?}", input.more_edits)
    };
    assert!(extra.replace_all);
    let plain: SearchReplaceInput = serde_json::from_value(serde_json::json!({
        "file_path": "a.rs",
        "old_string": "x",
        "new_string": "y",
    }))
    .unwrap();
    assert!(plain.more_edits.is_empty() && plain.old_string_end.is_none());
}

fn input_schema() -> serde_json::Value {
    crate::registry::types::generate_schema::<SearchReplaceInput>()
}

fn property_names(schema: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = schema
        .get("properties")
        .and_then(|properties| properties.as_object())
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn the_schema_holds_every_edit_parameter_and_requires_only_the_strings() {
    let schema = input_schema();
    for param in EVERY_PARAM {
        assert!(
            property_names(&schema).iter().any(|name| name == param),
            "the schema must hold {param}: {schema}"
        );
    }
    let required = schema.get("required").cloned().unwrap_or_default();
    assert_eq!(
        required,
        serde_json::json!(["file_path", "old_string", "new_string"])
    );
}

#[test]
fn the_block_and_line_parameters_have_plain_types_that_every_provider_takes() {
    let schema = input_schema();
    let property = |name: &str| {
        schema
            .get("properties")
            .and_then(|properties| properties.get(name))
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(
        property("old_string_end").get("type"),
        Some(&serde_json::json!("string"))
    );
    for line in ["start_line", "end_line"] {
        assert_eq!(
            property(line).get("type"),
            Some(&serde_json::json!("number")),
            "{line}"
        );
    }
    let more_edits = property("more_edits");
    assert_eq!(more_edits.get("type"), Some(&serde_json::json!("array")));
    let item = more_edits.get("items").cloned().unwrap_or_default();
    assert_eq!(
        property_names(&item),
        [
            "end_line",
            "new_string",
            "old_string",
            "old_string_end",
            "replace_all",
            "start_line"
        ]
    );
    assert_eq!(
        item.get("required"),
        Some(&serde_json::json!(["old_string", "new_string"]))
    );
    let text = schema.to_string();
    assert!(
        !text.contains("$ref") && !text.contains("anyOf") && !text.contains("null"),
        "{text}"
    );
}

fn definition(renderer: &TemplateRenderer) -> (String, serde_json::Value) {
    let definition = SearchReplaceTool.tool_definition(
        "search_replace",
        None,
        renderer,
        &HashMap::new(),
        &input_schema(),
        &serde_json::json!({}),
    );
    (
        definition.function.description.unwrap_or_default(),
        definition.function.parameters,
    )
}

#[test]
fn the_description_names_each_form_and_forbids_writes_through_the_shell() {
    let (description, parameters) = definition(&renderer(&EVERY_PARAM, true));
    for needed in [
        "`old_string_end`",
        "`start_line`",
        "`end_line`",
        "`more_edits`",
        "Never create or change a file through `run_terminal_cmd`",
        "No heredoc",
        "`sed -i`",
    ] {
        assert!(description.contains(needed), "{needed:?}: {description}");
    }
    assert!(
        !description.contains("${") && !description.contains("``"),
        "{description}"
    );
    assert!(
        !description.contains("add surrounding lines"),
        "the line hint replaces the advice to add context: {description}"
    );
    assert_eq!(property_names(&parameters).len(), 8);
}

/// The example in the description must be a call the tool takes.
#[test]
fn the_description_opens_with_the_block_form_and_a_valid_example() {
    let (description, _) = definition(&renderer(&EVERY_PARAM, true));
    let first_bullet = description
        .find("\n- ")
        .expect("the description has bullets");
    let example_start = description
        .find("\n{\"")
        .expect("the description has an example")
        + 1;
    assert!(
        description.find("ONLY its last line in `old_string_end`") < Some(example_start)
            && example_start < first_bullet,
        "the block form and its example come before the bullets: {description}"
    );
    let example = description
        .get(example_start..)
        .and_then(|rest| rest.lines().next())
        .expect("one line of example");
    let mut call: serde_json::Value = serde_json::from_str(example).expect(example);
    call["file_path"] = "a.rs".into();
    let input: SearchReplaceInput = serde_json::from_value(call).unwrap();
    assert_eq!(input.old_string_end.as_deref(), Some("}"));
    assert_eq!((input.start_line, input.end_line), (Some(120), Some(159)));
}

#[test]
fn the_schema_text_points_at_the_block_form_and_describes_every_nested_field() {
    let rendered = |params: &[&str]| {
        let mut schema = input_schema();
        renderer(params, true).render_schema_descriptions(&mut schema);
        schema
    };
    let text = |schema: &serde_json::Value, path: &str| {
        schema
            .pointer(&format!("{path}/description"))
            .and_then(|description| description.as_str())
            .unwrap_or_else(|| panic!("{path} has a description: {schema}"))
            .to_owned()
    };
    let schema = rendered(&EVERY_PARAM);
    assert!(text(&schema, "/properties/old_string").contains("last line in old_string_end"));
    for field in EVERY_PARAM.iter().filter(|param| **param != "more_edits") {
        text(
            &schema,
            &format!("/properties/more_edits/items/properties/{field}"),
        );
    }
    let hidden = rendered(&["old_string", "new_string", "replace_all"]);
    assert_eq!(
        text(&hidden, "/properties/old_string"),
        "The text to replace."
    );
}

#[tokio::test]
async fn a_long_text_that_is_not_found_is_told_about_the_block_form() {
    let fixture = Fixture::new(SOURCE);
    match fixture.run(edit(&numbered(0..8), "x")).await {
        SearchReplaceOutput::NoMatchesFound(error) => assert!(
            error
                .message
                .contains("old_string held 8 lines, and every one must match")
                && error.message.contains("the last line in old_string_end"),
            "{}",
            error.message
        ),
        other => panic!("expected NoMatchesFound, got {other:?}"),
    }
    match fixture.run(edit("no such text", "x")).await {
        SearchReplaceOutput::NoMatchesFound(error) => {
            assert!(
                !error.message.contains("old_string_end"),
                "{}",
                error.message
            );
        }
        other => panic!("expected NoMatchesFound, got {other:?}"),
    }
}

#[test]
fn the_description_leaves_out_what_the_toolset_hides() {
    let hidden = renderer(&["old_string", "new_string", "replace_all"], false);
    let (description, _) = definition(&hidden);
    for absent in [
        "old_string_end",
        "start_line",
        "more_edits",
        "heredoc",
        "${",
        "``",
    ] {
        assert!(!description.contains(absent), "{absent:?}: {description}");
    }
    assert!(
        description.contains("add surrounding lines"),
        "{description}"
    );
}

#[test]
fn a_preview_shows_all_that_a_block_edit_and_a_several_edit_call_change() {
    assert!(
        edit("four();", "cuatro();").preview(SOURCE).is_none(),
        "the top-level strings already show a plain edit"
    );
    let block = SearchReplaceInput {
        old_string_end: Some("}".to_string()),
        ..edit("fn beta() {", "fn beta() {}")
    };
    let preview = block.preview(SOURCE).expect("a block edit has a preview");
    assert!(
        preview.old_text.starts_with("fn beta() {\n") && preview.old_text.ends_with("    }\n}"),
        "{:?}",
        preview.old_text
    );
    assert_eq!(preview.new_text, "fn beta() {}");
    assert_eq!(preview.edits.details.len(), 1);

    let several = SearchReplaceInput {
        more_edits: vec![more("four();", "cuatro();"), more("no such text", "x")],
        ..edit("one();", "uno();")
    };
    let preview = several.preview(SOURCE).expect("two edits resolve");
    let lines: Vec<usize> = preview
        .edits
        .details
        .iter()
        .map(|detail| detail.old_line)
        .collect();
    assert_eq!(lines, [2, 15]);

    let none_resolve = SearchReplaceInput {
        more_edits: vec![more("nor this", "x")],
        ..edit("no such text", "x")
    };
    assert!(none_resolve.preview(SOURCE).is_none());
}
