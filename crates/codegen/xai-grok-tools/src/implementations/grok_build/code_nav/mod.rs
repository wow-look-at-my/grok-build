//! `code_nav` — code-aware lookups answered in process from `xai-code-index`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use xai_code_index::catalog::WalkSpec;
use xai_code_index::index::Index;
use xai_code_index::outline::SymbolKind;
use xai_code_index::query::{
    self, DupsRequest, FilesRequest, FindRequest, QueryError, RefsRequest,
};
use xai_code_index::render::{self, View};
use xai_code_index::search::{SearchMode, SearchSpec};
use xai_code_index::store::MAX_PARSE_BYTES;

use crate::DEFAULT_TOOL_OUTPUT_BYTES;
use crate::types::GrokIntegerSchema;
use crate::types::output::{TextOutput, ToolOutput};
use crate::types::resources::{
    DenyReadGlobs, DisplayCwd, PathNotFoundHints, display_cwd_or_cwd, resolve_model_path,
};
use crate::types::tool::{ToolKind, ToolNamespace};
use crate::types::tool_metadata::ToolMetadata;

pub const CODE_NAV_TOOL_NAME: &str = "code_nav";

/// A lookup that runs longer than this is stopped.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Declarations shown whole by one `find`, unless `limit` says otherwise.
const DEFAULT_BODIES: usize = 3;
/// Lines one `refs` or one `search` reports, unless `limit` says otherwise.
const DEFAULT_LINES: usize = 200;
/// Paths one `files` reports, unless `limit` says otherwise.
const DEFAULT_FILES: usize = 100;
/// Groups one `dups` reports, unless `limit` says otherwise.
const DEFAULT_GROUPS: usize = 20;
/// Files one `outline` of a directory covers.
const MAX_OUTLINE_FILES: usize = 400;
/// Functions that overlap at least this much, in percent, are reported as near copies.
const DUP_SIMILARITY: u32 = 85;
/// A function with fewer tokens is too small to report.
const DUP_MIN_TOKENS: u32 = 60;

const DESCRIPTION: &str = r#"Code-aware lookup over the workspace, answered in milliseconds from an in-process index. No shell and no search process starts.${%- if tools.by_kind.search and tools.by_kind.read %} Use it instead of ${{ tools.by_kind.search }} plus ${{ tools.by_kind.read }}, and instead of shell `rg`, `grep`, `find` and `ls -R`, when the question is about code.${%- endif %}

- "find": where a function, type, method, constant or field is declared, with its full source. `query` is a name (`parse_args`), a qualified name (`Parser::next_token`, `pkg.Type.method`) or several names separated by commas. A partial name lists the names that resemble it. One call replaces a search and a file read.
- "outline": the symbols of a file, or of each file under a directory, with line ranges and signatures. Run it before you page through a large file. `output: "full"` adds fields and enum variants.
- "refs": every use of a name, grouped by the function that holds it. Declarations are marked. Comments and strings are left out. It answers "who calls this".
- "search": regex search with ripgrep syntax and ignore rules. Each hit names the function or type that holds it. `output` is "lines" (default), "files" or "count". `context` adds lines around each hit.
- "files": files by glob (`**/*.proto`) or by part of the name (`session_actor`).
- "dups": functions whose bodies repeat, renamed copies included. Run it before you write a helper that can already exist.

`scope` narrows any action to one file or directory (several paths for "outline", separated by commas). `glob` filters files (`*.rs`, `!**/tests/**`). `kind` keeps one kind of declaration in "find" (fn, method, struct, class, enum, trait, interface, type, const, field).
Source is printed in the file-read form: `LINE→text` on the first line, on each tenth line and on each match.
Full parsing: Rust, Go, Python, TypeScript, TSX, JavaScript, C, C++, Java, C#, Bash, Ruby, and Markdown headings. Other text gets an outline from the shape of its lines."#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeNavAction {
    Find,
    Outline,
    Refs,
    Search,
    Files,
    Dups,
}

