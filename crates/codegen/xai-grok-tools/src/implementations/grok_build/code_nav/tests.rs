use std::fs;
use std::path::Path;

use super::*;
use crate::types::resources::{Cwd, DenyReadGlobs, Resources};
use crate::types::tool_metadata::test_ctx;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("mkdir");
    fs::write(full, text).expect("write");
}

const LIB: &str = r#"pub struct Parser {
    pos: usize,
}

impl Parser {
    /// Reads one token.
    pub fn next_token(&mut self) -> Option<Token> {
        self.pos += 1;
        helper(self.pos)
    }
}

pub fn helper(pos: usize) -> Option<Token> {
    // helper is called by next_token
    None
}
"#;

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir(root.join(".git")).expect("git dir");
    write(root, "src/lib.rs", LIB);
    write(
        root,
        "src/main.go",
        "package main\n\nfunc Run() { helper() }\n",
    );
    write(root, "secrets/key.pem", "fn helper_in_secret() {}\n");
    write(root, "README.md", "# Guide\n\nCall helper.\n");
    dir
}

async fn call(root: &Path, input: serde_json::Value, deny: &[&str]) -> Result<String, String> {
    let mut resources = Resources::new();
    resources.insert(Cwd(root.to_path_buf()));
    if !deny.is_empty() {
        resources.insert(DenyReadGlobs(
            deny.iter().map(|g| (*g).to_owned()).collect(),
        ));
    }
    let input: CodeNavInput = serde_json::from_value(input).map_err(|e| e.to_string())?;
    xai_tool_runtime::Tool::run(&CodeNavTool, test_ctx(resources.into_shared()), input)
        .await
        .map(|output| output.text)
        .map_err(|error| error.to_string())
}

async fn ok(root: &Path, input: serde_json::Value) -> String {
    call(root, input.clone(), &[])
        .await
        .unwrap_or_else(|error| panic!("{input} failed: {error}"))
}

#[tokio::test]
async fn find_prints_the_declaration_with_its_source() {
    let dir = repo();
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "find", "query": "Parser::next_token"}),
    )
    .await;
    assert!(
        text.contains("── src/lib.rs:7-10  method Parser::next_token"),
        "{text}"
    );
    assert!(text.contains("6→    /// Reads one token."), "{text}");
    assert!(text.contains("        helper(self.pos)"), "{text}");

    // Several names in one call, and a list with no source.
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "find", "query": "helper, Run", "output": "list"}),
    )
    .await;
    assert!(text.contains("src/lib.rs:13-16  fn helper"), "{text}");
    assert!(text.contains("src/main.go:3  fn Run"), "{text}");
    assert!(!text.contains("──"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "find", "query": "Parser", "kind": "struct"}),
    )
    .await;
    assert!(text.contains("struct Parser"), "{text}");
    assert!(!text.contains("impl Parser"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "find", "query": "next_tok"}),
    )
    .await;
    assert!(text.contains("No declaration named `next_tok`"), "{text}");
    assert!(text.contains("method Parser::next_token"), "{text}");
}

#[tokio::test]
async fn outline_lists_one_file_several_files_and_a_directory() {
    let dir = repo();
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "outline", "scope": "src/lib.rs"}),
    )
    .await;
    let expected = "\
src/lib.rs — 16 lines, rust, 4 symbols (+1 not shown)
  1-3  pub struct Parser
  5-11  impl Parser
    7-10  pub fn next_token(&mut self) -> Option<Token>
  13-16  pub fn helper(pos: usize) -> Option<Token>
";
    assert_eq!(text, expected);

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "outline", "scope": "src/lib.rs", "output": "full"}),
    )
    .await;
    assert!(text.contains("    2  pos: usize"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "outline", "scope": "src/lib.rs, README.md"}),
    )
    .await;
    assert!(
        text.contains("README.md — 3 lines, markdown, 1 symbols"),
        "{text}"
    );
    assert!(text.contains("src/lib.rs — 16 lines"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "outline", "scope": "src"}),
    )
    .await;
    assert!(text.contains("src/lib.rs —"), "{text}");
    assert!(text.contains("src/main.go —"), "{text}");
}

