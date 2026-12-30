//! Mid-turn interjection images: harvesting images from queued rows and the `drain_pending_interjections` image pipeline.
use super::support::*;
use super::*;

/// Send-now of an image-bearing queued prompt keeps its `ContentBlock::Image`s on the promoted row.
#[tokio::test]
async fn queue_send_now_keeps_prompt_block_images_on_promoted_row() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.front_message_committed = true;
                let mut item = user_item("p1", "A");
                item.prompt_blocks
                    .push(acp::ContentBlock::Image(test_image_content()));
                state.pending_inputs.push_back(item);
            }
            *actor
                .current_prompt_id
                .lock()
                .expect("current_prompt_id mutex poisoned") = Some("running".into());

            let cancel = actor
                .handle_interject_queued_prompt("p1", 0, None, None)
                .await
                .cancel_running_turn;
            assert!(cancel, "promotion behind a running turn requests cancel");

            let state = actor.state.lock().await;
            let promoted = state
                .pending_inputs
                .iter()
                .find(|i| i.prompt_id == "p1")
                .expect("promoted row stays queued to run next");
            assert_eq!(
                promoted
                    .prompt_blocks
                    .iter()
                    .filter(|b| matches!(b, acp::ContentBlock::Image(_)))
                    .count(),
                1,
                "image blocks must survive promotion"
            );
            assert!(
                actor.pending_interjections.is_empty(),
                "send-now never buffers into the running turn"
            );
        })
        .await;
}

/// Send Now during an active goal turn merges into the turn and steers the
/// planner that is ALREADY running. The planner run is neither cancelled nor
/// replaced, and the text (with its images) still reaches the parent turn as an
/// interjection.
#[tokio::test]
async fn goal_send_now_steers_the_live_planner_without_restarting_it() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let (coordinator_tx, mut coordinator_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            actor.tool_context.subagent_event_tx = Some(coordinator_tx);
            let actor = std::sync::Arc::new(actor);
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
            }
            actor.goal_tracker.lock().create_goal(
                "goal".into(),
                "objective".into(),
                None,
                0,
                "2026-01-01T00:00:00Z".into(),
                None,
            );
            let cancel = tokio_util::sync::CancellationToken::new();
            let planner_id = actor.goal_tracker.lock().start_planner_run(cancel.clone());
            *planner_id.lock().unwrap() = Some("live-planner".to_owned());

            let (respond_to, response_rx) = tokio::sync::oneshot::channel();
            let cancelled = actor
                .queue_input(QueueInputRequest {
                    send_now: true,
                    ..queue_input_request(
                        vec![
                            acp::ContentBlock::Text(acp::TextContent::new("steer")),
                            acp::ContentBlock::Image(test_image_content()),
                        ],
                        "steer-image",
                        respond_to,
                    )
                })
                .await;

            assert!(!cancelled, "a goal send-now merges into the running turn");
            assert!(
                !cancel.is_cancelled(),
                "the live planner is steered, never restarted"
            );
            assert!(matches!(
                response_rx.await.unwrap().unwrap().completion_kind,
                PromptCompletionKind::RemovedFromQueue
            ));
            assert!(
                actor.goal_tracker.lock().take_planner_run().is_some(),
                "the planner run survives the send-now"
            );
            match coordinator_rx.try_recv() {
                Ok(
                    xai_grok_tools::implementations::grok_build::task::types::SubagentEvent::Interject {
                        subagent_id,
                        text,
                    },
                ) => {
                    assert_eq!(subagent_id, "live-planner", "addressed at the live planner");
                    assert_eq!(
                        text,
                        crate::session::goal_planner::planner_context_message("steer"),
                        "the planner receives the send-now text as context"
                    );
                }
                Ok(_) => panic!("send-now must reach the planner as an Interject"),
                Err(err) => panic!("send-now never reached the planner: {err:?}"),
            }
            assert!(
                coordinator_rx.try_recv().is_err(),
                "one send-now is one planner interjection"
            );
            let interjections = actor.pending_interjections.drain_all();
            let [inj] = interjections.as_slice() else {
                panic!("expected one interjection: {interjections:?}");
            };
            assert_eq!(inj.text, "steer");
            assert_eq!(inj.attachments.len(), 1);
        })
        .await;
}

