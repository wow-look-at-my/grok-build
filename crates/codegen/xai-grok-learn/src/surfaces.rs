//! What the grok home and the projects can load: names and paths only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::session::SessionRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    User,
    Project,
    Bundled,
    Plugin,
}

/// Why nobody may edit a skill in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protection {
    Plugin,
    Bundled,
    GitTracked,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub source: Source,
    pub plugin: Option<String>,
    pub loaded: bool,
    pub protected: Option<Protection>,
    /// The loaded skills that name this.
    pub referenced_by: BTreeSet<String>,
    #[serde(skip)]
    body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginState {
    Enabled,
    Disabled,
    /// No list names it. An installed plugin then loads.
    Unlisted,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plugin {
    pub name: String,
    pub dir: PathBuf,
    pub state: PluginState,
    pub skill_count: usize,
    pub has_hooks: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpServer {
    pub name: String,
    pub config_file: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct Workflow {
    pub name: String,
    pub source: Source,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Surfaces {
    pub config_file: PathBuf,
    pub user_skills_dir: PathBuf,
    pub project_roots: BTreeSet<PathBuf>,
    pub skills: Vec<Skill>,
    pub plugins: Vec<Plugin>,
    pub plugins_enabled_but_not_installed: Vec<String>,
    pub mcp_servers: Vec<McpServer>,
    pub hooks: Vec<String>,
    pub workflows: Vec<Workflow>,
    /// Commands the user picked from the slash menu.
    pub slash_mru: BTreeSet<String>,
    /// Skill names that load from more than one place.
    pub skill_name_collisions: BTreeMap<String, Vec<PathBuf>>,
}

/// The sorted entries of a directory. An absent directory has none.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The `name` and `description` of a SKILL.md. A block scalar joins into one line.
fn frontmatter(body: &str, fallback: &str) -> (String, String) {
    let mut name = fallback.to_owned();
    let mut description = String::new();
    let mut lines = body.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (name, description);
    }
    let mut in_description = false;
    for line in lines.take_while(|line| line.trim_end() != "---") {
        if line.starts_with([' ', '\t']) {
            if in_description {
                description.push(' ');
                description.push_str(line.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        in_description = key == "description";
        match key {
            "name" if !value.is_empty() => name = value.to_owned(),
            "description" if !matches!(value, ">" | ">-" | "|" | "|-") => {
                description = value.to_owned();
            }
            _ => {}
        }
    }
    (name, description.trim().chars().take(300).collect())
}

fn skills_in(dir: &Path, source: Source, plugin: Option<&str>, loaded: bool) -> Vec<Skill> {
    entries(dir)
        .into_iter()
        .filter_map(|entry| {
            let path = entry.join("SKILL.md");
            let body = String::from_utf8_lossy(&std::fs::read(&path).ok()?).into_owned();
            let (name, description) = frontmatter(&body, &file_name(&entry));
            Some(Skill {
                name,
                description,
                path,
                source,
                plugin: plugin.map(str::to_owned),
                loaded,
                protected: match source {
                    Source::Plugin => Some(Protection::Plugin),
                    Source::Bundled => Some(Protection::Bundled),
                    Source::User | Source::Project => None,
                },
                referenced_by: BTreeSet::new(),
                body,
            })
        })
        .collect()
}

fn workflows_in(dir: &Path, source: Source) -> Vec<Workflow> {
    entries(dir)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "rhai"))
        .map(|path| Workflow {
            name: path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
            source,
            path,
        })
        .collect()
}

/// The directories from `cwd` up to its git root. Each can hold a `.grok`.
fn project_dirs(session: &SessionRecord) -> Vec<PathBuf> {
    if session.cwd.is_empty() {
        return Vec::new();
    }
    let cwd = Path::new(&session.cwd);
    let root = Path::new(&session.git_root);
    if session.git_root.is_empty() || !cwd.starts_with(root) {
        return vec![cwd.to_path_buf()];
    }
    cwd.ancestors()
        .take_while(|dir| dir.starts_with(root))
        .map(Path::to_path_buf)
        .collect()
}

/// False only when git answers that it does not track the file.
fn may_be_tracked(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return true;
    };
    let answer = xai_tty_utils::git_command()
        .current_dir(dir)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .output();
    match answer {
        Ok(output) => output.status.code() != Some(1),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "git did not run; the skill counts as tracked");
            true
        }
    }
}

/// True when a skill body names another skill.
fn mentions(body: &str, name: &str) -> bool {
    if body.contains(&format!("`{name}`")) {
        return true;
    }
    let is_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let needle = format!("/{name}");
    body.match_indices(&needle).any(|(start, _)| {
        let before = body.get(..start).unwrap_or_default();
        let after = body.get(start + needle.len()..).unwrap_or_default();
        !after.starts_with(is_name) && (before.ends_with("skills") || !before.ends_with(is_name))
    })
}

fn names(config: &toml::Value, table: &str, key: &str) -> Vec<String> {
    config
        .get(table)
        .and_then(|table| table.get(key))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The user config with the internal key names. An unreadable config is an error,
/// because an empty one shows every plugin as unlisted.
fn read_config(path: &Path) -> Result<toml::Value> {
    if path.extension().is_some_and(|ext| ext == "json") {
        return xai_grok_config::format::read_config_tree(path)
            .with_context(|| format!("read {}", path.display()));
    }
    let source =
        std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    xai_grok_config::format::parse_toml_source(path, &source)
        .with_context(|| format!("parse {}", path.display()))
}

/// Each installed plugin and its directory. One repository can hold several.
fn installed_plugins(home: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let registry = crate::read_json(&home.join("installed-plugins").join("registry.json"))?;
    let mut found = BTreeMap::new();
    let repos = registry.as_ref().and_then(|r| r.get("repos")?.as_object());
    for repo in repos.into_iter().flat_map(|repos| repos.values()) {
        let Some(root) = repo.get("path").and_then(Value::as_str) else {
            continue;
        };
        let plugins = repo.get("plugins").and_then(Value::as_object);
        for (name, plugin) in plugins.into_iter().flatten() {
            let dir = match plugin.get("subdir").and_then(Value::as_str) {
                Some(subdir) => Path::new(root).join(subdir),
                None => PathBuf::from(root),
            };
            found.insert(name.clone(), dir);
        }
    }
    Ok(found)
}

/// A list entry is a plugin name or an id, `<scope>/<hash>/<name>`.
fn lists(list: &[String], name: &str) -> bool {
    list.iter()
        .any(|entry| entry.rsplit('/').next() == Some(name))
}

pub fn collect(home: &Path, sessions: &[SessionRecord]) -> Result<Surfaces> {
    let config_file = xai_grok_config::format::resolve_config_file(home, "config");
    let config = read_config(&config_file)?;
    let enabled = names(&config, "plugins", "enabled");
    let disabled = names(&config, "plugins", "disabled");
    let skills_off = names(&config, "skills", "disabled");

    let user_skills_dir = home.join("skills");
    let mut skills = skills_in(&user_skills_dir, Source::User, None, true);
    let mut seen_dirs: BTreeSet<PathBuf> =
        dunce::canonicalize(&user_skills_dir).into_iter().collect();
    if let Some(agents) = xai_dirs::home_dir().map(|dir| dir.join(".agents").join("skills"))
        && let Ok(real) = dunce::canonicalize(&agents)
        && seen_dirs.insert(real)
    {
        skills.extend(skills_in(&agents, Source::User, None, true));
    }

    let mut project_roots = BTreeSet::new();
    let mut workflows = workflows_in(&home.join("workflows"), Source::User);
    workflows.extend(workflows_in(
        &home.join("bundled").join("workflows"),
        Source::Bundled,
    ));
    // Worktrees of one repository hold the same skills, so one entry for each name stays.
    let mut project_names = BTreeSet::new();
    let dirs: BTreeSet<PathBuf> = sessions.iter().flat_map(project_dirs).collect();
    for dir in dirs {
        let grok_dir = dir.join(".grok");
        if grok_dir == home || !grok_dir.is_dir() {
            continue;
        }
        workflows.extend(workflows_in(&grok_dir.join("workflows"), Source::Project));
        let skills_dir = grok_dir.join("skills");
        if dunce::canonicalize(&skills_dir).is_ok_and(|real| seen_dirs.insert(real)) {
            for mut skill in skills_in(&skills_dir, Source::Project, None, true) {
                if !project_names.insert(skill.name.clone()) {
                    continue;
                }
                skill.protected = may_be_tracked(&skill.path).then_some(Protection::GitTracked);
                skills.push(skill);
            }
        }
        project_roots.insert(dir);
    }
    skills.extend(skills_in(
        &home.join("bundled").join("skills"),
        Source::Bundled,
        None,
        true,
    ));

    let installed = installed_plugins(home)?;
    let mut plugins = Vec::new();
    for (name, dir) in &installed {
        let state = if lists(&disabled, name) {
            PluginState::Disabled
        } else if lists(&enabled, name) {
            PluginState::Enabled
        } else {
            PluginState::Unlisted
        };
        let loaded = state != PluginState::Disabled;
        let found = skills_in(&dir.join("skills"), Source::Plugin, Some(name), loaded);
        plugins.push(Plugin {
            name: name.clone(),
            dir: dir.clone(),
            state,
            skill_count: found.len(),
            has_hooks: dir.join("hooks").is_dir(),
        });
        skills.extend(found);
    }

    for skill in &mut skills {
        skill.loaded &= !skills_off.contains(&skill.name);
    }
    let references: Vec<BTreeSet<String>> = skills
        .iter()
        .map(|skill| {
            skills
                .iter()
                .filter(|other| other.loaded && other.path != skill.path)
                .filter(|other| mentions(&other.body, &skill.name))
                .map(|other| other.name.clone())
                .collect()
        })
        .collect();
    for (skill, referenced_by) in skills.iter_mut().zip(references) {
        skill.referenced_by = referenced_by;
    }
    let mut by_name: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for skill in skills.iter().filter(|skill| skill.loaded) {
        by_name
            .entry(skill.name.clone())
            .or_default()
            .push(skill.path.clone());
    }
    by_name.retain(|_, paths| paths.len() > 1);

    let mut mcp_servers: Vec<McpServer> = config
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|table| table.keys())
        .map(|name| McpServer {
            name: name.clone(),
            config_file: config_file.clone(),
        })
        .collect();
    let settings_file = home.join("settings.json");
    let settings = crate::read_json(&settings_file)?;
    let servers = settings
        .as_ref()
        .and_then(|settings| settings.get("mcpServers")?.as_object());
    mcp_servers.extend(
        servers
            .into_iter()
            .flat_map(|servers| servers.keys())
            .map(|name| McpServer {
                name: name.clone(),
                config_file: settings_file.clone(),
            }),
    );

    let mru = crate::read_json(&home.join("slash-mru.json"))?;
    let slash_mru = mru
        .as_ref()
        .and_then(|mru| mru.get("by_command")?.as_object())
        .into_iter()
        .flat_map(|commands| commands.keys().cloned())
        .collect();

    Ok(Surfaces {
        config_file,
        user_skills_dir,
        project_roots,
        skills,
        plugins,
        plugins_enabled_but_not_installed: enabled
            .into_iter()
            .filter(|entry| {
                !installed
                    .keys()
                    .any(|name| lists(std::slice::from_ref(entry), name))
            })
            .collect(),
        mcp_servers,
        hooks: entries(&home.join("hooks"))
            .iter()
            .map(|path| file_name(path))
            .collect(),
        workflows,
        slash_mru,
        skill_name_collisions: by_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_reads_plain_and_block_values() {
        let plain = "---\nname: \"ship\"\ndescription: Ship it\n---\nbody";
        assert_eq!(frontmatter(plain, "dir"), ("ship".into(), "Ship it".into()));
        let block = "---\ndescription: >-\n  Line one\n  line two\nother: x\n---\n";
        assert_eq!(
            frontmatter(block, "dir"),
            ("dir".into(), "Line one line two".into())
        );
        assert_eq!(
            frontmatter("no header", "dir"),
            ("dir".into(), String::new())
        );
    }

    #[test]
    fn a_mention_is_the_whole_name() {
        assert!(mentions("run /ship now", "ship"));
        assert!(mentions("the `ship` skill", "ship"));
        assert!(mentions("read skills/ship/SKILL.md", "ship"));
        assert!(!mentions("run /ship-it and src/ship", "ship"));
        assert!(!mentions("ship the build", "ship"));
    }
}
