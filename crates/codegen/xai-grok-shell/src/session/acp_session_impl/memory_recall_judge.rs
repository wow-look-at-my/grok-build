//! The judge of a memory recall: a small model call that reads the candidate notes beside the
//! prompt and names the ones worth showing.

use super::*;
use xai_grok_memory::V2RecallHit;

/// The harness model slot of the judge.
const JUDGE_SLOT: &str = "memory_recall";
/// The turn waits on the judge. Past this, the recall shows only the notes that stand alone.
const JUDGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);
const JUDGE_MAX_OUTPUT_TOKENS: u32 = 64;
/// Marks the judge's request apart from a turn's.
const JUDGE_REQ_ID_PREFIX: &str = "xai-memory-recall-judge-";
const JUDGE_NOTE_CHARS: usize = 600;

const JUDGE_SYSTEM_PROMPT: &str = "You decide which stored notes a coding assistant sees beside \
    a new message. Each note was found by a word or vector search, and most such finds are \
    noise. A note is worth showing only when it is about the same subject as the message: the \
    same file, tool, command, component, ticket or decision. A note that only shares common \
    words with the message is not. A note that repeats a general working rule is not. When the \
    message is a short remark, a status question or a correction of the assistant, no note is \
    worth showing.\n\nReply with one JSON object and nothing else: {\"show\": [numbers of the \
    notes to show]}. An empty list is a good answer.";

/// What the judge reads: the message, then each candidate under its number.
pub(super) fn judge_request_text(prompt: &str, mid_task: bool, hits: &[V2RecallHit]) -> String {
    let source = if mid_task {
        "The assistant's own text, in the middle of a task"
    } else {
        "The user's message"
    };
    let mut text = format!("{source}:\n<message>\n{prompt}\n</message>\n\nCandidate notes:\n");
    for (index, hit) in hits.iter().enumerate() {
        let snippet: String = hit.snippet.chars().take(JUDGE_NOTE_CHARS).collect();
        text.push_str(&format!(
            "\n<note number=\"{}\" title=\"{}\">\n{snippet}\n</note>\n",
            index + 1,
            hit.title.replace('"', "'"),
        ));
    }
    text
}

/// The numbers the judge named, as positions in the candidate list. `None` when the reply is
/// not the object that was asked for.
pub(super) fn parse_judge_reply(reply: &str, candidates: usize) -> Option<Vec<usize>> {
    #[derive(serde::Deserialize)]
    struct Reply {
        show: Vec<usize>,
    }
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    let reply: Reply = serde_json::from_str(reply.get(start..=end)?).ok()?;
    let mut positions: Vec<usize> = reply
        .show
        .into_iter()
        .filter(|number| (1..=candidates).contains(number))
        .map(|number| number - 1)
        .collect();
    positions.sort_unstable();
    positions.dedup();
    Some(positions)
}

impl SessionActor {
    /// Ask the judge which of `hits` to show. `None` when it gave no usable answer.
    pub(super) async fn judge_memory_recall(
        &self,
        prompt: &str,
        mid_task: bool,
        hits: &[V2RecallHit],
    ) -> Option<Vec<usize>> {
        let mut request = ConversationRequest {
            items: vec![
                ConversationItem::system(JUDGE_SYSTEM_PROMPT),
                ConversationItem::user(judge_request_text(prompt, mid_task, hits)),
            ],
            temperature: Some(0.0),
            max_output_tokens: Some(JUDGE_MAX_OUTPUT_TOKENS),
            x_grok_conv_id: Some(format!("{JUDGE_REQ_ID_PREFIX}{}", uuid::Uuid::new_v4())),
            x_grok_req_id: Some(format!("{JUDGE_REQ_ID_PREFIX}{}", uuid::Uuid::new_v4())),
            x_grok_session_id: Some(self.session_info.id.to_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            ..ConversationRequest::default()
        };
        let slot_sampler = self.resolve_slot_sampler(JUDGE_SLOT).await;
        let client = match slot_sampler {
            Some((client, config)) => {
                request.model = Some(config.model);
                client
            }
            None => {
                request.model = Some(self.reconstruct_full_config().await.model);
                match self.prepare_chat_completion(false).await {
                    Ok(client) => client,
                    Err(error) => {
                        self.report_judge_failure(&error.to_string());
                        return None;
                    }
                }
            }
        };
        let client =
            self.memory_billed_client(client, &self.memory.token_totals.recall_cost_usd_ticks);
        let reply = xai_grok_sampler::timeout_excluding_queue(
            JUDGE_TIMEOUT,
            client.conversation_collect(request),
        )
        .await;
        let reply = match reply {
            Ok(Ok(response)) => response.assistant_text(),
            Ok(Err(error)) => {
                self.report_judge_failure(&error.to_string());
                return None;
            }
            Err(_) => {
                self.report_judge_failure("no answer within the time limit");
                return None;
            }
        };
        let positions = parse_judge_reply(&reply, hits.len());
        if positions.is_none() {
            self.report_judge_failure("the reply was not the JSON object that was asked for");
        }
        positions
    }

    fn report_judge_failure(&self, reason: &str) {
        tracing::warn!(
            target: xai_grok_telemetry::memory_log::TARGET,
            session_id = %self.session_info.id.0,
            %reason,
            "MEMORY_RECALL: the judge gave no answer; only notes that share a name with the prompt are shown"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_judge_reply_is_read_as_positions_in_the_candidate_list() {
        assert_eq!(
            parse_judge_reply(r#"{"show": [2, 1, 2]}"#, 3),
            Some(vec![0, 1])
        );
        assert_eq!(parse_judge_reply(r#"{"show": []}"#, 3), Some(vec![]));
        // A model that wraps the object in prose or a fence still answered.
        assert_eq!(
            parse_judge_reply("```json\n{\"show\": [3]}\n```", 3),
            Some(vec![2])
        );
        // A number outside the list names no note.
        assert_eq!(parse_judge_reply(r#"{"show": [0, 4, 9]}"#, 3), Some(vec![]));
    }

    #[test]
    fn a_reply_that_is_not_the_object_is_no_answer() {
        for reply in ["", "none of them", r#"{"keep": [1]}"#, r#"{"show": "all"}"#] {
            assert_eq!(parse_judge_reply(reply, 3), None, "{reply}");
        }
    }
}
