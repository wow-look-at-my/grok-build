//! The tool-schema fallback that every conversation request gets.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{LazyLock, Mutex};

use xai_grok_sampling_types::{ConversationRequest, Result, ToolSchemaForm};

/// Models that rejected the native form. Process-wide, because each turn builds a new client.
static REJECTED_BY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

#[allow(clippy::disallowed_methods)] // A poisoned set is still a valid set.
fn rejected_by() -> std::sync::MutexGuard<'static, HashSet<String>> {
    REJECTED_BY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Send `request` with `send`. A model that rejected the native form before
/// starts in the fallback form. A rejection of the native form sends the
/// request once more in the fallback form. A second rejection is the real
/// error.
pub(crate) async fn send<T, Fut>(
    model: &str,
    mut request: ConversationRequest,
    send: impl Fn(ConversationRequest) -> Fut,
) -> Result<T>
where
    Fut: Future<Output = Result<T>>,
{
    if rejected_by().contains(model) {
        request.tool_schema_form = ToolSchemaForm::NoTopLevelCombinators;
    }
    let affected: Vec<String> = match request.tool_schema_form {
        ToolSchemaForm::Native => request
            .tools_with_top_level_combinators()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ToolSchemaForm::NoTopLevelCombinators => Vec::new(),
    };
    // Only a request the fallback can change keeps a copy for the resend.
    let Some(mut fallback) = (!affected.is_empty()).then(|| request.clone()) else {
        return send(request).await;
    };
    let err = match send(request).await {
        Err(err) if err.is_tool_schema_combinator_error() => err,
        other => return other,
    };
    fallback.degrade_tool_schemas();
    rejected_by().insert(model.to_owned());
    tracing::warn!(
        model,
        tools = ?affected,
        reason = %err,
        "provider rejected a top-level oneOf/anyOf/allOf tool schema; \
         sending the merged object form for this and later requests"
    );
    send(fallback).await
}