impl CodeNavAction {
    fn label(self) -> &'static str {
        match self {
            CodeNavAction::Find => "find",
            CodeNavAction::Outline => "outline",
            CodeNavAction::Refs => "refs",
            CodeNavAction::Search => "search",
            CodeNavAction::Files => "files",
            CodeNavAction::Dups => "dups",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CodeNavInput {
    #[schemars(description = "What to look up: find, outline, refs, search, files or dups.")]
    pub action: CodeNavAction,

    #[schemars(
        description = "find and refs: a symbol name, or several for find, separated by commas. search: a regular expression. files: a glob or a part of a file name. Not used by outline and dups."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,

    #[schemars(
        description = "A file or directory to look in. Defaults to the workspace. outline takes several paths separated by commas."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,

    #[schemars(
        description = "Keep only files that fit this glob, for example \"*.rs\" or \"!**/tests/**\"."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,

    #[schemars(
        description = "find: keep one kind of declaration, for example fn, method, struct, class, enum, trait, interface, type, const or field."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,

    #[schemars(
        with = "GrokIntegerSchema",
        description = "find: declarations shown with their source (default 3). refs and search: lines (default 200). files: paths (default 100). dups: groups (default 20)."
    )]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::types::schema::deserialize_lenient_u64"
    )]
    pub limit: Option<u64>,

    #[schemars(
        with = "GrokIntegerSchema",
        description = "search: lines to show before and after each hit."
    )]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::types::schema::deserialize_lenient_u64"
    )]
    pub context: Option<u64>,

    #[schemars(description = "search: match letters in any case.")]
    #[serde(
        default,
        deserialize_with = "crate::types::schema::deserialize_lenient_bool"
    )]
    pub ignore_case: bool,

    #[schemars(
        description = "search: \"lines\" (default), \"files\" or \"count\". find: \"list\" for locations with no source. outline: \"full\" to add fields and enum variants."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,

    /// Accepted on the wire and left out of the schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub from_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CodeNavOutput {
    pub text: String,
}

impl xai_tool_runtime::ToolOutput for CodeNavOutput {
    fn model_output(&self) -> Vec<xai_tool_runtime::ContentBlock> {
        vec![xai_tool_runtime::ContentBlock::Text {
            text: self.text.clone(),
        }]
    }
}

impl From<CodeNavOutput> for ToolOutput {
    fn from(o: CodeNavOutput) -> Self {
        ToolOutput::Text(TextOutput::from(o.text))
    }
}

#[derive(Debug, Default)]
pub struct CodeNavTool;

impl ToolMetadata for CodeNavTool {
    fn kind(&self) -> ToolKind {
        ToolKind::CodeNav
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        DESCRIPTION
    }
}

fn tool_id() -> xai_tool_protocol::ToolId {
    xai_tool_protocol::ToolId::new(CODE_NAV_TOOL_NAME).expect("valid tool id")
}

fn invalid(message: impl Into<String>) -> xai_tool_runtime::ToolError {
    xai_tool_runtime::ToolError::invalid_arguments(message.into())
}

fn failed(message: impl Into<String>) -> xai_tool_runtime::ToolError {
    xai_tool_runtime::ToolError::execution(tool_id(), message.into())
}

