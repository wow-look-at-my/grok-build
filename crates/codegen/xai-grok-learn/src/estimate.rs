//! The price of a run, from the number of sessions.

use serde::Serialize;

/// Notes one reducer merges. The workflow uses the same number.
const FAN: u64 = 10;
/// The verifiers and the reporter.
const FIXED_AGENTS: u64 = 4;
const REDUCER_TOKENS: u64 = 1_300_000;
const VERIFY_AND_REPORT_TOKENS: u64 = 4_900_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Estimate {
    pub sessions: u64,
    pub mappers: u64,
    pub reducers: u64,
    pub agents: u64,
    pub tokens: u64,
    /// The low and the high end of the wall time.
    pub minutes: [u64; 2],
}

pub fn estimate(sessions: usize, batch: u64) -> Estimate {
    let sessions = u64::try_from(sessions).unwrap_or(u64::MAX);
    if sessions == 0 {
        return Estimate::default();
    }
    let batch = batch.max(1);
    let mappers = sessions.div_ceil(batch);
    let mut reducers = 0;
    let mut level = mappers;
    loop {
        level = level.div_ceil(FAN);
        reducers += level;
        if level <= 1 {
            break;
        }
    }
    // A mapper has a fixed cost, so a small batch costs more for each session.
    let per_session = 94_000 + 156_000 / batch;
    let middle = 30 + sessions / 6;
    Estimate {
        sessions,
        mappers,
        reducers,
        agents: mappers + reducers + FIXED_AGENTS,
        tokens: sessions
            .saturating_mul(per_session)
            .saturating_add(reducers.saturating_mul(REDUCER_TOKENS))
            .saturating_add(VERIFY_AND_REPORT_TOKENS),
        minutes: [middle.saturating_sub(15).max(15), middle + 20],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_match_the_rounds_the_workflow_runs() {
        assert_eq!(estimate(0, 10), Estimate::default());
        let small = estimate(25, 10);
        assert_eq!((small.mappers, small.reducers, small.agents), (3, 1, 8));
        let large = estimate(206, 10);
        assert_eq!((large.mappers, large.reducers, large.agents), (21, 4, 29));
        let per_trace = estimate(25, 1);
        assert_eq!((per_trace.mappers, per_trace.reducers), (25, 4));
        assert!(per_trace.tokens > small.tokens);
    }
}
