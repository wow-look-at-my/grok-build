//! The process-wide request speeds, and the fallback for a provider that refuses one.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{LazyLock, Mutex, MutexGuard};

use xai_grok_sampling_types::{ConversationRequest, RequestLane, RequestSpeed, Result, SentSpeed};

#[derive(Default)]
struct State {
    speeds: HashMap<RequestLane, RequestSpeed>,
    /// The (base URL and model, speed) pairs a provider refused.
    refused: HashSet<(String, RequestSpeedKey)>,
}

type RequestSpeedKey = &'static str;

/// Process-wide, because each turn builds a new client.
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

#[allow(clippy::disallowed_methods)] // A poisoned state is still a valid state.
fn state() -> MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The speed that requests of `lane` ask.
pub fn request_speed(lane: RequestLane) -> RequestSpeed {
    state().speeds.get(&lane).copied().unwrap_or_default()
}

/// Set the speed of `lane` for every later request of this process.
/// A change forgets the refusals, so the new choice is tried at every provider.
pub fn set_request_speed(lane: RequestLane, speed: RequestSpeed) {
    let mut state = state();
    let previous = state.speeds.insert(lane, speed).unwrap_or_default();
    if previous == speed {
        return;
    }
    state.refused.clear();
    drop(state);
    tracing::info!(
        target: crate::sampling_log::TARGET,
        ?lane,
        previous = previous.as_canonical(),
        speed = speed.as_canonical(),
        "request speed changed"
    );
}

tokio::task_local! {
    /// The speed of the conversation request that this task sends now.
    static SENDING: SentSpeed;
}

/// The speed the current send carries. `None` outside [`send`], so a call with no fallback names no tier.
pub(crate) fn sending() -> Option<SentSpeed> {
    SENDING.try_with(|speed| *speed).ok()
}

fn choose(route: &str, asked: RequestSpeed) -> SentSpeed {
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
    SentSpeed { asked, sent }
}

/// Send `request` at the speed `asked`. When the provider refuses the speed, send it again at the
/// next candidate, and last with no tier. `route` keeps the refusals of one model at one provider.
pub(crate) async fn send<T, Fut>(
    route: &str,
    asked: RequestSpeed,
    request: ConversationRequest,
    send: impl Fn(ConversationRequest) -> Fut,
) -> Result<T>
where
    Fut: Future<Output = Result<T>>,
{
    if asked == RequestSpeed::Auto {
        return send(request).await;
    }
    let mut refused_now = Vec::new();
    loop {
        let speed = choose(route, asked);
        if speed.sent == RequestSpeed::Auto {
            let result = SENDING.scope(speed, send(request)).await;
            // The same error with no tier in the request was never about the tier.
            if matches!(&result, Err(e) if e.is_request_speed_rejected_error()) {
                let mut state = state();
                for key in refused_now {
                    state.refused.remove(&(route.to_owned(), key));
                }
            }
            return result;
        }
        match SENDING.scope(speed, send(request.clone())).await {
            Err(err) if err.is_request_speed_rejected_error() => {
                let key = speed.sent.as_canonical();
                state().refused.insert((route.to_owned(), key));
                refused_now.push(key);
                tracing::warn!(
                    route,
                    refused = key,
                    asked = asked.as_canonical(),
                    reason = %err,
                    "provider refused the request speed; trying the next one"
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

    type Sent = Arc<Mutex<Vec<RequestSpeed>>>;

    /// A provider that takes a request with no tier and the speeds of `accepts`.
    async fn provider(accepts: &[RequestSpeed], sent: Sent) -> Result<RequestSpeed> {
        let speed = sending().expect("a send has a speed").sent;
        sent.lock().unwrap().push(speed);
        if speed == RequestSpeed::Auto || accepts.contains(&speed) {
            return Ok(speed);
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
    async fn a_refused_speed_falls_back_and_is_not_sent_again() {
        use RequestSpeed::*;
        let sent = Sent::default();
        let run = |route: &'static str, accepts: &'static [RequestSpeed]| {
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
        let taken = run("speed-priority", &[Priority]).await;
        assert_eq!(taken, (Priority, vec![Ultrafast, Priority]));
        let taken = run("speed-priority", &[Priority]).await;
        assert_eq!(taken, (Priority, vec![Priority]));
        let taken = run("speed-none", &[]).await;
        assert_eq!(taken, (Auto, vec![Ultrafast, Priority, Auto]));
        let taken = run("speed-none", &[]).await;
        assert_eq!(taken, (Auto, vec![Auto]));
    }

    #[tokio::test]
    async fn an_error_that_stays_without_a_tier_is_no_refusal() {
        let route = "speed-other-error";
        let result: Result<()> = send(
            route,
            RequestSpeed::Priority,
            Default::default(),
            |_| async { Err(refusal("the tool `speed_test` has a bad schema")) },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            choose(route, RequestSpeed::Priority).sent,
            RequestSpeed::Priority
        );
    }

    #[tokio::test]
    async fn auto_names_no_speed() {
        let speed = send(
            "speed-auto",
            RequestSpeed::Auto,
            Default::default(),
            |_| async { Ok(sending()) },
        )
        .await
        .unwrap();
        assert_eq!(speed, None);
    }
}
