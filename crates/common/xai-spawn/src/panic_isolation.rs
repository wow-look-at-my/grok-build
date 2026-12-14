//! Which panics end the process, and which end only the thread they are on.

use std::cell::RefCell;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;

thread_local! {
    static ISOLATED: RefCell<Option<Isolation>> = const { RefCell::new(None) };
}

static HOOK: Once = Once::new();
static ABORT_UNISOLATED: AtomicBool = AtomicBool::new(false);

struct Isolation {
    panicked: Option<oneshot::Sender<()>>,
}

/// Resolves at the first panic on the thread that made it.
pub struct PanicSignal(oneshot::Receiver<()>);

impl PanicSignal {
    /// Waits for a panic on the isolated thread. It never resolves when the thread does not panic.
    pub async fn panicked(self) {
        if self.0.await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Makes a panic on this thread unwind the thread and leave the process alive.
pub fn isolate_current_thread() -> PanicSignal {
    install_hook();
    let (tx, rx) = oneshot::channel();
    ISOLATED.with(|slot| *slot.borrow_mut() = Some(Isolation { panicked: Some(tx) }));
    PanicSignal(rx)
}

/// Marks a helper thread of an isolated owner, such as a blocking-pool thread of its runtime.
pub fn isolate_helper_thread() {
    install_hook();
    ISOLATED.with(|slot| *slot.borrow_mut() = Some(Isolation { panicked: None }));
}

pub fn current_thread_is_isolated() -> bool {
    ISOLATED.with(|slot| slot.try_borrow().is_ok_and(|slot| slot.is_some()))
}

/// Ends the process on a panic of any thread that is not isolated.
pub fn abort_on_unisolated_panic() {
    ABORT_UNISOLATED.store(true, Ordering::SeqCst);
    install_hook();
}

fn install_hook() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            previous(info);
            if notify_isolated_owner() {
                return;
            }
            if ABORT_UNISOLATED.load(Ordering::SeqCst) {
                std::process::abort();
            }
        }));
    });
}

/// Returns true when the panicking thread is isolated.
fn notify_isolated_owner() -> bool {
    ISOLATED.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(isolation) = slot.as_mut() else {
            return false;
        };
        if let Some(tx) = isolation.panicked.take() {
            let _ = tx.send(());
        }
        true
    })
}

#[cfg(test)]
#[path = "panic_isolation_tests.rs"]
mod tests;
