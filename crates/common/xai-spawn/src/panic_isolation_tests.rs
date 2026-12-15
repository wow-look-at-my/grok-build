// panic_isolation_tests.rs holds run_child_mode.

use std::process::Command;

use super::*;

const CHILD_MODE_ENV: &str = "XAI_SPAWN_PANIC_ISOLATION_CHILD";
const SURVIVED_EXIT_CODE: i32 = 42;

/// Runs in a child process, because the hook under test ends the process.
fn run_child_mode(mode: &str) -> ! {
    abort_on_unisolated_panic();
    let isolated = mode == "isolated";
    let worker = std::thread::spawn(move || {
        let _signal = isolated.then(isolate_current_thread);
        panic!("the test panics on purpose");
    });
    let panicked = worker.join().is_err();
    std::process::exit(if panicked { SURVIVED_EXIT_CODE } else { 0 });
}

fn spawn_child(mode: &str) -> std::process::ExitStatus {
    let exe = std::env::current_exe().expect("the test binary has a path");
    Command::new(exe)
        .args([
            "--exact",
            "panic_isolation::tests::child_entry",
            "--nocapture",
        ])
        .env(CHILD_MODE_ENV, mode)
        .status()
        .expect("the child test process starts")
}

#[test]
fn child_entry() {
    if let Ok(mode) = std::env::var(CHILD_MODE_ENV) {
        run_child_mode(&mode);
    }
}

#[test]
fn a_panic_on_an_isolated_thread_leaves_the_process_alive() {
    let status = spawn_child("isolated");
    assert_eq!(
        status.code(),
        Some(SURVIVED_EXIT_CODE),
        "the process must outlive the panic and see it at the join, got {status:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_panic_on_any_other_thread_aborts_the_process() {
    use std::os::unix::process::ExitStatusExt;
    let status = spawn_child("plain");
    assert_eq!(
        status.signal(),
        Some(6),
        "the process must end with SIGABRT, got {status:?}"
    );
}

#[tokio::test]
async fn the_signal_resolves_at_the_first_panic_of_its_thread() {
    let (signal_tx, signal_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let signal = isolate_current_thread();
        signal_tx
            .send(signal)
            .expect("the test waits for the signal");
        go_rx.recv().expect("the test tells the thread to panic");
        let _ = std::panic::catch_unwind(|| panic!("the test panics on purpose"));
        assert!(current_thread_is_isolated());
    });
    let signal = signal_rx.recv().expect("the thread sends its signal");
    go_tx.send(()).expect("the thread waits for the order");
    tokio::time::timeout(std::time::Duration::from_secs(10), signal.panicked())
        .await
        .expect("the signal must resolve after the panic");
    worker.join().expect("the thread caught its own panic");
}

#[test]
fn a_thread_is_not_isolated_until_it_asks() {
    let isolated = std::thread::spawn(current_thread_is_isolated)
        .join()
        .expect("the thread does not panic");
    assert!(!isolated);
}
