# Request-priority notes

- `ui.request_priority` and `ui.background_request_priority` name a service tier (`RequestPriority` in `xai-grok-sampling-types`). Both default to `auto`, which sends no field. The background setting never inherits the main one.
- The priorities are process-wide, like the parallelism cap. Every config load sets them (`apply_request_priorities` in `util/config/campaigns.rs`). So a change reaches a running session at its next request, with no session command.
- A client carries a `RequestLane`, not a priority. `reconstruct_full_config` stamps `Background` for a subagent and `Main` for any other session. A side call takes the lane of its model slot (`SessionActor::slot_lane`). `ModelSlot::runs_in_background` lists the slots that no turn waits for. A new slot fails `every_slot_is_named_as_awaited_or_background` until it is in one of the lists.
- A side call that uses the session's own client with no slot takes `prepare_background_client` when no turn waits for it.
- `RequestPriority::wire_fields` holds the spelling of each API. Messages takes `speed: "fast"` and the `anthropic-beta` header for priority.
- `xai-grok-sampler/src/request_priority.rs` wraps every `conversation*` send. A 400, 403 or 422 that names the tier sends the request again at the next candidate, and last with no tier. The refusal is kept for each base URL and model. A change of either setting clears all refusals.
- The priority of a send is a task-local. `build_json_request` reads it, so a call outside that wrapper names no tier. Web search and embeddings are such calls.
- A `service_tier` or `speed` key in a model's `extra_body` turns the setting off for that model.
- `RequestTransport::priority` reports what was asked and what was sent. The route dialog draws it as "Priority".
- A provider can take the field and still serve another tier. `served_tier` reads the tier that the response names, and `SamplingEvent::ServiceTier` carries it to the same dialog row. Claude names fast mode in `usage.speed`. `rs::ServiceTier` is a closed enum. The client keeps a Responses tier in the metadata of the terminal event.
- The line under the prompt ends the model label with the priority (`priority_label` in `views/hops_dialog.rs`): `priority tier`, or `priority → standard tier` when the provider served another one. `auto` draws nothing, unless the response names a special tier. A subagent view has no prompt. It has no such line. The welcome and dashboard prompts show the setting alone.
- The setting always offers every level. When an endpoint listing names the endpoints of the selected model, `ModelTiers::missing_note` marks each level that none of them offers. No listing means no mark. A listing can be out of date. A marked level can still be picked.
- `price_model_call` knows no tier price. A call whose provider reports no cost is priced at the standard rates.
