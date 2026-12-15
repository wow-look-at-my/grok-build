//! Mock language servers used by the LSP tests.

use std::ffi::OsStr;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// The first argument of a mock server process. The spec file path follows it.
const MOCK_FLAG: &str = "--xai-mock-lsp";

/// The command that starts a mock server: this test binary.
pub(super) fn mock_command() -> String {
    std::env::current_exe()
        .expect("current test binary")
        .to_string_lossy()
        .into_owned()
}

/// The arguments that make [`mock_command`] serve the mock `spec_path` names.
pub(super) fn mock_args(spec_path: &Path) -> Vec<String> {
    vec![
        MOCK_FLAG.to_string(),
        spec_path.to_string_lossy().into_owned(),
    ]
}

/// Runs before `main`. Without [`MOCK_FLAG`] it returns, and the test harness starts as usual.
#[ctor::ctor]
fn serve_mock_when_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(MOCK_FLAG)) {
        return;
    }
    let spec_path = PathBuf::from(args.next().expect("the mock flag needs a spec file path"));
    let spec = std::fs::read_to_string(&spec_path).expect("read the mock spec file");
    let dir = spec_path
        .parent()
        .expect("the spec file has a directory")
        .to_path_buf();
    Mock::new(&spec, dir).serve();
    std::process::exit(0);
}

/// Write the spec file of one mock. Side files of the mock go next to it.
fn write_spec(spec: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let spec_path = dir.path().join("mock_lsp.spec");
    std::fs::write(&spec_path, spec).unwrap();
    (dir, spec_path)
}

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.trim().eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    if length == 0 {
        return None;
    }
    let mut body = vec![0u8; length];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// One lock for the whole frame: a mock can also send from a second thread.
fn send_message(msg: &Value) {
    let body = msg.to_string();
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len());
    let _ = out.flush();
}

fn one_diagnostic(message: &str) -> Value {
    json!([{
        "range": {"start": {"line": 0, "character": 0},
                  "end": {"line": 0, "character": 1}},
        "severity": 1,
        "source": "mock",
        "message": message
    }])
}

fn publish(uri: &str, message: &str) {
    send_message(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {"uri": uri, "diagnostics": one_diagnostic(message)}
    }));
}

fn publish_at(uri: &str, message: &str, version: i64) {
    send_message(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {"uri": uri, "diagnostics": one_diagnostic(message), "version": version}
    }));
}

fn reply(msg: &Value, result: Value) {
    send_message(&json!({"jsonrpc": "2.0", "id": msg.get("id"), "result": result}));
}

fn reply_error(msg: &Value, code: i64, message: &str) {
    send_message(&json!({
        "jsonrpc": "2.0",
        "id": msg.get("id"),
        "error": {"code": code, "message": message}
    }));
}

fn notify(method: &str) {
    send_message(&json!({"jsonrpc": "2.0", "method": method, "params": null}));
}

fn ask(method: &str, params: Value, request_id: i64) {
    send_message(&json!({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}));
}

fn full_report(result_id: String, items: Value) -> Value {
    json!({"kind": "full", "resultId": result_id, "items": items})
}

fn doc_uri(msg: &Value) -> &str {
    msg.pointer("/params/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn doc_version(msg: &Value) -> i64 {
    msg.pointer("/params/textDocument/version")
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn is_open_or_change(method: Option<&str>) -> bool {
    matches!(
        method,
        Some("textDocument/didOpen" | "textDocument/didChange")
    )
}

/// The assertions of the suite read `True` and `False` in diagnostic messages.
fn flag(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Touch `name` in the directory of the document `msg` is about.
fn touch_beside_document(msg: &Value, name: &str) {
    let path = Path::new(doc_uri(msg).trim_start_matches("file://"));
    if let Some(dir) = path.parent() {
        std::fs::write(dir.join(name), "").expect("touch the marker file");
    }
}

fn pull_capabilities(inter_file_dependencies: bool) -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 2},
        "diagnosticProvider": {
            "interFileDependencies": inter_file_dependencies,
            "workspaceDiagnostics": false
        }
    })
}