impl xai_tool_runtime::Tool for CodeNavTool {
    type Args = CodeNavInput;
    type Output = CodeNavOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        tool_id()
    }

    fn description(
        &self,
        _ctx: &::xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            CODE_NAV_TOOL_NAME,
            ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: true,
            tool_scope: Some(xai_tool_protocol::ToolScope::Read),
            ..Default::default()
        }
    }

    #[tracing::instrument(
        name = "tool.code_nav",
        skip_all,
        fields(action = input.action.label(), wall_ms = tracing::field::Empty)
    )]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: CodeNavInput,
    ) -> Result<CodeNavOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::{resolve_cwd, shared_resources};
        let started = std::time::Instant::now();
        let resources = shared_resources(&ctx)?;
        let cwd = resolve_cwd(&ctx, &resources).await?;
        let (display_cwd, hints_enabled, deny_read_globs) = {
            let res = resources.lock().await;
            (
                res.get::<DisplayCwd>().map(|d| d.0.clone()),
                res.get::<PathNotFoundHints>().is_some_and(|h| h.0),
                res.get::<DenyReadGlobs>()
                    .map(|d| d.0.clone())
                    .unwrap_or_default(),
            )
        };
        let display_base = display_cwd_or_cwd(&cwd, display_cwd.as_deref());

        // Every path the model named, as a real path.
        let named: Vec<&str> = input
            .scope
            .as_deref()
            .map(|scope| {
                scope
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if named.len() > 1 && input.action != CodeNavAction::Outline {
            return Err(invalid(format!(
                "`scope` holds {} paths. Only \"outline\" takes several; give \"{}\" one file or directory.",
                named.len(),
                input.action.label()
            )));
        }
        let mut roots: Vec<PathBuf> = Vec::new();
        for path in &named {
            let resolved = resolve_model_path(&cwd, display_cwd.as_deref(), path);
            if let Err(error) =
                crate::types::memory_v2::validate_memory_v2_read(&resources, &resolved).await
            {
                return Err(failed(error));
            }
            if tokio::fs::metadata(&resolved).await.is_err() {
                let display_path = resolved
                    .strip_prefix(&cwd)
                    .map_or_else(|_| resolved.clone(), |suffix| display_base.join(suffix));
                return Err(failed(
                    crate::util::format_not_found_error(
                        &display_path,
                        &resolved,
                        &cwd,
                        &display_base,
                        hints_enabled,
                    )
                    .await,
                ));
            }
            roots.push(resolved);
        }
        if roots.is_empty() {
            roots.push(cwd.clone());
        }

        let request = Request {
            input,
            cwd: cwd.clone(),
            view_base: cwd.clone(),
            roots,
            deny_read_globs,
        };
        let work = tokio::task::spawn_blocking(move || answer(&request));
        let text = match tokio::time::timeout(TIMEOUT, work).await {
            Err(_) => {
                return Err(failed(format!(
                    "the lookup did not finish in {} seconds. Narrow `scope` or add `glob`.",
                    TIMEOUT.as_secs()
                )));
            }
            Ok(Err(join)) => return Err(failed(format!("the lookup stopped: {join}"))),
            Ok(Ok(Err(error))) => return Err(error),
            Ok(Ok(Ok(text))) => text,
        };
        tracing::Span::current().record(
            "wall_ms",
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        );
        // The model sees paths from the display directory, which can differ from the real one.
        let text = match display_cwd.as_deref() {
            Some(display) if display != cwd => text.replace(
                &format!("{}/", cwd.display()),
                &format!("{}/", display.display()),
            ),
            _ => text,
        };
        Ok(CodeNavOutput { text })
    }
}

/// One call, with its paths resolved.
struct Request {
    input: CodeNavInput,
    cwd: PathBuf,
    view_base: PathBuf,
    roots: Vec<PathBuf>,
    deny_read_globs: Vec<String>,
}

impl Request {
    /// The walk of `root` with the caller's glob and the read-deny globs.
    fn scope(&self, root: &Path) -> WalkSpec {
        let mut spec = WalkSpec::new(root);
        spec.glob_base = self.cwd.clone();
        spec.globs = self
            .input
            .glob
            .iter()
            .filter(|g| !g.trim().is_empty())
            .cloned()
            .chain(self.deny_read_globs.iter().map(|deny| format!("!{deny}")))
            .collect();
        spec
    }

    /// The first path of the call.
    fn root(&self) -> &Path {
        self.roots
            .first()
            .map_or(self.cwd.as_path(), PathBuf::as_path)
    }

    fn query(&self) -> Result<&str, xai_tool_runtime::ToolError> {
        self.input
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or_else(|| invalid(format!("\"{}\" needs `query`.", self.input.action.label())))
    }

    fn limit(&self, default: usize) -> usize {
        self.input
            .limit
            .and_then(|l| usize::try_from(l).ok())
            .filter(|l| *l > 0)
            .unwrap_or(default)
    }
}

