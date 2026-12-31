//! Repeat reads through the shipped tool, with and without a history.

use std::path::Path;
use std::sync::Arc;

use tempfile::TempDir;

use super::history::ReadHistory;
use super::{ReadFileInput, ReadFileParams, ReadFileTool};
use crate::computer::local::LocalFs;
use crate::types::output::{ReadFileOutput, ToolOutput};
use crate::types::resources::{Cwd, FileSystem, Params, Resources, SharedResources};
use crate::types::tool_metadata::test_ctx;

fn resources(cwd: &Path) -> Resources {
    let mut resources = Resources::new();
    resources.insert(Cwd(cwd.to_path_buf()));
    resources.insert(FileSystem(Arc::new(LocalFs)));
    resources.insert(ReadHistory::default());
    resources
}

fn numbered(lines: usize) -> String {
    (1..=lines).map(|i| format!("line {i}\n")).collect()
}

async fn read(
    shared: &SharedResources,
    offset: Option<i64>,
    limit: Option<usize>,
) -> ReadFileOutput {
    let input = ReadFileInput {
        path: "a.txt".to_owned(),
        offset,
        limit,
    };
    xai_tool_runtime::Tool::run(&ReadFileTool, test_ctx(shared.clone()), input)
        .await
        .unwrap()
}

fn assert_full(output: &ReadFileOutput) {
    assert!(
        matches!(output, ReadFileOutput::FileContent(_)),
        "expected the text, got {output:?}"
    );
}

fn assert_notice(output: ReadFileOutput, lines: &str) {
    assert!(
        matches!(output, ReadFileOutput::AlreadyRead(_)),
        "expected the notice, got {output:?}"
    );
    let output = ToolOutput::ReadFile(output);
    assert!(!output.is_error());
    let prompt = output.to_prompt_format();
    assert_eq!(
        prompt,
        format!("You already read lines {lines} of a.txt; they have not changed.")
    );
}

#[tokio::test]
async fn the_same_section_is_returned_once() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(100)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, Some(30), Some(40)).await);
    assert_notice(read(&shared, Some(30), Some(40)).await, "30-69");
    assert_notice(read(&shared, Some(30), Some(40)).await, "30-69");
}

/// Reads of other sections in between, and a window that shifts by some lines, do not hide the repeat.
#[tokio::test]
async fn a_shifted_window_over_seen_lines_is_a_repeat() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(100)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, Some(30), Some(20)).await);
    assert_full(&read(&shared, Some(1), Some(5)).await);
    assert_full(&read(&shared, Some(45), Some(20)).await);
    assert_notice(read(&shared, Some(35), Some(25)).await, "35-59");
}

#[tokio::test]
async fn a_window_with_one_unseen_line_is_returned_whole() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(100)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, Some(30), Some(20)).await);
    let ReadFileOutput::FileContent(content) = read(&shared, Some(30), Some(21)).await else {
        panic!("a window with an unseen line must return the text");
    };
    assert_eq!(content.raw_output.lines().count(), 21);
}

#[tokio::test]
async fn an_edit_makes_only_the_changed_lines_readable_again() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("a.txt");
    std::fs::write(&path, numbered(100)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, None, None).await);
    std::fs::write(&path, numbered(100).replace("line 40\n", "changed\n")).unwrap();
    assert_notice(read(&shared, Some(1), Some(39)).await, "1-39");
    let ReadFileOutput::FileContent(content) = read(&shared, Some(35), Some(10)).await else {
        panic!("a changed section must return the text");
    };
    assert!(content.raw_output.contains("changed"));
    assert_notice(read(&shared, Some(35), Some(10)).await, "35-44");
}

#[tokio::test]
async fn a_new_history_returns_the_text_again() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(10)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, None, None).await);
    shared.lock().await.insert(ReadHistory::default());
    assert_full(&read(&shared, None, None).await);
}

#[tokio::test]
async fn without_a_history_every_read_returns_the_text() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(10)).unwrap();
    let mut resources = resources(tmp.path());
    resources.remove::<ReadHistory>();
    let shared = resources.into_shared();
    assert_full(&read(&shared, None, None).await);
    assert_full(&read(&shared, None, None).await);
}

/// Lines cut by the byte budget never reached the model, so they stay readable.
#[tokio::test]
async fn lines_cut_by_the_byte_budget_do_not_count_as_read() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(100)).unwrap();
    let mut resources = resources(tmp.path());
    resources.insert(Params(ReadFileParams {
        max_output_bytes: Some(100),
        ..Default::default()
    }));
    let shared = resources.into_shared();
    let ReadFileOutput::FileContent(first) = read(&shared, None, None).await else {
        panic!("the first read must return text");
    };
    let shown = first.raw_output.lines().count();
    assert!(shown < 100);
    assert_notice(read(&shared, None, None).await, &format!("1-{shown}"));
    assert_full(&read(&shared, Some(shown as i64), Some(2)).await);
}

#[tokio::test]
async fn a_window_past_the_end_is_never_a_repeat() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("a.txt"), numbered(10)).unwrap();
    let shared = resources(tmp.path()).into_shared();
    assert_full(&read(&shared, Some(50), Some(5)).await);
    assert_full(&read(&shared, Some(50), Some(5)).await);
}

async fn assert_repeats_get_the_notice<T>(tool: T, path_key: &str)
where
    T: xai_tool_runtime::Tool<Output = ReadFileOutput>,
    T::Args: serde::de::DeserializeOwned,
{
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("a.txt");
    std::fs::write(&path, numbered(100)).unwrap();
    let name = path.to_str().unwrap();
    let shared = resources(tmp.path()).into_shared();
    let args = serde_json::json!({path_key: name, "offset": 30, "limit": 20});
    let call = || {
        let args = serde_json::from_value(args.clone()).unwrap();
        tool.run(test_ctx(shared.clone()), args)
    };
    assert_full(&call().await.unwrap());
    let ReadFileOutput::AlreadyRead(notice) = call().await.unwrap() else {
        panic!("{path_key}: a repeat read must return the notice");
    };
    assert_eq!(
        notice,
        format!("You already read lines 30-49 of {name}; they have not changed.")
    );
    std::fs::write(&path, numbered(100).replace("line 40\n", "changed\n")).unwrap();
    assert_full(&call().await.unwrap());
}

#[tokio::test]
async fn every_read_tool_gives_the_notice() {
    use crate::implementations::{
        grok_build_concise::read_file::ReadFileConciseTool,
        grok_build_hashline::read_file::HashlineReadTool, opencode::read::ReadTool,
    };
    assert_repeats_get_the_notice(ReadFileTool, "target_file").await;
    assert_repeats_get_the_notice(ReadFileConciseTool, "target_file").await;
    assert_repeats_get_the_notice(HashlineReadTool, "target_file").await;
    assert_repeats_get_the_notice(ReadTool, "filePath").await;
}
