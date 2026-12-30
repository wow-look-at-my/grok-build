// types.rs holds LINE_TRUNCATION_LIMIT.

use std::collections::BTreeMap;

use super::watch::{
    DEFAULT_INTERVAL_S, DEFAULT_MAX_CONSECUTIVE_ERRORS, DEFAULT_POLL_TIMEOUT_S,
    DEFAULT_STALE_AFTER_S, DEFAULT_STARTUP_CHECK_MS, MAX_STARTUP_CHECK_MS, Watch, WatchSpec,
};

/// Max characters per individual stdout line before truncation.
pub const LINE_TRUNCATION_LIMIT: usize = 500;

/// Max characters per batched event (multiple lines joined).
pub const BATCH_TRUNCATION_LIMIT: usize = 3_000;

/// Raw stdout buffer cap in bytes.
pub const BUFFER_CAP_BYTES: usize = 1_048_576; // 1 MB

/// Debounce window for batching concurrent stdout lines (ms).
pub const DEBOUNCE_MS: u64 = 200;

/// Token bucket capacity.
pub const RATE_LIMIT_CAPACITY: u32 = 10;

/// Token bucket refill interval in milliseconds.
pub const RATE_LIMIT_REFILL_MS: u64 = 2_000;

/// Auto-kill after this many ms of continuous rate-limit violations.
pub const AUTO_KILL_THRESHOLD_MS: u64 = 30_000;

/// Default monitor timeout (non-persistent). 10 hours to avoid short
/// unexpected cutoffs for monitors the model starts without an explicit deadline.
pub const DEFAULT_TIMEOUT_MS: u64 = 36_000_000; // 10 hours

/// Maximum monitor timeout.
pub const MAX_TIMEOUT_MS: u64 = 36_000_000; // 10 hours

/// Max result size for the tool_result response.
pub const MAX_RESULT_SIZE_CHARS: usize = 10_000;

fn default_timeout_ms() -> Option<u64> {
    Some(DEFAULT_TIMEOUT_MS)
}

/// How the tool watches the command. Each mode owns its polling, its error handling and its wakes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MonitorMode {
    /// Run a command that blocks until the thing is done. One wake, when it exits.
    WaitExit,
    /// Run a command that prints JSON, on an interval, and test conditions on the document.
    JsonPoll,
    /// Run a command that prints text, on an interval, and test its lines and exit code.
    CommandPoll,
    /// Run one long command and test each line it prints.
    LineStream,
}