struct Mock {
    kind: String,
    arg: u64,
    /// The directory of the spec file.
    dir: PathBuf,
    saves: u64,
    pulls: u64,
    revisions: u64,
    answered_refresh: bool,
}

impl Mock {
    fn new(spec: &str, dir: PathBuf) -> Self {
        let mut words = spec.split_whitespace();
        let kind = words.next().expect("the spec names a mock").to_string();
        let arg = words.next().map_or(0, |word| {
            word.parse().expect("the spec argument is a number")
        });
        Self {
            kind,
            arg,
            dir,
            saves: 0,
            pulls: 0,
            revisions: 0,
            answered_refresh: false,
        }
    }

    fn serve(&mut self) {
        let mut input = std::io::stdin().lock();
        while let Some(msg) = read_message(&mut input) {
            let method = msg.get("method").and_then(Value::as_str);
            match method {
                Some("initialize") => {
                    if !self.initialize(&msg) {
                        return;
                    }
                }
                Some("shutdown") => reply(&msg, Value::Null),
                Some("exit") => return,
                _ => self.handle(&msg, method),
            }
        }
    }

    /// Answers `initialize`. False means the server stops.
    fn initialize(&mut self, msg: &Value) -> bool {
        match self.kind.as_str() {
            "slow_init" => std::thread::sleep(Duration::from_millis(self.arg)),
            "init_failure" => {
                let counter_file = std::env::var_os("INIT_FAILURE_COUNTER_FILE")
                    .expect("INIT_FAILURE_COUNTER_FILE is set");
                let attempts = std::fs::read_to_string(&counter_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<u64>().ok())
                    .unwrap_or(0)
                    + 1;
                std::fs::write(&counter_file, attempts.to_string()).expect("write the counter");
                if attempts <= self.arg {
                    let message = format!("init failed on purpose after {} failures", self.arg);
                    reply_error(msg, -32603, &message);
                    return false;
                }
            }
            "file_watch" => self.dump(
                "initialize_caps.json",
                msg.pointer("/params/capabilities").unwrap_or(&Value::Null),
            ),
            _ => {}
        }
        reply(msg, json!({"capabilities": self.capabilities()}));
        true
    }

