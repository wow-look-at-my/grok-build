//! The watch engine: the stored spec, the poller script, and the verdict of each poll.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::Value;

use super::expr::{self, Expr, ExprError, Scope};
use super::types::MonitorMode;

pub const DEFAULT_INTERVAL_S: u64 = 30;
pub const DEFAULT_POLL_TIMEOUT_S: u64 = 30;
pub const DEFAULT_MAX_CONSECUTIVE_ERRORS: u32 = 3;
pub const DEFAULT_STALE_AFTER_S: u64 = 3600;
pub const DEFAULT_STARTUP_CHECK_MS: u64 = 2000;
pub const MAX_STARTUP_CHECK_MS: u64 = 30_000;
/// Polls in a row that are not JSON end a `json_poll` watch.
pub const MAX_PARSE_ERRORS: u32 = 2;

const DETAIL_TAIL_CHARS: usize = 1500;
const SNAPSHOT_CHARS: usize = 2000;

/// The validated form of a monitor call. It is stored beside the output file,
/// so a pipeline that restarts and the completion message read the same rules.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WatchSpec {
    pub mode: MonitorMode,
    pub argv: Vec<String>,
    pub timeout_ms: u64,
    pub success_exit_codes: Vec<i32>,
    pub interval_s: u64,
    pub poll_timeout_s: u64,
    pub max_consecutive_errors: u32,
    /// Zero turns the staleness wake off.
    pub stale_after_s: u64,
    pub extract: BTreeMap<String, String>,
    pub done_when: Option<String>,
    pub fail_when: Option<String>,
    pub expect: Option<String>,
    pub expect_within_s: u64,
    pub done_regex: Option<String>,
    pub fail_regex: Option<String>,
    pub event_regex: Option<String>,
    pub done_exit_code: Option<i32>,
    pub ok_exit_codes: Vec<i32>,
    pub allow_empty_stdout: bool,
}

pub fn spec_path(output_file: &Path) -> PathBuf {
    output_file.with_extension("spec.json")
}

pub fn status_path(output_file: &Path) -> PathBuf {
    output_file.with_extension("status.json")
}

pub fn load_spec(output_file: &Path) -> Result<WatchSpec, String> {
    let path = spec_path(output_file);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read the watch spec {}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("cannot parse the watch spec {}: {e}", path.display()))
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max).collect();
    format!("...{tail}")
}

fn head_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}...")
}

// Commands

pub fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

fn quoted_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The argv as a person reads it: an argument is quoted only when it needs it.
pub fn display_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            let plain = !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c));
            if plain { arg.clone() } else { shell_quote(arg) }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const POLL_FUNCTION: &str = r#"d=$(mktemp -d "${TMPDIR:-/tmp}/watch.XXXXXX") || { echo "@@fatal cannot make a temporary directory"; exit 97; }
trap 'rm -rf "$d"' EXIT
trap 'exit 143' TERM INT HUP
n=0
poll() {
  rm -f "$d/to"
  ( exec __ARGV__ ) >"$d/out" 2>"$d/err" </dev/null &
  p=$!
  ( sleep __TIMEOUT__; : >"$d/to"; kill -TERM "$p"; sleep 2; kill -KILL "$p" ) >/dev/null 2>&1 &
  w=$!
  wait "$p"; c=$?
  kill "$w" >/dev/null 2>&1; wait "$w" >/dev/null 2>&1
  t=0; [ -e "$d/to" ] && t=1
  printf '@@poll %s %s %s ' "$n" "$c" "$t"
  if [ "$n" -gt 0 ] && cmp -s "$d/out" "$d/prev"; then printf '='; else
    printf 'b'; head -c 4194304 "$d/out" | base64 | tr -d '\n'; cp "$d/out" "$d/prev"
  fi
  printf ' e'; head -c 8192 "$d/err" | base64 | tr -d '\n'
  printf '\n'
  n=$((n+1))
}
"#;

fn poll_script(spec: &WatchSpec, tail: &str) -> String {
    let body = POLL_FUNCTION
        .replace("__ARGV__", &quoted_argv(&spec.argv))
        .replace("__TIMEOUT__", &spec.poll_timeout_s.to_string());
    format!("exec sh -c {}", shell_quote(&format!("{body}{tail}")))
}

/// Runs the command one time and prints one frame.
pub fn probe_command(spec: &WatchSpec) -> String {
    poll_script(spec, "poll\n")
}

/// Runs the command on the interval, and prints one frame for each run. The probe was poll zero, so the loop sleeps first.
pub fn loop_command(spec: &WatchSpec) -> String {
    let tail = format!("while :; do sleep {}; poll; done\n", spec.interval_s);
    poll_script(spec, &tail)
}

/// Runs the argv itself. A stream gets line buffering when `stdbuf` exists.
pub fn direct_command(spec: &WatchSpec) -> String {
    let argv = quoted_argv(&spec.argv);
    let script = if spec.mode == MonitorMode::LineStream {
        format!(
            "if command -v stdbuf >/dev/null 2>&1; then exec stdbuf -oL -eL {argv} </dev/null; fi\nexec {argv} </dev/null\n"
        )
    } else {
        format!("exec {argv} </dev/null\n")
    };
    format!("exec sh -c {}", shell_quote(&script))
}