/// The goal exception for the send-now of an ALREADY-QUEUED row: a command row
/// is promoted to run as its own turn. Steering it would hand the model the
/// literal `/cmd args` (only a prompt's leading token is resolved), so the
/// planner must not see it and the row must keep its turn.
#[tokio::test]
async fn goal_queued_send_now_promotes_a_command_row_instead_of_steering_it() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.front_message_committed = true;
                state
                    .pending_inputs
                    .push_back(slash_command_item("cmd1", "/pr-cleanup fix the branch"));
            }
            *actor
                .current_prompt_id
                .lock()
                .expect("current_prompt_id mutex poisoned") = Some("running".into());
            actor.goal_tracker.lock().create_goal(
                "goal".into(),
                "objective".into(),
                None,
                0,
                "2026-01-01T00:00:00Z".into(),
                None,
            );

            let cancel = actor
                .handle_interject_queued_prompt("cmd1", 0, None, None)
                .await
                .cancel_running_turn;
            assert!(!cancel, "a goal turn is never cancelled for a send-now");

            assert!(
                actor.pending_interjections.is_empty(),
                "a command line is never steered into the goal turn as text"
            );
            let state = actor.state.lock().await;
            assert!(
                state
                    .pending_inputs
                    .iter()
                    .any(|item| item.prompt_id == "cmd1"),
                "the command row keeps its own turn: {:?}",
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>()
            );
        })
        .await;
}

/// A send-now of a queued `/goal clear` or `/goal pause` cancels the goal turn.
/// The command then runs as the next turn. Without the cancel it waits for a
/// turn that the goal keeps running.
#[tokio::test]
async fn goal_queued_send_now_of_a_goal_stop_command_cancels_the_goal_turn() {
    for command in ["/goal clear", "/goal pause"] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (actor, _rx) = build_actor().await;
                {
                    let mut state = actor.state.lock().await;
                    state.pending_inputs.push_back(user_item("running", "A"));
                    state.running_task = Some(running_task_stub("running"));
                    state.front_message_committed = true;
                    state.pending_inputs.push_back(user_item("later", "A"));
                    state
                        .pending_inputs
                        .push_back(slash_command_item("cmd1", command));
                }
                *actor
                    .current_prompt_id
                    .lock()
                    .expect("current_prompt_id mutex poisoned") = Some("running".into());
                actor.goal_tracker.lock().create_goal(
                    "goal".into(),
                    "objective".into(),
                    None,
                    0,
                    "2026-01-01T00:00:00Z".into(),
                    None,
                );

                let cancel = actor
                    .handle_interject_queued_prompt("cmd1", 0, None, None)
                    .await
                    .cancel_running_turn;
                assert!(cancel, "{command} must cancel the goal turn");

                assert!(actor.pending_interjections.is_empty());
                let state = actor.state.lock().await;
                assert_eq!(
                    state
                        .pending_inputs
                        .iter()
                        .map(|item| item.prompt_id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["running", "cmd1", "later"],
                    "{command} runs next, as its own turn"
                );
            })
            .await;
    }
}