    fn capabilities(&self) -> Value {
        match self.kind.as_str() {
            "basic" => json!({
                "textDocumentSync": 1,
                "definitionProvider": true,
                "referencesProvider": true
            }),
            "slow_init" => json!({"textDocumentSync": 1, "definitionProvider": true}),
            "delayed" | "silent" | "init_failure" | "file_watch" => json!({"textDocumentSync": 1}),
            "incremental" => json!({"textDocumentSync": 2}),
            "pull" | "loads_late" | "diagnostic_refresh" | "push_and_pull"
            | "clean_then_silent" | "loads_after_quiet" | "slow_check" => pull_capabilities(true),
            "selective_pull" | "mid_analysis_pull" | "slow_pull" | "stale_clean_pull"
            | "partial_pull" => pull_capabilities(false),
            "save_text" => json!({
                "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": true}}
            }),
            "versioned_push"
            | "publishes_before_open"
            | "refresh_without_pull"
            | "pull_rejecting" => json!({"textDocumentSync": {"openClose": true, "change": 1}}),
            other => panic!("unknown mock language server: {other}"),
        }
    }

    fn dump(&self, name: &str, value: &Value) {
        std::fs::write(self.dir.join(name), value.to_string()).expect("write the dump file");
    }

    /// Count one pull and give the result id of its report.
    fn next_pull(&mut self) -> String {
        self.pulls += 1;
        format!("r-{}", self.pulls)
    }

    fn handle(&mut self, msg: &Value, method: Option<&str>) {
        let is_pull = method == Some("textDocument/diagnostic");
        let uri = doc_uri(msg);
        match self.kind.as_str() {
            "basic" => self.handle_basic(msg, method),
            "delayed" => {
                if method == Some("textDocument/didOpen") {
                    std::thread::sleep(Duration::from_secs(1));
                    send_message(&json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri,
                            "diagnostics": [{
                                "range": {
                                    "start": {"line": 0, "character": 0},
                                    "end": {"line": 0, "character": 5}
                                },
                                "severity": 1,
                                "source": "delayed",
                                "message": "delayed diagnostic after restart"
                            }]
                        }
                    }));
                }
            }
            "slow_init" => {
                if method == Some("textDocument/definition") {
                    reply(
                        msg,
                        json!([{
                            "uri": uri,
                            "range": {
                                "start": {"line": 1, "character": 0},
                                "end": {"line": 1, "character": 5}
                            }
                        }]),
                    );
                }
            }
            "init_failure" | "silent" => {}
            // Reports, as the diagnostic message, whether the `didChange` carried a `range`.
            "incremental" => match method {
                Some("textDocument/didOpen") => publish(uri, "opened"),
                Some("textDocument/didChange") => {
                    let range = msg
                        .pointer("/params/contentChanges/0/range")
                        .filter(|range| !range.is_null());
                    match range {
                        None => publish(uri, "changed without range"),
                        Some(range) => {
                            let at = |pointer: &str| {
                                range.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
                            };
                            let message = format!(
                                "changed with range {}:{}-{}:{}",
                                at("/start/line"),
                                at("/start/character"),
                                at("/end/line"),
                                at("/end/character")
                            );
                            publish(uri, &message);
                        }
                    }
                }
                _ => {}
            },
            // Never publishes. Its message reports what the client did.
            "pull" => {
                if method == Some("textDocument/didSave") {
                    self.saves += 1;
                } else if is_pull {
                    self.pulls += 1;
                    let previous = msg
                        .pointer("/params/previousResultId")
                        .and_then(Value::as_str)
                        .unwrap_or("None");
                    let message =
                        format!("pull #{} saves={} prev={previous}", self.pulls, self.saves);
                    reply(
                        msg,
                        full_report(format!("result-{}", self.pulls), one_diagnostic(&message)),
                    );
                }
            }
            // A document is clean unless its name says "broken".
            "selective_pull" => {
                if is_pull {
                    let items = if uri.contains("broken") {
                        one_diagnostic("pulled problem")
                    } else {
                        json!([])
                    };
                    reply(msg, full_report(self.next_pull(), items));
                }
            }
            // The second pull gets an empty report.
            "mid_analysis_pull" => {
                if is_pull {
                    let id = self.next_pull();
                    let items = if self.pulls == 2 {
                        json!([])
                    } else {
                        one_diagnostic(&format!("real problem {}", self.pulls))
                    };
                    reply(msg, full_report(id, items));
                }
            }
            // Every answer is slow and names the revision it was asked about.
            "slow_pull" => {
                if is_open_or_change(method) {
                    self.revisions += 1;
                } else if is_pull {
                    let id = self.next_pull();
                    let asked_about = self.revisions;
                    if self.pulls == 1 {
                        touch_beside_document(msg, FIRST_PULL_MARKER);
                    }
                    std::thread::sleep(Duration::from_millis(300));
                    let message = format!("pull {} answers revision {asked_about}", self.pulls);
                    reply(msg, full_report(id, one_diagnostic(&message)));
                }
            }
            "stale_clean_pull" => {
                if is_pull {
                    self.pulls += 1;
                    let previous = msg
                        .pointer("/params/previousResultId")
                        .and_then(Value::as_str);
                    let clean = full_report("clean".to_string(), json!([]));
                    if self.pulls == 1 {
                        reply(
                            msg,
                            full_report("r1".to_string(), one_diagnostic("the problem")),
                        );
                    } else if self.pulls == 2 {
                        touch_beside_document(msg, SECOND_PULL_MARKER);
                        std::thread::sleep(Duration::from_millis(300));
                        reply(msg, clean);
                    } else if previous == Some("clean") {
                        reply(msg, json!({"kind": "unchanged", "resultId": "clean"}));
                    } else {
                        reply(msg, clean);
                    }
                }
            }
            // Documents whose name contains "loud" get an error. The rest get no reply.
            "partial_pull" => {
                if is_pull && uri.contains("loud") {
                    reply(
                        msg,
                        full_report(self.next_pull(), one_diagnostic("loud problem")),
                    );
                }
            }
            "save_text" => {
                if method == Some("textDocument/didSave") {
                    let has_text = msg.pointer("/params/text").is_some_and(|t| !t.is_null());
                    publish(uri, &format!("saved with text={}", flag(has_text)));
                }
            }
            // The first answer is empty, and a notification says when the load is complete.
            "loads_late" => {
                if is_pull {
                    let id = self.next_pull();
                    if self.pulls == 1 {
                        reply(msg, full_report(id, json!([])));
                        notify("workspace/projectInitializationComplete");
                    } else {
                        reply(
                            msg,
                            full_report(id, one_diagnostic("found once the solution was loaded")),
                        );
                    }
                }
            }
            // The same, with a `workspace/diagnostic/refresh` request the client must answer.
            "diagnostic_refresh" => {
                if method.is_none() && msg.get("id").and_then(Value::as_i64) == Some(9001) {
                    self.answered_refresh = true;
                } else if is_pull {
                    let id = self.next_pull();
                    if self.pulls == 1 {
                        reply(msg, full_report(id, json!([])));
                        ask("workspace/diagnostic/refresh", Value::Null, 9001);
                    } else {
                        let message = format!("refresh answered={}", flag(self.answered_refresh));
                        reply(msg, full_report(id, one_diagnostic(&message)));
                    }
                }
            }
            // The report for an edit describes the text before it.
            "versioned_push" => {
                let version = doc_version(msg);
                match method {
                    Some("textDocument/didOpen") => {
                        publish_at(uri, &format!("verdict on version {version}"), version);
                    }
                    Some("textDocument/didChange") => {
                        let stale = version - 1;
                        publish_at(uri, &format!("stale verdict on version {stale}"), stale);
                    }
                    _ => {}
                }
            }
            // It publishes, and it answers a pull with a different, smaller set.
            "push_and_pull" => {
                if is_open_or_change(method) {
                    let message = format!(
                        "the check that only the push channel runs, pulls={}",
                        self.pulls
                    );
                    publish_at(uri, &message, doc_version(msg));
                } else if is_pull {
                    reply(msg, full_report(self.next_pull(), json!([])));
                }
            }
            "publishes_before_open" => {
                if method == Some("initialized") {
                    let uri = std::env::var("PREOPENED_URI").expect("PREOPENED_URI is set");
                    publish(&uri, "reported before the file was opened");
                }
            }
            "refresh_without_pull" => {
                if is_open_or_change(method) {
                    publish(uri, "a real problem");
                    ask("workspace/diagnostic/refresh", Value::Null, 9002);
                }
            }
            // The count goes to a file: a server that publishes is not one the client pulls from.
            "pull_rejecting" => {
                if is_pull {
                    self.pulls += 1;
                    std::fs::write(self.dir.join("pulls.txt"), self.pulls.to_string())
                        .expect("write the pull count");
                    reply_error(msg, -32601, "method not found");
                }
            }
            // One real problem, then clean answers, then no reply at all.
            "clean_then_silent" => {
                if is_pull {
                    let id = self.next_pull();
                    if self.pulls == 1 {
                        reply(msg, full_report(id, one_diagnostic("the real problem")));
                    } else if self.pulls <= 3 {
                        reply(msg, full_report(id, json!([])));
                    }
                }
            }
            // The first pull fails. The server then says it is ready and answers slowly.
            "loads_after_quiet" => {
                if is_pull {
                    let id = self.next_pull();
                    if self.pulls == 1 {
                        reply_error(msg, -32603, "still loading");
                        std::thread::sleep(Duration::from_millis(100));
                        notify("workspace/projectInitializationComplete");
                    } else {
                        std::thread::sleep(Duration::from_millis(250));
                        reply(
                            msg,
                            full_report(id, one_diagnostic("found once the solution was loaded")),
                        );
                    }
                }
            }
            // A pull gets an empty answer at once. The real error arrives later by push.
            "slow_check" => {
                if is_open_or_change(method) {
                    let uri = uri.to_string();
                    let version = doc_version(msg);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        publish_at(&uri, "an error only the check finds", version);
                    });
                } else if is_pull {
                    reply(msg, full_report(self.next_pull(), json!([])));
                }
            }
            "file_watch" => match method {
                Some("initialized") => ask(
                    "client/registerCapability",
                    json!({
                        "registrations": [{
                            "id": "nuget-dlls",
                            "method": "workspace/didChangeWatchedFiles",
                            "registerOptions": {
                                "watchers": [
                                    {
                                        "globPattern": {
                                            "baseUri": "file:///tmp/fake-nuget/packages",
                                            "pattern": "**/*.dll"
                                        }
                                    },
                                    {
                                        "globPattern": "**/*.{ts,tsx,js}"
                                    }
                                ]
                            }
                        }]
                    }),
                    100,
                ),
                Some("workspace/didChangeWatchedFiles") => {
                    self.dump("watched.json", msg.get("params").unwrap_or(&Value::Null));
                }
                None if msg.get("id").is_some() => self.dump("register_reply.json", msg),
                _ => {}
            },
            other => panic!("unknown mock language server: {other}"),
        }
    }

    fn handle_basic(&self, msg: &Value, method: Option<&str>) {
        let uri = doc_uri(msg);
        match method {
            Some("initialized" | "textDocument/didSave") => {}
            Some("textDocument/didOpen" | "textDocument/didChange") => send_message(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": uri,
                    "diagnostics": [
                        {
                            "range": {
                                "start": {"line": 0, "character": 5},
                                "end": {"line": 0, "character": 10}
                            },
                            "severity": 1,
                            "source": "mock",
                            "message": "mock error: undeclared variable"
                        },
                        {
                            "range": {
                                "start": {"line": 2, "character": 0},
                                "end": {"line": 2, "character": 15}
                            },
                            "severity": 2,
                            "source": "mock",
                            "message": "mock warning: unused import"
                        }
                    ]
                }
            })),
            Some("textDocument/definition") => reply(
                msg,
                json!([{
                    "uri": uri,
                    "range": {
                        "start": {"line": 10, "character": 0},
                        "end": {"line": 10, "character": 20}
                    }
                }]),
            ),
            Some("textDocument/references") => reply(
                msg,
                json!([
                    {
                        "uri": uri,
                        "range": {
                            "start": {"line": 5, "character": 0},
                            "end": {"line": 5, "character": 10}
                        }
                    },
                    {
                        "uri": uri,
                        "range": {
                            "start": {"line": 15, "character": 3},
                            "end": {"line": 15, "character": 13}
                        }
                    }
                ]),
            ),
            // Real servers answer requests they do not implement rather than
            // leaving the client hanging.
            _ if msg.get("id").is_some_and(|id| !id.is_null()) => {
                reply_error(msg, -32601, "Method not found");
            }
            _ => {}
        }
    }
}

