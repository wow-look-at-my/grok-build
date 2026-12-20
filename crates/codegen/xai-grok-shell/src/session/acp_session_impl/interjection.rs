//! Mid-turn interjection handling for `SessionActor`: buffer type, formatting, broadcast, and drain.
//! Also hosts `inject_synthetic_user_message`, the shared synthetic-user-message injector the permission-panel followup path reuses.

use super::*;

// Buffer, entry type, and formatting live in the shared xai-interjection-core crate so the server-side agent loop can adopt the same behaviour.
// The shell keeps arrival (ACP ext methods), persistence, and pager echo.
// Re-exported for `acp_session.rs`, which does `pub(crate) use interjection::*;`.
#[allow(unused_imports)]
pub(crate) use xai_interjection_core::{
    INTERRUPT_NOTE, InterjectionBuffer, drain_formatted, format_interjection, frame_user_turn,
};

/// Shell instantiation of the shared entry type: images are ACP content.
pub(crate) type PendingInterjection = xai_interjection_core::PendingInterjection<acp::ImageContent>;

/// Prompt-id prefix for interjections that missed their turn and were converted into standalone prompt turns.
/// The prefix keeps the turn's user echo persist-only.
/// Every pane already rendered the text from the `example.invalid/session/interjection` broadcast, so a live echo would duplicate it.
pub(crate) const INTERJECT_FALLBACK_PROMPT_PREFIX: &str = "interject-fallback-";

pub(crate) fn is_interject_fallback(prompt_id: &str) -> bool {
    prompt_id.starts_with(INTERJECT_FALLBACK_PROMPT_PREFIX)
}

impl SessionActor {
    /// An interjection is only merged into a *running* turn (`drain_pending_interjections`).
    /// One that arrives while the session is idle, or lands after the running turn's final drain, would sit in `pending_interjections` forever.
    /// The user's message would be silently lost (the pager already rendered it and said "Interjection sent").
    pub(super) async fn queue_interjection_fallback_prompt(
        &self,
        text: String,
        images: Vec<acp::ImageContent>,
        front: bool,
    ) {
        let prompt_id = format!("{INTERJECT_FALLBACK_PROMPT_PREFIX}{}", uuid::Uuid::now_v7());
        let mut prompt_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        prompt_blocks.extend(images.into_iter().map(acp::ContentBlock::Image));
        // Respect an active plan mode: the interjection was aimed at a turn that ran under it, so its fallback turn must not escape the gate
        let prompt_mode = if self.plan_mode.lock().is_active() {
            crate::session::plan_mode::PromptMode::Plan
        } else {
            crate::session::plan_mode::PromptMode::Agent
        };
        let (respond_to, _) = tokio::sync::oneshot::channel();
        // User message (skips queue_input); invalidate in-flight recap now.
        self.invalidate_side_calls_for_new_prompt();
        let item = InputItem {
            prompt_id,
            prompt_blocks,
            prompt_mode,
            trace_gcs_config: None,
            artifact_tracker: None,
            client_identifier: None,
            screen_mode: None,
            verbatim: false,
            json_schema: None,
            input_origin: InputOrigin::new(super::super::PromptOrigin::User),
            task_wake_fallback: None,
            tool_overrides_update: None,
            respond_to,
            persist_ack: None,
            parsed_prompt_tx: None,
            initial_child_prompt_ready: None,
            queue_meta: None,
            queue_mutation_policy: QueueMutationPolicy::hidden(),
            // Send-now placement (see doc): a later real send-now must not leapfrog this fallback in `queue_input`'s FIFO scan
            send_now: front,
            traceparent: None,
        };
        let mut state = self.state.lock().await;
        if front {
            // Never displace a running front (see doc): insert after it when the front row is the in-flight turn's own item
            let insert_at = usize::from(matches!(
                (state.pending_inputs.front(), state.running_prompt_id()),
                (Some(front_item), Some(running)) if front_item.prompt_id == running
            ));
            state.pending_inputs.insert(insert_at, item);
        } else {
            state.pending_inputs.push_back(item);
        }
        tracing::info!("Converted stranded interjection into a queued prompt turn");
    }