/// Draining an image-bearing interjection injects structured `ContentPart::Image` parts (base64 data URLs) on the synthetic user message.
/// The message keeps `SyntheticReason::Interjection`.
#[tokio::test]
async fn drain_interjection_with_images_attaches_image_parts() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            actor.pending_interjections.push(PendingInterjection {
                text: "look at [Image #1]".to_string(),
                attachments: vec![test_image_content()],
            });

            assert!(actor.drain_pending_interjections().await);

            let conversation = actor.chat_state_handle.get_conversation().await;
            let user_item = match conversation.last() {
                Some(ConversationItem::User(u)) => u,
                other => panic!("conversation tail must be a user item, got: {other:?}"),
            };
            assert_eq!(user_item.synthetic_reason, SyntheticReason::Interjection);
            let image_urls: Vec<&str> = user_item
                .content
                .iter()
                .filter_map(|p| match p {
                    xai_grok_sampling_types::ContentPart::Image { url } => Some(url.as_ref()),
                    _ => None,
                })
                .collect();
            let [url] = image_urls.as_slice() else {
                panic!("image part must be attached: {image_urls:?}");
            };
            assert!(
                url.starts_with("data:image/"),
                "inline base64 data URL expected, got {}",
                url.get(..url.len().min(32)).unwrap_or(*url)
            );
            let text = conversation.last().unwrap().text_content();
            assert!(
                text.contains("[Image #1]") && text.contains("<user_query>"),
                "placeholder text must survive in the wrapped query, got: {text}"
            );
        })
        .await;
}

/// A grok-build interjection persists its images under the session `assets/` dir and leads with the
/// `<image_files>` block, like a prompt turn, so compaction can later list the paths.
#[tokio::test]
async fn grok_build_interjection_with_images_gets_image_files_block() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            actor.pending_interjections.push(PendingInterjection {
                text: "look at [Image #1]".to_string(),
                attachments: vec![test_image_content()],
            });

            assert!(actor.drain_pending_interjections().await);

            let conversation = actor.chat_state_handle.get_conversation().await;
            let user_item = match conversation.last() {
                Some(ConversationItem::User(u)) => u,
                other => panic!("conversation tail must be a user item, got: {other:?}"),
            };
            assert_eq!(user_item.synthetic_reason, SyntheticReason::Interjection);
            let text = conversation.last().unwrap().text_content();
            assert!(text.starts_with("<image_files>\n"), "got: {text}");
            let path = text
                .lines()
                .find_map(|line| line.strip_prefix("1. "))
                .unwrap_or_else(|| panic!("no persisted path line, got: {text}"));
            assert!(
                path.contains("/assets/image-") && std::path::Path::new(path).is_file(),
                "path must point at the persisted asset, got: {path}"
            );
            assert!(
                text.find("</image_files>") < text.find("<user_query>"),
                "block must precede the wrapped query, got: {text}"
            );
            std::fs::remove_file(path).unwrap();
        })
        .await;
}

/// The drain strips `[Image #N: <path>]` down to `[Image #N]` before the text reaches the model, the same gate as the prompt path.
/// Covers raw text from legacy clients and text harvested from a queued row (raw `queue_meta.text`).
#[tokio::test]
async fn drain_interjection_strips_placeholder_paths_from_text() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            actor.pending_interjections.push(PendingInterjection {
                text: "look at [Image #1: /tmp/secret/x.png] please".to_string(),
                attachments: vec![test_image_content()],
            });

            assert!(actor.drain_pending_interjections().await);

            let conversation = actor.chat_state_handle.get_conversation().await;
            let text = conversation.last().expect("user item").text_content();
            assert!(
                text.contains("[Image #1]"),
                "bare placeholder must survive, got: {text}"
            );
            assert!(
                !text.contains("/tmp/secret/x.png"),
                "path must be stripped from the model-visible text, got: {text}"
            );
        })
        .await;
}