pub(super) fn write_mock_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("basic")
}

/// Publishes one second after `didOpen`.
pub(super) fn write_delayed_diagnostics_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("delayed")
}

pub(super) fn write_init_failure_server() -> (tempfile::TempDir, PathBuf) {
    write_init_failure_server_n_times(3)
}

pub(super) fn write_slow_init_server(delay_ms: u64) -> (tempfile::TempDir, PathBuf) {
    write_spec(&format!("slow_init {delay_ms}"))
}

/// Fails `initialize` and exits that many times, counted in `INIT_FAILURE_COUNTER_FILE`.
pub(super) fn write_init_failure_server_n_times(
    failures_before_success: usize,
) -> (tempfile::TempDir, PathBuf) {
    write_spec(&format!("init_failure {failures_before_success}"))
}

/// A server that declares **incremental** sync (`textDocumentSync: 2`), like
/// Roslyn does.
pub(super) fn write_incremental_sync_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("incremental")
}

/// A Roslyn-shaped server: incremental sync, **no** save support, and
/// diagnostics served by pull only — it never publishes.
pub(super) fn write_pull_diagnostics_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("pull")
}

/// A pull server that answers honestly: a document is clean unless its name
/// says "broken".
pub(super) fn write_selective_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("selective_pull")
}

/// A pull server that answers the second pull with an empty report before
/// going back to reporting the problem.
pub(super) fn write_mid_analysis_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("mid_analysis_pull")
}

