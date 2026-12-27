//! Builds the session's LSP backend from the discovered language-server config.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::Mutex as TokioMutex;
use xai_grok_tools::implementations::lsp::{LspBackend, LspBackendAdapter, LspManager};
use xai_grok_tools::notification::ToolNotificationHandle;

/// The session's LSP backend, or `None` when no server is configured for its directory.
pub(crate) fn build_lsp_backend(
    cwd: &Path,
    process_scope: Option<xai_tty_utils::ProcessScope>,
    plugin_registry: Option<&Arc<xai_grok_agent::plugins::PluginRegistry>>,
) -> Option<Arc<dyn LspBackend>> {
    let active: Vec<_> = plugin_registry
        .into_iter()
        .flat_map(|reg| reg.active_plugins())
        .collect();
    let (plugin_lsp_paths, plugin_names): (Vec<std::path::PathBuf>, Vec<&str>) = active
        .iter()
        .filter_map(|p| {
            p.lsp_config_path
                .as_ref()
                .map(|path| (path.clone(), p.name.as_str()))
        })
        .unzip();
    let (plugin_inline_lsp, inline_names): (Vec<&serde_json::Value>, Vec<&str>) = active
        .iter()
        .filter_map(|p| p.inline_lsp_servers.as_ref().map(|v| (v, p.name.as_str())))
        .unzip();
    let sourced = xai_grok_tools::implementations::lsp::config::load_servers_with_plugins_sourced(
        cwd,
        &plugin_lsp_paths,
        &plugin_inline_lsp,
        &plugin_names,
        &inline_names,
    );
    let servers = crate::agent::folder_trust::filter_untrusted_project_lsp(cwd, sourced);
    if servers.is_empty() {
        return None;
    }
    let mgr = Arc::new(TokioMutex::new(
        LspManager::new(
            servers,
            cwd.to_path_buf(),
            true,
            ToolNotificationHandle::noop(),
        )
        .with_process_scope(process_scope),
    ));
    let adapter = Arc::new(LspBackendAdapter::new(mgr));
    adapter.ensure_started_background();
    Some(adapter as Arc<dyn LspBackend>)
}
