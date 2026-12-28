//! The served search must report what `rg` reports.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;

use super::*;
use crate::computer::local::LocalFs;
use crate::computer::types::{AsyncFileSystem, ComputerError};
use crate::implementations::grok_build::grep::{GrepSearchInput, GrepTool};
use crate::types::output::GrepSearchOutput;
use crate::types::resources::{Cwd, DenyReadGlobs, FileSystem, Resources};
use crate::types::tool_metadata::test_ctx;

/// The local file system, with a record of how each offered search ended.
struct Recording {
    ended: Arc<Mutex<Vec<Result<(), &'static str>>>>,
}

#[async_trait::async_trait]
impl AsyncFileSystem for Recording {
    async fn read_file(&self, path: &Path) -> Result<Vec<u8>, ComputerError> {
        LocalFs.read_file(path).await
    }

    async fn write_file(&self, path: &Path, data: &[u8]) -> Result<(), ComputerError> {
        LocalFs.write_file(path, data).await
    }

    async fn delete_file(&self, path: &Path) -> Result<(), ComputerError> {
        LocalFs.delete_file(path).await
    }

    fn offer_content_search(&self, request: &ContentSearchRequest) -> Option<ContentSearchJob> {
        let job = LocalFs.offer_content_search(request)?;
        let ended = Arc::clone(&self.ended);
        Some(Box::pin(async move {
            let result = job.await;
            ended
                .lock()
                .push(result.as_ref().map(|_| ()).map_err(|failed| failed.label));
            result
        }))
    }
}

fn write(root: &Path, path: &str, text: impl AsRef<[u8]>) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("mkdir");
    fs::write(full, text).expect("write");
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir(root.join(".git")).expect("git dir");
    write(root, ".gitignore", "ignored/\n*.log\n");
    write(
        root,
        "src/main.rs",
        "fn main() {\n    let needle = 1;\n    println!(\"{needle}\");\n}\n",
    );
    write(
        root,
        "src/lib.rs",
        "pub fn lib() {}\n// needle in a comment\nfn other() {\n    needle();\n}\n",
    );
    write(root, "src/deep/mod.rs", "mod x;\nNEEDLE upper\n");
    write(
        root,
        "docs/readme.md",
        "# Needle\n\nA needle here.\nstart\n  end\n",
    );
    write(root, "ignored/x.rs", "needle\n");
    write(root, "app.log", "needle\n");
    write(root, ".hidden/h.rs", "needle\n");
    write(root, ".env", "needle=1\n");
    write(root, "bin.dat", b"\0\0needle\n");
    write(root, "big.txt", "needle line\n".repeat(500_000));
    write(root, "long.txt", format!("needle {}\n", "x".repeat(3000)));
    write(root, "unicode.txt", "nëedle needle ñ\n");
    write(root, "crlf.txt", "needle\r\nnext\r\n");
    dir
}

async fn run(
    root: &Path,
    input: &serde_json::Value,
    native: bool,
    deny: &[&str],
) -> (GrepSearchOutput, Vec<Result<(), &'static str>>) {
    let ended = Arc::new(Mutex::new(Vec::new()));
    let mut resources = Resources::new();
    resources.insert(Cwd(root.to_path_buf()));
    if native {
        let file_system: Arc<dyn AsyncFileSystem> = Arc::new(Recording {
            ended: Arc::clone(&ended),
        });
        resources.insert(FileSystem(file_system));
    }
    if !deny.is_empty() {
        resources.insert(DenyReadGlobs(
            deny.iter().map(|g| (*g).to_owned()).collect(),
        ));
    }
    let input: GrepSearchInput = serde_json::from_value(input.clone()).expect("a grep input");
    let output = xai_tool_runtime::Tool::run(&GrepTool, test_ctx(resources.into_shared()), input)
        .await
        .expect("grep runs");
    let ended = ended.lock().clone();
    (output, ended)
}

/// The output with its files in one order. `rg` prints files in the order its walk finds them.
fn normalized(stdout: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(stdout);
    // The card wraps the body in one tag pair and puts a summary line on top.
    // Those lines would stick to the first and the last file.
    let text: String = text
        .lines()
        .filter(|line| {
            !line.starts_with("<workspace_result")
                && *line != "</workspace_result>"
                && !line.starts_with("Found ")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut parts: Vec<String> = if text.contains("\n\n") {
        text.split("\n\n")
            .map(|b| b.trim_end().to_owned())
            .collect()
    } else {
        text.lines().map(str::to_owned).collect()
    };
    parts.retain(|p| !p.is_empty());
    parts.sort();
    parts
}

/// Fail with the parts only one side holds, each cut short, so a long line does not hide the difference.
fn assert_same(served: &GrepSearchOutput, from_rg: &GrepSearchOutput, case: &serde_json::Value) {
    let (ours, theirs) = (normalized(&served.stdout), normalized(&from_rg.stdout));
    let short = |part: &String| part.chars().take(160).collect::<String>();
    let only_served: Vec<String> = ours
        .iter()
        .filter(|p| !theirs.contains(p))
        .map(short)
        .collect();
    let only_rg: Vec<String> = theirs
        .iter()
        .filter(|p| !ours.contains(p))
        .map(short)
        .collect();
    assert!(
        only_served.is_empty() && only_rg.is_empty(),
        "stdout differs for {case}\nonly served: {only_served:#?}\nonly rg: {only_rg:#?}"
    );
    // The summary line carries the counts, so it must agree too.
    let summary = |out: &GrepSearchOutput| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|line| line.starts_with("Found "))
            .map(str::to_owned)
    };
    assert_eq!(
        summary(served),
        summary(from_rg),
        "summary differs for {case}"
    );
}