/// Draining an interjection whose text is a skill slash invocation appends the `<skill_information>` envelope after the wrapped `<user_query>`.
/// Send-now of a queued `/skill` row (and a typed `/skill` interjection) must not reach the model unexpanded.
#[tokio::test]
async fn drain_interjection_expands_skill_slash_reference() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("SKILL.md");
            std::fs::write(&path, "Find sessions matching $ARGUMENTS").unwrap();
            let skill = xai_grok_tools::implementations::skills::types::SkillInfo {
                name: "find-session".to_owned(),
                description: "Find past sessions".to_owned(),
                path: path.to_string_lossy().into_owned(),
                ..Default::default()
            };
            actor
                .agent
                .borrow()
                .tool_bridge()
                .clone()
                .seed_skill_discovery(
                    Some(std::path::PathBuf::from("/tmp")),
                    None,
                    vec![skill],
                    None,
                    Some(256_000),
                    None,
                    xai_grok_tools::types::compat::CompatConfig::default(),
                )
                .await;

            actor.pending_interjections.push(PendingInterjection {
                text: "/find-session foo".to_string(),
                attachments: vec![],
            });
            assert!(actor.drain_pending_interjections().await);

            let conversation = actor.chat_state_handle.get_conversation().await;
            let text = conversation.last().expect("user item").text_content();
            assert!(
                text.contains("<user_query>\n/find-session foo\n</user_query>"),
                "raw slash text stays the visible query, got: {text}"
            );
            let query_end = text.find("</user_query>").expect("wrapped query");
            let envelope = text
                .find("<skill_information>")
                .unwrap_or_else(|| panic!("skill envelope must be appended, got: {text}"));
            assert!(
                query_end < envelope,
                "envelope must follow the query, got: {text}"
            );
            assert!(
                text.contains("Find sessions matching foo"),
                "SKILL.md body with substituted args must ride along, got: {text}"
            );

            // A steering interjection that only mentions the skill mid-text (no leading slash) stays untouched
            // The same gating applies at turn start, where "don't run /commit yet" is not an invocation
            actor.pending_interjections.push(PendingInterjection {
                text: "don't run /find-session yet".to_string(),
                attachments: vec![],
            });
            assert!(actor.drain_pending_interjections().await);
            let conversation = actor.chat_state_handle.get_conversation().await;
            let text = conversation.last().expect("user item").text_content();
            assert!(
                !text.contains("<skill_information>"),
                "non-leading slash mentions must not grow an envelope, got: {text}"
            );
        })
        .await;
}

/// `format_interjection`'s large-prompt truncation applies to the text only.
/// Image data travels as structured parts and is never truncated or inlined.
#[tokio::test]
async fn drain_interjection_truncation_never_touches_image_data() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            let original_image = test_image_content();
            // Way over LARGE_PROMPT_THRESHOLD so the text path truncates.
            let huge_text = "x".repeat(3_000_000);
            actor.pending_interjections.push(PendingInterjection {
                text: huge_text,
                attachments: vec![original_image.clone()],
            });

            assert!(actor.drain_pending_interjections().await);

            let conversation = actor.chat_state_handle.get_conversation().await;
            let user_item = match conversation.last() {
                Some(ConversationItem::User(u)) => u,
                other => panic!("conversation tail must be a user item, got: {other:?}"),
            };
            let text = conversation.last().unwrap().text_content();
            assert!(text.contains("[truncated]"), "oversized text must truncate");
            let image_url = user_item
                .content
                .iter()
                .find_map(|p| match p {
                    xai_grok_sampling_types::ContentPart::Image { url } => Some(url.as_ref()),
                    _ => None,
                })
                .expect("image part must survive truncation");
            assert!(
                image_url.ends_with(&original_image.data),
                "image payload must be byte-identical (never truncated)"
            );
        })
        .await;
}

/// A turn abort (send-now or cancel) can drop the drain future at an await before the batch is submitted.
/// The drained entries must go back to the buffer in arrival order so `flush_stranded_interjections` can still convert them into fallback prompts; previously they left the buffer and vanished.
#[tokio::test]
async fn cancelled_drain_restores_entries_for_stranded_flush() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            actor.pending_interjections.push(PendingInterjection {
                text: "first steer".to_string(),
                attachments: vec![],
            });
            actor.pending_interjections.push(PendingInterjection {
                text: "second steer".to_string(),
                attachments: vec![],
            });
            let conversation_len_before = actor.chat_state_handle.get_conversation().await.len();

            {
                let mut drain = std::pin::pin!(actor.drain_pending_interjections());
                // The first poll runs past the buffer drain to the chat-state round trip
                // (`current_model_id`) and pends there, before the batch submit.
                assert!(
                    futures::poll!(drain.as_mut()).is_pending(),
                    "drain must hit an await before submitting the batch"
                );
                // Dropping the pending future here simulates the turn abort.
            }

            let restored: Vec<String> = actor
                .pending_interjections
                .snapshot()
                .into_iter()
                .map(|e| e.text)
                .collect();
            assert_eq!(
                restored,
                vec!["first steer".to_string(), "second steer".to_string()],
                "aborted drain must restore its entries in arrival order"
            );
            assert_eq!(
                actor.chat_state_handle.get_conversation().await.len(),
                conversation_len_before,
                "nothing may reach the model from an aborted drain"
            );
            assert_eq!(
                actor.flush_stranded_interjections().await,
                2,
                "the cancel path can still convert the restored entries into fallback prompts"
            );
        })
        .await;
}