    /// Move eligible queued follow-ups into the interjection buffer so the
    /// running turn picks them up at its next safe point. Without this a
    /// follow-up typed mid-turn sits in `pending_inputs` until the whole turn
    /// ends. A message aimed at work in flight arrives after that work is
    /// finished. The turn loop calls this immediately before
    /// `drain_pending_interjections`, which is immediately before each model
    /// request. The earliest point the model can see the text without
    /// cancelling anything. Every gap passes `include_queued_at_turn_start =
    /// true`, so a row listed in [`SessionActor::queued_at_turn_start`] goes
    /// in as well: a message waits for no tokens it does not need to. `false`
    /// leaves those rows to run as their own turns. Returns whether anything moved.
    pub(super) async fn harvest_queued_prompts_into_interjections(
        &self,
        include_queued_at_turn_start: bool,
    ) -> bool {
        // The skill catalog costs a tool listing, so read it only when a slash row waits.
        let has_slash_row = self.state.lock().await.pending_inputs.iter().any(|item| {
            item.queue_meta
                .as_ref()
                .is_some_and(|meta| Self::row_text_is_command(&meta.text))
        });
        let skill_catalog = if has_slash_row {
            let skills = self.slash_skills_for_resolve().await;
            let tool_names = self.registered_tool_names().await;
            let has_workflow_runs = !self.workflow_tracker().await.lock().list().is_empty();
            Some((
                skills,
                self.build_command_availability(&tool_names, has_workflow_runs),
            ))
        } else {
            None
        };
        let row_is_skill = |text: &str| {
            skill_catalog
                .as_ref()
                .is_some_and(|(skills, availability)| {
                    slash_commands::leading_token_is_skill(text, skills, *availability)
                })
        };
        // Before the sweep, so that no await stands between the sweep and the buffer.
        if !self.user_bash_runs.borrow().is_empty() {
            let waiting: Vec<String> = {
                let state = self.state.lock().await;
                let running = state.running_prompt_id();
                state
                    .pending_inputs
                    .iter()
                    .filter(|item| Some(item.prompt_id.as_str()) != running)
                    .filter(|item| Self::is_user_bash_row(item) && !item.send_now)
                    .map(|item| item.prompt_id.clone())
                    .collect()
            };
            self.await_user_bash_grace(&waiting).await;
        }
        let harvested = {
            let mut state = self.state.lock().await;
            let queued_at_turn_start = self.queued_at_turn_start.borrow();
            let settled_bash = self.settled_user_bash_ids();
            // `sweep_pending_inputs` exempts the running slot only when
            // `running_task` is armed.
            let Some(running) = state.running_prompt_id().map(str::to_string) else {
                return false;
            };
            // A row submitted under a different mode than the turn is running
            // in would escape its gate if folded in.
            let Some(running_mode) = state
                .pending_inputs
                .iter()
                .find(|item| item.prompt_id == running)
                .map(|item| item.prompt_mode)
            else {
                tracing::warn!(
                    running_prompt_id = %running,
                    "running turn is not at the queue front; delivering no follow-ups"
                );
                return false;
            };
            let holds: std::collections::HashSet<String> =
                state.edit_holds.keys().cloned().collect();
            let deliverable = |item: &InputItem| {
                if !include_queued_at_turn_start && queued_at_turn_start.contains(&item.prompt_id) {
                    return false;
                }
                // The command of a `!` row already ran, so the mode of the turn does not gate it.
                if Self::is_user_bash_row(item) {
                    return !item.send_now
                        && !holds.contains(&item.prompt_id)
                        && settled_bash.contains(&item.prompt_id);
                }
                item.prompt_mode == running_mode
                    && Self::deliverable_mid_turn(item, &holds, &row_is_skill)
            };
            // In queue order: each row that leaves the queue, and the notice of each `!` row that still runs and stays.
            let order: Vec<(String, Option<String>)> = state
                .pending_inputs
                .iter()
                .filter(|item| item.prompt_id != running)
                .filter_map(|item| {
                    if deliverable(item) {
                        return Some((item.prompt_id.clone(), None));
                    }
                    if !Self::is_user_bash_row(item) || item.send_now {
                        return None;
                    }
                    let notice = self.take_user_bash_running_notice(&item.prompt_id)?;
                    Some((item.prompt_id.clone(), Some(notice)))
                })
                .collect();
            if order.is_empty() {
                return false;
            }
            let mut dropped: HashMap<String, InputItem> = state
                .sweep_pending_inputs(&deliverable)
                .into_iter()
                .map(|item| (item.prompt_id.clone(), item))
                .collect();
            let queue_changed = !dropped.is_empty();
            let harvested: Vec<PendingInterjection> = order
                .into_iter()
                .filter_map(|(prompt_id, notice)| {
                    if let Some(text) = notice {
                        return Some(PendingInterjection {
                            text,
                            attachments: Vec::new(),
                        });
                    }
                    let item = dropped.remove(&prompt_id)?;
                    let text = self
                        .take_settled_user_bash_message(&item.prompt_id)
                        .or_else(|| item.queue_meta.as_ref().map(|meta| meta.text.clone()))
                        .unwrap_or_default();
                    let attachments = item
                        .prompt_blocks
                        .iter()
                        .filter_map(|block| match block {
                            acp::ContentBlock::Image(img) => Some(img.clone()),
                            _ => None,
                        })
                        .collect();
                    Self::respond_removed_prompt(item.respond_to);
                    Some(PendingInterjection { text, attachments })
                })
                .collect();
            if queue_changed {
                self.broadcast_queue_changed(&state);
            }
            harvested
        };

        tracing::info!(
            count = harvested.len(),
            "delivering queued follow-up(s) into the running turn"
        );
        for entry in harvested {
            xai_grok_telemetry::unified_log::info(
                "shell.prompt.delivered_mid_turn",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({ "image_count": entry.attachments.len() })),
            );
            self.events
                .emit(crate::session::events::Event::Interjected {
                    source: crate::session::events::InterjectionSource::Queue,
                    image_count: entry.attachments.len() as u32,
                    redirect_kind: crate::session::events::RedirectKind::Interjection,
                });
            // Every attached pane renders the user block from this broadcast: the submitting client painted only a queue row.
            self.broadcast_interjection(&entry.text, None);
            self.pending_interjections.push(entry);
        }
        true
    }

    /// Cancel the in-flight model stream. Do this so the turn loop iterates now,
    /// drains `pending_interjections`, and resubmits — instead of waiting out a
    /// stream that can run for minutes. A no-op between requests (inside a tool
    /// call), where the drain happens at the next loop boundary anyway.
    /// Returns whether a stream was cut.
    pub(super) fn cancel_in_flight_stream_for_interjection(&self) -> bool {
        let Some(req_id) = self.in_flight_sampler_request_id.lock().take() else {
            return false;
        };
        self.interjection_cancel_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.sampler_handle.cancel(req_id);
        tracing::info!("Cancelled in-flight model stream for asap interjection");
        true
    }

    /// Whether a queued row is a `!` command that the user typed.
    fn is_user_bash_row(item: &InputItem) -> bool {
        !item.input_origin.is_synthetic()
            && item
                .queue_meta
                .as_ref()
                .is_some_and(|meta| meta.kind == "bash")
    }

    /// Whether a queued row can be folded into another turn as user text.
    /// Everything excluded here keeps today's behaviour (it runs as its own
    /// turn once the current one ends).
    fn deliverable_mid_turn(
        item: &InputItem,
        holds: &std::collections::HashSet<String>,
        row_is_skill: &dyn Fn(&str) -> bool,
    ) -> bool {
        // Auto-wake, nudges and drains are the system talking to itself; each
        // is written to own a turn.
        if item.input_origin.is_synthetic() || item.send_now {
            return false;
        }
        // A row under composer edit must not vanish from under the editor.
        if holds.contains(&item.prompt_id) {
            return false;
        }
        // A bash row's command is executed from its block meta, never sent to
        // the model.
        let Some(meta) = &item.queue_meta else {
            return false;
        };
        if meta.kind != "prompt"
            || item.verbatim
            || item.json_schema.is_some()
            || item.tool_overrides_update.is_some()
            || item.trace_gcs_config.is_some()
            || item.task_wake_fallback.is_some()
            || item.parsed_prompt_tx.is_some()
            || item.persist_ack.is_some()
        {
            return false;
        }
        if meta.text.trim().is_empty() {
            return false;
        }
        // A builtin slash command runs only when its OWN turn starts (`resolve`).
        // The drain expands a skill, so a `/skill` row goes in like text.
        if Self::row_text_is_command(&meta.text) && !row_is_skill(&meta.text) {
            return false;
        }
        // Text and images are all the interjection pipeline carries.
        item.prompt_blocks.iter().all(|block| {
            matches!(
                block,
                acp::ContentBlock::Text(_) | acp::ContentBlock::Image(_)
            )
        })
    }

    /// Flush interjections that missed the completed turn's final drain into
    /// queued prompt turns (front of the queue, original order). Returns how
    /// many were flushed; the caller kicks `maybe_start_running_task`.
    pub(super) async fn flush_stranded_interjections(&self) -> usize {
        let stranded = self.pending_interjections.drain_all();
        let count = stranded.len();
        // Reversed push_fronts keep entry 0 front-most.
        for entry in stranded.into_iter().rev() {
            self.queue_interjection_fallback_prompt(entry.text, entry.attachments, true)
                .await;
        }
        count
    }
    /// Normalize interjection images for injection (shared pipeline above); notices append to `wrapped` (TEXT side only).
    /// Returns the images to attach structurally.
    /// Sessions whose template rejects inline images instead transcribe normalized survivors into the text via the describe pipeline.
    pub(super) async fn prepare_interjection_images(
        &self,
        wrapped: &mut String,
        images: Vec<acp::ImageContent>,
    ) -> Vec<acp::ImageContent> {
        if images.is_empty() {
            return images;
        }
        let is_cursor = self.is_cursor_harness();
        let images = self
            .normalize_images_with_notices(wrapped, images, is_cursor)
            .await;
        if !is_cursor {
            // The `<image_files>` block is the only durable record of where these images live.
            // An interjection still goes through when the assets dir cannot be written.
            if !images.is_empty() {
                let persisted =
                    crate::session::persistence::ensure_owner_only_session_dir(&self.session_info)
                        .and_then(|session_dir| {
                            crate::session::image_describe::persist_and_prepend_image_files(
                                &session_dir,
                                &images,
                                wrapped.as_str(),
                            )
                        });
                match persisted {
                    Ok(with_files) => *wrapped = with_files,
                    Err(error) => tracing::warn!(
                        ?error,
                        "interjection images not saved to assets; sending without <image_files>"
                    ),
                }
            }
            return images;
        }
        if !images.is_empty() {
            match self.transcribe_user_images(wrapped.clone(), &images).await {
                Ok(new_text) => *wrapped = new_text,
                Err(e) => {
                    tracing::warn!(?e, "interjection image processing failed; dropping images");
                    wrapped.push_str(
                        "\n\n[Note: the user attached image(s) to this message, but they could \
                         not be processed in this session and were dropped.]",
                    );
                }
            }
        }
        Vec::new()
    }

    /// Broadcast a mid-turn interjection to every attached client.
    /// The originator uses `id` to claim its optimistic prompt block; other clients render the notification normally.
    pub(super) fn broadcast_interjection(&self, text: &str, id: Option<&str>) {
        let mut payload = serde_json::json!({
            "sessionId": self.session_info.id.0.as_ref(),
            "text": text,
        });
        if let Some(id) = id
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("interjectionId".into(), serde_json::json!(id));
        }
        if let Ok(params) = serde_json::value::to_raw_value(&payload) {
            self.notifications
                .gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    "example.invalid/session/interjection",
                    params.into(),
                ));
        }
    }

    /// Persist and optionally notify the pager for a synthetic user message.
    pub(super) async fn persist_synthetic_user_message(
        &self,
        text: &str,
        notify_pager: bool,
        images: &[acp::ImageContent],
    ) {
        let model_id = self.current_model_id().await;
        self.persist_synthetic_user_message_with_model(text, None, images, &model_id);

        // Notify pager (skipped for interjections; the pager has a local block)
        if notify_pager {
            let user_chunk_meta = serde_json::json!({ "modelId": model_id })
                .as_object()
                .cloned();
            self.send_update(
                acp::SessionUpdate::UserMessageChunk(
                    acp::ContentChunk::new(acp::ContentBlock::Text(acp::TextContent::new(
                        text.to_string(),
                    )))
                    .meta(user_chunk_meta),
                ),
                None,
            )
            .await;
        }
    }

    /// Persistence half of `persist_synthetic_user_message`, synchronous (model id.
    /// pre-fetched) so the interjection drain can keep the batch submit and its.
    /// persisted user chunks on the same side of any cancellation point.
    fn persist_synthetic_user_message_with_model(
        &self,
        text: &str,
        interjection_display_text: Option<&str>,
        images: &[acp::ImageContent],
        model_id: &str,
    ) {
        let mut user_chunk_meta = serde_json::Map::new();
        user_chunk_meta.insert("modelId".into(), serde_json::json!(model_id));
        let mut text_block = acp::TextContent::new(text.to_string());
        if let Some(display_text) = interjection_display_text {
            user_chunk_meta.insert(
                crate::session::storage::INTERJECTION_META_KEY.into(),
                serde_json::json!(true),
            );
            let mut text_meta = serde_json::Map::new();
            text_meta.insert("displayText".into(), serde_json::json!(display_text));
            text_block = text_block.meta(Some(text_meta));
        }
        let user_chunk_meta = Some(user_chunk_meta);

        // Persist to updates.jsonl: one UserMessageChunk per content block (text first, then any images; Image chunks already round-trip)
        let mut content_blocks = vec![acp::ContentBlock::Text(text_block)];
        content_blocks.extend(images.iter().cloned().map(acp::ContentBlock::Image));
        let notification_meta = self.build_notification_meta();
        for content_block in content_blocks {
            let update = acp::SessionUpdate::UserMessageChunk(
                acp::ContentChunk::new(content_block).meta(user_chunk_meta.clone()),
            );
            let _ = self
                .notifications
                .persistence_tx
                .send(PersistenceMsg::Update(SessionUpdate::Acp(Box::new(
                    acp::SessionNotification::new(self.session_info.id.clone(), update)
                        .meta(notification_meta.clone().as_object().cloned()),
                ))));
        }
    }

    /// Inject a synthetic user message: persist, optionally notify pager, and push to the conversation as a standalone synthetic user message.
    pub(super) async fn inject_synthetic_user_message(
        &self,
        text: &str,
        item: ConversationItem,
        notify_pager: bool,
        images: &[acp::ImageContent],
    ) {
        self.persist_synthetic_user_message(text, notify_pager, images)
            .await;
        self.chat_state_handle.push_user_message(item);
    }

    /// Expand skill slash references in interjection text into the `<skill_information>` envelope (loaded and substituted SKILL.md bodies).
    /// Interjections bypass turn-start slash resolution (`slash_commands::resolve`).
    /// Without this, a queued `/skill` row force-sent mid-turn, or a typed `/skill` interjection, reaches the model as a bare, unexpanded slash command.
    async fn interjection_skill_information(&self, text: &str) -> Option<String> {
        // Mirror turn-start gating (`parse_slash_prefix`): only a leading slash invokes skills
        // "don't run /commit yet" is steering text, not an invocation
        if !text.trim_start().starts_with('/') {
            return None;
        }
        let slash_skills = self.slash_skills_for_resolve().await;
        // Availability without `command_availability()`'s goal-reconciliation side effects; this runs mid-turn inside the drain
        let tool_names = self.registered_tool_names().await;
        let has_workflow_runs = !self.workflow_tracker().await.lock().list().is_empty();
        let availability = self.build_command_availability(&tool_names, has_workflow_runs);
        let parsed = slash_commands::parse_skill_references(text, &slash_skills, availability)?;
        // Deliberately lighter telemetry than turn start: no `skill.activated` span, `PluginUsed`, or `active_skill` stamp
        // Those attribute the turn, which this skill did not start
        // `SkillDispatched` still carries `plugin_source`, so dispatch counts stay complete
        for sk in &parsed {
            xai_grok_telemetry::session_ctx::log_event(
                xai_grok_telemetry::events::SlashCommandUsed {
                    command: sk.name.clone(),
                    args_provided: !sk.args.is_empty(),
                },
            );
            let skill_source =
                crate::session::telemetry::skill_source(sk.scope, sk.plugin_name.as_deref());
            xai_grok_telemetry::session_ctx::log_event(
                xai_grok_telemetry::events::SkillDispatched {
                    skill_name: sk.name.clone(),
                    plugin_source: sk.plugin_name.clone(),
                    trigger: xai_grok_telemetry::events::SkillTrigger::SlashCommand,
                    skill_source: Some(skill_source.to_owned()),
                    skill_origin: sk.origin.clone(),
                },
            );
        }
        slash_commands::build_skill_information_for_refs(
            &parsed,
            &slash_skills,
            &self.session_id_string(),
        )
        .await
    }

    /// When follow-up behavior is Steer, promote held queue rows into interjections, then drain.
    /// Call after a tool batch, at loop top, and before the turn returns to the user.
    /// Returns `true` if any interjections were drained (caller may `continue` so the model sees them next).
    pub(super) async fn drain_interjections_at_safe_point(&self) -> bool {
        // Queue (default) must not re-parse config on every tool, model, or turn-end drain
        // config.json. A live pager settings write is visible without restarting the shell agent
        // The pager is a separate process; an unchanged mtime is a cheap stat
        if crate::util::config::follow_up_steer_enabled().await {
            let has_held = {
                let state = self.state.lock().await;
                let running = state.running_prompt_id();
                // Only editable human rows are promotable; protected pins and queue-hidden fallbacks must not trigger steer promotion
                running.is_some()
                    && state.pending_inputs.iter().any(|item| {
                        item.is_queue_editable() && Some(item.prompt_id.as_str()) != running
                    })
            };
            if has_held {
                self.promote_queued_as_interjections().await;
            }
        }
        self.drain_admitted_messages_at_safe_point().await
    }

    /// Drain already-admitted human interjections and parent Steers.
    /// Does not promote held queue rows; use after turn-end bookkeeping so
    /// late admissions still inject into the running turn.
    pub(super) async fn drain_admitted_messages_at_safe_point(&self) -> bool {
        let drained_human = self.drain_pending_interjections().await;
        self.drain_parent_messages_at_safe_point().await || drained_human
    }

    pub(super) async fn drain_pending_interjections(&self) -> bool {
        // Manual drain (not `drain_formatted`): skill parsing needs the raw text.
        // Parsed after wrapping, the envelope's closing `</user_query>` tag would pollute the trailing skill's args.
        // The guard owns the drained entries until the batch is submitted: every await below is a.
        let guard = RestoreOnCancel {
            buffer: self.pending_interjections.clone(),
            entries: self.pending_interjections.drain_all(),
        };
        if guard.entries.is_empty() {
            return false;
        }

        let mut prepared = Vec::with_capacity(guard.entries.len());
        for PendingInterjection { text, attachments } in &guard.entries {
            // The sanitizer rewrites `[Image #N: <path>]` to `[Image #N]` before the text reaches the model
            // It covers legacy-client raw text AND text harvested from queued rows sent as interjections
            // Wrapping and truncation stay in the shared crate (`format_interjection`)
            let sanitized = crate::session::placeholder_images::strip_paths_from_image_placeholders(
                text.clone(),
            );
            let skill_information = self.interjection_skill_information(&sanitized).await;
            let mut wrapped = format_interjection(sanitized.clone());
            // The pipeline consumes a clone; the guard keeps the original attachments restorable
            let images = self
                .prepare_interjection_images(&mut wrapped, attachments.clone())
                .await;
            // Model-visible text: <skill_information> follows the wrapped <user_query>, the same order as turn-start prompt assembly
            // It is appended after the image pipeline so the template-specific transcription rewrite cannot mangle the envelope
            // The persisted user chunk stays envelope-only (no SKILL.md body); the typed text rides in `displayText` for replay
            let model_text = match &skill_information {
                Some(skill_information) => {
                    tracing::info!("expanded skill references in mid-turn interjection");
                    format!("{wrapped}\n{skill_information}")
                }
                None => wrapped.clone(),
            };
            let mut item = ConversationItem::interjection(model_text);
            for img in &images {
                item.add_image(pick_user_image_url(img));
            }
            prepared.push((wrapped, sanitized, images, item));
        }
        // Last await before the submit; from here persistence is deliberately synchronous so no
        // cancellation point can separate the submitted batch from its persisted user chunks
        let model_id = self.current_model_id().await;
        let (persist_parts, chat_items): (Vec<_>, Vec<_>) = prepared
            .into_iter()
            .map(|(wrapped, typed, images, item)| ((wrapped, typed, images), item))
            .unzip();
        let typed_texts: Vec<String> = persist_parts
            .iter()
            .map(|(_, typed, _): &(String, String, Vec<acp::ImageContent>)| typed.clone())
            .collect();
        if self
            .chat_state_handle
            .try_push_user_messages_batch(chat_items)
            .is_err()
        {
            // The guard restores the entries so `flush_stranded_interjections` can still deliver them
            tracing::error!(
                session_id = %self.session_info.id.0,
                "interjection drain skipped: chat-state actor unavailable"
            );
            return false;
        }
        // Persist only after the submit succeeded: on the failure/cancel paths the entries go back
        // to the buffer and the fallback-prompt turn persists them, so persisting here too would
        // duplicate the user chunks in updates.jsonl
        for (wrapped, typed, images) in persist_parts {
            self.persist_synthetic_user_message_with_model(
                &wrapped,
                Some(&typed),
                &images,
                &model_id,
            );
        }
        guard.defuse();
        tracing::info!("Injected mid-turn interjections as standalone synthetic user messages");
        self.note_mid_turn_questions(&typed_texts);
        // An interjection never cancels the turn, so it leaves no marker on the next user turn (that field is reserved for fatal aborts)
        // The interjection itself is recorded at enqueue time via `Event::Interjected` (carrying the shared `redirect_kind`)
        true
    }
}

/// Cancel-safety guard for `drain_pending_interjections`: a turn abort drops the drain future at one of its awaits (skill resolution, image pipeline, model-id fetch).
/// Entries already drained but not yet submitted to chat state would vanish — `flush_stranded_interjections` would find an empty buffer with nothing to convert into fallback prompts.
/// On drop, unsubmitted entries go back to the front of the buffer, ahead of anything pushed since, keeping arrival order.
#[must_use]
struct RestoreOnCancel {
    buffer: InterjectionBuffer<acp::ImageContent>,
    entries: Vec<PendingInterjection>,
}

impl RestoreOnCancel {
    /// The batch was submitted; the entries are chat state's responsibility now.
    fn defuse(mut self) {
        self.entries.clear();
    }
}

impl Drop for RestoreOnCancel {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        tracing::warn!(
            count = self.entries.len(),
            "interjection drain aborted before submit; restoring entries for a later drain or flush"
        );
        self.buffer.restore_front(std::mem::take(&mut self.entries));
    }
}
