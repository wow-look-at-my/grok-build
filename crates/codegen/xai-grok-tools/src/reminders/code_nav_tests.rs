// code_nav_tests.rs holds LONG.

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
    collect(resources, &grep_output(), LONG).await
}

/// Long enough for a lookup on a loaded machine to end inside the call that started it.
const LONG: Duration = Duration::from_secs(60);

fn edit_output(path: PathBuf) -> ToolOutput {
    ToolOutput::SearchReplace(SearchReplaceOutput::EditsApplied(
        crate::types::output::SearchReplaceEditsApplied {
            old_string: String::new(),
            new_string: String::new(),
            tool_output_for_prompt: String::new(),
            tool_output_for_prompt_concise: None,
            absolute_path: path,
            edits: Default::default(),
            patch: None,
            unicode_normalized: false,
        },
    ))
}

/// One function of more than `DUP_MIN_TOKENS` tokens.
fn long_function(name: &str) -> String {
    let mut text = format!("pub fn {name}(a: u32) -> u32 {{\n    let mut t = a;\n");
    for n in 0..20 {
        text.push_str(&format!("    t = t * {n} + a;\n"));
    }
    text.push_str("    t\n}\n");
    text
}

async fn warm(dir: &Path) {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || Index::open(&dir).warm(&[], &dir).map(|_| ()))
        .await
        .expect("join")
        .expect("warm");
}

fn repo_with_a_copy() -> (tempfile::TempDir, PathBuf) {
    let dir = repo();
    fs::write(dir.path().join("src/old.rs"), long_function("first")).expect("write");
    let edited = dir.path().join("src/new.rs");
    fs::write(&edited, long_function("second")).expect("write");
    (dir, edited)
}

#[tokio::test]
async fn an_edit_that_adds_a_copy_is_told_one_time() {
    let (dir, edited) = repo_with_a_copy();
    warm(dir.path()).await;
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    let resources = resources.into_shared();

    let told = collect(&resources, &edit_output(edited.clone()), LONG).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0]
            .contains("fn second (src/new.rs:1-24) has the same shape as first at src/old.rs:1-24"),
        "{}",
        told[0]
    );
    assert!(
        collect(&resources, &edit_output(edited), LONG)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_copy_in_a_read_denied_file_is_not_named() {
    let (dir, edited) = repo_with_a_copy();
    warm(dir.path()).await;
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    resources.insert(DenyReadGlobs(vec!["**/old.rs".to_owned()]));
    let resources = resources.into_shared();
    assert!(
        collect(&resources, &edit_output(edited), LONG)
            .await
            .is_empty()
    );
}

/// A drive with many repositories must not be indexed because of one edit.
#[tokio::test]
async fn an_edit_indexes_the_repository_of_its_file_and_not_the_session_folder() {
    let drive = tempfile::tempdir().expect("tempdir");
    let repository = drive.path().join("one");
    fs::create_dir_all(repository.join(".git")).expect("git dir");
    fs::write(repository.join("old.rs"), long_function("first")).expect("write");
    let edited = repository.join("new.rs");
    fs::write(&edited, long_function("second")).expect("write");
    let script = tempfile::tempdir().expect("tempdir");
    let script = script.path().join("link.mjs");
    let mut resources = Resources::new();
    resources.insert(Cwd(drive.path().to_path_buf()));
    let resources = resources.into_shared();

    assert!(
        collect(&resources, &edit_output(script), LONG)
            .await
            .is_empty()
    );
    warm(&repository).await;
    let told = collect(&resources, &edit_output(edited), LONG).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("first at one/old.rs:1-24"), "{}", told[0]);
    assert!(Index::is_open(&repository));
    assert!(!Index::is_open(drive.path()));
}

#[tokio::test]
async fn an_edit_before_the_index_is_warm_is_checked_later() {
    let (dir, edited) = repo_with_a_copy();
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    let resources = resources.into_shared();

    // The edit starts the warm-up and does not wait for it.
    let first = collect(&resources, &edit_output(edited), Duration::ZERO).await;
    assert!(first.is_empty(), "{first:?}");
    warm(dir.path()).await;

    // Any later tool result carries the warning.
    let mut told = Vec::new();
    for _ in 0..10 {
        told.extend(collect(&resources, &grep_output(), LONG).await);
        if !told.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("fn second"), "{}", told[0]);
}

#[tokio::test]
async fn a_result_that_is_late_goes_out_with_a_later_call() {
    let dir = repo();
    let mut resources = Resources::new();
    resources.insert(Cwd(dir.path().to_path_buf()));
    let resources = resources.into_shared();
    let work = Arc::clone(&resources.lock().await.get_or_default::<CodeNavHints>().work);

    // A lookup that still runs holds nobody up, and no second one starts beside it.
    work.lock().searching = true;
    assert!(searched(&resources, "split_call").await.is_empty());
    work.lock().declared = Some("late".to_owned());
    let edit = edit_output(dir.path().join("src/lib.rs"));
    assert_eq!(collect(&resources, &edit, LONG).await, ["late"]);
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