/// An interjection converted to a fallback prompt turn lands at the front of the queue: send-now beats queued-for-later.
/// It carries the text and image blocks and uses the persist-only `interject-fallback-` prompt-id prefix.
#[tokio::test]
async fn interjection_fallback_prompt_queues_front_with_prefix() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state
                    .pending_inputs
                    .push_back(user_item("queued-later", "A"));
            }

            actor
                .queue_interjection_fallback_prompt(
                    "steer now".to_string(),
                    vec![test_image_content()],
                    true,
                )
                .await;

            let state = actor.state.lock().await;
            assert_eq!(state.pending_inputs.len(), 2);
            let front = state.pending_inputs.front().expect("front item");
            assert!(
                front.prompt_id.starts_with("interject-fallback-"),
                "fallback prompt id must carry the persist-only prefix, got {}",
                front.prompt_id
            );
            assert!(
                matches!(
                    front.prompt_blocks.first(),
                    Some(acp::ContentBlock::Text(t)) if t.text == "steer now"
                ),
                "text block first"
            );
            assert!(
                matches!(
                    front.prompt_blocks.get(1),
                    Some(acp::ContentBlock::Image(_))
                ),
                "image blocks ride along"
            );
            assert!(front.queue_meta.is_none(), "not a shared-queue row");
            assert_eq!(
                state.pending_inputs.get(1).map(|i| i.prompt_id.as_str()),
                Some("queued-later"),
                "previously queued prompt stays behind the send-now text"
            );
        })
        .await;
}

/// Interjections that miss the completed turn's final drain are flushed into fallback prompt turns, front of the queue in arrival order.
/// Without the flush they strand in `pending_interjections`: the pager said "Interjection sent" but the message never went out.
#[tokio::test]
async fn flush_stranded_interjections_converts_to_front_prompts_in_order() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state
                    .pending_inputs
                    .push_back(user_item("queued-later", "A"));
            }
            actor.pending_interjections.push(PendingInterjection {
                text: "first steer".to_string(),
                attachments: vec![],
            });
            actor.pending_interjections.push(PendingInterjection {
                text: "second steer".to_string(),
                attachments: vec![],
            });

            assert_eq!(actor.flush_stranded_interjections().await, 2);
            assert!(
                actor.pending_interjections.is_empty(),
                "flush must drain the buffer"
            );

            let state = actor.state.lock().await;
            let texts: Vec<String> = state
                .pending_inputs
                .iter()
                .map(|i| match i.prompt_blocks.first() {
                    Some(acp::ContentBlock::Text(t)) => t.text.clone(),
                    other => panic!("expected text block, got {other:?}"),
                })
                .collect();
            assert_eq!(
                texts,
                vec![
                    "first steer".to_string(),
                    "second steer".to_string(),
                    "text for queued-later".to_string()
                ],
                "stranded interjections run next, in arrival order"
            );
        })
        .await;
}

#[tokio::test]
async fn flush_stranded_interjections_noop_when_empty() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            assert_eq!(actor.flush_stranded_interjections().await, 0);
            assert!(actor.state.lock().await.pending_inputs.is_empty());
        })
        .await;
}