/// A pull server that takes its time.
pub(super) fn write_slow_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("slow_pull")
}

/// The file [`write_slow_pull_server`] touches once its first pull is in flight.
pub(super) const FIRST_PULL_MARKER: &str = "first-pull-started";

/// The file [`write_stale_clean_pull_server`] touches once its second pull is in flight.
pub(super) const SECOND_PULL_MARKER: &str = "second-pull-started";

/// A pull server whose "the file is clean now" answer arrives late, and which
/// then stands by it when asked again with its own result id.
pub(super) fn write_stale_clean_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("stale_clean_pull")
}

/// A pull server that answers for some documents and never replies for others
/// — the shape of a server that is working.
pub(super) fn write_partially_answering_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("partial_pull")
}

/// A server that accepts everything and never reports a diagnostic.
pub(super) fn write_silent_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("silent")
}

/// A server that asks for `didSave` **with** the document text, and reports
/// back whether it got it.
pub(super) fn write_save_with_text_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("save_text")
}

/// A pull server in the shape Roslyn has at session start: it answers before
/// it has loaded the solution, so its first answer is empty.
pub(super) fn write_loads_late_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("loads_late")
}

/// The same, but announced the way the specification provides for: a
/// `workspace/diagnostic/refresh` request, which the client has to answer.
pub(super) fn write_diagnostic_refresh_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("diagnostic_refresh")
}

