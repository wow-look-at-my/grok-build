//! Use counts for each surface, and the prompts that several sessions repeat.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::session::{Counts, SessionRecord};
use crate::surfaces::{Protection, Source, Surfaces};

const SESSION_IDS_SHOWN: usize = 8;
const PHRASES_SHOWN: usize = 60;
const PHRASE_CHARS: usize = 400;

/// Slash words that are commands of grok itself or parts of a path.
const NOT_A_SKILL: &[&str] = &[
    "api",
    "bin",
    "btw",
    "clear",
    "compact",
    "config",
    "cost",
    "dev",
    "diff",
    "docs",
    "doctor",
    "etc",
    "exit",
    "feedback",
    "goal",
    "help",
    "home",
    "init",
    "lib",
    "login",
    "logout",
    "loop",
    "mcp",
    "memory",
    "model",
    "opt",
    "plugins",
    "private",
    "quit",
    "rename",
    "resume",
    "rewind",
    "skills",
    "src",
    "status",
    "terminal",
    "test",
    "tests",
    "theme",
    "tmp",
    "todo",
    "users",
    "usr",
    "var",
    "vim",
    "workflow",
    "workflows",
];

#[derive(Debug, Clone, Default, Serialize)]
pub struct Hits {
    pub count: u64,
    pub sessions: Vec<String>,
    pub last_used: Option<DateTime<Utc>>,
}