/// Front placement never displaces a pinned running front: the fallback item lands right behind it when a promotion raced the check.
#[tokio::test]
async fn fallback_prompt_lands_behind_running_front() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.pending_inputs.push_back(user_item("later", "A"));
            }
            *actor
                .current_prompt_id
                .lock()
                .expect("current_prompt_id mutex poisoned") = Some("running".into());

            actor
                .queue_interjection_fallback_prompt("urgent".to_string(), vec![], true)
                .await;

            let state = actor.state.lock().await;
            let ids: Vec<&str> = state
                .pending_inputs
                .iter()
                .map(|i| i.prompt_id.as_str())
                .collect();
            let [running, fallback, later] = ids.as_slice() else {
                panic!("expected running/fallback/later: {ids:?}");
            };
            assert_eq!(*running, "running", "running front stays pinned");
            assert!(
                fallback.starts_with("interject-fallback-"),
                "fallback lands right behind the running front, got {ids:?}"
            );
            assert_eq!(*later, "later");
        })
        .await;
}

/// A fallback prompt turn created while plan mode is active must not escape the plan gate: it carries `PromptMode::Plan`.
#[tokio::test]
async fn fallback_prompt_respects_active_plan_mode() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut tracker = actor.plan_mode.lock();
                tracker.enter_pending();
                tracker.activate();
            }

            actor
                .queue_interjection_fallback_prompt("plan steer".to_string(), vec![], true)
                .await;

            let state = actor.state.lock().await;
            let front = state.pending_inputs.front().expect("fallback queued");
            assert_eq!(
                front.prompt_mode,
                crate::session::plan_mode::PromptMode::Plan,
                "fallback turn must stay inside plan mode"
            );
        })
        .await;
}

/// A follow-up queued behind a running turn is harvested into the interjection
/// buffer, so the next model request in that turn carries it. Its RPC resolves
/// `RemovedFromQueue` (it never runs as its own turn) and the row leaves the
/// shared queue.
#[tokio::test]
async fn harvest_delivers_queued_follow_up_into_the_running_turn() {
    use crate::session::commands::{PromptCompletionKind, PromptTurnOk};

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            let (queued, mut queued_rx) = user_item_with_rx("p1", "A");
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.pending_inputs.push_back(queued);
            }

            assert!(actor.harvest_queued_prompts_into_interjections(false).await);

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running"],
                "the running turn keeps its slot; the follow-up leaves the queue"
            );
            assert!(
                actor.build_queue_wire(&state).is_empty(),
                "the harvested row must disappear from the shared queue"
            );
            drop(state);

            assert!(
                actor.drain_pending_interjections().await,
                "the harvested follow-up must be buffered for the next request"
            );
            let conversation = actor.chat_state_handle.get_conversation().await;
            assert!(
                matches!(conversation.last(), Some(ConversationItem::User(_))),
                "the follow-up lands as its own user message, got: {:?}",
                conversation.last()
            );
            let text = conversation.last().unwrap().text_content();
            assert!(
                text.contains("text for p1"),
                "the model must see the follow-up text, got: {text}"
            );

            assert!(matches!(
                queued_rx.try_recv(),
                Ok(Ok(PromptTurnOk {
                    completion_kind: PromptCompletionKind::RemovedFromQueue,
                    ..
                }))
            ));
        })
        .await;
}

/// With no turn running there is nothing to deliver into: the front row is the
/// one `maybe_start_running_task` is about to promote. Harvesting it would
/// strand the user's message in a buffer only the turn loop drains.
#[tokio::test]
async fn harvest_is_a_noop_while_idle() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("p1", "A"));
            }

            assert!(!actor.harvest_queued_prompts_into_interjections(false).await);

            let state = actor.state.lock().await;
            assert_eq!(
                actor
                    .build_queue_wire(&state)
                    .iter()
                    .map(|e| e.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["p1"]
            );
            assert!(actor.pending_interjections.is_empty());
        })
        .await;
}

