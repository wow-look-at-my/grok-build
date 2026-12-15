//! A panic on a session thread ends that session and nothing else.

use super::{build_session_runtime, run_actor_until_panic};
use std::time::Duration;

/// Runs `actor` the way a session thread runs its actor, and reports whether a panic ended it.
fn run_on_session_thread<F, Fut>(actor: F) -> bool
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    std::thread::spawn(move || {
        let panic_signal = xai_spawn::panic_isolation::isolate_current_thread();
        let rt = build_session_runtime().expect("the session runtime builds");
        let local = tokio::task::LocalSet::new();
        run_actor_until_panic(&local, &rt, panic_signal, actor())
    })
    .join()
    .expect("the session thread must end without a panic of its own")
}

#[test]
fn a_panic_in_a_session_task_stops_the_actor() {
    let crashed = run_on_session_thread(|| async {
        tokio::task::spawn_local(async { panic!("the test panics in a session task") });
        std::future::pending::<()>().await;
    });
    assert!(
        crashed,
        "the actor must stop at the panic of one of its tasks"
    );
}

#[test]
fn a_panic_in_the_actor_itself_stops_the_actor() {
    let crashed = run_on_session_thread(|| async {
        tokio::task::yield_now().await;
        panic!("the test panics in the actor");
    });
    assert!(crashed);
}

#[test]
fn an_actor_that_ends_by_itself_did_not_crash() {
    let crashed = run_on_session_thread(|| async {
        tokio::time::sleep(Duration::from_millis(5)).await;
    });
    assert!(!crashed);
}

#[test]
fn a_panic_in_blocking_work_reaches_the_session_as_a_join_error() {
    let crashed = run_on_session_thread(|| async {
        let joined = tokio::task::spawn_blocking(|| {
            assert!(
                xai_spawn::panic_isolation::current_thread_is_isolated(),
                "a blocking thread of a session runtime must be isolated"
            );
            panic!("the test panics in blocking work");
        })
        .await;
        assert!(joined.is_err_and(|e| e.is_panic()));
    });
    assert!(
        !crashed,
        "the session handles the join error, so the actor ends by itself"
    );
}

#[test]
fn a_second_session_thread_is_not_touched_by_the_first_ones_panic() {
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let healthy = std::thread::spawn(move || {
        run_on_session_thread(move || async move {
            tokio::task::spawn_blocking(move || release_rx.recv())
                .await
                .expect("the wait does not panic")
                .expect("the test releases the healthy session");
        })
    });
    let crashed = run_on_session_thread(|| async {
        tokio::task::spawn_local(async { panic!("the test panics in the first session") });
        std::future::pending::<()>().await;
    });
    assert!(crashed);
    release_tx
        .send(())
        .expect("the healthy session still waits");
    assert!(
        !healthy.join().expect("the healthy thread ends"),
        "the healthy session must end by itself"
    );
}