impl MonitorMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::WaitExit => "wait_exit",
            Self::JsonPoll => "json_poll",
            Self::CommandPoll => "command_poll",
            Self::LineStream => "line_stream",
        }
    }

    pub fn polls(self) -> bool {
        matches!(self, Self::JsonPoll | Self::CommandPoll)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct MonitorInput {
    #[schemars(
        description = "wait_exit: argv blocks until the thing is done (a native waiter such as `gh run watch` or `kubectl wait`, or a build); one wake when it exits. Prefer it when such a command exists. json_poll: argv prints JSON; the tool runs it every interval_s and tests done_when / fail_when. command_poll: argv prints text; the tool runs it every interval_s and tests done_regex / fail_regex / done_exit_code. line_stream: argv runs for a long time (`tail -F`, a log follower); the tool tests each line against done_regex / fail_regex / event_regex."
    )]
    pub mode: MonitorMode,

    #[schemars(
        description = "The program and its arguments, run directly with no shell. The tool captures stdout, stderr and the exit code itself, so do not redirect or discard them. In json_poll and command_poll this is ONE check that exits; the tool repeats it. Never pass a loop."
    )]
    pub argv: Vec<String>,

    #[serde(default)]
    #[schemars(
        description = "json_poll, required. The watch ends with DONE when this is true. Expression over the JSON document `$` and the `extract` names. Paths: `$.key.sub`, `$.list[0]`. Operators: == != < <= > >= in && || !. Functions: any(list, x => cond), all(list, x => cond), count(list, x => cond), map(list, x => value), len(v), has(object, 'key'), matches(string, 'regex'). A key that does not exist is an error that ends the watch and lists the real keys; use has() for a key that is absent on purpose. Example: any($.jobs, j => j.name == 'package' && j.status == 'SUCCESS')"
    )]
    pub done_when: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "json_poll. The watch ends with FAILED when this is true. Same language as done_when. Put every failure signal here."
    )]
    pub fail_when: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "json_poll. Must be true on the first poll, or the watch is not armed. Use it to prove the command returned the object you mean, for example `$.id == 4217`."
    )]
    pub assert_initial: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "json_poll. Name -> expression. Each value is shown in the first-poll report, kept in the status file, usable by name in the conditions, and compared between polls for staleness. Example: {\"jobs\": \"map($.jobs, j => [j.name, j.status])\"}"
    )]
    pub extract: Option<BTreeMap<String, String>>,

    #[serde(default)]
    #[schemars(
        description = "json_poll. A condition that must become true within expect_within_s, or you get one EXPECT_TIMEOUT wake. Catches a filter that never matches, for example `any($.jobs, j => j.name == 'package')`."
    )]
    pub expect: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "json_poll. Seconds that `expect` may stay false. Required with expect."
    )]
    pub expect_within_s: Option<u64>,

    #[serde(default)]
    #[schemars(
        description = "command_poll, line_stream. Regex tested on each line. A match ends the watch with DONE."
    )]
    pub done_regex: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "command_poll, line_stream. Regex tested on each line. A match ends the watch with FAILED."
    )]
    pub fail_regex: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "line_stream. Regex tested on each line. Each match wakes you and the watch continues. Keep it selective: a flood of matches stops the watch."
    )]
    pub event_regex: Option<String>,

    #[serde(default)]
    #[schemars(
        description = "command_poll. The watch ends with DONE when the command exits with this code. Needs ok_exit_codes for the codes that mean `not yet`."
    )]
    pub done_exit_code: Option<i32>,

    #[serde(default)]
    #[schemars(
        description = "command_poll. Exit codes that mean the command worked and the thing is not done yet. Default [0]. Any other code counts as a failed poll."
    )]
    pub ok_exit_codes: Option<Vec<i32>>,

    #[serde(
        default,
        deserialize_with = "crate::types::schema::deserialize_lenient_bool"
    )]
    #[schemars(
        description = "command_poll. With a regex, a poll that prints nothing counts as a failed poll unless this is true."
    )]
    pub allow_empty_stdout: bool,

    #[serde(default)]
    #[schemars(description = "json_poll, command_poll. Seconds between polls. Default 30.")]
    pub interval_s: Option<u64>,

    #[serde(default)]
    #[schemars(
        description = "json_poll, command_poll. Seconds one run of argv may take before it is stopped and counted as a failed poll. Default 30."
    )]
    pub poll_timeout_s: Option<u64>,

    #[serde(default)]
    #[schemars(
        description = "json_poll, command_poll. Failed polls in a row that end the watch with WATCHER_ERROR. Default 3. The first poll has no budget: it must work."
    )]
    pub max_consecutive_errors: Option<u32>,

    #[serde(default)]
    #[schemars(
        description = "Seconds without change before one STALE wake. Polls: the observed state did not change (default 3600, 0 = off). wait_exit and line_stream: the command printed nothing (default off)."
    )]
    pub stale_after_s: Option<u64>,

    #[serde(default)]
    #[schemars(
        description = "wait_exit, line_stream. The tool waits this long before it answers. A command that exits in that time is reported in the tool result, so a bad flag or a login error is not armed. Default 2000, max 30000."
    )]
    pub startup_check_ms: Option<u64>,

    #[serde(default)]
    #[schemars(
        description = "wait_exit. Exit codes that mean DONE. Default [0]. Any other exit is FAILED."
    )]
    pub success_exit_codes: Option<Vec<i32>>,

    /// Short human-readable description of what you are monitoring (shown in every notification).
    #[schemars(
        description = "Short human-readable description of what you are monitoring (shown in every notification)."
    )]
    pub description: String,

    /// Kill the monitor after this deadline (ms). Ignored when persistent is true.
    /// Default: 36000000 (10 hr). Max: 36000000 (10 hr).
    #[serde(default = "default_timeout_ms")]
    #[schemars(
        description = "Kill the monitor after this deadline (ms). Default: 36000000 (10 hr). Max: 36000000 (10 hr).",
        default = "default_timeout_ms"
    )]
    pub timeout_ms: Option<u64>,

    /// Run for the lifetime of the session (no timeout). Use for session-length watches.
    /// Stop with kill_command_or_subagent.
    #[serde(
        default,
        deserialize_with = "crate::types::schema::deserialize_lenient_bool"
    )]
    #[schemars(
        description = "Run for the lifetime of the session (no timeout).${%- if tools.by_kind.kill_task_action %} Stop with ${{ tools.by_kind.kill_task_action }}.${%- endif %}"
    )]
    pub persistent: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MonitorOutput {
    /// ID of the background monitor task (used with kill_command_or_subagent to cancel).
    pub task_id: String,
    /// Timeout deadline in milliseconds. 0 when persistent.
    pub timeout_ms: u64,
    /// Whether the monitor runs until kill_command_or_subagent or session end.
    pub persistent: bool,
    #[serde(default)]
    pub status: MonitorStatus,
    /// What the first check observed.
    #[serde(default)]
    pub report: String,
    /// A JSON file the watch rewrites on every poll.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_file: Option<String>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MonitorStatus {
    /// The first check passed and the watch runs in the background.
    #[default]
    Armed,
    /// The condition was already true. No background task runs.
    Done,
    /// The failure condition was already true. No background task runs.
    Failed,
}

