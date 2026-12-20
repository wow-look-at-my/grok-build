//! A create never replaces a file that has content.
use std::path::Path;
use std::sync::Arc;

use crate::computer::types::AsyncFileSystem;
use crate::types::resources::SharedResources;
use crate::types::template_renderer::TemplateRenderer;

/// Whether `path` holds a file with content. An empty file counts as absent: no edit can match text in it.
pub async fn has_content(fs: &Arc<dyn AsyncFileSystem>, path: &Path) -> bool {
    matches!(fs.read_file(path).await, Ok(bytes) if !bytes.is_empty())
}

/// The refusal the model reads when a create names `file_path`, a file that has content.
pub async fn refusal(resources: &SharedResources, file_path: &str) -> String {
    let edit_tool = {
        let res = resources.lock().await;
        res.get::<TemplateRenderer>()
            .and_then(|renderer| renderer.render("${{ tools.by_kind.edit }}").ok())
            .filter(|name| !name.trim().is_empty())
    };
    refusal_text(file_path, edit_tool.as_deref())
}

fn refusal_text(file_path: &str, edit_tool: Option<&str>) -> String {
    let how = match edit_tool {
        Some(name) => format!("with `{name}`"),
        None => "with an edit".to_string(),
    };
    format!(
        "Error: {file_path} already exists. This call creates a file, and a file that exists cannot be created. \
         To change it, replace only the part that changes {how}. Do not send the whole file again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_names_the_path_and_the_edit_tool() {
        let text = refusal_text("src/a.rs", Some("search_replace"));
        assert!(text.contains("src/a.rs already exists"), "{text}");
        assert!(text.contains("`search_replace`"), "{text}");
    }

    #[test]
    fn the_refusal_reads_without_an_edit_tool() {
        let text = refusal_text("src/a.rs", None);
        assert!(text.contains("with an edit."), "{text}");
    }
}