/// True when a read-deny glob covers `path`. A file the caller names itself is never walked,
/// so the globs are checked here.
fn is_denied(path: &Path, cwd: &Path, deny_read_globs: &[String]) -> bool {
    if deny_read_globs.is_empty() {
        return false;
    }
    let mut builder = ignore::overrides::OverrideBuilder::new(cwd);
    for glob in deny_read_globs {
        if builder.add(glob).is_err() {
            // A glob that does not parse cannot be checked. Refuse rather than read.
            return true;
        }
    }
    builder
        .build()
        .map_or(true, |globs| globs.matched(path, false).is_whitelist())
}

fn query_error(error: QueryError) -> xai_tool_runtime::ToolError {
    match error {
        QueryError::Walk(e) => invalid(format!("bad `glob`: {e}")),
        QueryError::Search(e) => invalid(format!("bad `query` pattern: {e}")),
        QueryError::Io(e) => failed(e),
    }
}

fn answer(request: &Request) -> Result<String, xai_tool_runtime::ToolError> {
    for root in &request.roots {
        if root.is_file() && is_denied(root, &request.cwd, &request.deny_read_globs) {
            return Err(failed(format!(
                "reading {} is denied by the permission rules",
                root.display()
            )));
        }
    }
    // The folder the call names can lie in another repository than the session.
    let root = request.root();
    let inside = if root.is_file() {
        root.to_path_buf()
    } else {
        root.join("any")
    };
    let index =
        Index::open_for_file(&inside, &request.cwd).unwrap_or_else(|| Index::open(&request.cwd));
    let excludes: Vec<String> = request
        .deny_read_globs
        .iter()
        .map(|deny| format!("!{deny}"))
        .collect();
    index.warm_in_background(&excludes, &request.cwd);
    let view = View::new(&request.view_base, DEFAULT_TOOL_OUTPUT_BYTES);
    let input = &request.input;
    let text = match input.action {
        CodeNavAction::Find => {
            let kinds = match input.kind.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
                Some(word) => vec![SymbolKind::from_label(word).ok_or_else(|| {
                    invalid(format!(
                        "unknown `kind` \"{word}\". Use fn, method, struct, class, enum, trait, interface, type, const, static, var, macro, field, variant, mod or impl."
                    ))
                })?],
                None => Vec::new(),
            };
            // A function and its methods are one question to the model.
            let kinds = match kinds.as_slice() {
                [SymbolKind::Function] => vec![SymbolKind::Function, SymbolKind::Method],
                _ => kinds,
            };
            let mut outputs = Vec::new();
            for name in request
                .query()?
                .split([',', '\n'])
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                outputs.push(
                    query::find(
                        &index,
                        &FindRequest {
                            name: name.to_owned(),
                            scope: request.scope(request.root()),
                            kinds: kinds.clone(),
                        },
                    )
                    .map_err(query_error)?,
                );
            }
            let with_bodies = input.output.as_deref() != Some("list");
            render::find(&view, &outputs, request.limit(DEFAULT_BODIES), with_bodies)
        }
        CodeNavAction::Outline => {
            let mut files: Vec<(PathBuf, Result<Arc<_>, String>)> = Vec::new();
            let mut left_out = 0usize;
            for root in &request.roots {
                if root.is_file() {
                    files.push((
                        root.clone(),
                        index.store.outline(root).map_err(|e| e.to_string()),
                    ));
                    continue;
                }
                let mut scope = request.scope(root);
                scope.max_file_bytes = Some(MAX_PARSE_BYTES);
                let (list, _) = index
                    .catalog
                    .list(&scope)
                    .map_err(|e| query_error(QueryError::Walk(e)))?;
                let room = MAX_OUTLINE_FILES.saturating_sub(files.len());
                left_out += list.files.len().saturating_sub(room);
                let wanted: Vec<PathBuf> = list.files.iter().take(room).cloned().collect();
                files.extend(
                    index
                        .store
                        .outlines(&wanted)
                        .into_iter()
                        // A file with no symbol says nothing in a directory outline.
                        .filter(|(_, outline)| !outline.symbols.is_empty())
                        .map(|(path, outline)| (path, Ok(outline))),
                );
            }
            files.sort_by(|a, b| a.0.cmp(&b.0));
            let detail = input.output.as_deref() == Some("full");
            // A directory shows the top a couple of levels. One file shows everything.
            let one_file = request.roots.len() == 1 && request.root().is_file();
            let max_depth = if one_file || detail { None } else { Some(1) };
            let mut text = render::outlines(&view, &files, detail, max_depth);
            if left_out > 0 {
                text.push_str(&format!(
                    "[{left_out} more files not read: an outline covers {MAX_OUTLINE_FILES} files. Narrow `scope` or add `glob`]\n"
                ));
            }
            if files.is_empty() {
                text = "No file with symbols here.\n".to_owned();
            }
            text
        }
        CodeNavAction::Refs => {
            let output = query::refs(
                &index,
                &RefsRequest {
                    name: request.query()?.to_owned(),
                    scope: request.scope(request.root()),
                    max_lines: request.limit(DEFAULT_LINES),
                },
            )
            .map_err(query_error)?;
            render::refs(&view, &output)
        }
        CodeNavAction::Search => {
            let pattern = request.query()?;
            let mode = match input.output.as_deref().map(str::trim) {
                None | Some("" | "lines" | "content") => SearchMode::Lines,
                Some("files" | "files_with_matches") => SearchMode::Files,
                Some("count") => SearchMode::Count,
                Some(other) => {
                    return Err(invalid(format!(
                        "unknown `output` \"{other}\" for search. Use \"lines\", \"files\" or \"count\"."
                    )));
                }
            };
            let mut spec = SearchSpec::new(pattern);
            spec.case_insensitive = input.ignore_case;
            spec.mode = mode;
            let context = input
                .context
                .and_then(|c| usize::try_from(c).ok())
                .unwrap_or(0)
                .min(50);
            spec.before = context;
            spec.after = context;
            spec.max_results = request.limit(DEFAULT_LINES);
            spec.max_file_bytes = Some(5 * 1024 * 1024);
            spec.max_line_bytes = 600;
            spec.deadline = Some(std::time::Instant::now() + TIMEOUT);
            let result = query::search(
                &index,
                &request.scope(request.root()),
                &spec,
                mode == SearchMode::Lines,
            )
            .map_err(query_error)?;
            match mode {
                SearchMode::Lines => render::search(&view, &result, pattern),
                SearchMode::Files => render::search_files_only(&view, &result, pattern, false),
                SearchMode::Count => render::search_files_only(&view, &result, pattern, true),
            }
        }
        CodeNavAction::Files => {
            let pattern = input.query.as_deref().unwrap_or("").trim();
            let output = query::files(
                &index,
                &FilesRequest {
                    pattern: pattern.to_owned(),
                    scope: request.scope(request.root()),
                    limit: request.limit(DEFAULT_FILES),
                },
            )
            .map_err(query_error)?;
            let shown = if pattern.is_empty() { "*" } else { pattern };
            render::files(&View::new(request.root(), view.max_bytes), &output, shown)
        }
        CodeNavAction::Dups => {
            let output = query::dups(
                &index,
                &DupsRequest {
                    scope: request.scope(request.root()),
                    min_similarity: DUP_SIMILARITY,
                    min_tokens: DUP_MIN_TOKENS,
                },
            )
            .map_err(query_error)?;
            render::dups(&view, &output, request.limit(DEFAULT_GROUPS))
        }
    };
    index.save_soon();
    // The model wrote a shell command. Say what ran in its place, so the next search is this tool.
    let text = match input.from_command.as_deref() {
        Some(command) => format!(
            "[`{command}` ran as a `{CODE_NAV_TOOL_NAME}` \"{}\" over the index, with no shell. Ignored and hidden files are left out. Call `{CODE_NAV_TOOL_NAME}` for the next search.]\n{text}",
            input.action.label()
        ),
        None => text,
    };
    Ok(text)
}

#[cfg(test)]
mod tests;
