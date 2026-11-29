//! Token counts for a call the provider never reported usage for.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

/// The `go-tokenizer` binary on `PATH`, looked up once per process.
static GO_TOKENIZER: LazyLock<Option<PathBuf>> = LazyLock::new(|| find_on_path("go-tokenizer"));

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The `go-tokenizer` binary, if one is installed.
pub(crate) fn go_tokenizer() -> Option<&'static Path> {
    GO_TOKENIZER.as_deref()
}

/// The go-tokenizer encoding for `model`. A model it has no vocabulary for
/// counts with `cl100k_base`.
pub(crate) fn encoding_for_model(model: &str) -> &'static str {
    let lower = model.to_ascii_lowercase();
    if lower.contains("deepseek") {
        return "deepseek";
    }
    if lower.contains("gemma") {
        return "gemma";
    }
    let Some(tail) = lower.split("claude").nth(1) else {
        return "cl100k_base";
    };
    let version: Vec<u32> = tail
        .split(['-', '.', '_', '@', ':', '/'])
        .filter(|p| matches!(p.len(), 1 | 2))
        .map_while(|p| p.parse().ok())
        .take(2)
        .collect();
    match version.as_slice() {
        [major, ..] if *major >= 5 => "claude_5",
        [4, minor] if *minor >= 7 => "claude_5",
        _ => "claude_4_5",
    }
}

/// Count `texts` with the tokenizer at `binary`. `None` when the binary fails
/// or answers with anything but one count per text.
pub(crate) fn count_with(binary: &Path, encoding: &str, texts: &[&str]) -> Option<Vec<u32>> {
    let mut command = Command::new(binary);
    command
        .args(["count", "--batch", "--encoding", encoding])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    xai_tty_utils::detach_std_command(&mut command);
    #[allow(clippy::disallowed_methods)] // Enrolled in the process scope on the next line.
    let mut child = command
        .spawn()
        .inspect_err(|e| tracing::warn!(error = %e, "go-tokenizer did not start"))
        .ok()?;
    // The scope kills the tokenizer if the process exits first.
    let _group = xai_tty_utils::global_process_scope()
        .enroll_std(&child)
        .inspect_err(|e| tracing::warn!(error = %e, "go-tokenizer is not in the process scope"))
        .ok();
    let mut stdin = child.stdin.take()?;
    let lines: Vec<String> = texts
        .iter()
        .map(|text| serde_json::to_string(text).unwrap_or_default())
        .collect();
    // Write from another thread: a large input fills the pipe before the
    // tokenizer drains it, and its answers fill the other pipe.
    let writer = std::thread::spawn(move || {
        for line in lines {
            if writeln!(stdin, "{line}").is_err() {
                return;
            }
        }
    });
    let counts: Vec<u32> = BufReader::new(child.stdout.take()?)
        .lines()
        .map_while(|line| line.ok()?.trim().parse().ok())
        .collect();
    let _ = writer.join();
    let status = child.wait().ok()?;
    if !status.success() || counts.len() != texts.len() {
        tracing::warn!(
            ?status,
            counts = counts.len(),
            texts = texts.len(),
            "go-tokenizer did not count every text"
        );
        return None;
    }
    Some(counts)
}

pub(crate) fn bytes_over_four(bytes: usize) -> u32 {
    u32::try_from(bytes / 4).unwrap_or(u32::MAX)
}

/// The text a provider tokenizes in a JSON request body: every string, keys
/// included, joined by newlines. Inline image and file data is left out: a
/// provider prices an image by its pixels, not its base64.
pub(crate) fn request_text(body: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return String::from_utf8_lossy(body).into_owned();
    };
    let mut out = String::new();
    collect_strings(&value, None, &mut out);
    out
}

fn collect_strings(value: &serde_json::Value, key: Option<&str>, out: &mut String) {
    match value {
        serde_json::Value::String(s) => {
            if key == Some("data") || s.starts_with("data:") {
                return;
            }
            out.push_str(s);
            out.push('\n');
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_strings(item, key, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                out.push_str(k);
                out.push('\n');
                collect_strings(v, Some(k), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "token_estimate_tests.rs"]
pub(crate) mod tests;