impl xai_tool_runtime::ToolOutput for MonitorOutput {}

#[derive(thiserror::Error, Debug)]
pub enum MonitorError {
    #[error("persistent must be true when timeout_ms exceeds {MAX_TIMEOUT_MS}ms")]
    TimeoutExceedsMax,
    #[error("{0}")]
    Invalid(String),
}

const RESERVED_NAMES: [&str; 11] = [
    "true", "false", "null", "in", "any", "all", "count", "map", "len", "has", "matches",
];

impl MonitorInput {
    /// The startup wait of a `wait_exit` or `line_stream` watch.
    pub fn resolved_startup_check_ms(&self) -> u64 {
        self.startup_check_ms.unwrap_or(DEFAULT_STARTUP_CHECK_MS)
    }

    /// Check the call against its mode and compile every expression and regex.
    /// A field that the mode does not read is an error, so an ignored condition cannot look armed.
    pub fn to_watch(&self) -> Result<Watch, MonitorError> {
        self.validate()?;
        let invalid = |message: String| Err(MonitorError::Invalid(message));
        let mode = self.mode;
        if self
            .argv
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            return invalid("argv must name a program".to_string());
        }

        use MonitorMode::{CommandPoll, JsonPoll, LineStream, WaitExit};
        let polls: &[MonitorMode] = &[JsonPoll, CommandPoll];
        let lines: &[MonitorMode] = &[CommandPoll, LineStream];
        let fields: [(&str, bool, &[MonitorMode]); 17] = [
            ("done_when", self.done_when.is_some(), &[JsonPoll]),
            ("fail_when", self.fail_when.is_some(), &[JsonPoll]),
            ("assert_initial", self.assert_initial.is_some(), &[JsonPoll]),
            ("extract", self.extract.is_some(), &[JsonPoll]),
            ("expect", self.expect.is_some(), &[JsonPoll]),
            (
                "expect_within_s",
                self.expect_within_s.is_some(),
                &[JsonPoll],
            ),
            ("done_regex", self.done_regex.is_some(), lines),
            ("fail_regex", self.fail_regex.is_some(), lines),
            ("event_regex", self.event_regex.is_some(), &[LineStream]),
            (
                "done_exit_code",
                self.done_exit_code.is_some(),
                &[CommandPoll],
            ),
            (
                "ok_exit_codes",
                self.ok_exit_codes.is_some(),
                &[CommandPoll],
            ),
            (
                "allow_empty_stdout",
                self.allow_empty_stdout,
                &[CommandPoll],
            ),
            ("interval_s", self.interval_s.is_some(), polls),
            ("poll_timeout_s", self.poll_timeout_s.is_some(), polls),
            (
                "max_consecutive_errors",
                self.max_consecutive_errors.is_some(),
                polls,
            ),
            (
                "startup_check_ms",
                self.startup_check_ms.is_some(),
                &[WaitExit, LineStream],
            ),
            (
                "success_exit_codes",
                self.success_exit_codes.is_some(),
                &[WaitExit],
            ),
        ];
        for (name, set, modes) in fields {
            if set && !modes.contains(&mode) {
                let allowed: Vec<&str> = modes.iter().map(|m| m.name()).collect();
                return invalid(format!(
                    "{name} is not read in mode {}. It belongs to: {}",
                    mode.name(),
                    allowed.join(", ")
                ));
            }
        }

