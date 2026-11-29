// token_estimate_tests.rs holds tests for the go-tokenizer estimate.

use super::*;

#[test]
fn each_model_counts_with_its_own_vocabulary() {
    for (model, encoding) in [
        ("deepseek-chat", "deepseek"),
        ("openrouter/deepseek/deepseek-v4", "deepseek"),
        ("gemma-3-27b", "gemma"),
        ("claude-haiku-5-5", "claude_5"),
        ("claude-opus-5", "claude_5"),
        ("claude-opus-4-7", "claude_5"),
        ("anthropic/claude-opus-4.8", "claude_5"),
        ("claude-sonnet-4-6", "claude_4_5"),
        ("claude-haiku-4-5-20251001", "claude_4_5"),
        ("claude-3-7-sonnet", "claude_4_5"),
        ("grok-4", "cl100k_base"),
        ("gpt-5", "cl100k_base"),
    ] {
        assert_eq!(encoding_for_model(model), encoding, "{model}");
    }
}

#[test]
fn request_text_keeps_strings_and_drops_inline_data() {
    let body = serde_json::json!({
        "model": "m",
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hello"},
            {"type": "image", "source": {"type": "base64", "data": "QUJD"}},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
        ]}],
        "max_tokens": 10,
    });
    let text = request_text(&serde_json::to_vec(&body).unwrap());
    assert!(text.contains("hello"), "{text}");
    assert!(
        text.contains("messages"),
        "keys are text the provider reads: {text}"
    );
    assert!(
        !text.contains("QUJD"),
        "inline data is priced by pixels: {text}"
    );
    assert!(!text.contains("10"), "numbers are not text: {text}");
}

/// A stand-in for go-tokenizer, written to a directory of its own named after
/// the test.
#[cfg(unix)]
pub(crate) fn fake_tokenizer(test: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("fake-go-tokenizer-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("go-tokenizer");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Speaks the `count --batch` protocol: one JSON string per line in, one count
/// per line out. Each count is the length of its line.
#[cfg(unix)]
pub(crate) const LINE_LENGTH_TOKENIZER: &str =
    "#!/bin/sh\nwhile IFS= read -r line; do echo \"${#line}\"; done\n";

#[cfg(unix)]
#[test]
fn count_with_reads_one_count_per_text() {
    let binary = fake_tokenizer(
        "reads_one_count_per_text",
        "#!/bin/sh\n[ \"$1 $2 $3 $4\" = \"count --batch --encoding deepseek\" ] || exit 2\n\
         while IFS= read -r line; do echo \"${#line}\"; done\n",
    );
    let long = "x".repeat(200_000);
    let counts = count_with(&binary, "deepseek", &["ab", &long]).expect("counts");
    // Each line is the JSON string, quotes included.
    assert_eq!(counts, vec![4, 200_002]);
}

#[cfg(unix)]
#[test]
fn count_with_refuses_a_short_answer() {
    let binary = fake_tokenizer("short_answer", "#!/bin/sh\nread -r line; echo 1\n");
    assert_eq!(count_with(&binary, "cl100k_base", &["a", "b"]), None);
}

#[cfg(unix)]
#[test]
fn count_with_refuses_a_failed_run() {
    let binary = fake_tokenizer("failed_run", "#!/bin/sh\ncat >/dev/null; exit 1\n");
    assert_eq!(count_with(&binary, "cl100k_base", &["a"]), None);
}
