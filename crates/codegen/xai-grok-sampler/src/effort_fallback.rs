//! The effort fallback that every conversation request gets.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex};

use xai_grok_sampling_types::{ConversationRequest, ReasoningEffort, Result};

/// What a model did with each level, as a bit per `ReasoningEffort::strength`.
#[derive(Default, Clone, Copy)]
struct Seen {
    rejected: u8,
    accepted: u8,
}

/// Process-wide, because each turn builds a new client.
static SEEN: LazyLock<Mutex<HashMap<String, Seen>>> = LazyLock::new(Default::default);

#[allow(clippy::disallowed_methods)] // A poisoned map is still a valid map.
fn seen() -> std::sync::MutexGuard<'static, HashMap<String, Seen>> {
    SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn seen_for(model: &str) -> Seen {
    seen().get(model).copied().unwrap_or_default()
}

const LEVELS: [ReasoningEffort; 6] = [
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Xhigh,
    ReasoningEffort::Max,
];

fn bit(level: ReasoningEffort) -> u8 {
    1 << level.strength()
}

/// The order to try levels in. The request's own level is first. The weaker
/// levels come next, nearest first. The stronger levels come last, nearest
/// first. `None` is in the list only as the level the request asked for. No other
/// level falls to it, because it turns reasoning off.
fn candidates(requested: ReasoningEffort) -> Vec<ReasoningEffort> {
    let mut weaker: Vec<_> = LEVELS
        .into_iter()
        .filter(|l| l.strength() < requested.strength())
        .collect();
    weaker.reverse();
    let stronger = LEVELS
        .into_iter()
        .filter(|l| l.strength() > requested.strength());
    std::iter::once(requested)
        .chain(weaker)
        .chain(stronger)
        .collect()
}

