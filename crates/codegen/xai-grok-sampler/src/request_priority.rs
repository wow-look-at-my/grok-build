//! The process-wide request prioritys, and the fallback for a provider that refuses one.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{LazyLock, Mutex, MutexGuard};

use xai_grok_sampling_types::{
    ConversationRequest, RequestLane, RequestPriority, Result, SentPriority,
};

#[derive(Default)]
struct State {
    priorities: HashMap<RequestLane, RequestPriority>,
    /// The (base URL and model, priority) pairs a provider refused.
    refused: HashSet<(String, RequestPriorityKey)>,
}

type RequestPriorityKey = &'static str;

/// Process-wide, because each turn builds a new client.
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

#[allow(clippy::disallowed_methods)] // A poisoned state is still a valid state.
fn state() -> MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The priority that requests of `lane` ask.
pub fn request_priority(lane: RequestLane) -> RequestPriority {
    state().priorities.get(&lane).copied().unwrap_or_default()
}

/// Set the priority of `lane` for every later request of this process.
/// A change forgets the refusals, so the new choice is tried at every provider.
pub fn set_request_priority(lane: RequestLane, priority: RequestPriority) {
    let mut state = state();
    let previous = state.priorities.insert(lane, priority).unwrap_or_default();
    if previous == priority {
        return;
    }
    state.refused.clear();
    drop(state);
    tracing::info!(
        target: crate::sampling_log::TARGET,
        ?lane,
        previous = previous.as_canonical(),
        priority = priority.as_canonical(),
        "request priority changed"
    );
}

tokio::task_local! {
    /// The priority of the conversation request that this task sends now.
    static SENDING: SentPriority;
}

/// The priority the current send carries. `None` outside [`send`], so a call with no fallback names no tier.
pub(crate) fn sending() -> Option<SentPriority> {
    SENDING.try_with(|priority| *priority).ok()
}

fn choose(route: &str, asked: RequestPriority) -> SentPriority {
    let state = state();
    let sent = asked
        .candidates()
        .iter()
        .copied()
        .find(|s| {
            !state
                .refused
                .contains(&(route.to_owned(), s.as_canonical()))
        })
        .unwrap_or_default();
    SentPriority { asked, sent }
}

/// Send `request` at the priority `asked`. When the provider refuses the priority, send it again at the
/// next candidate, and last with no tier. `route` keeps the refusals of one model at one provider.
pub(crate) async fn send<T, Fut>(
    route: &str,
    asked: RequestPriority,
    request: ConversationRequest,
    send: impl Fn(ConversationRequest) -> Fut,
) -> Result<T>
where
    Fut: Future<Output = Result<T>>,
{
    if asked == RequestPriority::Auto {
        return send(request).await;
    }
    let mut refused_now = Vec::new();
    loop {
        let priority = choose(route, asked);
        if priority.sent == RequestPriority::Auto {
            let result = SENDING.scope(priority, send(request)).await;
            // The same error with no tier in the request was never about the tier.
            if matches!(&result, Err(e) if e.is_request_priority_rejected_error()) {
                let mut state = state();
                for key in refused_now {
                    state.refused.remove(&(route.to_owned(), key));
                }
            }
            return result;
        }
        match SENDING.scope(priority, send(request.clone())).await {
            Err(err) if err.is_request_priority_rejected_error() => {
                let key = priority.sent.as_canonical();
                state().refused.insert((route.to_owned(), key));
                refused_now.push(key);
                tracing::warn!(
                    route,
                    refused = key,
                    asked = asked.as_canonical(),
                    reason = %err,
                    "provider refused the request priority; trying the next one"
                );
            }
            result => return result,
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // A test panics on a poisoned lock.
mod tests {
    use super::*;
    use std::sync::Arc;
    use xai_grok_net::StatusCode;
    use xai_grok_sampling_types::SamplingError;

    type Sent = Arc<Mutex<Vec<RequestPriority>>>;

    /// A provider that takes a request with no tier and the priorities of `accepts`.
    async fn provider(accepts: &[RequestPriority], sent: Sent) -> Result<RequestPriority> {
        let priority = sending().expect("a send has a priority").sent;
        sent.lock().unwrap().push(priority);
        if priority == RequestPriority::Auto || accepts.contains(&priority) {
            return Ok(priority);
        }
        Err(refusal("service_tier is not supported"))
    }

    fn refusal(message: &str) -> SamplingError {
        SamplingError::Api {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        }
    }

    #[tokio::test]
    async fn a_refused_priority_falls_back_and_is_not_sent_again() {
        use RequestPriority::*;
        let sent = Sent::default();
        let run = |route: &'static str, accepts: &'static [RequestPriority]| {
            let sent = sent.clone();
            async move {
                let result = send(route, Ultrafast, Default::default(), |_| {
                    provider(accepts, sent.clone())
                })
                .await
                .unwrap();
                (result, std::mem::take(&mut *sent.lock().unwrap()))
            }
        };
        let taken = run("priority-priority", &[Priority]).await;
        assert_eq!(taken, (Priority, vec![Ultrafast, Priority]));
        let taken = run("priority-priority", &[Priority]).await;
        assert_eq!(taken, (Priority, vec![Priority]));
        let taken = run("priority-none", &[]).await;
        assert_eq!(taken, (Auto, vec![Ultrafast, Priority, Auto]));
        let taken = run("priority-none", &[]).await;
        assert_eq!(taken, (Auto, vec![Auto]));
    }

    #[tokio::test]
    async fn an_error_that_stays_without_a_tier_is_no_refusal() {
        let route = "priority-other-error";
        let result: Result<()> = send(
            route,
            RequestPriority::Priority,
            Default::default(),
            |_| async { Err(refusal("the tool `speed_test` has a bad schema")) },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            choose(route, RequestPriority::Priority).sent,
            RequestPriority::Priority
        );
    }

    #[tokio::test]
    async fn auto_names_no_priority() {
        let priority = send(
            "priority-auto",
            RequestPriority::Auto,
            Default::default(),
            |_| async { Ok(sending()) },
        )
        .await
        .unwrap();
        assert_eq!(priority, None);
    }
}
