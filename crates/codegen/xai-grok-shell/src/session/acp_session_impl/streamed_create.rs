//! Refuses a create over an existing file while the call still streams.
use super::*;

/// The longest string value kept. A path is short, and file content is never needed.
const FIELD_VALUE_CAP: usize = 8 * 1024;

/// Where the scanner is in the arguments object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Before the opening brace.
    Start,
    /// Before a key, or after a value.
    Key,
    InKey,
    Colon,
    Value,
    InString,
    Scalar,
    /// Inside a nested array or object.
    Nested {
        depth: u32,
        in_string: bool,
    },
    /// The object closed, or the text is not an object.
    Done,
}

/// One JSON string as it arrives.
#[derive(Debug, Default)]
struct StringDecoder {
    text: String,
    /// The text passed the cap. The value is not kept.
    dropped: bool,
    escaped: bool,
    /// Hex digits still to come of a `\u` escape, and the value so far.
    unicode: Option<(u8, u32)>,
    high_surrogate: Option<u32>,
}

impl StringDecoder {
    /// Take one character. Returns true when it is the closing quote.
    fn push(&mut self, c: char) -> bool {
        if let Some((left, value)) = self.unicode {
            let value = (value << 4) | c.to_digit(16).unwrap_or(0);
            if left > 1 {
                self.unicode = Some((left - 1, value));
            } else {
                self.unicode = None;
                self.push_code_unit(value);
            }
            return false;
        }
        if self.escaped {
            self.escaped = false;
            match c {
                'u' => self.unicode = Some((4, 0)),
                'n' => self.keep('\n'),
                't' => self.keep('\t'),
                'r' => self.keep('\r'),
                'b' => self.keep('\u{8}'),
                'f' => self.keep('\u{c}'),
                other => self.keep(other),
            }
            return false;
        }
        match c {
            '\\' => self.escaped = true,
            '"' => return true,
            other => self.keep(other),
        }
        false
    }

    fn push_code_unit(&mut self, unit: u32) {
        if let Some(high) = self.high_surrogate.take()
            && (0xDC00..0xE000).contains(&unit)
        {
            let scalar = 0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00);
            self.keep(char::from_u32(scalar).unwrap_or(char::REPLACEMENT_CHARACTER));
        } else if (0xD800..0xDC00).contains(&unit) {
            self.high_surrogate = Some(unit);
        } else {
            self.keep(char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }

    fn keep(&mut self, c: char) {
        if self.text.len() + c.len_utf8() > FIELD_VALUE_CAP {
            self.dropped = true;
        }
        if !self.dropped {
            self.text.push(c);
        }
    }
}

/// The top-level string fields of a streaming arguments object that have arrived whole.
#[derive(Debug)]
pub(crate) struct WholeFields {
    at: At,
    key: String,
    string: StringDecoder,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl Default for WholeFields {
    fn default() -> Self {
        Self {
            at: At::Start,
            key: String::new(),
            string: StringDecoder::default(),
            fields: serde_json::Map::new(),
        }
    }
}

impl WholeFields {
    /// Take one argument fragment. Returns true when a field closed in it.
    pub(crate) fn push(&mut self, fragment: &str) -> bool {
        let mut closed = false;
        for c in fragment.chars() {
            if self.at == At::Done {
                break;
            }
            closed |= self.step(c);
        }
        closed
    }

    pub(crate) fn fields(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.fields
    }

