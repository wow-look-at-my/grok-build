//! The process-wide chat-mode switch (`grok --chat`).
use std::sync::atomic::{AtomicBool, Ordering};

/// Set to `1` or `true` to start an agent process in chat mode without the pager flag.
pub const GROK_CHAT_MODE_ENV: &str = "GROK_CHAT_MODE";

static PROCESS_CHAT_MODE: AtomicBool = AtomicBool::new(false);

/// The pager calls this at startup when it is given `--chat`.
pub fn set_process_chat_mode(enabled: bool) {
    PROCESS_CHAT_MODE.store(enabled, Ordering::Relaxed);
}

/// True when every session list of this process shows chat sessions only.
pub fn process_chat_mode_enabled() -> bool {
    PROCESS_CHAT_MODE.load(Ordering::Relaxed) || env_enables_chat_mode()
}

fn env_enables_chat_mode() -> bool {
    std::env::var(GROK_CHAT_MODE_ENV).is_ok_and(|v| is_truthy(&v))
}

fn is_truthy(value: &str) -> bool {
    let value = value.trim();
    value == "1" || value.eq_ignore_ascii_case("true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthy_values_enable_chat_mode() {
        for on in ["1", "true", "TRUE", " 1 "] {
            assert!(is_truthy(on), "{on:?} must enable chat mode");
        }
        for off in ["", "0", "false", "yes", "2"] {
            assert!(!is_truthy(off), "{off:?} must not enable chat mode");
        }
    }

    #[test]
    #[serial_test::serial]
    fn the_env_var_and_the_pager_switch_each_enable_chat_mode() {
        let _unset = xai_grok_test_support::EnvGuard::unset(GROK_CHAT_MODE_ENV);
        set_process_chat_mode(false);
        assert!(!process_chat_mode_enabled());
        {
            let _env = xai_grok_test_support::EnvGuard::set(GROK_CHAT_MODE_ENV, "1");
            assert!(process_chat_mode_enabled());
        }
        assert!(!process_chat_mode_enabled());
        set_process_chat_mode(true);
        assert!(process_chat_mode_enabled());
        set_process_chat_mode(false);
    }
}