#[tokio::test]
async fn the_served_search_reports_what_rg_reports() {
    let dir = tree();
    let root = dir.path();
    let cases = [
        serde_json::json!({"pattern": "needle"}),
        serde_json::json!({"pattern": "needle", "-i": true}),
        serde_json::json!({"pattern": "fn \\w+\\("}),
        serde_json::json!({"pattern": "needle", "glob": "*.rs"}),
        serde_json::json!({"pattern": "needle", "glob": "!*.md"}),
        serde_json::json!({"pattern": "needle", "glob": "src/**"}),
        serde_json::json!({"pattern": "needle", "glob": "*"}),
        serde_json::json!({"pattern": "needle", "type": "rust"}),
        serde_json::json!({"pattern": "needle", "type": "md", "-i": true}),
        serde_json::json!({"pattern": "needle", "-C": 1}),
        serde_json::json!({"pattern": "needle", "-B": 2, "-A": 1}),
        serde_json::json!({"pattern": "needle", "output_mode": "files_with_matches"}),
        serde_json::json!({"pattern": "needle", "output_mode": "count"}),
        serde_json::json!({"pattern": "start\\s+end", "multiline": true}),
        serde_json::json!({"pattern": "start\\s+end"}),
        serde_json::json!({"pattern": "needle", "path": "src"}),
        serde_json::json!({"pattern": "needle", "path": "src/lib.rs"}),
        serde_json::json!({"pattern": "needle", "path": ".hidden"}),
        serde_json::json!({"pattern": "needle", "path": "app.log"}),
        serde_json::json!({"pattern": "^needle$"}),
        serde_json::json!({"pattern": "no_such_text_zzz"}),
    ];
    for case in &cases {
        let (served, ended) = run(root, case, true, &[]).await;
        assert_eq!(ended, [Ok(())], "the search was not served: {case}");
        let (from_rg, _) = run(root, case, false, &[]).await;
        assert_same(&served, &from_rg, case);
        assert_eq!(
            served.exit_code, from_rg.exit_code,
            "exit code differs for {case}"
        );
        assert_eq!(
            served.match_count, from_rg.match_count,
            "match count differs for {case}"
        );
    }
}

/// An index of each folder a grep names would hold the symbols of every repository on the machine.
#[tokio::test]
async fn a_grep_opens_no_code_index() {
    let dir = tree();
    let input = serde_json::json!({"pattern": "fn", "path": dir.path()});
    let (_, ended) = run(dir.path(), &input, true, &[]).await;
    assert_eq!(ended, [Ok(())], "the search was served in process");
    assert!(!xai_code_index::index::Index::is_open(dir.path()));
}

#[tokio::test]
async fn read_deny_globs_hold_for_the_served_search() {
    let dir = tree();
    let root = dir.path();
    let deny = ["**/.env", "**/*.md"];
    // A glob that names every file brings back the hidden and the ignored ones, and never a denied one.
    let case = serde_json::json!({"pattern": "needle", "glob": "*", "-i": true});
    let (served, ended) = run(root, &case, true, &deny).await;
    assert_eq!(ended, [Ok(())]);
    let (from_rg, _) = run(root, &case, false, &deny).await;
    assert_same(&served, &from_rg, &case);
    let text = String::from_utf8_lossy(&served.stdout);
    assert!(text.contains(".hidden/h.rs"), "{text}");
    assert!(!text.contains(".env"), "{text}");
    assert!(!text.contains("readme.md"), "{text}");
}

#[tokio::test]
async fn what_the_served_search_cannot_reproduce_goes_to_rg() {
    let dir = tree();
    let root = dir.path();
    for (case, label) in [
        (serde_json::json!({"pattern": "("}), "native_pattern"),
        (
            serde_json::json!({"pattern": "needle", "path": "bin.dat"}),
            "native_binary_root_file",
        ),
        (
            serde_json::json!({"pattern": "needle", "type": "no-such-type"}),
            "native_walk_refused",
        ),
    ] {
        let (served, ended) = run(root, &case, true, &[]).await;
        assert_eq!(ended, [Err(label)], "{case}");
        let (from_rg, _) = run(root, &case, false, &[]).await;
        assert_eq!(served.stdout, from_rg.stdout, "{case}");
        assert_eq!(served.stderr, from_rg.stderr, "{case}");
        assert_eq!(served.exit_code, from_rg.exit_code, "{case}");
    }
}

#[tokio::test]
async fn a_file_made_after_a_search_is_found_by_the_next_one() {
    let dir = tree();
    let root = dir.path();
    let case = serde_json::json!({"pattern": "brand_new_token", "path": "src"});
    let (before, _) = run(root, &case, true, &[]).await;
    assert_eq!(before.match_count, 0);
    write(root, "src/added.rs", "fn brand_new_token() {}\n");
    let (after, ended) = run(root, &case, true, &[]).await;
    assert_eq!(ended, [Ok(())]);
    assert_eq!(
        after.match_count,
        1,
        "{}",
        String::from_utf8_lossy(&after.stdout)
    );
    // An edit of a file that is already listed is read at once: no file text is kept.
    write(root, "src/added.rs", "fn renamed() {}\n");
    let (edited, _) = run(root, &case, true, &[]).await;
    assert_eq!(edited.match_count, 0);
}