/// A push server that names the revision it analyzed, and runs one behind:
/// the report for an edit describes the text before it.
pub(super) fn write_versioned_push_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("versioned_push")
}

/// rust-analyzer's shape: it publishes, *and* it answers
/// `textDocument/diagnostic` — but deliberately with a different, smaller
/// set.
pub(super) fn write_push_and_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("push_and_pull")
}

/// A server that publishes for a file before it has ever been told about it.
pub(super) fn write_publishes_before_open_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("publishes_before_open")
}

/// A push-only server that asks for a diagnostics refresh anyway.
pub(super) fn write_refresh_without_pull_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("refresh_without_pull")
}

/// A server that says nothing of its own accord and does not implement pull
/// diagnostics either.
pub(super) fn write_pull_rejecting_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("pull_rejecting")
}

/// Reports a real problem once, then answers "clean" twice, then stops
/// answering at all.
pub(super) fn write_clean_then_silent_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("clean_then_silent")
}

/// Roslyn's worst-case shape: asked for diagnostics before it has loaded the
/// solution, it does not answer at all.
pub(super) fn write_loads_after_going_quiet_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("loads_after_quiet")
}

/// rust-analyzer at its most dangerous: it answers a pull promptly.
pub(super) fn write_slow_check_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("slow_check")
}

/// A server that behaves like Roslyn on file watching.
pub(super) fn write_file_watch_server() -> (tempfile::TempDir, PathBuf) {
    write_spec("file_watch")
}