        match mode {
            JsonPoll if self.done_when.is_none() => {
                return invalid("json_poll needs done_when".to_string());
            }
            CommandPoll if self.done_regex.is_none() && self.done_exit_code.is_none() => {
                return invalid("command_poll needs done_regex or done_exit_code".to_string());
            }
            LineStream
                if self.done_regex.is_none()
                    && self.fail_regex.is_none()
                    && self.event_regex.is_none() =>
            {
                return invalid(
                    "line_stream needs done_regex, fail_regex or event_regex".to_string(),
                );
            }
            _ => {}
        }
        if self.expect.is_some() != self.expect_within_s.is_some() {
            return invalid("expect and expect_within_s go together".to_string());
        }
        if let Some(code) = self.done_exit_code {
            let Some(ok) = &self.ok_exit_codes else {
                return invalid(
                    "done_exit_code needs ok_exit_codes: the exit codes that mean `not yet`"
                        .to_string(),
                );
            };
            if ok.contains(&code) {
                return invalid(format!(
                    "exit code {code} is in both done_exit_code and ok_exit_codes"
                ));
            }
        }
        for (name, value) in [
            ("interval_s", self.interval_s),
            ("poll_timeout_s", self.poll_timeout_s),
            (
                "max_consecutive_errors",
                self.max_consecutive_errors.map(u64::from),
            ),
        ] {
            if value == Some(0) {
                return invalid(format!("{name} must be at least 1"));
            }
        }
        if self.resolved_startup_check_ms() > MAX_STARTUP_CHECK_MS {
            return invalid(format!(
                "startup_check_ms is at most {MAX_STARTUP_CHECK_MS}"
            ));
        }
        let extract = self.extract.clone().unwrap_or_default();
        for name in extract.keys() {
            let identifier = name.chars().all(|c| c.is_alphanumeric() || c == '_')
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '_');
            if !identifier || RESERVED_NAMES.contains(&name.as_str()) {
                return invalid(format!(
                    "extract name '{name}' must be an identifier that is not a keyword or a function"
                ));
            }
        }

        let default_stale = if mode.polls() {
            DEFAULT_STALE_AFTER_S
        } else {
            0
        };
        let spec = WatchSpec {
            mode,
            argv: self.argv.clone(),
            timeout_ms: self.resolved_timeout_ms(),
            success_exit_codes: self.success_exit_codes.clone().unwrap_or_else(|| vec![0]),
            interval_s: self.interval_s.unwrap_or(DEFAULT_INTERVAL_S),
            poll_timeout_s: self.poll_timeout_s.unwrap_or(DEFAULT_POLL_TIMEOUT_S),
            max_consecutive_errors: self
                .max_consecutive_errors
                .unwrap_or(DEFAULT_MAX_CONSECUTIVE_ERRORS),
            stale_after_s: self.stale_after_s.unwrap_or(default_stale),
            extract,
            done_when: self.done_when.clone(),
            fail_when: self.fail_when.clone(),
            expect: self.expect.clone(),
            expect_within_s: self.expect_within_s.unwrap_or(0),
            done_regex: self.done_regex.clone(),
            fail_regex: self.fail_regex.clone(),
            event_regex: self.event_regex.clone(),
            done_exit_code: self.done_exit_code,
            ok_exit_codes: self.ok_exit_codes.clone().unwrap_or_else(|| vec![0]),
            allow_empty_stdout: self.allow_empty_stdout,
        };
        Watch::new(spec, self.assert_initial.as_deref()).map_err(MonitorError::Invalid)
    }

    /// Validate input constraints.
    pub fn validate(&self) -> Result<(), MonitorError> {
        let persistent = self.persistent;
        if let Some(timeout) = self.timeout_ms
            && !persistent
            && timeout > MAX_TIMEOUT_MS
        {
            return Err(MonitorError::TimeoutExceedsMax);
        }
        Ok(())
    }

    /// Resolved timeout in milliseconds (0 for persistent / no-deadline monitors).
    pub fn resolved_timeout_ms(&self) -> u64 {
        if self.persistent {
            0
        } else {
            self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)
        }
    }
}

