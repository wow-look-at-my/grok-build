# Gemini thought-summary notes

- Gemini's returns of the thought of the Chat Completions endpoint summaries only on request. For a model whose id names a Gemini, the streamed request carries `extra_body.google.thinking_config.include_thoughts` (`gemini_thinking::request_thoughts` in `xai-grok-sampling-types`).
- Gemini refuses `reasoning_effort` beside a `thinking_config`. So the effort moves into the config: `thinking_level` from Gemini 3 on, `thinking_budget` on 2.x. An effort of `none`, and a `thinking_config` from `[model.<id>].extra_body`, stay as written.
- A streamed summary is a `delta.content` with `extra_content.google.thought: true` and no tag. `ChatChunkDelta`'s parse moves that content to `reasoning_content`, so it draws as thinking.
- A summary can also arrive in the answer text between `<thought>` or `<think>` tags. A whole `message` uses `<think>`, and its flag covers the answer too. The parse drops that flag. `ThoughtTagSplitter` moves the tagged text to `reasoning_content`. It reads a tag only before the answer text begins. A tag after that is the model's own text.