/// Rows that own their turn stay queued: a bash row is executed from its block
/// meta rather than sent to the model. A send-now row is cancel-and-send. A
/// synthetic wake is the system talking to itself, and a row under composer
/// edit must not vanish mid-edit.
#[tokio::test]
async fn harvest_leaves_rows_that_own_their_turn_queued() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));

                let mut bash = user_item("bash1", "A");
                bash.queue_meta.as_mut().unwrap().kind = "bash".to_string();
                state.pending_inputs.push_back(bash);

                let mut send_now = user_item("now1", "A");
                send_now.send_now = true;
                state.pending_inputs.push_back(send_now);

                state.pending_inputs.push_back(
                    input_with_origin_rx(
                        "wake1",
                        crate::session::PromptOrigin::TaskCompleted {
                            task_id: "t1".to_string(),
                        },
                    )
                    .0,
                );

                state.pending_inputs.push_back(user_item("edit1", "A"));
                state
                    .edit_holds
                    .insert("edit1".to_string(), std::time::Instant::now());

                state.pending_inputs.push_back(user_item("plain1", "A"));
            }

            assert!(actor.harvest_queued_prompts_into_interjections(false).await);

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running", "bash1", "now1", "wake1", "edit1"],
                "only the plain user follow-up may be delivered mid-turn"
            );
        })
        .await;
}

/// A row already queued when the turn started was next in line before that
/// turn existed, so it stays queued. It runs as its own turn — only a
/// follow-up that arrives mid-turn is delivered into it.
#[tokio::test]
async fn harvest_leaves_rows_queued_before_the_turn_started() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.pending_inputs.push_back(user_item("before", "A"));
                state.pending_inputs.push_back(user_item("during", "A"));
            }
            *actor.queued_at_turn_start.borrow_mut() =
                ["running".to_string(), "before".to_string()].into();

            assert!(actor.harvest_queued_prompts_into_interjections(false).await);

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running", "before"],
                "only the row queued during the turn may be delivered into it"
            );
        })
        .await;
}

/// `DeliverQueuedPromptsNow` (bare Enter on an empty composer) means "every
/// message I can see, as soon as you can": the pre-turn row that the turn
/// loop's own harvest leaves alone is delivered too. Rows that own their turn still stay queued —
/// forcing does not make a bash row model-visible.
#[tokio::test]
async fn forced_harvest_delivers_rows_queued_before_the_turn_started() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state.pending_inputs.push_back(user_item("before", "A"));
                let mut bash = user_item("bash1", "A");
                bash.queue_meta.as_mut().unwrap().kind = "bash".to_string();
                state.pending_inputs.push_back(bash);
                state.pending_inputs.push_back(user_item("during", "A"));
            }
            *actor.queued_at_turn_start.borrow_mut() =
                ["running".to_string(), "before".to_string()].into();

            assert!(actor.harvest_queued_prompts_into_interjections(true).await);

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running", "bash1"],
                "both user rows are delivered; the bash row still owns its turn"
            );
        })
        .await;
}

/// The first-Enter contract, shell side: a row that arrives while a turn is
/// running is picked up by the turn loop's OWN harvest. The one it runs
/// before each model request, with no user gesture behind it. It lands in the
/// interjection buffer the next request drains. No second Enter, and no
/// `DeliverQueuedPromptsNow`, is involved anywhere in this path.
#[tokio::test]
async fn a_row_arriving_mid_turn_reaches_the_asap_buffer_unprompted() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
            }
            // The turn is under way and nothing else is queued yet.
            *actor.queued_at_turn_start.borrow_mut() = ["running".to_string()].into();
            assert!(
                !actor.harvest_queued_prompts_into_interjections(false).await,
                "precondition: nothing to deliver before the user types"
            );

            // First Enter: the prompt lands on the shell's queue mid-turn.
            {
                let mut state = actor.state.lock().await;
                state
                    .pending_inputs
                    .push_back(user_item("typed-while-streaming", "A"));
            }

            assert!(
                actor.harvest_queued_prompts_into_interjections(false).await,
                "the turn loop's own harvest must take it, unprompted"
            );

            let buffered: Vec<String> = actor
                .pending_interjections
                .drain_all()
                .into_iter()
                .map(|entry| entry.text)
                .collect();
            assert_eq!(
                buffered.len(),
                1,
                "the row is in the ASAP buffer the next model request drains: {buffered:?}"
            );
            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running"],
                "and it no longer waits to run as its own turn afterwards"
            );
        })
        .await;
}

