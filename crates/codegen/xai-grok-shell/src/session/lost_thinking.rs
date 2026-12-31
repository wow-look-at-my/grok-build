//! Finds a Gemini session whose calls stopped thinking.

/// Calls in a row without a thinking token before the first repair. A short run is normal.
const FIRST_REPAIR_AFTER: u32 = 4;
/// Each repair sends the history uncached, so each doubles the wait for the next, up to this many times.
const MAX_DOUBLINGS: u32 = 6;

#[derive(Debug, Default)]
pub(crate) struct LostThinking {
    silent_calls: u32,
    repairs: u32,
}

impl LostThinking {
    /// Count one finished call. `thinks` is false for a model or an effort this repair is not for.
    pub(crate) fn record_call(&mut self, thinks: bool, reasoning_tokens: Option<u32>) {
        match reasoning_tokens {
            Some(0) if thinks => self.silent_calls += 1,
            None if thinks => {}
            _ => self.silent_calls = 0,
        }
    }

    pub(crate) fn is_due(&self) -> bool {
        self.silent_calls >= FIRST_REPAIR_AFTER << self.repairs.min(MAX_DOUBLINGS)
    }

    /// The length of the run that makes a repair due. Taking it starts a new run.
    pub(crate) fn take_due(&mut self) -> Option<u32> {
        if !self.is_due() {
            return None;
        }
        self.repairs += 1;
        Some(std::mem::take(&mut self.silent_calls))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent(state: &mut LostThinking, calls: u32) {
        for _ in 0..calls {
            state.record_call(true, Some(0));
        }
    }

    #[test]
    fn a_run_without_thinking_makes_a_repair_due_one_time() {
        let mut state = LostThinking::default();
        silent(&mut state, 3);
        assert_eq!(state.take_due(), None);
        silent(&mut state, 1);
        assert_eq!(state.take_due(), Some(4));
        assert_eq!(state.take_due(), None);
    }

    #[test]
    fn a_call_that_thinks_starts_the_run_again() {
        let mut state = LostThinking::default();
        silent(&mut state, 3);
        state.record_call(true, Some(52));
        silent(&mut state, 3);
        assert_eq!(state.take_due(), None);
    }

    #[test]
    fn each_repair_doubles_the_wait() {
        let mut state = LostThinking::default();
        silent(&mut state, 4);
        assert_eq!(state.take_due(), Some(4));
        silent(&mut state, 7);
        assert_eq!(state.take_due(), None);
        silent(&mut state, 1);
        assert_eq!(state.take_due(), Some(8));
    }

    #[test]
    fn other_models_and_calls_without_usage_are_not_counted() {
        let mut state = LostThinking::default();
        silent(&mut state, 3);
        state.record_call(true, None);
        assert_eq!(state.take_due(), None);
        state.record_call(false, Some(0));
        silent(&mut state, 3);
        assert_eq!(state.take_due(), None);
    }
}
