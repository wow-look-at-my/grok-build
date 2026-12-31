//! `reasoning_details` of a Chat Completions turn: the reasoning entries a gateway returns beside the answer.

use serde_json::Value;

/// Marks a `ReasoningItem::encrypted_content` that holds the entries of a Chat Completions turn.
const BLOB_PREFIX: &str = "reasoning_details:";

/// The string fields a stream sends in pieces.
const PIECE_KEYS: [&str; 3] = ["text", "summary", "data"];

/// Joins the pieces of a stream into whole entries.
#[derive(Debug, Default)]
pub struct DetailsAccumulator {
    entries: Vec<Value>,
}

impl DetailsAccumulator {
    /// Add the entries of one chunk. A piece joins the entry with its `index` and `type`.
    pub fn push(&mut self, pieces: &[Value]) {
        for piece in pieces {
            let Some(fields) = piece.as_object() else {
                continue;
            };
            let same_entry = |entry: &&mut Value| {
                piece.get("index").is_some_and(Value::is_number)
                    && entry.get("index") == piece.get("index")
                    && entry.get("type") == piece.get("type")
            };
            let Some(entry) = self.entries.iter_mut().find(same_entry) else {
                self.entries.push(piece.clone());
                continue;
            };
            let Some(entry) = entry.as_object_mut() else {
                continue;
            };
            for (key, value) in fields {
                let joined = match (entry.get(key), value) {
                    (Some(Value::String(have)), Value::String(more))
                        if PIECE_KEYS.contains(&key.as_str()) =>
                    {
                        Value::String(format!("{have}{more}"))
                    }
                    (Some(have), Value::Null) => have.clone(),
                    _ => value.clone(),
                };
                entry.insert(key.clone(), joined);
            }
        }
    }

    /// The entries as a blob for `ReasoningItem::encrypted_content`.
    /// `None` when no entry holds a signature: the text of such a turn already goes back as text.
    pub fn finish(self) -> Option<String> {
        if !self.entries.iter().any(holds_signature) {
            return None;
        }
        let json = serde_json::to_string(&self.entries).ok()?;
        Some(format!("{BLOB_PREFIX}{json}"))
    }
}

fn holds_signature(entry: &Value) -> bool {
    let filled = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    filled("data") || filled("signature")
}

/// The entries a blob holds. `None` for a blob of another API.
pub fn details_from_blob(blob: &str) -> Option<Vec<Value>> {
    serde_json::from_str(blob.strip_prefix(BLOB_PREFIX)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pieces_of_one_entry_join_and_the_blob_reads_back() {
        let mut details = DetailsAccumulator::default();
        details.push(&[
            json!({"type": "reasoning.text", "index": 0, "text": "I read ", "format": "x"}),
        ]);
        details.push(&[
            json!({"type": "reasoning.text", "index": 0, "text": "the file.", "signature": null}),
        ]);
        details.push(&[
            json!({"type": "reasoning.encrypted", "index": 1, "data": "c2ln", "id": "tool_1"}),
        ]);

        let blob = details.finish().expect("an entry holds a signature");

        assert_eq!(
            details_from_blob(&blob),
            Some(vec![
                json!({"type": "reasoning.text", "index": 0, "text": "I read the file.", "format": "x", "signature": null}),
                json!({"type": "reasoning.encrypted", "index": 1, "data": "c2ln", "id": "tool_1"}),
            ])
        );
    }

    #[test]
    fn entries_with_no_signature_make_no_blob() {
        let mut details = DetailsAccumulator::default();
        details.push(&[json!({"type": "reasoning.text", "index": 0, "text": "plain"})]);
        assert_eq!(details.finish(), None);
    }

    #[test]
    fn a_blob_of_another_api_is_not_read() {
        assert_eq!(details_from_blob("gAAAAB-responses-blob"), None);
    }
}