// Frames

/// The result of one run of the polled command.
#[derive(Debug, Clone, PartialEq)]
pub struct PollFrame {
    pub seq: u64,
    pub exit_code: i32,
    pub timed_out: bool,
    /// `None` when the script saw the same bytes as on its previous poll.
    pub stdout: Option<Vec<u8>>,
    pub stderr: String,
}

pub fn parse_frame(line: &str) -> Result<PollFrame, String> {
    if let Some(message) = line.strip_prefix("@@fatal ") {
        return Err(format!("the poller stopped: {message}"));
    }
    let bad = || {
        format!(
            "the poller printed a line that is not a poll result: {}",
            head_chars(line, 300)
        )
    };
    let rest = line.strip_prefix("@@poll ").ok_or_else(bad)?;
    let mut fields = rest.split(' ');
    let mut next = || fields.next().ok_or_else(bad);
    let seq = next()?.parse::<u64>().map_err(|_| bad())?;
    let exit_code = next()?.parse::<i32>().map_err(|_| bad())?;
    let timed_out = match next()? {
        "0" => false,
        "1" => true,
        _ => return Err(bad()),
    };
    let decode = |text: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|_| bad())
    };
    let stdout = match next()? {
        "=" => None,
        field => Some(decode(field.strip_prefix('b').ok_or_else(bad)?)?),
    };
    let stderr = decode(next()?.strip_prefix('e').ok_or_else(bad)?)?;
    Ok(PollFrame {
        seq,
        exit_code,
        timed_out,
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// Splits a byte stream into whole lines. It does not shorten a line, because a frame is one long line.
#[derive(Default)]
pub struct RawLines {
    buffer: Vec<u8>,
}

impl RawLines {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.buffer.drain(..=end).collect();
            let text = String::from_utf8_lossy(&raw);
            let text = text.trim_end_matches(['\n', '\r']);
            if !text.is_empty() {
                lines.push(text.to_string());
            }
        }
        lines
    }

    pub fn flush(&mut self) -> Option<String> {
        let raw = std::mem::take(&mut self.buffer);
        let text = String::from_utf8_lossy(&raw).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

// Verdicts

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeKind {
    Done,
    Failed,
    SchemaError,
    ParseError,
    WatcherError,
    Stale,
    ExpectTimeout,
    Event,
}

impl WakeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Done => "DONE",
            Self::Failed => "FAILED",
            Self::SchemaError => "SCHEMA_ERROR",
            Self::ParseError => "PARSE_ERROR",
            Self::WatcherError => "WATCHER_ERROR",
            Self::Stale => "STALE",
            Self::ExpectTimeout => "EXPECT_TIMEOUT",
            Self::Event => "EVENT",
        }
    }

    pub fn ends_watch(self) -> bool {
        !matches!(self, Self::Stale | Self::ExpectTimeout | Self::Event)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Wake {
    pub kind: WakeKind,
    pub text: String,
}

impl Wake {
    fn new(kind: WakeKind, body: impl AsRef<str>) -> Self {
        Self {
            kind,
            text: format!("{}: {}", kind.label(), body.as_ref()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WatchState {
    pub polls: u64,
    pub consecutive_errors: u32,
    pub consecutive_parse_errors: u32,
    pub last_stdout: Option<Vec<u8>>,
    pub fingerprint: Option<u64>,
    pub started_at: u64,
    pub last_change_at: u64,
    pub last_poll_at: u64,
    pub stale_reported: bool,
    pub expect_met: bool,
    pub expect_reported: bool,
    pub extracted: serde_json::Map<String, Value>,
    pub conditions: BTreeMap<&'static str, bool>,
    pub last_error: Option<String>,
    pub lines: u64,
    pub last_line: Option<String>,
}

impl WatchState {
    pub fn started(now: u64) -> Self {
        Self {
            started_at: now,
            last_change_at: now,
            ..Self::default()
        }
    }
}

/// A spec with its expressions and regexes compiled.
pub struct Watch {
    pub spec: WatchSpec,
    extract: Vec<(String, Expr)>,
    assert_initial: Option<Expr>,
    done_when: Option<Expr>,
    fail_when: Option<Expr>,
    expect: Option<Expr>,
    done_regex: Option<regex::Regex>,
    fail_regex: Option<regex::Regex>,
    event_regex: Option<regex::Regex>,
}

fn compile_expr(field: &str, source: Option<&str>) -> Result<Option<Expr>, String> {
    source
        .map(|text| expr::parse(text).map_err(|e| format!("{field}: {e}")))
        .transpose()
}

fn compile_regex(field: &str, source: Option<&str>) -> Result<Option<regex::Regex>, String> {
    source
        .map(|text| regex::Regex::new(text).map_err(|e| format!("{field}: {e}")))
        .transpose()
}

fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn frame_detail(frame: &PollFrame, stdout: &[u8]) -> String {
    let mut detail = format!("exit code: {}", frame.exit_code);
    if frame.timed_out {
        detail.push_str(" (the poll timeout stopped the command)");
    }
    let stderr = frame.stderr.trim();
    if !stderr.is_empty() {
        detail.push_str(&format!(
            "\nstderr: {}",
            tail_chars(stderr, DETAIL_TAIL_CHARS)
        ));
    }
    let stdout = String::from_utf8_lossy(stdout);
    let stdout = stdout.trim();
    if !stdout.is_empty() {
        detail.push_str(&format!(
            "\nstdout: {}",
            tail_chars(stdout, DETAIL_TAIL_CHARS)
        ));
    }
    detail
}

impl Watch {
    pub fn new(spec: WatchSpec, assert_initial: Option<&str>) -> Result<Self, String> {
        let extract = spec
            .extract
            .iter()
            .map(|(name, source)| {
                expr::parse(source)
                    .map(|parsed| (name.clone(), parsed))
                    .map_err(|e| format!("extract.{name}: {e}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            extract,
            assert_initial: compile_expr("assert_initial", assert_initial)?,
            done_when: compile_expr("done_when", spec.done_when.as_deref())?,
            fail_when: compile_expr("fail_when", spec.fail_when.as_deref())?,
            expect: compile_expr("expect", spec.expect.as_deref())?,
            done_regex: compile_regex("done_regex", spec.done_regex.as_deref())?,
            fail_regex: compile_regex("fail_regex", spec.fail_regex.as_deref())?,
            event_regex: compile_regex("event_regex", spec.event_regex.as_deref())?,
            spec,
        })
    }

    fn snapshot(&self, state: &WatchState) -> String {
        if state.extracted.is_empty() {
            return String::new();
        }
        let text = Value::Object(state.extracted.clone()).to_string();
        format!("\nextracted: {}", head_chars(&text, SNAPSHOT_CHARS))
    }

    /// A poll that did not give a usable answer. The first poll has no budget.
    fn poll_error(
        &self,
        state: &mut WatchState,
        first: bool,
        message: String,
        frame: &PollFrame,
        stdout: &[u8],
    ) -> Option<Wake> {
        state.consecutive_errors += 1;
        state.last_error = Some(message.clone());
        if !first && state.consecutive_errors < self.spec.max_consecutive_errors {
            return None;
        }
        Some(Wake::new(
            WakeKind::WatcherError,
            format!(
                "{message}\n{} poll(s) in a row failed.\n{}",
                state.consecutive_errors,
                frame_detail(frame, stdout)
            ),
        ))
    }

    /// Judge one poll. `first` is the synchronous poll that runs before the watch is armed.
    pub fn poll(
        &self,
        state: &mut WatchState,
        frame: &PollFrame,
        now: u64,
        first: bool,
    ) -> Option<Wake> {
        state.polls += 1;
        state.last_poll_at = now;
        let stdout = match (&frame.stdout, &state.last_stdout) {
            (Some(bytes), _) => bytes.clone(),
            (None, Some(previous)) => previous.clone(),
            (None, None) => {
                return Some(Wake::new(
                    WakeKind::WatcherError,
                    "the poller reported unchanged output, and no earlier output is known",
                ));
            }
        };
        state.last_stdout = Some(stdout.clone());
        if frame.timed_out {
            let message = format!(
                "the command ran longer than poll_timeout_s ({} s)",
                self.spec.poll_timeout_s
            );
            return self.poll_error(state, first, message, frame, &stdout);
        }
        let wake = match self.spec.mode {
            MonitorMode::JsonPoll => self.json_poll(state, frame, &stdout, first),
            _ => self.command_poll(state, frame, &stdout, first),
        };
        if wake.is_some() {
            return wake;
        }
        if state.last_error.is_some() && state.consecutive_errors > 0 {
            return None;
        }
        self.overdue(state, &stdout, now)
    }

    fn json_poll(
        &self,
        state: &mut WatchState,
        frame: &PollFrame,
        stdout: &[u8],
        first: bool,
    ) -> Option<Wake> {
        if frame.exit_code != 0 {
            let message = format!("the command exited with code {}", frame.exit_code);
            return self.poll_error(state, first, message, frame, stdout);
        }
        let doc: Value = match serde_json::from_slice(stdout) {
            Ok(doc) => doc,
            Err(error) => {
                state.consecutive_errors += 1;
                state.consecutive_parse_errors += 1;
                let message = format!("the command's stdout is not JSON: {error}");
                state.last_error = Some(message.clone());
                let limit = MAX_PARSE_ERRORS.min(self.spec.max_consecutive_errors);
                if !first && state.consecutive_parse_errors < limit {
                    return None;
                }
                return Some(Wake::new(
                    WakeKind::ParseError,
                    format!("{message}\n{}", frame_detail(frame, stdout)),
                ));
            }
        };
        state.consecutive_errors = 0;
        state.consecutive_parse_errors = 0;
        state.last_error = None;

        let shape = || format!("\ndocument: {}", expr::describe_shape(&doc));
        let schema_error = |field: &str, error: ExprError| {
            Some(Wake::new(
                WakeKind::SchemaError,
                format!("{field}: {error}{}", shape()),
            ))
        };
        let mut scope = Scope::from([("$".to_string(), doc.clone())]);
        let mut extracted = serde_json::Map::new();
        for (name, parsed) in &self.extract {
            match expr::eval(parsed, &scope) {
                Ok(value) => {
                    extracted.insert(name.clone(), value);
                }
                Err(error) => return schema_error(&format!("extract.{name}"), error),
            }
        }
        for (name, value) in &extracted {
            scope.insert(name.clone(), value.clone());
        }
        state.extracted = extracted;

        // Every condition is evaluated on every poll, so a wrong key in one of them cannot hide behind another.
        let mut results = BTreeMap::new();
        let conditions: [(&'static str, &Option<Expr>); 4] = [
            ("assert_initial", &self.assert_initial),
            ("fail_when", &self.fail_when),
            ("done_when", &self.done_when),
            ("expect", &self.expect),
        ];
        for (field, parsed) in conditions {
            let Some(parsed) = parsed else { continue };
            if field == "assert_initial" && !first {
                continue;
            }
            match expr::eval_bool(parsed, &scope, field) {
                Ok(value) => {
                    results.insert(field, value);
                }
                Err(error) => return schema_error(field, error),
            }
        }
        state.conditions = results.clone();
        if results.get("assert_initial") == Some(&false) {
            return Some(Wake::new(
                WakeKind::SchemaError,
                format!("assert_initial is false{}{}", self.snapshot(state), shape()),
            ));
        }
        if results.get("fail_when") == Some(&true) {
            return Some(Wake::new(
                WakeKind::Failed,
                format!("fail_when is true{}", self.snapshot(state)),
            ));
        }
        if results.get("done_when") == Some(&true) {
            return Some(Wake::new(
                WakeKind::Done,
                format!("done_when is true{}", self.snapshot(state)),
            ));
        }
        if results.get("expect") == Some(&true) {
            state.expect_met = true;
        }
        None
    }

    fn command_poll(
        &self,
        state: &mut WatchState,
        frame: &PollFrame,
        stdout: &[u8],
        first: bool,
    ) -> Option<Wake> {
        let text = String::from_utf8_lossy(stdout);
        let done_exit = self.spec.done_exit_code == Some(frame.exit_code);
        if !done_exit && !self.spec.ok_exit_codes.contains(&frame.exit_code) {
            let message = format!(
                "the command exited with code {}, which is not in ok_exit_codes {:?}",
                frame.exit_code, self.spec.ok_exit_codes
            );
            return self.poll_error(state, first, message, frame, stdout);
        }
        let matching_line = |regex: &Option<regex::Regex>| {
            let regex = regex.as_ref()?;
            text.lines()
                .find(|line| regex.is_match(line))
                .map(str::to_string)
        };
        if let Some(line) = matching_line(&self.fail_regex) {
            return Some(Wake::new(
                WakeKind::Failed,
                format!("fail_regex matched: {}", head_chars(&line, 500)),
            ));
        }
        if let Some(line) = matching_line(&self.done_regex) {
            return Some(Wake::new(
                WakeKind::Done,
                format!("done_regex matched: {}", head_chars(&line, 500)),
            ));
        }
        if done_exit {
            return Some(Wake::new(
                WakeKind::Done,
                format!(
                    "the command exited with done_exit_code {}\n{}",
                    frame.exit_code,
                    frame_detail(frame, stdout)
                ),
            ));
        }
        let wants_text = self.done_regex.is_some() || self.fail_regex.is_some();
        if wants_text && !self.spec.allow_empty_stdout && text.trim().is_empty() {
            let message = "the command printed nothing on stdout, and allow_empty_stdout is false"
                .to_string();
            return self.poll_error(state, first, message, frame, stdout);
        }
        state.consecutive_errors = 0;
        state.last_error = None;
        None
    }

    /// The wakes of a watch that polls without error and still does not move.
    fn overdue(&self, state: &mut WatchState, stdout: &[u8], now: u64) -> Option<Wake> {
        let current = if state.extracted.is_empty() {
            fingerprint(stdout)
        } else {
            fingerprint(
                Value::Object(state.extracted.clone())
                    .to_string()
                    .as_bytes(),
            )
        };
        if state.fingerprint != Some(current) {
            state.fingerprint = Some(current);
            state.last_change_at = now;
            state.stale_reported = false;
        }
        let waited = now.saturating_sub(state.started_at);
        if self.expect.is_some()
            && !state.expect_met
            && !state.expect_reported
            && waited >= self.spec.expect_within_s
        {
            state.expect_reported = true;
            return Some(Wake::new(
                WakeKind::ExpectTimeout,
                format!(
                    "`{}` is still false {waited} s after the watch started. The watch continues.{}\nlast stdout: {}",
                    self.spec.expect.as_deref().unwrap_or_default(),
                    self.snapshot(state),
                    tail_chars(String::from_utf8_lossy(stdout).trim(), DETAIL_TAIL_CHARS)
                ),
            ));
        }
        let unchanged = now.saturating_sub(state.last_change_at);
        if self.spec.stale_after_s > 0
            && !state.stale_reported
            && unchanged >= self.spec.stale_after_s
        {
            state.stale_reported = true;
            return Some(Wake::new(
                WakeKind::Stale,
                format!(
                    "the observed state has not changed for {unchanged} s. The watch continues.{}\nlast stdout: {}",
                    self.snapshot(state),
                    tail_chars(String::from_utf8_lossy(stdout).trim(), DETAIL_TAIL_CHARS)
                ),
            ));
        }
        None
    }

    pub fn line(&self, state: &mut WatchState, line: &str, now: u64) -> Option<Wake> {
        state.lines += 1;
        state.last_line = Some(head_chars(line, 500));
        state.last_change_at = now;
        state.stale_reported = false;
        let hit = |regex: &Option<regex::Regex>| regex.as_ref().is_some_and(|r| r.is_match(line));
        if hit(&self.fail_regex) {
            return Some(Wake::new(
                WakeKind::Failed,
                format!("fail_regex matched: {}", head_chars(line, 500)),
            ));
        }
        if hit(&self.done_regex) {
            return Some(Wake::new(
                WakeKind::Done,
                format!("done_regex matched: {}", head_chars(line, 500)),
            ));
        }
        if hit(&self.event_regex) {
            return Some(Wake {
                kind: WakeKind::Event,
                text: head_chars(line, 500),
            });
        }
        None
    }

    /// The wake of a process that has printed nothing for `stale_after_s`.
    pub fn silence(&self, state: &mut WatchState, now: u64) -> Option<Wake> {
        let quiet = now.saturating_sub(state.last_change_at);
        if self.spec.stale_after_s == 0 || state.stale_reported || quiet < self.spec.stale_after_s {
            return None;
        }
        state.stale_reported = true;
        Some(Wake::new(
            WakeKind::Stale,
            format!("the command has printed nothing for {quiet} s. The watch continues."),
        ))
    }

    /// What the first poll saw. The tool result carries it, so the model reads real values before it waits on them.
    pub fn probe_report(&self, state: &WatchState, frame: &PollFrame, duration_ms: u128) -> String {
        let mut report = format!("poll 0: exit code {} in {duration_ms} ms", frame.exit_code);
        let stderr = frame.stderr.trim();
        if !stderr.is_empty() {
            report.push_str(&format!("\nstderr: {}", tail_chars(stderr, 500)));
        }
        let stdout = state.last_stdout.as_deref().unwrap_or_default();
        if self.spec.mode != MonitorMode::JsonPoll {
            let text = String::from_utf8_lossy(stdout);
            report.push_str(&format!(
                "\nstdout: {}",
                tail_chars(text.trim(), SNAPSHOT_CHARS)
            ));
            return report;
        }
        if let Ok(doc) = serde_json::from_slice::<Value>(stdout) {
            report.push_str(&format!("\ndocument: {}", expr::describe_shape(&doc)));
            if let Value::Object(map) = &doc {
                for (key, value) in map
                    .iter()
                    .filter(|(_, v)| v.is_array() || v.is_object())
                    .take(20)
                {
                    report.push_str(&format!("\n  {key}: {}", expr::describe_shape(value)));
                }
            }
        }
        report.push_str(&self.snapshot(state));
        for (field, value) in &state.conditions {
            report.push_str(&format!("\n{field}: {value}"));
        }
        report
    }

    pub fn status(&self, state: &WatchState, phase: &str, verdict: Option<&Wake>) -> Value {
        serde_json::json!({
            "mode": self.spec.mode,
            "command": display_command(&self.spec.argv),
            "phase": phase,
            "verdict": verdict.map(|w| w.text.clone()),
            "polls": state.polls,
            "lines": state.lines,
            "started_at_unix": state.started_at,
            "last_poll_at_unix": state.last_poll_at,
            "last_change_at_unix": state.last_change_at,
            "consecutive_errors": state.consecutive_errors,
            "last_error": state.last_error,
            "extracted": state.extracted,
            "conditions": state.conditions,
            "last_line": state.last_line,
        })
    }
}

/// Replace the status file in one step, so a reader never sees half of it.
pub async fn write_status(output_file: &Path, status: &Value) {
    let path = status_path(output_file);
    let temp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(status).unwrap_or_default();
    let written = async {
        tokio::fs::write(&temp, text).await?;
        tokio::fs::rename(&temp, &path).await
    };
    if let Err(error) = written.await {
        tracing::warn!(path = %path.display(), %error, "cannot write the watch status file");
    }
}

// ---------------------------------------------------------------------------
// The verdict of a watch whose process ended
// ---------------------------------------------------------------------------

fn ended_reason(exit_code: Option<i32>, signal: Option<&str>) -> String {
    match (signal, exit_code) {
        (Some(signal), _) => format!("signal {signal} stopped it"),
        (None, Some(code)) => format!("it exited with code {code}"),
        (None, None) => "it ended".to_string(),
    }
}

/// The verdict of a watch from how its process ended. `None` when no spec is stored for the output file.
pub fn completion_verdict(
    output_file: &Path,
    output: &str,
    exit_code: Option<i32>,
    signal: Option<&str>,
) -> Option<String> {
    let spec = load_spec(output_file).ok()?;
    let reason = ended_reason(exit_code, signal);
    let tail = || {
        let text = output.trim();
        if text.is_empty() {
            return "\nThe command printed no output.".to_string();
        }
        format!("\noutput tail:\n{}", tail_chars(text, SNAPSHOT_CHARS))
    };
    let timeout = if signal.is_some() && spec.timeout_ms > 0 {
        format!(" The watch timeout is {} s.", spec.timeout_ms / 1000)
    } else {
        String::new()
    };
    Some(match spec.mode {
        MonitorMode::WaitExit => {
            let success =
                signal.is_none() && exit_code.is_some_and(|c| spec.success_exit_codes.contains(&c));
            let label = if success { "DONE" } else { "FAILED" };
            format!("{label}: {reason}.{timeout}{}", tail())
        }
        MonitorMode::LineStream => {
            let watch = Watch::new(spec, None).ok()?;
            let mut state = WatchState::default();
            let verdict = output
                .lines()
                .filter_map(|line| watch.line(&mut state, line, 0))
                .find(|wake| wake.kind.ends_watch());
            match verdict {
                Some(wake) => wake.text,
                None => format!(
                    "STREAM_ENDED_WITHOUT_MATCH: the stream ended ({reason}) and no line matched done_regex or fail_regex.{timeout}{}",
                    tail()
                ),
            }
        }
        MonitorMode::JsonPoll | MonitorMode::CommandPoll => {
            let status = std::fs::read_to_string(status_path(output_file)).unwrap_or_default();
            format!(
                "WATCHER_ERROR: the poller ended ({reason}) before a condition matched.{timeout}\nlast status:\n{}",
                head_chars(&status, SNAPSHOT_CHARS)
            )
        }
    })
}

/// [`completion_verdict`] for a task that ended. The output file is the source, because a snapshot can carry a part of the output or none.
pub fn task_verdict(task: &crate::computer::types::TaskSnapshot) -> Option<String> {
    const MAX_BYTES: usize = 1024 * 1024;
    let output = match std::fs::read(&task.output_file) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(MAX_BYTES);
            String::from_utf8_lossy(bytes.get(start..).unwrap_or_default()).into_owned()
        }
        Err(_) => task.output.clone(),
    };
    completion_verdict(
        &task.output_file,
        &output,
        task.exit_code,
        task.signal.as_deref(),
    )
}

#[cfg(test)]
pub(crate) fn test_spec(mode: MonitorMode, argv: &[&str]) -> WatchSpec {
    WatchSpec {
        mode,
        argv: argv.iter().map(|a| (*a).to_string()).collect(),
        timeout_ms: 60_000,
        success_exit_codes: vec![0],
        interval_s: 1,
        poll_timeout_s: 5,
        max_consecutive_errors: DEFAULT_MAX_CONSECUTIVE_ERRORS,
        stale_after_s: 0,
        extract: BTreeMap::new(),
        done_when: None,
        fail_when: None,
        expect: None,
        expect_within_s: 0,
        done_regex: None,
        fail_regex: None,
        event_regex: None,
        done_exit_code: None,
        ok_exit_codes: vec![0],
        allow_empty_stdout: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN_LIST: &str = r#"{"id": 4217, "state": "sent", "runs": [
        {"number": 11, "status": "SUCCESS", "job": {"name": "compile"}},
        {"number": 12, "status": "SUCCESS", "job": {"name": "package"}}]}"#;

    fn frame(exit_code: i32, stdout: &str) -> PollFrame {
        PollFrame {
            seq: 0,
            exit_code,
            timed_out: false,
            stdout: Some(stdout.as_bytes().to_vec()),
            stderr: String::new(),
        }
    }

    fn json_watch(done_when: &str) -> Watch {
        let mut spec = test_spec(MonitorMode::JsonPoll, &["true"]);
        spec.done_when = Some(done_when.to_string());
        Watch::new(spec, None).unwrap()
    }

    /// A condition on a key that the document does not have. The first poll must refuse it.
    #[test]
    fn a_guessed_root_key_is_refused_on_the_first_poll() {
        let watch = json_watch("any($.entries, b => b.title == 'package' && b.status == 'SUCCESS')");
        let mut state = WatchState::started(0);
        let wake = watch
            .poll(&mut state, &frame(0, RUN_LIST), 0, true)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::SchemaError);
        assert!(
            wake.text.contains("key 'entries' does not exist"),
            "{}",
            wake.text
        );
        assert!(wake.text.contains("runs"), "{}", wake.text);
    }

    /// The array is empty when the watch arms, so the item keys cannot be checked yet. The first poll with an item checks them.
    #[test]
    fn a_guessed_item_key_ends_the_watch_on_the_first_item() {
        let watch = json_watch("any($.runs, b => b.title == 'package')");
        let mut state = WatchState::started(0);
        let empty = r#"{"id": 1, "runs": []}"#;
        assert_eq!(watch.poll(&mut state, &frame(0, empty), 0, true), None);
        let wake = watch
            .poll(&mut state, &frame(0, RUN_LIST), 30, false)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::SchemaError);
        assert!(wake.text.contains("job"), "{}", wake.text);
    }

    #[test]
    fn a_true_condition_on_the_first_poll_is_done() {
        let watch = json_watch(
            "any($.runs, b => b.job.name == 'package' && b.status == 'SUCCESS')",
        );
        let mut state = WatchState::started(0);
        let wake = watch
            .poll(&mut state, &frame(0, RUN_LIST), 0, true)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::Done);
    }

    #[test]
    fn fail_when_wins_and_assert_initial_refuses() {
        let mut spec = test_spec(MonitorMode::JsonPoll, &["true"]);
        spec.done_when = Some("$.state == 'sent'".to_string());
        spec.fail_when = Some("$.id == 4217".to_string());
        let watch = Watch::new(spec.clone(), None).unwrap();
        let wake = watch
            .poll(
                &mut WatchState::started(0),
                &frame(0, RUN_LIST),
                0,
                true,
            )
            .unwrap();
        assert_eq!(wake.kind, WakeKind::Failed);

        let watch = Watch::new(spec, Some("$.id == 7")).unwrap();
        let wake = watch
            .poll(
                &mut WatchState::started(0),
                &frame(0, RUN_LIST),
                0,
                true,
            )
            .unwrap();
        assert_eq!(wake.kind, WakeKind::SchemaError);
        assert!(
            wake.text.contains("assert_initial is false"),
            "{}",
            wake.text
        );
    }

    #[test]
    fn a_failing_command_is_refused_first_and_budgeted_later() {
        let watch = json_watch("$.done == true");
        let mut failing = frame(3, "");
        failing.stderr = "401 unauthorized".to_string();
        let wake = watch
            .poll(&mut WatchState::started(0), &failing, 0, true)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::WatcherError);
        assert!(wake.text.contains("401 unauthorized"), "{}", wake.text);

        let mut state = WatchState::started(0);
        let pending = frame(0, r#"{"done": false}"#);
        assert_eq!(watch.poll(&mut state, &pending, 0, true), None);
        assert_eq!(watch.poll(&mut state, &failing, 1, false), None);
        assert_eq!(watch.poll(&mut state, &failing, 2, false), None);
        assert_eq!(watch.poll(&mut state, &pending, 3, false), None);
        assert_eq!(state.consecutive_errors, 0, "a good poll resets the budget");
        assert_eq!(watch.poll(&mut state, &failing, 4, false), None);
        assert_eq!(watch.poll(&mut state, &failing, 5, false), None);
        let wake = watch.poll(&mut state, &failing, 6, false).unwrap();
        assert_eq!(wake.kind, WakeKind::WatcherError);
    }

    #[test]
    fn output_that_is_not_json_ends_the_watch_on_the_second_poll() {
        let watch = json_watch("$.done == true");
        let wake = watch
            .poll(&mut WatchState::started(0), &frame(0, "<html>"), 0, true)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::ParseError);

        let mut state = WatchState::started(0);
        assert_eq!(
            watch.poll(&mut state, &frame(0, r#"{"done": false}"#), 0, true),
            None
        );
        assert_eq!(watch.poll(&mut state, &frame(0, "<html>"), 1, false), None);
        let wake = watch
            .poll(&mut state, &frame(0, "<html>"), 2, false)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::ParseError);
    }

    #[test]
    fn an_unchanged_state_wakes_one_time_and_the_watch_continues() {
        let mut spec = test_spec(MonitorMode::JsonPoll, &["true"]);
        spec.done_when = Some("$.done == true".to_string());
        spec.stale_after_s = 100;
        spec.expect = Some("len($.items) > 0".to_string());
        spec.expect_within_s = 50;
        let watch = Watch::new(spec, None).unwrap();
        let mut state = WatchState::started(0);
        let pending = frame(0, r#"{"done": false, "items": []}"#);
        assert_eq!(watch.poll(&mut state, &pending, 0, true), None);
        assert_eq!(watch.poll(&mut state, &pending, 40, false), None);
        let wake = watch.poll(&mut state, &pending, 60, false).unwrap();
        assert_eq!(wake.kind, WakeKind::ExpectTimeout);
        assert!(!wake.kind.ends_watch());
        assert_eq!(watch.poll(&mut state, &pending, 90, false), None);
        let wake = watch.poll(&mut state, &pending, 120, false).unwrap();
        assert_eq!(wake.kind, WakeKind::Stale);
        assert_eq!(
            watch.poll(&mut state, &pending, 400, false),
            None,
            "one wake for each unchanged run"
        );
        let unchanged = PollFrame {
            stdout: None,
            ..pending
        };
        assert_eq!(watch.poll(&mut state, &unchanged, 430, false), None);
    }

    #[test]
    fn command_poll_reads_exit_codes_and_lines() {
        let mut spec = test_spec(MonitorMode::CommandPoll, &["true"]);
        spec.done_regex = Some("^state=COMPLETED".to_string());
        spec.fail_regex = Some("^state=FAILED".to_string());
        let watch = Watch::new(spec, None).unwrap();
        let mut state = WatchState::started(0);
        assert_eq!(
            watch.poll(&mut state, &frame(0, "state=RUNNING\n"), 0, true),
            None
        );
        let wake = watch.poll(&mut state, &frame(0, ""), 1, true).unwrap();
        assert_eq!(
            wake.kind,
            WakeKind::WatcherError,
            "empty stdout is an error for a regex watch"
        );
        let wake = watch
            .poll(&mut state, &frame(2, "state=RUNNING\n"), 2, true)
            .unwrap();
        assert_eq!(
            wake.kind,
            WakeKind::WatcherError,
            "an exit code outside ok_exit_codes is an error"
        );
        let wake = watch
            .poll(&mut state, &frame(0, "x\nstate=FAILED\n"), 3, false)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::Failed);
        let wake = watch
            .poll(&mut state, &frame(0, "state=COMPLETED\n"), 4, false)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::Done);

        let mut spec = test_spec(MonitorMode::CommandPoll, &["test", "-e", "/x"]);
        spec.done_exit_code = Some(0);
        spec.ok_exit_codes = vec![1];
        let watch = Watch::new(spec, None).unwrap();
        assert_eq!(
            watch.poll(&mut WatchState::started(0), &frame(1, ""), 0, true),
            None
        );
        let wake = watch
            .poll(&mut WatchState::started(0), &frame(0, ""), 0, true)
            .unwrap();
        assert_eq!(wake.kind, WakeKind::Done);
    }

    #[test]
    fn the_poller_script_frames_a_real_command() {
        let run = |spec: &WatchSpec| {
            let output = std::process::Command::new("sh")
                .args(["-c", &probe_command(spec)])
                .output()
                .unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            parse_frame(text.trim()).unwrap_or_else(|e| panic!("{e}: {text:?}"))
        };
        let spec = test_spec(
            MonitorMode::CommandPoll,
            &["sh", "-c", "echo it's out; echo err >&2; exit 3"],
        );
        let frame = run(&spec);
        assert_eq!(frame.exit_code, 3);
        assert!(!frame.timed_out);
        assert_eq!(frame.stdout.as_deref(), Some(b"it's out\n".as_slice()));
        assert_eq!(frame.stderr, "err\n");

        let frame = run(&test_spec(
            MonitorMode::CommandPoll,
            &["no-such-command-for-this-test"],
        ));
        assert_eq!(frame.exit_code, 127);
        assert!(!frame.stderr.is_empty());

        let mut slow = test_spec(MonitorMode::CommandPoll, &["sleep", "30"]);
        slow.poll_timeout_s = 1;
        let frame = run(&slow);
        assert!(frame.timed_out);
    }

    #[test]
    fn a_line_that_is_not_a_frame_is_an_error() {
        assert!(parse_frame("@@fatal cannot make a temporary directory").is_err());
        assert!(parse_frame("sh: 1: mktemp: not found").is_err());
        assert!(parse_frame("@@poll 0 0 0 bnot-base64! e").is_err());
        let same = parse_frame("@@poll 4 0 0 = e").unwrap();
        assert_eq!(same.stdout, None);
        assert_eq!(same.seq, 4);
    }

    #[test]
    fn the_verdict_of_an_ended_watch_follows_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let output_file = dir.path().join("monitor-x.log");
        let store = |spec: &WatchSpec| {
            std::fs::write(
                spec_path(&output_file),
                serde_json::to_string(spec).unwrap(),
            )
            .unwrap();
        };
        assert_eq!(completion_verdict(&output_file, "", Some(0), None), None);

        store(&test_spec(MonitorMode::WaitExit, &["make"]));
        let done = completion_verdict(&output_file, "built\n", Some(0), None).unwrap();
        assert!(done.starts_with("DONE: it exited with code 0"), "{done}");
        assert!(done.contains("built"), "{done}");
        let failed = completion_verdict(&output_file, "", Some(2), None).unwrap();
        assert!(
            failed.starts_with("FAILED: it exited with code 2"),
            "{failed}"
        );
        let killed = completion_verdict(&output_file, "", None, Some("SIGKILL")).unwrap();
        assert!(killed.starts_with("FAILED: signal SIGKILL"), "{killed}");

        let mut stream = test_spec(MonitorMode::LineStream, &["tail"]);
        stream.done_regex = Some("ready".to_string());
        store(&stream);
        let matched =
            completion_verdict(&output_file, "boot\nserver ready\n", Some(0), None).unwrap();
        assert!(
            matched.starts_with("DONE: done_regex matched: server ready"),
            "{matched}"
        );
        let ended = completion_verdict(&output_file, "boot\n", Some(255), None).unwrap();
        assert!(ended.starts_with("STREAM_ENDED_WITHOUT_MATCH"), "{ended}");

        store(&test_spec(MonitorMode::JsonPoll, &["x"]));
        let poller = completion_verdict(&output_file, "", None, Some("SIGTERM")).unwrap();
        assert!(
            poller.starts_with("WATCHER_ERROR: the poller ended"),
            "{poller}"
        );
    }
}
