//! Where a credential variable is read from on this thread.

use std::cell::RefCell;
use std::rc::Rc;

/// Looks one variable up. `None` means the variable is not set.
pub type EnvSource = Rc<dyn Fn(&str) -> Option<String>>;

thread_local! {
    static SOURCE: RefCell<Option<EnvSource>> = const { RefCell::new(None) };
}

/// The value this thread's source gives for `name`. The outer `None` means no source is installed.
pub fn overridden(name: &str) -> Option<Option<String>> {
    let source = SOURCE.with(|slot| slot.borrow().clone())?;
    Some(source(name))
}

/// Read `name` from this thread's source, else from the process environment.
pub fn var(name: &str) -> Option<String> {
    match overridden(name) {
        Some(value) => value,
        None => std::env::var(name).ok(),
    }
}

/// Restores the source when dropped.
pub struct EnvSourceGuard {
    previous: Option<EnvSource>,
}

/// Install `source` on this thread until the guard drops. Hold the guard across synchronous code only, or for the whole life of a thread that serves one session.
pub fn scoped(source: EnvSource) -> EnvSourceGuard {
    let previous = SOURCE.with(|slot| slot.borrow_mut().replace(source));
    EnvSourceGuard { previous }
}

impl Drop for EnvSourceGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SOURCE.with(|slot| *slot.borrow_mut() = previous);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(pairs: &'static [(&'static str, &'static str)]) -> EnvSource {
        Rc::new(move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn an_installed_source_answers_in_place_of_the_process_environment() {
        assert_eq!(overridden("PATH"), None);
        assert_eq!(var("PATH"), std::env::var("PATH").ok());
        {
            let _guard = scoped(fixed(&[("ACME_KEY", "from-client")]));
            assert_eq!(var("ACME_KEY").as_deref(), Some("from-client"));
            // The source is the whole environment: a variable it lacks is unset, whatever this process has.
            assert_eq!(var("PATH"), None);
            assert_eq!(overridden("PATH"), Some(None));
        }
        assert_eq!(overridden("ACME_KEY"), None);
        assert_eq!(var("PATH"), std::env::var("PATH").ok());
    }

    #[test]
    fn a_nested_source_restores_the_outer_one() {
        let _outer = scoped(fixed(&[("K", "outer")]));
        {
            let _inner = scoped(fixed(&[("K", "inner")]));
            assert_eq!(var("K").as_deref(), Some("inner"));
        }
        assert_eq!(var("K").as_deref(), Some("outer"));
    }

    #[test]
    fn a_source_stays_on_its_own_thread() {
        let _guard = scoped(fixed(&[("K", "here")]));
        let elsewhere = std::thread::spawn(|| overridden("K")).join().unwrap();
        assert_eq!(elsewhere, None);
    }
}
