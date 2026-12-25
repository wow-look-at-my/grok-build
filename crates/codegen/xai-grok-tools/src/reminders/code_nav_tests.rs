use std::fs;

use super::*;
use crate::types::output::GrepSearchOutput;
use crate::types::resources::Resources;

#[test]
fn a_pattern_that_hunts_a_symbol_names_it() {
    for (pattern, name) in [
        ("fn split_call", "split_call"),
        (r"fn\s+split_call\(", "split_call"),
        (r"pub fn split_call", "split_call"),
        ("class Parser", "Parser"),
        (r"^struct\s+Parser", "Parser"),
        ("def next_token", "next_token"),
        ("split_joined_bash_calls", "split_joined_bash_calls"),
        (r"\bnextToken\b", "nextToken"),
        (r"next_token\(", "next_token"),
        ("impl Parser", "Parser"),
    ] {
        assert_eq!(
            symbol_in_pattern(pattern).as_deref(),
            Some(name),
            "{pattern}"
        );
    }
    // Prose, a regular expression over text, and a short word are not a symbol hunt.
    for pattern in [
        "error",
        "TODO",
        "connection refused",
        r"foo.*bar",
        "a_b",
        r"\d+ms",
        "Parser|Lexer",
    ] {
        assert_eq!(symbol_in_pattern(pattern), None, "{pattern}");
    }
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join(".git")).expect("git dir");
    fs::create_dir(dir.path().join("src")).expect("mkdir");
    fs::write(
        dir.path().join("src/lib.rs"),
        "pub fn split_call(x: u32) -> u32 {\n    x + 1\n}\n",
    )
    .expect("write");
    dir
}

fn grep_output() -> ToolOutput {
    ToolOutput::GrepSearch(GrepSearchOutput {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit_code: 0,
        match_count: 0,
        file_matches: Vec::new(),
    })
}

async fn searched(resources: &SharedResources, pattern: &str) -> Vec<String> {
    resources
        .lock()
        .await
        .get_or_default::<CodeNavHints>()
        .searched
        .push(pattern.to_owned());
    CodeNavReminder
        .collect_reminders(resources.clone(), &grep_output())
        .await
}

#[tokio::test]
async fn a_symbol_search_gets_the_declaration_and_the_one_call_that_prints_it() {
    let dir = repo();
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    let resources = resources.into_shared();

    let hints = searched(&resources, r"fn\s+split_call").await;
    assert_eq!(hints.len(), 1);
    assert!(
        hints[0].contains("`split_call` is declared at:"),
        "{}",
        hints[0]
    );
    assert!(
        hints[0].contains("src/lib.rs:1-3  fn split_call"),
        "{}",
        hints[0]
    );
    assert!(
        hints[0].contains("`code_nav` with action \"find\" and query \"split_call\""),
        "{}",
        hints[0]
    );

    // A text search, and a name this tree does not declare, get no hint.
    assert!(searched(&resources, "connection refused").await.is_empty());
    assert!(
        searched(&resources, "no_such_function_here")
            .await
            .is_empty()
    );

    // The hint stops after a few times: by then the model knows.
    for _ in 1..MAX_SEARCH_HINTS {
        assert_eq!(searched(&resources, "split_call").await.len(), 1);
    }
    assert!(searched(&resources, "split_call").await.is_empty());
}

#[tokio::test]
async fn a_read_denied_declaration_is_not_named() {
    let dir = repo();
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    resources.insert(DenyReadGlobs(vec!["**/lib.rs".to_owned()]));
    let resources = resources.into_shared();
    assert!(searched(&resources, "split_call").await.is_empty());
}
