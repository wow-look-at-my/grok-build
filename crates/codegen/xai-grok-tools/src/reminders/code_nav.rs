//! Cross-cutting reminder: points a text search for a symbol at the code
//! index.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use xai_code_index::catalog::WalkSpec;
use xai_code_index::index::Index;
use xai_code_index::query::{self, FindRequest};
use xai_code_index::render::{self, View};

use crate::types::output::{SearchReplaceOutput, ToolOutput};
use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::resources::{Cwd, DenyReadGlobs, SharedResources};
use crate::types::template_renderer::TemplateRenderer;
use crate::types::tool::{Reminder, ToolKind};

/// A session hears about the index after a symbol search this many times. After that the model knows.
const MAX_SEARCH_HINTS: u32 = 3;
/// Declarations named in one search hint.
const MAX_HINT_LOCATIONS: usize = 4;
/// Copies named in one warning.
const MAX_DUP_LINES: usize = 3;
/// Functions that overlap at least this much, in percent, are reported after an edit.
const DUP_SIMILARITY: u32 = 90;
/// A function with fewer tokens is too small to report.
const DUP_MIN_TOKENS: u32 = 60;

/// What the hints of one session already said.
#[derive(Debug, Default)]
pub struct CodeNavHints {
    /// The patterns of the grep calls that ran and were not looked at yet.
    pub searched: Vec<String>,
    search_hints_sent: u32,
    /// The copies already reported, as `function@file -> other@file`.
    reported_dups: HashSet<String>,
}

pub struct CodeNavReminder;

/// A declaration keyword, then a name.
static DECLARATION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^A-Za-z_])(?:fn|def|func|function|class|struct|enum|trait|interface|type|impl|const|static|mod|module|namespace)(?:\\s[+*]| \+| )+([A-Za-z_][A-Za-z0-9_]{2,})",
    )
    .ok()
});

