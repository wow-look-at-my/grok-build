//! The process-wide chat-mode switch (`grok --chat`).

/// The pager sets this to `1` when it is given `--chat`. An agent process started without the pager can set it too.
pub const GROK_CHAT_MODE_ENV: &str = "GROK_CHAT_MODE";

/// True when every session list of this process shows chat sessions only.
pub fn process_chat_mode_enabled() -> bool {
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
    fn the_env_var_enables_chat_mode() {
        {
            let _unset = xai_grok_test_support::EnvGuard::unset(GROK_CHAT_MODE_ENV);
            assert!(!process_chat_mode_enabled());
        }
        let _set = xai_grok_test_support::EnvGuard::set(GROK_CHAT_MODE_ENV, "1");
        assert!(process_chat_mode_enabled());
    }
}