#[tokio::test]
async fn refs_search_and_files_answer_in_one_call() {
    let dir = repo();
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "refs", "query": "helper"}),
    )
    .await;
    assert!(text.contains("method Parser::next_token [7-10]"), "{text}");
    assert!(
        text.contains("13→pub fn helper(pos: usize) -> Option<Token> {  ← declared here"),
        "{text}"
    );
    assert!(text.contains("src/main.go"), "{text}");
    // The comment in lib.rs is counted and not listed. Markdown has no comments, so its line is code.
    assert!(text.contains("1 more in comments or strings"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "search", "query": "self\\.pos", "context": 1}),
    )
    .await;
    assert!(
        text.contains("  method Parser::next_token [7-10]"),
        "{text}"
    );
    assert!(text.contains("    8→        self.pos += 1;"), "{text}");
    assert!(text.contains("    7·    pub fn next_token"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "search", "query": "HELPER", "ignore_case": true, "output": "files", "glob": "*.go"}),
    )
    .await;
    assert!(text.ends_with("src/main.go\n"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "search", "query": "helper", "output": "count", "scope": "src"}),
    )
    .await;
    assert!(text.contains("src/lib.rs:3"), "{text}");

    let text = ok(
        dir.path(),
        serde_json::json!({"action": "files", "query": "*.go"}),
    )
    .await;
    assert!(text.ends_with("src/main.go\n"), "{text}");
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "files", "query": "lib"}),
    )
    .await;
    assert!(text.ends_with("src/lib.rs\n"), "{text}");

    let text = ok(dir.path(), serde_json::json!({"action": "dups"})).await;
    assert!(text.contains("No repeated function"), "{text}");
}

#[tokio::test]
async fn a_read_denied_file_is_never_read() {
    let dir = repo();
    let deny = ["**/*.pem"];
    for input in [
        serde_json::json!({"action": "find", "query": "helper_in_secret"}),
        serde_json::json!({"action": "search", "query": "helper_in_secret"}),
        serde_json::json!({"action": "refs", "query": "helper_in_secret"}),
        serde_json::json!({"action": "files", "query": "key"}),
        // A glob that asks for the file by name does not bring it back.
        serde_json::json!({"action": "search", "query": "helper_in_secret", "glob": "*.pem"}),
    ] {
        let text = call(dir.path(), input.clone(), &deny).await.expect("runs");
        assert!(!text.contains("key.pem"), "{input}: {text}");
    }
    // Without the rule the same call finds it.
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "search", "query": "helper_in_secret", "glob": "*.pem"}),
    )
    .await;
    assert!(text.contains("secrets/key.pem"), "{text}");

    // The file named as the scope is refused, for every action that would read it.
    for action in ["outline", "find", "search"] {
        let error = call(
            dir.path(),
            serde_json::json!({"action": action, "query": "helper", "scope": "secrets/key.pem"}),
            &deny,
        )
        .await
        .expect_err("a denied file");
        assert!(error.contains("denied by the permission rules"), "{error}");
    }
}

#[tokio::test]
async fn a_bad_call_says_what_to_change() {
    let dir = repo();
    let root = dir.path();
    let fail = |input: serde_json::Value| async move {
        call(root, input.clone(), &[])
            .await
            .expect_err(&format!("{input} should fail"))
    };
    let error = fail(serde_json::json!({"action": "find"})).await;
    assert!(error.contains("\"find\" needs `query`"), "{error}");
    let error = fail(serde_json::json!({"action": "search", "query": "("})).await;
    assert!(error.contains("bad `query` pattern"), "{error}");
    let error = fail(serde_json::json!({"action": "find", "query": "x", "kind": "gadget"})).await;
    assert!(error.contains("unknown `kind` \"gadget\""), "{error}");
    let error = fail(serde_json::json!({"action": "search", "query": "x", "output": "json"})).await;
    assert!(error.contains("unknown `output` \"json\""), "{error}");
    let error =
        fail(serde_json::json!({"action": "refs", "query": "x", "scope": "src, README.md"})).await;
    assert!(error.contains("Only \"outline\" takes several"), "{error}");
    let error = fail(serde_json::json!({"action": "outline", "scope": "no/such/dir"})).await;
    assert!(error.contains("does not exist"), "{error}");
    let error = fail(serde_json::json!({"action": "search", "query": "x", "glob": "["})).await;
    assert!(error.contains("bad `glob`"), "{error}");
    let error = fail(serde_json::json!({"action": "explode"})).await;
    assert!(error.contains("explode"), "{error}");
}

#[tokio::test]
async fn numbers_and_flags_may_arrive_as_strings() {
    let dir = repo();
    let text = ok(
        dir.path(),
        serde_json::json!({"action": "search", "query": "HELPER", "ignore_case": "true", "limit": "5", "context": "0"}),
    )
    .await;
    assert!(text.contains("src/lib.rs"), "{text}");
}

#[test]
fn the_schema_has_no_property_the_per_path_lock_reads() {
    // Calls of one batch that share such an argument run one after another. Lookups must run together.
    let schema = serde_json::to_value(schemars::schema_for!(CodeNavInput)).expect("a schema");
    let properties = schema["properties"].as_object().expect("properties");
    for name in crate::registry::types::LOCK_PATH_SHAPED_PROPERTIES {
        assert!(!properties.contains_key(*name), "{name}");
    }
}
