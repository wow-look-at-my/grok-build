//! Ends a response at a tool call the caller already refused.

use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use tokio_util::sync::CancellationToken;
use xai_grok_sampling_types::{ConversationItem, ConversationResponse, StopReason, ToolCall};

/// The refused call, as the response records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutToolCall {
    /// The id the stream gave the call. The caller's own id when the stream gave none.
    pub id: String,
    pub name: String,
    /// Whole JSON. It replaces the arguments the stream did not finish.
    pub arguments: String,
}

/// One request's cut. A clone shares the state.
#[derive(Clone, Default)]
pub(crate) struct StreamCut {
    call: Arc<Mutex<Option<CutToolCall>>>,
    stop: CancellationToken,
}

impl StreamCut {
    /// Ask for the cut. The first call wins: a response ends at one place.
    pub(crate) fn request(&self, call: CutToolCall) {
        let mut slot = self.slot();
        if slot.is_none() {
            *slot = Some(call);
            self.stop.cancel();
        }
    }

    pub(crate) fn requested(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// End `raw` when the cut is asked for. A backend transform reads the end
    /// of its raw stream as the end of the response.
    pub(crate) fn wrap<'a, T: Send + 'a>(&self, raw: BoxStream<'a, T>) -> BoxStream<'a, T> {
        raw.take_until(self.stop.clone().cancelled_owned()).boxed()
    }

    /// Put the refused call on a response that the cut ended. No effect on a
    /// response that no cut was asked for.
    pub(crate) fn apply(&self, response: &mut ConversationResponse) {
        let Some(cut) = self.slot().clone() else {
            return;
        };
        let assistant = response.items.iter_mut().rev().find_map(|item| match item {
            ConversationItem::Assistant(assistant) => Some(assistant),
            _ => None,
        });
        let assistant = match assistant {
            Some(assistant) => assistant,
            None => {
                response.items.push(ConversationItem::assistant(""));
                let Some(ConversationItem::Assistant(assistant)) = response.items.last_mut() else {
                    return;
                };
                assistant
            }
        };
        let arguments = Arc::<str>::from(cut.arguments);
        match assistant
            .tool_calls
            .iter()
            .position(|call| call.id.as_ref() == cut.id)
        {
            // A transform that keeps an unfinished call keeps its cut arguments.
            Some(at) => {
                assistant.tool_calls.truncate(at + 1);
                if let Some(call) = assistant.tool_calls.last_mut() {
                    call.arguments = arguments;
                }
            }
            None => {
                // The stream gave the call no id, so a transform kept it
                // under another. Its cut arguments are not JSON, and no later
                // request may replay them.
                while assistant.tool_calls.last().is_some_and(|call| {
                    serde_json::from_str::<serde_json::Value>(&call.arguments).is_err()
                }) {
                    assistant.tool_calls.pop();
                }
                assistant.tool_calls.push(ToolCall {
                    id: Arc::<str>::from(cut.id),
                    name: cut.name,
                    arguments,
                    vendor: Default::default(),
                });
            }
        }
        response.stop_reason = Some(StopReason::ToolCalls);
    }

    /// The slot, taken back from a holder that died holding it.
    #[allow(clippy::disallowed_methods)]
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<CutToolCall>> {
        self.call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    fn cut_call() -> CutToolCall {
        CutToolCall {
            id: "call-1".to_owned(),
            name: "write".to_owned(),
            arguments: r#"{"file_path":"a.rs"}"#.to_owned(),
        }
    }

    fn response_with(tool_calls: Vec<ToolCall>) -> ConversationResponse {
        let mut item = ConversationItem::assistant("text so far");
        if let ConversationItem::Assistant(assistant) = &mut item {
            assistant.tool_calls = tool_calls;
        }
        ConversationResponse {
            items: vec![item],
            stop_reason: None,
            usage: None,
            cost_usd_ticks: None,
            message_chunks_emitted: 0,
            doom_loop_signals: Vec::new(),
            stop_message: None,
            message_id: None,
            raw_stop_reason: None,
            stop_sequence: None,
        }
    }

    fn calls(response: &ConversationResponse) -> Vec<(String, String)> {
        response
            .assistant()
            .expect("an assistant item")
            .tool_calls
            .iter()
            .map(|call| (call.id.to_string(), call.arguments.to_string()))
            .collect()
    }

    fn call(id: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: Arc::<str>::from(id),
            name: "write".to_owned(),
            arguments: Arc::<str>::from(arguments),
            vendor: Default::default(),
        }
    }

    #[tokio::test]
    async fn a_cut_ends_the_raw_stream_that_would_never_end() {
        let cut = StreamCut::default();
        let mut raw = cut.wrap(stream::iter([1, 2]).chain(stream::pending()).boxed());
        assert_eq!(raw.next().await, Some(1));
        assert_eq!(raw.next().await, Some(2));
        cut.request(cut_call());
        assert_eq!(raw.next().await, None);
        assert!(cut.requested());
    }

    #[test]
    fn the_refused_call_is_added_to_a_response_that_dropped_it() {
        let cut = StreamCut::default();
        cut.request(cut_call());
        let mut response = response_with(vec![call("call-0", "{}")]);
        cut.apply(&mut response);
        assert_eq!(
            calls(&response),
            vec![
                ("call-0".to_owned(), "{}".to_owned()),
                ("call-1".to_owned(), r#"{"file_path":"a.rs"}"#.to_owned()),
            ]
        );
        assert_eq!(response.stop_reason, Some(StopReason::ToolCalls));
    }

    #[test]
    fn cut_arguments_replace_the_unfinished_ones_and_later_calls_go() {
        let cut = StreamCut::default();
        cut.request(cut_call());
        let mut response = response_with(vec![
            call("call-1", r#"{"file_path":"a.rs","content":"fn ma"#),
            call("call-2", r#"{"file_"#),
        ]);
        cut.apply(&mut response);
        assert_eq!(
            calls(&response),
            vec![("call-1".to_owned(), r#"{"file_path":"a.rs"}"#.to_owned())]
        );
    }

    #[test]
    fn an_unfinished_call_kept_under_another_id_is_replaced() {
        let cut = StreamCut::default();
        cut.request(cut_call());
        let mut response = response_with(vec![
            call("call-0", "{}"),
            call("", r#"{"file_path":"a.rs","content":"fn ma"#),
        ]);
        cut.apply(&mut response);
        assert_eq!(
            calls(&response),
            vec![
                ("call-0".to_owned(), "{}".to_owned()),
                ("call-1".to_owned(), r#"{"file_path":"a.rs"}"#.to_owned()),
            ]
        );
    }

    #[test]
    fn a_response_with_no_assistant_item_gets_one() {
        let cut = StreamCut::default();
        cut.request(cut_call());
        let mut response = response_with(Vec::new());
        response.items.clear();
        cut.apply(&mut response);
        assert_eq!(calls(&response).len(), 1);
    }

    #[test]
    fn no_cut_leaves_the_response_as_it_is() {
        let mut response = response_with(vec![call("call-0", "{}")]);
        StreamCut::default().apply(&mut response);
        assert_eq!(calls(&response).len(), 1);
        assert_eq!(response.stop_reason, None);
    }

    #[test]
    fn the_first_cut_wins() {
        let cut = StreamCut::default();
        cut.request(cut_call());
        cut.request(CutToolCall {
            id: "call-9".to_owned(),
            ..cut_call()
        });
        let mut response = response_with(Vec::new());
        cut.apply(&mut response);
        assert_eq!(
            calls(&response).first().map(|c| c.0.as_str()),
            Some("call-1")
        );
    }
}