impl Hits {
    fn add(&mut self, session: &SessionRecord, n: u64) {
        self.count += n;
        if self.sessions.len() < SESSION_IDS_SHOWN && !self.sessions.contains(&session.id) {
            self.sessions.push(session.id.clone());
        }
        self.last_used = self.last_used.max(session.updated_at);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Item {
    Skill {
        name: String,
        path: PathBuf,
        source: Source,
        plugin: Option<String>,
        loaded: bool,
        protected: Option<Protection>,
        referenced_by: BTreeSet<String>,
        in_slash_mru: bool,
        #[serde(flatten)]
        hits: Hits,
    },
    Plugin {
        name: String,
        path: PathBuf,
        skill_count: usize,
        #[serde(flatten)]
        hits: Hits,
    },
    Mcp {
        name: String,
        path: PathBuf,
        #[serde(flatten)]
        hits: Hits,
    },
    Workflow {
        name: String,
        path: PathBuf,
        source: Source,
        #[serde(flatten)]
        hits: Hits,
    },
    /// A trace does not show hook use, so a hook has no count.
    Hook { name: String },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Usage {
    pub kept_sessions: usize,
    pub items: Vec<Item>,
    pub unused_loaded_skills: Vec<String>,
    pub slash_commands_with_no_loaded_skill: Counts,
    pub mcp_servers_used_but_not_in_local_config: Counts,
}

pub fn usage(sessions: &[SessionRecord], surfaces: &Surfaces) -> Usage {
    let skill_names: BTreeSet<&str> = surfaces.skills.iter().map(|s| s.name.as_str()).collect();
    let workflow_names: BTreeSet<&str> =
        surfaces.workflows.iter().map(|w| w.name.as_str()).collect();
    let server_names: BTreeSet<&str> = surfaces
        .mcp_servers
        .iter()
        .map(|s| s.name.as_str())
        .collect();

    let mut skills: BTreeMap<&str, Hits> = BTreeMap::new();
    let mut servers: BTreeMap<&str, Hits> = BTreeMap::new();
    let mut workflows: BTreeMap<&str, Hits> = BTreeMap::new();
    let mut unknown_slash = Counts::new();
    for session in sessions {
        for (name, n) in &session.skills_loaded {
            skills.entry(name).or_default().add(session, *n);
        }
        for (name, n) in &session.slash_commands {
            if skill_names.contains(name.as_str()) {
                skills.entry(name).or_default().add(session, *n);
            } else if workflow_names.contains(name.as_str()) {
                workflows.entry(name).or_default().add(session, *n);
            } else if !NOT_A_SKILL.contains(&name.as_str()) {
                *unknown_slash.entry(name.clone()).or_default() += n;
            }
        }
        for (name, n) in &session.mcp_servers_used {
            servers.entry(name).or_default().add(session, *n);
        }
        if session.workflow_launches > 0 {
            for name in &workflow_names {
                if session.turns.iter().any(|turn| turn.contains(name)) {
                    workflows.entry(name).or_default().add(session, 1);
                }
            }
        }
    }

    let hits =
        |table: &BTreeMap<&str, Hits>, name: &str| table.get(name).cloned().unwrap_or_default();
    let mut items = Vec::new();
    let mut unused = Vec::new();
    for skill in &surfaces.skills {
        let hits = hits(&skills, &skill.name);
        let in_slash_mru = surfaces.slash_mru.contains(&skill.name);
        if skill.loaded && hits.count == 0 && !in_slash_mru {
            unused.push(skill.name.clone());
        }
        items.push(Item::Skill {
            name: skill.name.clone(),
            path: skill.path.clone(),
            source: skill.source,
            plugin: skill.plugin.clone(),
            loaded: skill.loaded,
            protected: skill.protected,
            referenced_by: skill.referenced_by.clone(),
            in_slash_mru,
            hits,
        });
    }
    for plugin in &surfaces.plugins {
        let mut total = Hits::default();
        let own = surfaces
            .skills
            .iter()
            .filter(|skill| skill.plugin.as_ref() == Some(&plugin.name));
        for skill in own {
            let hits = hits(&skills, &skill.name);
            total.count += hits.count;
            total.last_used = total.last_used.max(hits.last_used);
            for id in hits.sessions {
                if total.sessions.len() < SESSION_IDS_SHOWN && !total.sessions.contains(&id) {
                    total.sessions.push(id);
                }
            }
        }
        items.push(Item::Plugin {
            name: plugin.name.clone(),
            path: plugin.dir.clone(),
            skill_count: plugin.skill_count,
            hits: total,
        });
    }
    items.extend(surfaces.mcp_servers.iter().map(|server| Item::Mcp {
        name: server.name.clone(),
        path: server.config_file.clone(),
        hits: hits(&servers, &server.name),
    }));
    items.extend(surfaces.workflows.iter().map(|workflow| Item::Workflow {
        name: workflow.name.clone(),
        path: workflow.path.clone(),
        source: workflow.source,
        hits: hits(&workflows, &workflow.name),
    }));
    items.extend(
        surfaces
            .hooks
            .iter()
            .map(|name| Item::Hook { name: name.clone() }),
    );

    Usage {
        kept_sessions: sessions.len(),
        items,
        unused_loaded_skills: unused,
        slash_commands_with_no_loaded_skill: unknown_slash,
        mcp_servers_used_but_not_in_local_config: servers
            .iter()
            .filter(|(name, _)| !server_names.contains(*name))
            .map(|(name, hits)| ((*name).to_owned(), hits.count))
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Phrase {
    pub text: String,
    /// The number of distinct sessions.
    pub sessions: usize,
    pub occurrences: usize,
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Phrases {
    pub exact_prompts: Vec<Phrase>,
    pub prompt_stems: Vec<Phrase>,
    pub repeated_lines: Vec<Phrase>,
}

/// Lower case with single spaces, so a layout change does not hide a repeat.
pub fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

type Seen = BTreeMap<String, Vec<String>>;

fn rank(seen: Seen, min_sessions: usize) -> Vec<Phrase> {
    let mut rows: Vec<Phrase> = seen
        .into_iter()
        .filter_map(|(text, ids)| {
            let distinct: BTreeSet<&String> = ids.iter().collect();
            (distinct.len() >= min_sessions).then(|| Phrase {
                text: text.chars().take(PHRASE_CHARS).collect(),
                sessions: distinct.len(),
                occurrences: ids.len(),
                session_ids: distinct
                    .into_iter()
                    .take(SESSION_IDS_SHOWN)
                    .cloned()
                    .collect(),
            })
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse((row.sessions, row.occurrences)));
    rows.truncate(PHRASES_SHOWN);
    rows
}

pub fn phrases(sessions: &[SessionRecord]) -> Phrases {
    let (mut exact, mut stems, mut lines) = (Seen::new(), Seen::new(), Seen::new());
    // A phrase is what a person types. An agent or a script wrote the other prompts.
    let typed = |session: &&SessionRecord| {
        !session.repeated_single_turn
            && !session
                .session_kind
                .as_deref()
                .is_some_and(|kind| kind == "headless" || kind.starts_with("subagent"))
    };
    for session in sessions.iter().filter(typed) {
        for turn in &session.turns {
            let prompt = normalize(turn);
            let words: Vec<&str> = prompt.split(' ').collect();
            // A bare command is a use of a skill, not a phrase.
            let bare_command = prompt.starts_with('/') && words.len() <= 4;
            if prompt.chars().count() < 12 || bare_command {
                continue;
            }
            if words.len() >= 6 {
                let stem: Vec<&str> = words.iter().take(12).copied().collect();
                stems
                    .entry(stem.join(" "))
                    .or_default()
                    .push(session.id.clone());
            }
            for line in turn.lines().map(normalize) {
                if line.split(' ').count() >= 5 && line.chars().count() >= 24 {
                    lines.entry(line).or_default().push(session.id.clone());
                }
            }
            exact.entry(prompt).or_default().push(session.id.clone());
        }
    }
    Phrases {
        exact_prompts: rank(exact, 2),
        prompt_stems: rank(stems, 3),
        repeated_lines: rank(lines, 3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, turns: &[&str]) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            turns: turns.iter().map(|turn| (*turn).to_owned()).collect(),
            ..SessionRecord::default()
        }
    }

    #[test]
    fn a_phrase_counts_distinct_sessions() {
        let found = phrases(&[
            session("a", &["Run  the tests twice", "run the tests twice"]),
            session("b", &["run the tests twice", "/ship it to staging"]),
            session("c", &["only one session says this", "/ship it to staging"]),
        ]);
        assert_eq!(
            found.exact_prompts,
            [Phrase {
                text: "run the tests twice".into(),
                sessions: 2,
                occurrences: 3,
                session_ids: vec!["a".into(), "b".into()],
            }]
        );
    }
}