    fn step(&mut self, c: char) -> bool {
        match self.at {
            At::Start => match c {
                '{' => self.at = At::Key,
                c if c.is_whitespace() => {}
                _ => self.at = At::Done,
            },
            At::Key => match c {
                '"' => {
                    self.string = StringDecoder::default();
                    self.at = At::InKey;
                }
                '}' => self.at = At::Done,
                _ => {}
            },
            At::InKey => {
                if self.string.push(c) {
                    self.key = std::mem::take(&mut self.string.text);
                    self.at = At::Colon;
                }
            }
            At::Colon => {
                if c == ':' {
                    self.at = At::Value;
                }
            }
            At::Value => match c {
                '"' => {
                    self.string = StringDecoder::default();
                    self.at = At::InString;
                }
                '{' | '[' => {
                    self.at = At::Nested {
                        depth: 1,
                        in_string: false,
                    }
                }
                c if c.is_whitespace() => {}
                _ => self.at = At::Scalar,
            },
            At::InString => {
                if self.string.push(c) {
                    self.at = At::Key;
                    let value = std::mem::take(&mut self.string);
                    if !value.dropped {
                        self.fields.insert(
                            std::mem::take(&mut self.key),
                            serde_json::Value::String(value.text),
                        );
                        return true;
                    }
                }
            }
            At::Scalar => match c {
                ',' => self.at = At::Key,
                '}' => self.at = At::Done,
                _ => {}
            },
            At::Nested { depth, in_string } => {
                self.at = if in_string {
                    // The decoder tracks escapes. The text itself is not kept.
                    let closed = self.string.push(c);
                    self.string.text.clear();
                    At::Nested {
                        depth,
                        in_string: !closed,
                    }
                } else {
                    match c {
                        '"' => {
                            self.string = StringDecoder::default();
                            At::Nested {
                                depth,
                                in_string: true,
                            }
                        }
                        '{' | '[' => At::Nested {
                            depth: depth + 1,
                            in_string: false,
                        },
                        '}' | ']' if depth == 1 => At::Key,
                        '}' | ']' => At::Nested {
                            depth: depth - 1,
                            in_string: false,
                        },
                        _ => self.at,
                    }
                };
            }
            At::Done => {}
        }
        false
    }
}

/// One streaming call, as the create check sees it.
#[derive(Debug, Default)]
pub(crate) struct StreamedCall {
    /// The id the stream gave the call, when it gave one.
    pub(crate) id: Option<String>,
    pub(crate) fields: WholeFields,
    /// Set once the call is refused. The fragments still in flight are not checked again.
    pub(crate) refused: bool,
}

impl SessionActor {
    /// Check a streaming tool call after one fragment. When its whole fields
    /// show a create over a file that has content, record the refusal for the
    /// call and end the response there. The model then sends no content for it.
    pub(super) async fn refuse_streamed_create(
        self: &Arc<Self>,
        request_id: &xai_grok_sampler::types::RequestId,
        tool_index: u32,
        id: Option<&str>,
        arguments_delta: Option<&str>,
    ) {
        let (wire_name, fields) = {
            let mut live = self.streaming_tool_titles.lock();
            let Some(entry) = live.get_mut(&tool_index) else {
                return;
            };
            let call = &mut entry.create_check;
            if call.id.is_none() {
                call.id = id.map(str::to_owned);
            }
            if call.refused || !arguments_delta.is_some_and(|delta| call.fields.push(delta)) {
                return;
            }
            (entry.name.clone(), call.fields.fields().clone())
        };
        let bridge = self.agent.borrow().tool_bridge().clone();
        let Some(refusal) = bridge
            .refuse_create_over_existing(&wire_name, serde_json::Value::Object(fields.clone()))
            .await
        else {
            return;
        };
        let call_id = {
            let mut live = self.streaming_tool_titles.lock();
            // A new stream attempt replaced this call while the check ran.
            let Some(entry) = live.get_mut(&tool_index) else {
                return;
            };
            if entry.create_check.refused {
                return;
            }
            entry.create_check.refused = true;
            entry
                .create_check
                .id
                .clone()
                .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple()))
        };
        xai_grok_telemetry::unified_log::info(
            "shell.streamed_create.refused",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({ "tool_name": wire_name, "tool_index": tool_index })),
        );
        self.refused_creates.lock().insert(call_id.clone(), refusal);
        self.sampler_handle.cut_at_tool_call(
            request_id.clone(),
            xai_grok_sampler::CutToolCall {
                id: call_id,
                name: wire_name,
                arguments: serde_json::Value::Object(fields).to_string(),
            },
        );
    }

    /// Fail each call that was refused while it streamed. Returns the calls that still run.
    pub(super) async fn fail_refused_creates(
        &self,
        tool_calls: Vec<crate::sampling::types::ToolCallResponse>,
    ) -> Result<Vec<crate::sampling::types::ToolCallResponse>, acp::Error> {
        let mut refused = std::mem::take(&mut *self.refused_creates.lock());
        if refused.is_empty() {
            return Ok(tool_calls);
        }
        let mut run = Vec::with_capacity(tool_calls.len());
        for call in tool_calls {
            let Some(refusal) = refused.remove(&call.id) else {
                run.push(call);
                continue;
            };
            // The client needs the call registered before it can show the failure.
            let tool_call_id = acp::ToolCallId::new(std::sync::Arc::from(call.id.clone()));
            let raw_input =
                serde_json::from_str::<serde_json::Value>(&call.function.arguments).ok();
            self.send_update(
                acp::SessionUpdate::ToolCall(
                    acp::ToolCall::new(tool_call_id.clone(), call.function.name.clone())
                        .kind(acp::ToolKind::Edit)
                        .status(acp::ToolCallStatus::Pending)
                        .raw_input(raw_input)
                        .meta(self.stamp_tool_meta(None, &call.function.name, None)),
                ),
                None,
            )
            .await;
            self.handle_tool_not_executed(&call.id, &tool_call_id, refusal)
                .await?;
        }
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(fragments: &[&str]) -> serde_json::Value {
        let mut fields = WholeFields::default();
        for fragment in fragments {
            fields.push(fragment);
        }
        serde_json::Value::Object(fields.fields().clone())
    }

    #[test]
    fn a_field_counts_only_after_its_closing_quote() {
        let mut fields = WholeFields::default();
        assert!(!fields.push(r#"{"file_path":"/repo/src/ma"#));
        assert!(fields.fields().is_empty(), "the path is still arriving");
        assert!(fields.push(r#"in.rs","content":"fn ma"#));
        assert_eq!(
            serde_json::Value::Object(fields.fields().clone()),
            serde_json::json!({ "file_path": "/repo/src/main.rs" })
        );
    }

    #[test]
    fn an_empty_string_counts_once_it_closes() {
        assert_eq!(
            whole(&[r#"{"file_path":"a.rs","old_string":""#]),
            serde_json::json!({ "file_path": "a.rs" })
        );
        assert_eq!(
            whole(&[r#"{"file_path":"a.rs","old_string":"""#]),
            serde_json::json!({ "file_path": "a.rs", "old_string": "" })
        );
    }

    #[test]
    fn an_escape_split_across_fragments_decodes() {
        assert_eq!(
            whole(&[r#"{"p":"a\"#, r#"\b\u00"#, r#"e9\ud83d"#, r#"\ude00\"c"}"#]),
            serde_json::json!({ "p": "a\\b\u{e9}\u{1F600}\"c" })
        );
    }

    #[test]
    fn nested_values_and_scalars_are_skipped() {
        assert_eq!(
            whole(&[
                r#" {"edits":[{"file_path":"inner","t":"]}\""}],"n":12,"ok":true,"#,
                r#""file_path":"outer"}"#
            ]),
            serde_json::json!({ "file_path": "outer" })
        );
    }

    #[test]
    fn text_after_the_object_and_non_objects_add_nothing() {
        assert_eq!(
            whole(&[r#"{"a":"1"} {"b":"2"}"#]),
            serde_json::json!({ "a": "1" })
        );
        assert_eq!(whole(&[r#"["a","b"]"#]), serde_json::json!({}));
    }

    /// Feed one streaming `search_replace` call to a session, fragment by fragment.
    /// Returns the refusal recorded for the call after each fragment.
    async fn refusals_after_each_fragment(fragments: Vec<String>) -> Vec<Option<String>> {
        use super::super::replay_buffer_send_update_tests::make_replay_send_update_fixture;
        use super::super::support::{arm_tools, read_and_edit_toolset};
        use xai_grok_sampler::{RequestId, SamplingEvent};
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let mut fixture = make_replay_send_update_fixture().await;
                arm_tools(&mut fixture.actor, read_and_edit_toolset()).await;
                let actor = Arc::new(fixture.actor);
                let request_id = RequestId::random();
                let (tx, _rx) = tokio::sync::oneshot::channel();
                actor.turn_stream_drained.lock().insert(
                    request_id.clone(),
                    crate::session::acp_session::StreamOwnership::with_waiter(Some(tx)),
                );
                actor
                    .handle_sampling_event(SamplingEvent::StreamStarted {
                        request_id: request_id.clone(),
                        timestamp_ms: 0,
                    })
                    .await;
                let mut seen = Vec::new();
                for (at, fragment) in fragments.into_iter().enumerate() {
                    actor
                        .handle_sampling_event(SamplingEvent::ToolCallDelta {
                            request_id: request_id.clone(),
                            tool_index: 0,
                            id: (at == 0).then(|| "call-1".to_string()),
                            name: (at == 0).then(|| "search_replace".to_string()),
                            arguments_delta: Some(fragment),
                        })
                        .await;
                    seen.push(actor.refused_creates.lock().get("call-1").cloned());
                }
                seen
            })
            .await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_create_over_an_existing_file_is_refused_when_its_fields_close() {
        use super::super::support::at;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        let path = path.to_string_lossy().into_owned();
        let (head, tail) = path.split_at(path.len() - 4);

        let seen = refusals_after_each_fragment(vec![
            format!(r#"{{"file_path":"{head}"#),
            format!(r#"{tail}","old_string":""#),
            r#"","new_string":"fn"#.to_string(),
            r#" main() { todo!() }"#.to_string(),
        ])
        .await;

        assert_eq!(*at(&seen, 0), None, "the path is still arriving");
        assert_eq!(
            *at(&seen, 1),
            None,
            "old_string has not closed, so it may not be empty"
        );
        let refusal = at(&seen, 2)
            .as_deref()
            .expect("refused once both fields closed");
        assert!(refusal.contains("already exists"), "{refusal}");
        assert!(refusal.contains("existing.rs"), "{refusal}");
        assert_eq!(at(&seen, 3), at(&seen, 2));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("existing.rs")).unwrap(),
            "fn main() {}\n"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_create_of_a_new_file_and_an_edit_of_an_existing_one_are_not_refused() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.rs");
        std::fs::write(&existing, "fn main() {}\n").unwrap();
        let new_path = dir.path().join("new.rs");

        let create = refusals_after_each_fragment(vec![format!(
            r#"{{"file_path":"{}","old_string":"","new_string":"fn main() {{}}"}}"#,
            new_path.display()
        )])
        .await;
        assert_eq!(create, vec![None]);

        let edit = refusals_after_each_fragment(vec![format!(
            r#"{{"file_path":"{}","old_string":"main","new_string":"start"}}"#,
            existing.display()
        )])
        .await;
        assert_eq!(edit, vec![None]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_call_fails_with_the_refusal_and_runs_nothing() {
        use super::super::replay_buffer_send_update_tests::make_replay_send_update_fixture;
        use super::super::support::{arm_tools, read_and_edit_toolset, search_replace_call_at};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.rs");
        std::fs::write(&path, "abc\n").unwrap();
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let mut fixture = make_replay_send_update_fixture().await;
                arm_tools(&mut fixture.actor, read_and_edit_toolset()).await;
                let mut event_rx = fixture.event_rx;
                let actor = fixture.actor;
                actor
                    .refused_creates
                    .lock()
                    .insert("call-1".to_string(), "Error: refused".to_string());
                // The call as sent would edit the file. Only the refusal may answer it.
                let call = search_replace_call_at("call-1", &path.to_string_lossy());
                let run = actor.fail_refused_creates(vec![call]).await.unwrap();
                assert!(run.is_empty(), "a refused call must not run");
                assert!(actor.refused_creates.lock().is_empty());
                let mut shown = String::new();
                while let Ok(event) = event_rx.try_recv() {
                    shown.push_str(&format!("{event:?}\n"));
                }
                assert!(
                    shown.contains("Failed") && shown.contains("Error: refused"),
                    "the client must show the call failed with the refusal: {shown}"
                );
            })
            .await;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abc\n");
    }

    #[test]
    fn a_value_over_the_cap_is_not_kept() {
        let big = "x".repeat(FIELD_VALUE_CAP + 1);
        let mut fields = WholeFields::default();
        assert!(!fields.push(&format!(r#"{{"content":"{big}","#)));
        assert!(fields.push(r#""file_path":"a.rs"}"#));
        assert_eq!(
            serde_json::Value::Object(fields.fields().clone()),
            serde_json::json!({ "file_path": "a.rs" })
        );
    }
}