// Mid-turn monitor event buffer

/// A monitor event notification to be surfaced as a `<system-reminder>` mid-turn.
#[derive(Debug, Clone)]
pub struct MonitorEventNotification {
    pub task_id: String,
    pub event_text: String,
    /// Session that owns the monitor which produced this event. In leader mode every session shares one [`MonitorEventBuffer`], so the drain sites
    /// filter on this to avoid surfacing one session's monitor events inside another session's turn. `None` for legacy / non-grok-build backends,
    /// which any session drains for backwards compatibility.
    pub owner_session_id: Option<String>,
}

impl MonitorEventNotification {
    /// Whether this buffered event should surface in the session whose owner id is `my_owner`. Mirrors
    /// `task_owned_by_session`: an event surfaces only when it has no recorded owner (legacy) or its owner matches the
    /// draining session. Foreign events stay buffered for their own session to drain.
    pub fn owned_by_session(&self, my_owner: Option<&str>) -> bool {
        match (my_owner, self.owner_session_id.as_deref()) {
            (Some(me), Some(owner)) => me == owner,
            _ => true,
        }
    }
}

/// Shared buffer for mid-turn monitor event notifications: an [`EventQueue`] of
/// [`MonitorEventNotification`]. Producers `push_capped`; the turn loop drains its session's events
/// via [`drain_owned`]. [`EventQueue`]: xai_interjection_core::EventQueue
pub type MonitorEventBuffer = xai_interjection_core::EventQueue<MonitorEventNotification>;

crate::register_resource!("grok_build", "MonitorEventBuffer", MonitorEventBuffer);

/// Drain only `my_owner`'s events (the buffer is shared across sessions in
/// leader mode); owner-less legacy events drain anywhere.
pub fn drain_owned(
    buffer: &MonitorEventBuffer,
    my_owner: Option<&str>,
) -> Vec<MonitorEventNotification> {
    buffer.drain_matching(|e| e.owned_by_session(my_owner))
}

