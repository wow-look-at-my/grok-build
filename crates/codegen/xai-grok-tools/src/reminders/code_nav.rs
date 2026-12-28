//! Cross-cutting reminder: points a text search for a symbol at the code
//! index.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use regex::Regex;
use xai_code_index::catalog::WalkSpec;
use xai_code_index::index::Index;
use xai_code_index::query::{self, DupGroup, FindRequest};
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

/// A tool result waits this long for its own hint. A later hint goes out with a later tool result.
const WAIT: Duration = Duration::from_millis(20);

/// What the hints of one session already said.
#[derive(Debug, Default)]
pub struct CodeNavHints {
    /// The patterns of the grep calls that ran and were not looked at yet.
    pub searched: Vec<String>,
    search_hints_sent: u32,
    /// The copies already reported, as `function@file -> other@file`.
    reported_dups: HashSet<String>,
    work: Arc<Mutex<Work>>,
}

/// The lookups of one session. They run on the blocking pool, one of each kind at a time.
#[derive(Debug, Default)]
struct Work {
    /// Edited files with no check yet.
    edited: Vec<PathBuf>,
    checking: bool,
    searching: bool,
    /// Results that no tool result carried yet.
    declared: Option<String>,
    copies: Vec<DupGroup>,
}

/// Clears the flag of a lookup that ends, also when it panics.
struct Running {
    work: Arc<Mutex<Work>>,
    flag: fn(&mut Work) -> &mut bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        *(self.flag)(&mut self.work.lock()) = false;
    }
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

/// The read-deny globs of a session, built one time for many paths.
enum DenyGlobs {
    Nothing,
    Some(ignore::overrides::Override),
    /// A glob is not valid, so no path is safe to name.
    All,
}

impl DenyGlobs {
    fn new(cwd: &Path, deny: &[String]) -> DenyGlobs {
        if deny.is_empty() {
            return DenyGlobs::Nothing;
        }
        let mut builder = ignore::overrides::OverrideBuilder::new(cwd);
        for glob in deny {
            if builder.add(glob).is_err() {
                return DenyGlobs::All;
            }
        }
        builder.build().map_or(DenyGlobs::All, DenyGlobs::Some)
    }

    fn covers(&self, path: &Path) -> bool {
        match self {
            DenyGlobs::Nothing => false,
            DenyGlobs::Some(globs) => globs.matched(path, false).is_whitelist(),
            DenyGlobs::All => true,
        }
    }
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
        collect(&resources, tool_output, WAIT).await
    }
}

struct Session {
    cwd: PathBuf,
    deny: Vec<String>,
    tool: String,
}

/// Start the lookups this tool result asks for, wait for them at most `wait`, and take what is ready.
async fn collect(
    resources: &SharedResources,
    tool_output: &ToolOutput,
    wait: Duration,
) -> Vec<String> {
    let (work, session, search) = {
        let mut res = resources.lock().await;
        let hints = res.get_or_default::<CodeNavHints>();
        let work = Arc::clone(&hints.work);
        let patterns = match tool_output {
            ToolOutput::GrepSearch(_) => std::mem::take(&mut hints.searched),
            _ => Vec::new(),
        };
        let search = (hints.search_hints_sent < MAX_SEARCH_HINTS)
            .then(|| patterns.iter().find_map(|p| symbol_in_pattern(p)))
            .flatten();
        let Some(cwd) = res.get::<Cwd>().map(|cwd| cwd.0.clone()) else {
            return Vec::new();
        };
        let session = Session {
            cwd,
            deny: res
                .get::<DenyReadGlobs>()
                .map(|d| d.0.clone())
                .unwrap_or_default(),
            tool: res
                .get::<TemplateRenderer>()
                .and_then(|r| r.tool_for_kind(ToolKind::CodeNav))
                .unwrap_or(crate::implementations::grok_build::CODE_NAV_TOOL_NAME)
                .to_owned(),
        };
        (work, session, search)
    };
    if let ToolOutput::SearchReplace(SearchReplaceOutput::EditsApplied(edits)) = tool_output {
        let mut work = work.lock();
        if !work.edited.contains(&edits.absolute_path) {
            work.edited.push(edits.absolute_path.clone());
        }
    }
    let session = Arc::new(session);
    let started = [
        search.and_then(|name| start_search(&work, &session, name)),
        start_check(&work, &session),
    ];
    let _ = tokio::time::timeout(wait, async {
        for lookup in started.into_iter().flatten() {
            if let Err(error) = lookup.await {
                tracing::warn!(%error, "a code index lookup failed");
            }
        }
    })
    .await;

    let (declared, copies) = {
        let mut work = work.lock();
        (work.declared.take(), std::mem::take(&mut work.copies))
    };
    if declared.is_none() && copies.is_empty() {
        return Vec::new();
    }
    let mut res = resources.lock().await;
    let hints = res.get_or_default::<CodeNavHints>();
    let mut out = Vec::new();
    if let Some(text) = declared
        && hints.search_hints_sent < MAX_SEARCH_HINTS
    {
        hints.search_hints_sent += 1;
        out.push(text);
    }
    out.extend(dup_warning(&session, hints, copies));
    out
}

