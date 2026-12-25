//! A hook spawn must not copy the page tables of the process, nor run on the thread that polls the hooks.
//! `pthread_atfork` sees each `fork` and the thread that makes it. `posix_spawn` never calls it.
#![cfg(unix)]

use std::sync::atomic::{AtomicUsize, Ordering};

use xai_grok_hooks::discovery::load_hooks;
use xai_grok_hooks::dispatcher::dispatch_pre_tool_use;
use xai_grok_hooks::event::*;
use xai_grok_hooks::result::HookRunResult;
use xai_grok_hooks::runner::RunContext;

const HOOKS: usize = 4;
static FORKS: AtomicUsize = AtomicUsize::new(0);
static FORKS_ON_RUNTIME_THREAD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IS_RUNTIME_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

extern "C" fn count_fork() {
    FORKS.fetch_add(1, Ordering::SeqCst);
    if IS_RUNTIME_THREAD.get() {
        FORKS_ON_RUNTIME_THREAD.fetch_add(1, Ordering::SeqCst);
    }
}

/// Runs `test` alone in a copy of this binary that has no controlling terminal, as the leader has none.
fn run_without_a_terminal(test: &str, env: &[(&str, &str)]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([test, "--exact", "--ignored", "--nocapture"])
        .envs(env.iter().copied());
    xai_grok_tools::util::detach_std_command(&mut cmd);
    #[allow(clippy::disallowed_methods)]
    let output = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let hooks: Vec<_> = (0..HOOKS)
        .map(|i| {
            serde_json::json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("test \"$MARK\" = {i} && ! (exec 3</dev/tty) 2>/dev/null"),
                    "env": { "MARK": i.to_string(), "PATH": "/usr/bin:/bin" },
                }]
            })
        })
        .collect();
    std::fs::write(
        dir.path().join("hooks.json"),
        serde_json::json!({ "hooks": { "PreToolUse": hooks } }).to_string(),
    )
    .unwrap();
    let (registry, errors) = load_hooks(Some(dir.path()), None);
    assert!(errors.is_empty(), "{errors:?}");
    let envelope = HookEventEnvelope {
        hook_event_name: HookEventName::PreToolUse,
        session_id: "s".into(),
        cwd: "/tmp".into(),
        workspace_root: "/tmp".into(),
        timestamp: "2025-01-01T00:00:00Z".into(),
        transcript_path: None,
        client_identifier: None,
        prompt_id: None,
        permission_mode: None,
        payload: HookPayload::PreToolUse {
            tool_name: "read_file".into(),
            tool_use_id: "call-1".into(),
            tool_input: serde_json::json!({}),
            tool_input_truncated: false,
            subagent_type: None,
        },
    };
    let ctx = RunContext {
        session_id: "s",
        workspace_root: "/tmp",
        process_scope: None,
        disabled: Default::default(),
    };
    // SAFETY: the callback only touches atomics and a const-initialized thread local.
    assert_eq!(
        unsafe { libc::pthread_atfork(Some(count_fork), None, None) },
        0
    );
    IS_RUNTIME_THREAD.set(true);
    let results = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(dispatch_pre_tool_use(&registry, &envelope, &ctx))
        .results;
    assert_eq!(results.len(), HOOKS);
    assert!(
        results
            .iter()
            .all(|r| matches!(r, HookRunResult::Success { .. })),
        "{results:?}"
    );
}

#[test]
fn a_hook_starts_without_a_fork() {
    run_without_a_terminal("inner_no_fork", &[]);
}

#[test]
#[ignore = "a_hook_starts_without_a_fork runs it"]
fn inner_no_fork() {
    run_hooks();
    assert_eq!(FORKS.load(Ordering::SeqCst), 0);
}

/// An agent that runs inside the TUI process has the user's terminal. Its hooks must not reach it.
#[cfg(target_os = "linux")]
#[test]
fn a_hook_leaves_the_terminal_without_a_fork() {
    run_without_a_terminal("inner_no_fork_with_terminal", &[]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "a_hook_leaves_the_terminal_without_a_fork runs it"]
fn inner_no_fork_with_terminal() {
    use std::os::fd::AsRawFd;
    // A session leader with no terminal takes the first one it opens.
    let pty = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    let mut name = [0; 64];
    // SAFETY: the fd is an open pty master, and the buffer length is its real length.
    unsafe {
        assert_eq!(libc::grantpt(pty.as_raw_fd()), 0);
        assert_eq!(libc::unlockpt(pty.as_raw_fd()), 0);
        assert_eq!(
            libc::ptsname_r(pty.as_raw_fd(), name.as_mut_ptr(), name.len()),
            0
        );
    }
    // SAFETY: `ptsname_r` wrote a NUL-terminated name.
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
    let _terminal = std::fs::File::open(name.to_str().unwrap()).unwrap();
    std::fs::File::open("/dev/tty").expect("this process has a terminal now");
    run_hooks();
    assert_eq!(FORKS.load(Ordering::SeqCst), 0);
    // A close of the master hangs up this process before it can report.
    std::mem::forget(pty);
}

/// `GROK_TOOLS_RESET_CHILD_OOM` needs a `pre_exec` callback, so these spawns do fork.
#[test]
fn a_spawn_that_must_fork_leaves_the_runtime_thread_free() {
    run_without_a_terminal(
        "inner_fork_off_thread",
        &[("GROK_TOOLS_RESET_CHILD_OOM", "1")],
    );
}

#[test]
#[ignore = "a_spawn_that_must_fork_leaves_the_runtime_thread_free runs it"]
fn inner_fork_off_thread() {
    run_hooks();
    assert_eq!(FORKS.load(Ordering::SeqCst), HOOKS);
    assert_eq!(FORKS_ON_RUNTIME_THREAD.load(Ordering::SeqCst), 0);
}
