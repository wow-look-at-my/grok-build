use super::*;

#[test]
fn a_process_that_does_not_exist_is_never_called_unconfined_by_mistake() {
    // No process has this pid: it is above the largest pid a kernel gives out.
    assert_ne!(of_process(u32::MAX), Confinement::Confined);
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_process_is_not_confined() {
    assert_eq!(of_current_process(), Confinement::Unconfined);
    assert_eq!(of_process(std::process::id()), Confinement::Unconfined);
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::imp::{compare, no_new_privs};
    use super::*;

    #[test]
    fn the_flag_is_read_from_the_status_text() {
        let status = |flag: &str| Some(format!("Name:\tgrok\nNoNewPrivs:\t{flag}\nSeccomp:\t0\n"));
        assert_eq!(no_new_privs(&status("1")), Some(true));
        assert_eq!(no_new_privs(&status("0")), Some(false));
        assert_eq!(no_new_privs(&Some("Name:\tgrok\n".to_owned())), None);
        assert_eq!(no_new_privs(&None), None);
    }

    #[test]
    fn a_peer_is_confined_only_when_it_has_the_flag_and_this_process_does_not() {
        assert_eq!(compare(Some(false), Some(true)), Confinement::Confined);
        assert_eq!(compare(Some(false), Some(false)), Confinement::Unconfined);
        assert_eq!(
            compare(Some(true), Some(true)),
            Confinement::Unknown,
            "a process that has the flag itself cannot tell"
        );
        assert_eq!(compare(Some(false), None), Confinement::Unknown);
        assert_eq!(compare(None, Some(true)), Confinement::Unknown);
    }

    #[test]
    fn this_process_has_the_same_flag_as_itself() {
        assert_ne!(of_process(std::process::id()), Confinement::Confined);
    }
}
