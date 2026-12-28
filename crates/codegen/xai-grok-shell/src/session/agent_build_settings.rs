//! Config-derived inputs of [`AgentRebuildSpec`](super::agent_rebuild::AgentRebuildSpec) that a config reload replaces.

use std::collections::HashMap;

use xai_grok_agent::prompt::paths::PathsConfig;
use xai_grok_agent::prompt::skills::SkillsConfig;
use xai_grok_sampling_types::WebSearchOptions;
use xai_grok_tools::implementations::grok_build::app_builder::AppBuilderDeployerConfig;
use xai_grok_tools::implementations::grok_build::image_gen::ImageGenConfig;
use xai_grok_tools::implementations::grok_build::video_gen::VideoGenConfig;
use xai_grok_tools::implementations::grok_build::web_fetch::WebFetchConfig;
use xai_grok_tools::media_gen_limits::MediaGenBatchLimits;
use xai_grok_tools::types::compat::CompatConfig;

use crate::tools::FileToolset;
use crate::tools::config::HashlineSchemeConfig;

/// The config-file values that the built agent takes at build time.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentBuildSettings {
    pub file_toolset: FileToolset,
    pub hashline: HashlineSchemeConfig,
    pub web_fetch_config: WebFetchConfig,
    pub image_gen_config: ImageGenConfig,
    pub video_gen_config: VideoGenConfig,
    pub app_builder_deployer_config: AppBuilderDeployerConfig,
    pub media_gen_batch_limits: MediaGenBatchLimits,
    pub write_file_enabled: bool,
    pub active_agent_messages_enabled: bool,
    pub subagents_enabled: bool,
    pub subagent_usage_frequency: xai_tool_types::AgentUsageFrequency,
    pub subagent_toggle: HashMap<String, bool>,
    pub subagents_max_depth: u32,
    pub background_workflows_enabled: bool,
    pub ask_user_question_enabled: bool,
    pub skills_config: SkillsConfig,
    pub compat: CompatConfig,
    pub paths_config: PathsConfig,
    pub respect_gitignore: bool,
    pub path_not_found_hints: bool,
    pub backend_search: bool,
    pub web_search_domains: Option<WebSearchOptions>,
    pub disable_web_search: bool,
    pub lsp_tools_enabled: bool,
}

impl Default for AgentBuildSettings {
    fn default() -> Self {
        Self {
            file_toolset: FileToolset::Standard,
            hashline: HashlineSchemeConfig::default(),
            web_fetch_config: WebFetchConfig::default(),
            image_gen_config: ImageGenConfig::default(),
            video_gen_config: VideoGenConfig::default(),
            app_builder_deployer_config: AppBuilderDeployerConfig::default(),
            media_gen_batch_limits: MediaGenBatchLimits::default(),
            write_file_enabled: true,
            active_agent_messages_enabled: false,
            subagents_enabled: false,
            subagent_usage_frequency: xai_tool_types::AgentUsageFrequency::default(),
            subagent_toggle: HashMap::new(),
            subagents_max_depth:
                xai_grok_tools::implementations::grok_build::task::MAX_SUBAGENT_DEPTH,
            background_workflows_enabled: false,
            ask_user_question_enabled: true,
            skills_config: SkillsConfig::default(),
            compat: CompatConfig::default(),
            paths_config: PathsConfig::default(),
            respect_gitignore: false,
            path_not_found_hints: false,
            backend_search: false,
            web_search_domains: None,
            disable_web_search: false,
            lsp_tools_enabled: false,
        }
    }
}

impl AgentBuildSettings {
    /// The file tools this setting selects.
    pub(crate) fn file_tools(
        &self,
    ) -> Result<Vec<xai_grok_tools::registry::types::ToolConfig>, String> {
        self.file_toolset.tool_configs(&self.hashline)
    }
}