/// A queued slash command is NOT folded into the running turn: the drain
/// expands skills. However, the drain resolves no builtin, so `/cmd args` would
/// reach the model as literal user text (and `/plan <description>` would
/// swallow the prompt of the turn its mode switch was requested for). It stays
/// queued and runs as its own turn, where `resolve` executes it. Rows behind it
/// are unaffected.
#[tokio::test]
async fn harvest_leaves_a_queued_slash_command_to_its_own_turn() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state
                    .pending_inputs
                    .push_back(slash_command_item("cmd1", "/compact keep the auth notes"));
                state.pending_inputs.push_back(user_item("plain1", "A"));
            }
            *actor.queued_at_turn_start.borrow_mut() = ["running".to_string()].into();

            assert!(actor.harvest_queued_prompts_into_interjections(false).await);

            {
                let state = actor.state.lock().await;
                assert_eq!(
                    state
                        .pending_inputs
                        .iter()
                        .map(|i| i.prompt_id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["running", "cmd1"],
                    "the command keeps its own turn; the plain row is delivered"
                );
            }
            let buffered: Vec<String> = actor
                .pending_interjections
                .drain_all()
                .into_iter()
                .map(|entry| entry.text)
                .collect();
            assert_eq!(
                buffered,
                vec!["text for plain1"],
                "the command text never enters the ASAP buffer"
            );
        })
        .await;
}

/// The same rule under the forced ("deliver everything now") harvest: with only
/// a command queued there is nothing to deliver. The caller must not cancel the
/// in-flight stream for it.
#[tokio::test]
async fn forced_harvest_delivers_nothing_for_a_queued_slash_command() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state
                    .pending_inputs
                    .push_back(slash_command_item("cmd1", "/pr-cleanup fix the branch"));
            }
            *actor.queued_at_turn_start.borrow_mut() =
                ["running".to_string(), "cmd1".to_string()].into();

            assert!(
                !actor.harvest_queued_prompts_into_interjections(true).await,
                "a command row is not deliverable, so nothing is harvested"
            );

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running", "cmd1"],
                "the command is still queued to run as its own turn"
            );
            assert!(actor.pending_interjections.is_empty());
        })
        .await;
}

/// A queued `/skill` row is folded into the running turn like text: the drain expands it.
#[tokio::test]
async fn harvest_delivers_a_queued_skill_invocation() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (actor, _rx) = build_actor().await;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("SKILL.md");
            std::fs::write(&path, "Find sessions matching $ARGUMENTS").unwrap();
            let skill = xai_grok_tools::implementations::skills::types::SkillInfo {
                name: "find-session".to_owned(),
                description: "Find past sessions".to_owned(),
                path: path.to_string_lossy().into_owned(),
                ..Default::default()
            };
            actor
                .agent
                .borrow()
                .tool_bridge()
                .clone()
                .seed_skill_discovery(
                    Some(std::path::PathBuf::from("/tmp")),
                    None,
                    vec![skill],
                    None,
                    Some(256_000),
                    None,
                    xai_grok_tools::types::compat::CompatConfig::default(),
                )
                .await;
            {
                let mut state = actor.state.lock().await;
                state.pending_inputs.push_back(user_item("running", "A"));
                state.running_task = Some(running_task_stub("running"));
                state
                    .pending_inputs
                    .push_back(slash_command_item("skill1", "/find-session foo"));
            }
            *actor.queued_at_turn_start.borrow_mut() = ["running".to_string()].into();

            assert!(actor.harvest_queued_prompts_into_interjections(false).await);

            let state = actor.state.lock().await;
            assert_eq!(
                state
                    .pending_inputs
                    .iter()
                    .map(|i| i.prompt_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["running"],
                "the skill row leaves the queue"
            );
            drop(state);
            let buffered: Vec<String> = actor
                .pending_interjections
                .drain_all()
                .into_iter()
                .map(|entry| entry.text)
                .collect();
            assert_eq!(buffered, vec!["/find-session foo"]);
        })
        .await;
}