/// A lone identifier, with an optional word boundary or call parenthesis around it.
static IDENTIFIER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?:\\b)?([A-Za-z_][A-Za-z0-9_]{3,})(?:\\b|\\\(|\()?$").ok());

/// The symbol a search pattern hunts for, when the pattern has the shape of such a hunt.
pub(crate) fn symbol_in_pattern(pattern: &str) -> Option<String> {
    let pattern = pattern.trim();
    if let Some(caps) = DECLARATION.as_ref()?.captures(pattern) {
        return caps.get(1).map(|m| m.as_str().to_owned());
    }
    let name = IDENTIFIER.as_ref()?.captures(pattern)?.get(1)?.as_str();
    // `snake_case` and `camelCase` are names. A lone lower-case word is more often prose.
    let looks_like_a_name = name.contains('_')
        || (name.chars().any(char::is_lowercase) && name.chars().skip(1).any(char::is_uppercase));
    looks_like_a_name.then(|| name.to_owned())
}

/// True when a read-deny glob covers `path`.
fn is_denied(path: &Path, cwd: &Path, deny: &[String]) -> bool {
    if deny.is_empty() {
        return false;
    }
    let mut builder = ignore::overrides::OverrideBuilder::new(cwd);
    for glob in deny {
        if builder.add(glob).is_err() {
            return true;
        }
    }
    builder
        .build()
        .map_or(true, |globs| globs.matched(path, false).is_whitelist())
}

#[async_trait::async_trait]
impl Reminder for CodeNavReminder {
    fn requires_expr(&self) -> Expr<ToolRequirement> {
        Expr::Value(ToolRequirement::tool_kind(ToolKind::CodeNav))
    }

    async fn collect_reminders(
        &self,
        resources: SharedResources,
        tool_output: &ToolOutput,
    ) -> Vec<String> {
        match tool_output {
            ToolOutput::GrepSearch(_) => search_hint(&resources).await.into_iter().collect(),
            ToolOutput::SearchReplace(SearchReplaceOutput::EditsApplied(edits)) => {
                dup_warning(&resources, edits.absolute_path.clone())
                    .await
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        }
    }
}

struct Session {
    cwd: PathBuf,
    deny: Vec<String>,
    tool: String,
}

async fn session(resources: &SharedResources) -> Option<Session> {
    let res = resources.lock().await;
    Some(Session {
        cwd: res.get::<Cwd>()?.0.clone(),
        deny: res
            .get::<DenyReadGlobs>()
            .map(|d| d.0.clone())
            .unwrap_or_default(),
        tool: res
            .get::<TemplateRenderer>()
            .and_then(|r| r.tool_for_kind(ToolKind::CodeNav))
            .unwrap_or(crate::implementations::grok_build::CODE_NAV_TOOL_NAME)
            .to_owned(),
    })
}

/// After a grep whose pattern names a symbol: where that symbol is declared,
/// and the call that prints it.
async fn search_hint(resources: &SharedResources) -> Option<String> {
    let name = {
        let mut res = resources.lock().await;
        let hints = res.get_or_default::<CodeNavHints>();
        let patterns = std::mem::take(&mut hints.searched);
        if hints.search_hints_sent >= MAX_SEARCH_HINTS {
            return None;
        }
        patterns.iter().find_map(|p| symbol_in_pattern(p))?
    };
    let session = session(resources).await?;
    let (cwd, deny, wanted) = (session.cwd.clone(), session.deny.clone(), name.clone());
    let found = tokio::task::spawn_blocking(move || {
        let index = Index::open(&cwd);
        let mut scope = WalkSpec::new(&cwd);
        scope.globs = deny.iter().map(|d| format!("!{d}")).collect();
        query::find(
            &index,
            &FindRequest {
                name: wanted,
                scope,
                kinds: Vec::new(),
            },
        )
        .ok()
    })
    .await
    .ok()??;
    let exact: Vec<_> = found.found.iter().filter(|f| f.tier.is_exact()).collect();
    // A name with no declaration here is not a symbol of this tree. Say nothing.
    if exact.is_empty() {
        return None;
    }
    let view = View::new(&session.cwd, 2000);
    let mut text = format!("`{name}` is declared at:\n");
    for found in exact.iter().take(MAX_HINT_LOCATIONS) {
        text.push_str(&format!(
            "  {}:{}-{}  {} {}\n",
            view.show(&found.path),
            found.symbol.start_line,
            found.symbol.end_line,
            found.symbol.kind.label(),
            found.symbol.qualified
        ));
    }
    if exact.len() > MAX_HINT_LOCATIONS {
        text.push_str(&format!(
            "  … and {} more\n",
            exact.len() - MAX_HINT_LOCATIONS
        ));
    }
    text.push_str(&format!(
        "`{tool}` with action \"find\" and query \"{name}\" returns the declaration with its source in one call. Action \"refs\" lists every use of it, grouped by function.",
        tool = session.tool
    ));
    resources
        .lock()
        .await
        .get_or_default::<CodeNavHints>()
        .search_hints_sent += 1;
    Some(text)
}

/// After an edit: the functions of the edited file that repeat a function elsewhere.
async fn dup_warning(resources: &SharedResources, path: PathBuf) -> Option<String> {
    let session = session(resources).await?;
    let (cwd, deny, file) = (session.cwd.clone(), session.deny.clone(), path.clone());
    let groups = tokio::task::spawn_blocking(move || {
        let index = Index::open(&cwd);
        let excludes: Vec<String> = deny.iter().map(|d| format!("!{d}")).collect();
        // The first edit of a session starts the index. Its copies are reported from the next edit on.
        if !index.is_warm() {
            index.warm_in_background(&excludes, &cwd);
            return Vec::new();
        }
        query::dups_of_file(&index, &file, DUP_SIMILARITY, DUP_MIN_TOKENS, &|other| {
            other.exists() && !is_denied(other, &cwd, &deny)
        })
    })
    .await
    .ok()?;
    if groups.is_empty() {
        return None;
    }
    // Each copy is reported one time in a session.
    let fresh: Vec<_> = {
        let mut res = resources.lock().await;
        let hints = res.get_or_default::<CodeNavHints>();
        groups
            .into_iter()
            .filter(|group| {
                let key = group
                    .members
                    .iter()
                    .take(2)
                    .map(|m| format!("{}@{}", m.symbol.qualified, m.path.display()))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                hints.reported_dups.insert(key)
            })
            .collect()
    };
    let view = View::new(&session.cwd, 2000);
    let mut text = render::dup_warning(&view, &fresh, MAX_DUP_LINES)?;
    text.push_str(&format!(
        "Call the existing function, or say why a copy is needed. `{}` with action \"find\" prints it.",
        session.tool
    ));
    Some(text)
}

#[cfg(test)]
#[path = "code_nav_tests.rs"]
mod tests;
