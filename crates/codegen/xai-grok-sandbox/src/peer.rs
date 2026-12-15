//! Whether another process runs inside a sandbox.

/// What this process can tell about a process's confinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confinement {
    Confined,
    Unconfined,
    /// This platform has no test, or the test cannot tell the process from this.
    Unknown,
}

/// The confinement of the process `pid`.
pub fn of_process(pid: u32) -> Confinement {
    imp::of_process(pid)
}

/// The confinement of this process.
pub fn of_current_process() -> Confinement {
    imp::of_current_process()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Confinement;

    unsafe extern "C" {
        /// With no operation, it reports whether a Seatbelt profile confines the process.
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            kind: libc::c_int,
            ...
        ) -> libc::c_int;
    }

    fn check(pid: libc::pid_t) -> Confinement {
        // SAFETY: a null operation with filter the first type reads no further argument.
        match unsafe { sandbox_check(pid, std::ptr::null(), 0) } {
            0 => Confinement::Unconfined,
            1 => Confinement::Confined,
            _ => Confinement::Unknown,
        }
    }

    pub(super) fn of_process(pid: u32) -> Confinement {
        libc::pid_t::try_from(pid).map_or(Confinement::Unknown, check)
    }

    pub(super) fn of_current_process() -> Confinement {
        // SAFETY: getpid has no failure mode.
        check(unsafe { libc::getpid() })
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Confinement;

    /// Landlock and bwrap both need `no_new_privs`. A process that has it
    /// while this does not is confined more than this.
    pub(super) fn of_process(pid: u32) -> Confinement {
        let ours = no_new_privs(&status_of("self"));
        let theirs = no_new_privs(&status_of(&pid.to_string()));
        compare(ours, theirs)
    }

    pub(super) fn of_current_process() -> Confinement {
        Confinement::Unknown
    }

    fn status_of(pid: &str) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/status")).ok()
    }

    pub(super) fn no_new_privs(status: &Option<String>) -> Option<bool> {
        status
            .as_deref()?
            .lines()
            .find_map(|line| line.strip_prefix("NoNewPrivs:"))
            .map(|value| value.trim() == "1")
    }

    pub(super) fn compare(ours: Option<bool>, theirs: Option<bool>) -> Confinement {
        match (ours, theirs) {
            (Some(false), Some(true)) => Confinement::Confined,
            (Some(false), Some(false)) => Confinement::Unconfined,
            _ => Confinement::Unknown,
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::Confinement;

    pub(super) fn of_process(_pid: u32) -> Confinement {
        Confinement::Unknown
    }

    pub(super) fn of_current_process() -> Confinement {
        Confinement::Unknown
    }
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