/// Look up `name` on the blocking pool. A search that still runs is not joined by a second one.
fn start_search(
    work: &Arc<Mutex<Work>>,
    session: &Arc<Session>,
    name: String,
) -> Option<tokio::task::JoinHandle<()>> {
    if std::mem::replace(&mut work.lock().searching, true) {
        return None;
    }
    let running = Running {
        work: Arc::clone(work),
        flag: |work| &mut work.searching,
    };
    let session = Arc::clone(session);
    Some(tokio::task::spawn_blocking(move || {
        let text = search_hint(&session, &name);
        if text.is_some() {
            running.work.lock().declared = text;
        }
    }))
}

/// Check the edited files on the blocking pool. One check reads every file that waits.
fn start_check(
    work: &Arc<Mutex<Work>>,
    session: &Arc<Session>,
) -> Option<tokio::task::JoinHandle<()>> {
    {
        let mut work = work.lock();
        if work.edited.is_empty() || std::mem::replace(&mut work.checking, true) {
            return None;
        }
    }
    let running = Running {
        work: Arc::clone(work),
        flag: |work| &mut work.checking,
    };
    let session = Arc::clone(session);
    Some(tokio::task::spawn_blocking(move || {
        let excludes: Vec<String> = session.deny.iter().map(|d| format!("!{d}")).collect();
        let deny = DenyGlobs::new(&session.cwd, &session.deny);
        let mut waiting = Vec::new();
        loop {
            let files = std::mem::take(&mut running.work.lock().edited);
            if files.is_empty() {
                // These wait for a warm-up. Each later tool result looks at them again.
                running.work.lock().edited = waiting;
                return;
            }
            for file in files {
                // A session can work in a folder that holds many repositories, and edit a file outside all of them.
                let Some(index) = Index::open_for_file(&file, &session.cwd) else {
                    continue;
                };
                if !index.is_warm() {
                    index.warm_in_background(&excludes, &session.cwd);
                    waiting.push(file);
                    continue;
                }
                let copies =
                    query::dups_of_file(&index, &file, DUP_SIMILARITY, DUP_MIN_TOKENS, &|other| {
                        !deny.covers(other)
                    });
                let mut work = running.work.lock();
                // An older result for this file describes text that is gone.
                work.copies
                    .retain(|group| group.members.first().is_none_or(|own| own.path != file));
                work.copies.extend(copies);
                drop(work);
                index.refresh_in_background();
            }
        }
    }))
}

/// Where the symbol `name` is declared, and the call that prints it.
fn search_hint(session: &Session, name: &str) -> Option<String> {
    let index = Index::open(&session.cwd);
    let mut scope = WalkSpec::new(&session.cwd);
    scope.globs = session.deny.iter().map(|d| format!("!{d}")).collect();
    let found = query::find(
        &index,
        &FindRequest {
            name: name.to_owned(),
            scope,
            kinds: Vec::new(),
        },
    )
    .ok()?;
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
    Some(text)
}

/// The functions of the edited files that repeat a function elsewhere. Each copy is reported one time in a session.
fn dup_warning(
    session: &Session,
    hints: &mut CodeNavHints,
    groups: Vec<DupGroup>,
) -> Option<String> {
    let fresh: Vec<_> = groups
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
        .collect();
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