/// Send `request` with `send`. When the provider rejects the effort level,
/// send it again at the nearest level that the model has not rejected. When
/// every level is rejected, the last rejection is the error.
pub(crate) async fn send<T, Fut>(
    model: &str,
    request: ConversationRequest,
    send: impl Fn(ConversationRequest) -> Fut,
) -> Result<T>
where
    Fut: Future<Output = Result<T>>,
{
    let Some(requested) = request.reasoning_effort else {
        return send(request).await;
    };
    // A level the model took before needs no copy of the request for a resend.
    if seen_for(model).accepted & bit(requested) != 0 {
        return send(request).await;
    }
    let mut last_err = None;
    for level in candidates(requested) {
        if seen_for(model).rejected & bit(level) != 0 {
            continue;
        }
        let mut attempt = request.clone();
        attempt.reasoning_effort = Some(level);
        match send(attempt).await {
            Err(err) if err.is_reasoning_effort_rejected_error() => {
                seen().entry(model.to_owned()).or_default().rejected |= bit(level);
                tracing::warn!(
                    model,
                    rejected = level.as_ref(),
                    requested = requested.as_ref(),
                    reason = %err,
                    "provider rejected the reasoning effort; trying the next level"
                );
                last_err = Some(err);
            }
            Ok(value) => {
                seen().entry(model.to_owned()).or_default().accepted |= bit(level);
                if level != requested {
                    tracing::warn!(
                        model,
                        requested = %requested.as_ref(),
                        sent = %level.as_ref(),
                        "the model does not take the requested reasoning effort; sent the nearest level it takes"
                    );
                }
                return Ok(value);
            }
            Err(err) => return Err(err),
        }
    }
    match last_err {
        Some(err) => Err(err),
        // Every level was rejected before this request: send as asked, so the caller sees the provider's own error.
        None => send(request).await,
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // A test panics on a poisoned lock.
mod tests {
    use super::*;
    use std::sync::Arc;
    use xai_grok_net::StatusCode;
    use xai_grok_sampling_types::SamplingError;

    /// A provider that takes only `accepts` and records every level it got.
    fn provider(
        accepts: &'static [ReasoningEffort],
        sent: Arc<Mutex<Vec<ReasoningEffort>>>,
    ) -> impl Fn(ConversationRequest) -> std::future::Ready<Result<ReasoningEffort>> {
        move |r| {
            let level = r.reasoning_effort.expect("an effort is always sent");
            sent.lock().unwrap().push(level);
            std::future::ready(if accepts.contains(&level) {
                Ok(level)
            } else {
                Err(SamplingError::Api {
                    status: StatusCode::BAD_REQUEST,
                    message: format!("reasoning_effort '{}' is not supported", level.as_ref()),
                    model_metadata: None,
                    retry_after_secs: None,
                    should_retry: None,
                    error_code: None,
                })
            })
        }
    }

    fn request(level: ReasoningEffort) -> ConversationRequest {
        ConversationRequest {
            reasoning_effort: Some(level),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_rejected_level_falls_to_the_nearest_accepted_one_and_is_remembered() {
        use ReasoningEffort::*;
        let route = "test-route-kimi";
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send_fn = provider(&[Low, High, Max], sent.clone());
        assert_eq!(send(route, request(Medium), &send_fn).await.unwrap(), Low);
        assert_eq!(*sent.lock().unwrap(), vec![Medium, Low]);

        sent.lock().unwrap().clear();
        assert_eq!(send(route, request(Medium), &send_fn).await.unwrap(), Low);
        assert_eq!(
            *sent.lock().unwrap(),
            vec![Low],
            "the rejected level is not sent again"
        );

        sent.lock().unwrap().clear();
        assert_eq!(send(route, request(Xhigh), &send_fn).await.unwrap(), High);
        assert_eq!(*sent.lock().unwrap(), vec![Xhigh, High]);
    }

    #[tokio::test]
    async fn every_level_rejected_returns_the_providers_error() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send_fn = provider(&[], sent.clone());
        let err = send("test-route-none", request(ReasoningEffort::High), &send_fn)
            .await
            .unwrap_err();
        assert!(err.is_reasoning_effort_rejected_error());
        assert_eq!(sent.lock().unwrap().len(), LEVELS.len());
    }

    #[tokio::test]
    async fn another_error_is_not_retried() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let counter = sent.clone();
        let send_fn = move |r: ConversationRequest| {
            counter.lock().unwrap().push(r.reasoning_effort.unwrap());
            std::future::ready(Err::<(), _>(SamplingError::Api {
                status: StatusCode::BAD_REQUEST,
                message: "context length exceeded".into(),
                model_metadata: None,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
            }))
        };
        assert!(
            send(
                "test-route-other",
                request(ReasoningEffort::Medium),
                &send_fn
            )
            .await
            .is_err()
        );
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn candidates_go_down_first_then_up_and_never_none() {
        use ReasoningEffort::*;
        assert_eq!(
            candidates(Medium),
            vec![Medium, Low, Minimal, High, Xhigh, Max]
        );
        assert_eq!(
            candidates(Max),
            vec![Max, Xhigh, High, Medium, Low, Minimal]
        );
        assert_eq!(
            candidates(Minimal),
            vec![Minimal, Low, Medium, High, Xhigh, Max]
        );
        assert_eq!(
            candidates(None),
            vec![None, Minimal, Low, Medium, High, Xhigh, Max]
        );
    }

    #[tokio::test]
    async fn a_rejected_none_goes_up_to_the_weakest_level_the_model_takes() {
        use ReasoningEffort::*;
        let route = "test-route-no-none";
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send_fn = provider(&[Low, High], sent.clone());
        assert_eq!(send(route, request(None), &send_fn).await.unwrap(), Low);
        assert_eq!(*sent.lock().unwrap(), vec![None, Minimal, Low]);

        sent.lock().unwrap().clear();
        assert_eq!(send(route, request(None), &send_fn).await.unwrap(), Low);
        assert_eq!(*sent.lock().unwrap(), vec![Low], "the answer is remembered");
    }

    #[tokio::test]
    async fn a_model_that_takes_none_gets_none() {
        use ReasoningEffort::*;
        let sent = Arc::new(Mutex::new(Vec::new()));
        let send_fn = provider(&[None, Low], sent.clone());
        assert_eq!(
            send("test-route-takes-none", request(None), &send_fn)
                .await
                .unwrap(),
            None
        );
        assert_eq!(*sent.lock().unwrap(), vec![None]);
    }
}