#[cfg(test)]
pub(crate) fn test_input(mode: MonitorMode, argv: &[&str]) -> MonitorInput {
    serde_json::from_value(serde_json::json!({
        "mode": mode,
        "argv": argv,
        "description": "test watch",
    }))
    .expect("a minimal monitor input")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_timeout_is_10h() {
        let input = test_input(MonitorMode::WaitExit, &["make"]);
        assert_eq!(input.resolved_timeout_ms(), DEFAULT_TIMEOUT_MS);
        assert!(input.validate().is_ok());
        assert_eq!(DEFAULT_TIMEOUT_MS, 36_000_000);
    }

    #[test]
    fn persistent_has_zero_timeout() {
        let mut input = test_input(MonitorMode::WaitExit, &["make"]);
        input.persistent = true;
        assert_eq!(input.resolved_timeout_ms(), 0);
        assert!(input.validate().is_ok());
    }

    #[test]
    fn explicit_timeout_within_max() {
        let mut input = test_input(MonitorMode::WaitExit, &["make"]);
        input.timeout_ms = Some(600_000);
        assert_eq!(input.resolved_timeout_ms(), 600_000);
        assert!(input.validate().is_ok());
    }

    #[test]
    fn timeout_exceeds_max_without_persistent_fails() {
        let mut input = test_input(MonitorMode::WaitExit, &["make"]);
        input.timeout_ms = Some(MAX_TIMEOUT_MS + 1);
        assert!(input.validate().is_err());
    }

    #[test]
    fn timeout_exceeds_max_with_persistent_ok() {
        let mut input = test_input(MonitorMode::WaitExit, &["make"]);
        input.timeout_ms = Some(MAX_TIMEOUT_MS + 1);
        input.persistent = true;
        assert!(input.validate().is_ok());
    }

    /// The call was one shell string. It must not parse, so a hand-written
    /// loop cannot be armed.
    #[test]
    fn a_bare_shell_command_is_not_a_monitor_call() {
        let old = serde_json::json!({"command": "while true; do x; done", "description": "d"});
        assert!(serde_json::from_value::<MonitorInput>(old).is_err());
    }

    #[test]
    fn each_mode_needs_its_condition() {
        let message = |input: &MonitorInput| input.to_watch().err().map(|e| e.to_string());
        assert!(message(&test_input(MonitorMode::WaitExit, &["make"])).is_none());
        assert!(message(&test_input(MonitorMode::WaitExit, &[])).is_some());
        let json = message(&test_input(MonitorMode::JsonPoll, &["x"])).unwrap();
        assert!(json.contains("done_when"), "{json}");
        let command = message(&test_input(MonitorMode::CommandPoll, &["x"])).unwrap();
        assert!(command.contains("done_regex"), "{command}");
        let stream = message(&test_input(MonitorMode::LineStream, &["x"])).unwrap();
        assert!(stream.contains("event_regex"), "{stream}");
    }

    #[test]
    fn a_field_of_another_mode_is_refused() {
        let mut input = test_input(MonitorMode::CommandPoll, &["x"]);
        input.done_regex = Some("ok".into());
        input.done_when = Some("$.ok == true".into());
        let message = input.to_watch().err().unwrap().to_string();
        assert!(
            message.contains("done_when is not read in mode command_poll"),
            "{message}"
        );
    }

    #[test]
    fn a_bad_expression_or_regex_is_refused_before_anything_runs() {
        let mut input = test_input(MonitorMode::JsonPoll, &["x"]);
        input.done_when = Some("$.a ==".into());
        let message = input.to_watch().err().unwrap().to_string();
        assert!(message.starts_with("done_when:"), "{message}");

        let mut input = test_input(MonitorMode::LineStream, &["x"]);
        input.done_regex = Some("(".into());
        let message = input.to_watch().err().unwrap().to_string();
        assert!(message.starts_with("done_regex:"), "{message}");
    }

    #[test]
    fn done_exit_code_needs_the_not_yet_codes() {
        let mut input = test_input(MonitorMode::CommandPoll, &["test", "-e", "x"]);
        input.done_exit_code = Some(0);
        assert!(input.to_watch().is_err());
        input.ok_exit_codes = Some(vec![0, 1]);
        assert!(input.to_watch().is_err());
        input.ok_exit_codes = Some(vec![1]);
        assert!(input.to_watch().is_ok());
    }

    #[test]
    fn defaults_follow_the_mode() {
        let mut input = test_input(MonitorMode::JsonPoll, &["x"]);
        input.done_when = Some("$.ok == true".into());
        let spec = input.to_watch().unwrap().spec;
        assert_eq!(spec.stale_after_s, DEFAULT_STALE_AFTER_S);
        assert_eq!(spec.interval_s, DEFAULT_INTERVAL_S);
        let spec = test_input(MonitorMode::WaitExit, &["make"])
            .to_watch()
            .unwrap()
            .spec;
        assert_eq!(spec.stale_after_s, 0);
        assert_eq!(spec.success_exit_codes, vec![0]);
    }
}
