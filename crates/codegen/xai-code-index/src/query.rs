//! The questions an agent asks: where a symbol is, who uses it, which files exist, what repeats.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::catalog::{FileList, SpecFilter, WalkError, WalkSpec};
use crate::index::Index;
use crate::lang::Lang;
use crate::outline::{Outline, Role, Symbol, SymbolKind, roles};
use crate::search::{Outcome, SearchError, SearchMode, SearchOutput, SearchSpec, search_files};
use crate::store::{MAX_PARSE_BYTES, MIN_TABLE_SIMILARITY, comparable, copy_similarity};

/// A lookup parses at most this many files that hold the name.
const MAX_CANDIDATES: usize = 4000;

/// Names that only resemble the query are listed up to this many.
const MAX_LOOSE: usize = 20;

#[derive(Debug)]
pub enum QueryError {
    Walk(WalkError),
    Search(SearchError),
    Io(String),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::Walk(e) => write!(f, "{e}"),
            QueryError::Search(e) => write!(f, "{e}"),
            QueryError::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for QueryError {}

impl From<WalkError> for QueryError {
    fn from(e: WalkError) -> Self {
        QueryError::Walk(e)
    }
}

impl From<SearchError> for QueryError {
    fn from(e: SearchError) -> Self {
        QueryError::Search(e)
    }
}

/// The files of `scope`, and whether the walk named them (false for one file the caller named).
fn scope_files(index: &Index, scope: &WalkSpec) -> Result<(Arc<FileList>, bool), QueryError> {
    if scope.root.is_file() {
        return Ok((Arc::new(FileList::one(scope.root.clone())), false));
    }
    let (list, _) = index.catalog.list(scope)?;
    Ok((list, true))
}

/// `scope` with the size limit an outline has.
fn parse_scope(scope: &WalkSpec) -> WalkSpec {
    let mut scope = scope.clone();
    scope.max_file_bytes.get_or_insert(MAX_PARSE_BYTES);
    scope
}

/// True for a path that holds tests. Such a result ranks after the others.
#[must_use]
pub fn is_test_path(path: &Path) -> bool {
    let in_test_dir = path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("test" | "tests" | "__tests__" | "spec" | "testdata" | "fixtures" | "e2e")
        )
    });
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    in_test_dir
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

// ── find ────────────────────────────────────────────────────────────────────

/// How well a symbol's name fits a query. A lower tier fits better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// The whole qualified name.
    Exact,
    /// The last parts of the qualified name: the bare name, or `Type::name`.
    Suffix,
    /// As above, but for letter case.
    CaseFold,
    /// The name starts with the query.
    Prefix,
    /// The name holds the query.
    Contains,
}

impl Tier {
    /// True for a fit that names the symbol, not one that only resembles it.
    #[must_use]
    pub fn is_exact(self) -> bool {
        self <= Tier::CaseFold
    }
}

#[derive(Debug, Clone)]
pub struct FindRequest {
    pub name: String,
    pub scope: WalkSpec,
    /// Empty for every kind.
    pub kinds: Vec<SymbolKind>,
}

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub lang: Lang,
    pub symbol: Symbol,
    pub tier: Tier,
}

#[derive(Debug)]
pub struct FindOutput {
    pub name: String,
    /// Best fit first.
    pub found: Vec<Found>,
    /// Files that hold the name and were parsed.
    pub candidates: usize,
    /// More files held the name than were parsed.
    pub capped: bool,
    pub elapsed: Duration,
}

/// The parts of a qualified name, whatever separator the language writes.
fn name_parts(name: &str) -> Vec<&str> {
    name.split("::")
        .flat_map(|part| part.split(['.', '#']))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

/// The word to look for in file text: the last part of the name, without decoration.
fn search_word(name: &str) -> String {
    let last = name_parts(name).last().copied().unwrap_or(name);
    if let Some(rest) = last.strip_prefix("operator") {
        if !rest.chars().next().is_some_and(char::is_alphanumeric) {
            return "operator".to_owned();
        }
    }
    last.trim_start_matches(['~', '#', '@', '$'])
        .trim_end_matches(['?', '!', '(', ')'])
        .to_owned()
}

fn is_wordy(word: &str) -> bool {
    word.len() >= 2 && word.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn tier_of(query: &[&str], symbol: &Symbol) -> Option<Tier> {
    let parts = name_parts(&symbol.qualified);
    if parts.is_empty() || query.is_empty() {
        return None;
    }
    if parts == query {
        return Some(Tier::Exact);
    }
    let tail = parts.get(parts.len().saturating_sub(query.len())..)?;
    if parts.len() >= query.len() && tail == query {
        return Some(Tier::Suffix);
    }
    if parts.len() >= query.len()
        && tail
            .iter()
            .zip(query)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return Some(Tier::CaseFold);
    }
    let [single] = query else {
        return None;
    };
    let name = symbol.name.to_lowercase();
    let single = single.to_lowercase();
    if name.starts_with(&single) {
        Some(Tier::Prefix)
    } else if name.contains(&single) {
        Some(Tier::Contains)
    } else {
        None
    }
}

/// A smaller number sorts first within one tier.
fn rank(found: &Found) -> (bool, u8, bool) {
    let kind = match found.symbol.kind {
        SymbolKind::Field | SymbolKind::Variant => 3,
        SymbolKind::Impl => 2,
        SymbolKind::Heading => 4,
        _ => 0,
    };
    (is_test_path(&found.path), kind, !found.symbol.has_body)
}

/// Find the declarations named `name`. The text of the files narrows the search, so no index has to be current.
pub fn find(index: &Index, request: &FindRequest) -> Result<FindOutput, QueryError> {
    let started = Instant::now();
    let name = request.name.trim();
    let query = name_parts(name);
    let word = search_word(name);
    let scope = parse_scope(&request.scope);
    let (list, walked) = scope_files(index, &scope)?;
    let files = &list.files;

    let mut capped = false;
    let candidates: Vec<PathBuf> = if !walked || !is_wordy(&word) {
        files.iter().take(MAX_CANDIDATES).cloned().collect()
    } else {
        // Any file with the word in it, in any letter case, can hold a symbol of any tier.
        let mut spec = SearchSpec::new(word.clone());
        spec.fixed = true;
        spec.case_insensitive = true;
        spec.mode = SearchMode::Files;
        spec.max_file_bytes = Some(MAX_PARSE_BYTES);
        let mut hits = search_files(files, walked, &spec)?;
        if hits.files.len() > MAX_CANDIDATES {
            // Too many files: keep those that hold the word whole, in its own case.
            spec.case_insensitive = false;
            spec.word = true;
            hits = search_files(files, walked, &spec)?;
        }
        capped = hits.files.len() > MAX_CANDIDATES;
        hits.files
            .into_iter()
            .take(MAX_CANDIDATES)
            .map(|f| f.path)
            .collect()
    };
    capped |= files.len() > candidates.len() && (!walked || !is_wordy(&word));

    let outlines = index.store.outlines(&candidates);
    let mut found: Vec<Found> = outlines
        .par_iter()
        .flat_map_iter(|(path, outline)| {
            let query = &query;
            outline.symbols.iter().filter_map(move |symbol| {
                let tier = tier_of(query, symbol)?;
                if !request.kinds.is_empty() && !request.kinds.contains(&symbol.kind) {
                    return None;
                }
                Some(Found {
                    path: path.clone(),
                    lang: outline.lang,
                    symbol: symbol.clone(),
                    tier,
                })
            })
        })
        .collect();
    found.sort_by(|a, b| {
        (a.tier, rank(a), &a.path, a.symbol.start_line).cmp(&(
            b.tier,
            rank(b),
            &b.path,
            b.symbol.start_line,
        ))
    });
    // Names that only resemble the query matter when nothing fits, and a few of them are enough.
    let exact = found.iter().filter(|f| f.tier.is_exact()).count();
    found.truncate(exact + MAX_LOOSE);
    Ok(FindOutput {
        name: name.to_owned(),
        found,
        candidates: candidates.len(),
        capped,
        elapsed: started.elapsed(),
    })
}

// ── refs ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RefsRequest {
    pub name: String,
    pub scope: WalkSpec,
    /// Stop after this many lines.
    pub max_lines: usize,
}

#[derive(Debug, Clone)]
pub struct RefLine {
    pub line_no: u32,
    pub text: String,
    pub role: Role,
    /// The line declares the symbol.
    pub is_definition: bool,
}

/// The uses inside one declaration of one file.
#[derive(Debug, Clone)]
pub struct RefGroup {
    /// The declaration that holds the lines. `None` for lines outside every declaration.
    pub symbol: Option<Symbol>,
    pub lines: Vec<RefLine>,
}

#[derive(Debug, Clone)]
pub struct RefFile {
    pub path: PathBuf,
    pub groups: Vec<RefGroup>,
}

#[derive(Debug)]
pub struct RefsOutput {
    pub word: String,
    pub files: Vec<RefFile>,
    /// Lines in code, declarations included.
    pub uses: usize,
    pub definitions: usize,
    /// Lines where the word sits in a comment or a string. They are counted and not listed.
    pub non_code: usize,
    pub outcome: Outcome,
    pub elapsed: Duration,
}

/// Every line that names `name` as a whole word, grouped by the declaration that holds it.
pub fn refs(index: &Index, request: &RefsRequest) -> Result<RefsOutput, QueryError> {
    let started = Instant::now();
    let word = search_word(&request.name);
    let scope = parse_scope(&request.scope);
    let (list, walked) = scope_files(index, &scope)?;
    let mut spec = SearchSpec::new(word.clone());
    spec.fixed = true;
    spec.word = is_wordy(&word);
    spec.max_file_bytes = Some(MAX_PARSE_BYTES);
    spec.max_results = request.max_lines;
    spec.max_line_bytes = 400;
    let hits = search_files(&list.files, walked, &spec)?;
    let outcome = hits.outcome;

    let per_file: Vec<(RefFile, usize, usize, usize)> = hits
        .files
        .par_iter()
        .filter_map(|file| {
            let (outline, text) = index.store.outline_with_text(&file.path).ok()?;
            // Where the word starts on each matching line, to ask the parser what sits there.
            let points: Vec<(u32, u32)> = file
                .lines
                .iter()
                .map(|line| {
                    let col = memchr::memmem::find(&line.text, word.as_bytes()).unwrap_or(0);
                    (
                        u32::try_from(line.line_no).unwrap_or(u32::MAX),
                        u32::try_from(col).unwrap_or(0),
                    )
                })
                .collect();
            let line_roles = roles(outline.lang, &text, &points);
            let mut groups: Vec<(Option<usize>, RefGroup)> = Vec::new();
            let (mut uses, mut definitions, mut non_code) = (0usize, 0usize, 0usize);
            for (line, role) in file.lines.iter().zip(line_roles) {
                let line_no = u32::try_from(line.line_no).unwrap_or(u32::MAX);
                if role != Role::Code {
                    non_code += 1;
                    continue;
                }
                let is_definition = outline
                    .symbols
                    .iter()
                    .any(|s| s.name_line == line_no && s.name == word);
                uses += 1;
                definitions += usize::from(is_definition);
                let holder = outline.enclosing_index(line_no);
                let entry = RefLine {
                    line_no,
                    text: String::from_utf8_lossy(&line.text).trim().to_owned(),
                    role,
                    is_definition,
                };
                match groups.iter_mut().find(|(index, _)| *index == holder) {
                    Some((_, group)) => group.lines.push(entry),
                    None => groups.push((
                        holder,
                        RefGroup {
                            symbol: holder.and_then(|i| outline.symbols.get(i).cloned()),
                            lines: vec![entry],
                        },
                    )),
                }
            }
            if groups.is_empty() && non_code == 0 {
                return None;
            }
            Some((
                RefFile {
                    path: file.path.clone(),
                    groups: groups.into_iter().map(|(_, g)| g).collect(),
                },
                uses,
                definitions,
                non_code,
            ))
        })
        .collect();

    let mut output = RefsOutput {
        word,
        files: Vec::new(),
        uses: 0,
        definitions: 0,
        non_code: 0,
        outcome,
        elapsed: Duration::ZERO,
    };
    for (file, uses, definitions, non_code) in per_file {
        output.uses += uses;
        output.definitions += definitions;
        output.non_code += non_code;
        if !file.groups.is_empty() {
            output.files.push(file);
        }
    }
    // Declarations first, then code, then tests.
    output.files.sort_by_key(|f| {
        let declares = f
            .groups
            .iter()
            .any(|g| g.lines.iter().any(|l| l.is_definition));
        (!declares, is_test_path(&f.path), f.path.clone())
    });
    output.elapsed = started.elapsed();
    Ok(output)
}

// ── search ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct SearchResult {
    pub output: SearchOutput,
    /// The outline of each file with a hit, in the order of `output.files`. `None` when the file could not be parsed.
    pub outlines: Vec<Option<Arc<Outline>>>,
    /// The list of files came from memory.
    pub list_cached: bool,
    pub files_in_scope: usize,
}

/// Search the files of `scope`, and attach the outline of each file that matched.
pub fn search(
    index: &Index,
    scope: &WalkSpec,
    spec: &SearchSpec,
    with_outlines: bool,
) -> Result<SearchResult, QueryError> {
    let (list, walked, list_cached) = if scope.root.is_file() {
        (Arc::new(FileList::one(scope.root.clone())), false, false)
    } else {
        let (list, cached) = index.catalog.list(scope)?;
        (list, true, cached)
    };
    let output = search_files(&list.files, walked, spec)?;
    let outlines = if with_outlines {
        output
            .files
            .par_iter()
            .map(|file| index.store.outline(&file.path).ok())
            .collect()
    } else {
        Vec::new()
    };
    Ok(SearchResult {
        output,
        outlines,
        list_cached,
        files_in_scope: list.files.len(),
    })
}

// ── files ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct FilesRequest {
    /// Otherwise a part of the path, in any letter case.
    pub pattern: String,
    pub scope: WalkSpec,
    pub limit: usize,
}

#[derive(Debug)]
pub struct FilesOutput {
    /// Best fit first for a name, path order for a glob.
    pub paths: Vec<PathBuf>,
    /// How many files fit, before the limit.
    pub total: usize,
    pub scanned: usize,
    pub elapsed: Duration,
}

/// The files whose path fits `pattern`.
pub fn files(index: &Index, request: &FilesRequest) -> Result<FilesOutput, QueryError> {
    let started = Instant::now();
    let (held, _) = scope_files(index, &request.scope)?;
    let list = &held.files;
    let pattern = request.pattern.trim();
    let base = &request.scope.root;
    let relative = |path: &Path| -> String {
        path.strip_prefix(base)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut scored: Vec<(u8, usize, &PathBuf)> = if pattern.is_empty() {
        list.iter().map(|p| (0, 0, p)).collect()
    } else if pattern.contains(['*', '?', '[', '{']) {
        // A glob with no `/` fits the file name at any depth, as it does in ripgrep.
        let glob = if pattern.contains('/') {
            pattern.trim_start_matches("./").to_owned()
        } else {
            format!("**/{pattern}")
        };
        let matcher = globset::GlobBuilder::new(&glob)
            .literal_separator(true)
            .build()
            .map_err(|e| QueryError::Walk(WalkError::Invalid(e.to_string())))?
            .compile_matcher();
        list.par_iter()
            .filter(|path| matcher.is_match(relative(path)))
            .map(|p| (0, 0, p))
            .collect()
    } else {
        let needle = pattern.to_lowercase();
        list.par_iter()
            .filter_map(|path| {
                let rel = relative(path).to_lowercase();
                let name = rel.rsplit('/').next().unwrap_or(&rel);
                let stem = name.split('.').next().unwrap_or(name);
                let score = if name == needle || stem == needle {
                    0
                } else if name.starts_with(&needle) {
                    1
                } else if name.contains(&needle) {
                    2
                } else if rel.contains(&needle) {
                    3
                } else {
                    return None;
                };
                Some((score, rel.len(), path))
            })
            .collect()
    };
    scored.sort();
    let total = scored.len();
    Ok(FilesOutput {
        paths: scored
            .into_iter()
            .take(request.limit)
            .map(|(_, _, p)| p.clone())
            .collect(),
        total,
        scanned: list.len(),
        elapsed: started.elapsed(),
    })
}

// ── duplicates ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct DupsRequest {
    pub scope: WalkSpec,
    /// Bodies at or above this estimated overlap, in percent, are near copies.
    pub min_similarity: u32,
    /// A body with fewer tokens is ignored.
    pub min_tokens: u32,
}

#[derive(Debug, Clone)]
pub struct DupMember {
    pub path: PathBuf,
    pub symbol: Symbol,
}

#[derive(Debug, Clone)]
pub struct DupGroup {
    pub similarity: u32,
    pub tokens: u32,
    pub members: Vec<DupMember>,
    /// Copies that are not in `members`.
    pub more: usize,
}

#[derive(Debug)]
pub struct DupsOutput {
    /// The group that repeats the most code comes first.
    pub groups: Vec<DupGroup>,
    /// How many groups there are. `groups` can hold fewer.
    pub total: usize,
    pub functions: usize,
    pub files: usize,
    /// Other checkouts below the scope that a comparison this large leaves out.
    pub left_out: Vec<PathBuf>,
    pub elapsed: Duration,
}

/// A comparison in memory takes at most this many functions. A larger scope is compared through the body table.
const MAX_DUP_FUNCTIONS: usize = 100_000;

/// Groups read back from the body table, and the functions named in each.
const MAX_TABLE_GROUPS: usize = 500;
const MAX_TABLE_MEMBERS: usize = 50;

/// Functions whose bodies repeat, in the files of `scope`. Every function is compared, whatever the size of the scope.
pub fn dups(index: &Index, request: &DupsRequest) -> Result<DupsOutput, QueryError> {
    dups_with_limit(index, request, MAX_DUP_FUNCTIONS)
}

fn dups_with_limit(
    index: &Index,
    request: &DupsRequest,
    max_functions: usize,
) -> Result<DupsOutput, QueryError> {
    let scope = parse_scope(&request.scope);
    let in_memory = match scope_files(index, &scope) {
        Ok((list, _)) => dups_in_memory(index, request, &list, max_functions),
        Err(QueryError::Walk(WalkError::TooManyFiles { .. })) => None,
        Err(error) => return Err(error),
    };
    match in_memory {
        Some(output) => Ok(output),
        None => dups_in_table(index, request, &scope),
    }
}

/// The groups of a scope of any size, from the body table.
fn dups_in_table(
    index: &Index,
    request: &DupsRequest,
    scope: &WalkSpec,
) -> Result<DupsOutput, QueryError> {
    let started = Instant::now();
    let io = |error: std::io::Error| QueryError::Io(error.to_string());
    if !scope.root.starts_with(index.root()) {
        return Err(QueryError::Io(format!(
            "{} is too large to compare from another workspace. Name a smaller folder",
            scope.root.display()
        )));
    }
    if request.min_similarity < MIN_TABLE_SIMILARITY {
        return Err(QueryError::Io(format!(
            "a scope this large needs a similarity of {MIN_TABLE_SIMILARITY} or more"
        )));
    }
    let excludes: Vec<String> = scope
        .globs
        .iter()
        .filter(|glob| glob.starts_with('!'))
        .cloned()
        .collect();
    let mut left_out = index.warm(&excludes, &scope.glob_base)?.other_checkouts;
    left_out.retain(|dir| dir.starts_with(&scope.root));
    left_out.sort();
    let filter = SpecFilter::new(scope)?;
    let found = index
        .store
        .table_groups(
            request.min_similarity,
            request.min_tokens,
            MAX_TABLE_GROUPS,
            MAX_TABLE_MEMBERS,
            &|path| filter.has(path).then(|| is_test_path(path)),
        )
        .map_err(io)?;
    let groups = found
        .groups
        .par_iter()
        .filter_map(|group| {
            let mut members: Vec<DupMember> = group
                .places
                .iter()
                .filter_map(|(path, line)| {
                    let outline = index.store.outline(path).ok()?;
                    let symbol = outline
                        .symbols
                        .iter()
                        .find(|s| s.start_line == *line && s.print.is_some())?;
                    Some(DupMember {
                        path: path.clone(),
                        symbol: symbol.clone(),
                    })
                })
                .collect();
            sort_members(&mut members);
            let similarity = weakest_link(&members);
            // A file can change between the table and this read.
            (members.len() > 1).then(|| DupGroup {
                similarity: similarity.max(request.min_similarity),
                tokens: group.tokens,
                more: group.size.saturating_sub(members.len()),
                members,
            })
        })
        .collect();
    Ok(DupsOutput {
        groups,
        total: found.total,
        functions: found.functions,
        files: found.files,
        left_out,
        elapsed: started.elapsed(),
    })
}

/// How well the member that fits worst repeats its best partner, in percent.
fn weakest_link(members: &[DupMember]) -> u32 {
    let prints = || members.iter().filter_map(|m| m.symbol.print.as_ref());
    prints()
        .enumerate()
        .map(|(at, print)| {
            prints()
                .enumerate()
                .filter(|(other, _)| *other != at)
                .map(|(_, other)| {
                    if other.hash == print.hash {
                        100
                    } else {
                        print.similarity(other)
                    }
                })
                .max()
                .unwrap_or(0)
        })
        .min()
        .unwrap_or(0)
}

fn sort_members(members: &mut [DupMember]) {
    members.sort_by(|a, b| {
        (is_test_path(&a.path), &a.path, a.symbol.start_line).cmp(&(
            is_test_path(&b.path),
            &b.path,
            b.symbol.start_line,
        ))
    });
}

/// Compare the functions of `list` in memory. `None` when there are more than `max_functions`.
fn dups_in_memory(
    index: &Index,
    request: &DupsRequest,
    list: &FileList,
    max_functions: usize,
) -> Option<DupsOutput> {
    let started = Instant::now();
    index.load_saved();
    let functions = AtomicUsize::new(0);
    let is_too_many = AtomicBool::new(false);
    // Each outline goes as soon as its functions are taken, so the scope can be larger than the store.
    let members: Vec<DupMember> = list
        .files
        .par_iter()
        .flat_map_iter(|path| {
            let outline = if is_too_many.load(Ordering::Relaxed) {
                None
            } else {
                index.store.outline(path).ok()
            };
            let found: Vec<DupMember> = outline
                .iter()
                .flat_map(|outline| &outline.symbols)
                .filter(|s| {
                    s.print
                        .as_ref()
                        .is_some_and(|p| p.tokens >= request.min_tokens)
                })
                .map(|s| DupMember {
                    path: path.clone(),
                    symbol: s.clone(),
                })
                .collect();
            let before = functions.fetch_add(found.len(), Ordering::Relaxed);
            if before + found.len() > max_functions {
                is_too_many.store(true, Ordering::Relaxed);
            }
            found
        })
        .collect();
    if is_too_many.into_inner() {
        return None;
    }
    let groups = group_duplicates(&members, request.min_similarity);
    Some(DupsOutput {
        total: groups.len(),
        groups,
        functions: members.len(),
        files: list.files.len(),
        left_out: Vec::new(),
        elapsed: started.elapsed(),
    })
}

/// Copies named beside one function of an edited file.
const MAX_COPIES: usize = 4;

/// The functions elsewhere in the index that repeat a function of `path`.
/// It looks them up in the body table, which holds every function. Only a file it is about to name is read from disk.
/// `visible` says which of those files the caller may hear about.
pub fn dups_of_file(
    index: &Index,
    path: &Path,
    min_similarity: u32,
    min_tokens: u32,
    visible: &dyn Fn(&Path) -> bool,
) -> Vec<DupGroup> {
    let Ok(own) = index.store.outline(path) else {
        return Vec::new();
    };
    let mine: Vec<(&Symbol, &crate::outline::BodyPrint)> = own
        .symbols
        .iter()
        .filter_map(|s| Some((s, s.print.as_ref().filter(|p| p.tokens >= min_tokens)?)))
        .collect();
    if mine.is_empty() {
        return Vec::new();
    }
    let prints: Vec<&crate::outline::BodyPrint> = mine.iter().map(|(_, print)| *print).collect();
    let copies = index.store.copies_of(&prints, min_similarity);
    let real_path = dunce::canonicalize(path).ok();
    // The outline each file has now. `None` for a file the caller must not hear about.
    let mut current: HashMap<Arc<PathBuf>, Option<Arc<Outline>>> = HashMap::new();
    let mut groups = Vec::new();
    for ((symbol, print), found) in mine.into_iter().zip(copies) {
        let mut found: Vec<_> = found
            .into_iter()
            .map(|copy| (is_test_path(&copy.path), copy))
            .collect();
        found.sort_by(|(a_test, a), (b_test, b)| {
            (std::cmp::Reverse(a.similarity), a_test, &a.path, a.line).cmp(&(
                std::cmp::Reverse(b.similarity),
                b_test,
                &b.path,
                b.line,
            ))
        });
        let mut similarity = 0;
        let mut members = vec![DupMember {
            path: path.to_path_buf(),
            symbol: symbol.clone(),
        }];
        for (_, copy) in found {
            if members.len() > MAX_COPIES {
                break;
            }
            let now = current.entry(Arc::clone(&copy.path)).or_insert_with(|| {
                visible(&copy.path)
                    .then(|| index.store.outline(&copy.path).ok())
                    .flatten()
            });
            let Some(now) = now else {
                continue;
            };
            let same_file = copy.path.as_path() == path
                || real_path.is_some()
                    && dunce::canonicalize(copy.path.as_path()).ok() == real_path;
            let fits = |other: &Symbol| {
                if same_file && other.start_line == symbol.start_line {
                    return None;
                }
                copy_similarity(print, other, min_similarity)
            };
            if same_file && copy.line == symbol.start_line {
                continue;
            }
            // The file can differ from the text that matched: then any copy in its new text counts.
            let at_line = now
                .symbols
                .iter()
                .filter(|other| other.start_line == copy.line)
                .find_map(|other| Some((fits(other)?, other)));
            let matched = at_line.or_else(|| {
                now.symbols
                    .iter()
                    .filter(|other| {
                        !members.iter().any(|m| {
                            m.path == *copy.path && m.symbol.start_line == other.start_line
                        })
                    })
                    .find_map(|other| Some((fits(other)?, other)))
            });
            if let Some((percent, other)) = matched {
                similarity = similarity.max(percent);
                members.push(DupMember {
                    path: copy.path.as_path().to_path_buf(),
                    symbol: other.clone(),
                });
            }
        }
        if members.len() > 1 {
            groups.push(DupGroup {
                similarity,
                tokens: print.tokens,
                members,
                more: 0,
            });
        }
    }
    groups
}

fn group_duplicates(members: &[DupMember], min_similarity: u32) -> Vec<DupGroup> {
    let prints: Vec<&crate::outline::BodyPrint> = members
        .iter()
        .filter_map(|m| m.symbol.print.as_ref())
        .collect();
    if prints.len() != members.len() {
        return Vec::new();
    }
    let mut parent: Vec<usize> = (0..members.len()).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while let Some(&up) = parent.get(i) {
            if up == i {
                break;
            }
            i = up;
        }
        i
    }
    let join = |parent: &mut Vec<usize>, a: usize, b: usize| {
        let (ra, rb) = (root(parent, a), root(parent, b));
        if ra != rb
            && let Some(slot) = parent.get_mut(ra.max(rb))
        {
            *slot = ra.min(rb);
        }
    };
    // Bodies with the same shape.
    let mut by_hash: HashMap<u64, usize> = HashMap::new();
    for (i, print) in prints.iter().enumerate() {
        match by_hash.get(&print.hash) {
            Some(&first) => join(&mut parent, first, i),
            None => {
                by_hash.insert(print.hash, i);
            }
        }
    }
    // Bodies that share enough of their smallest window hashes.
    let mut by_window: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, print) in prints.iter().enumerate() {
        for window in &print.sketch {
            by_window.entry(*window).or_default().push(i);
        }
    }
    let mut pair_similarity: HashMap<(usize, usize), u32> = HashMap::new();
    for holders in by_window.values() {
        // A window in many bodies is boilerplate and pairs nothing.
        if holders.len() < 2 || holders.len() > 48 {
            continue;
        }
        for (position, &a) in holders.iter().enumerate() {
            for &b in holders.iter().skip(position + 1) {
                let key = (a.min(b), a.max(b));
                if pair_similarity.contains_key(&key) {
                    continue;
                }
                let (Some(pa), Some(pb)) = (prints.get(a), prints.get(b)) else {
                    continue;
                };
                let similarity = if pa.hash == pb.hash {
                    100
                } else if comparable(pa.tokens, pb.tokens) {
                    pa.similarity(pb)
                } else {
                    0
                };
                // Only a pair of copies is kept. The other pairs are many times more.
                if similarity >= min_similarity {
                    pair_similarity.insert(key, similarity);
                    join(&mut parent, a, b);
                }
            }
        }
    }
    let mut sets: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..members.len() {
        sets.entry(root(&mut parent, i)).or_default().push(i);
    }
    let mut groups: Vec<DupGroup> = sets
        .into_values()
        .filter(|set| set.len() > 1)
        .map(|set| {
            let identical = set
                .iter()
                .filter_map(|i| prints.get(*i))
                .map(|p| p.hash)
                .collect::<std::collections::HashSet<_>>()
                .len()
                == 1;
            let similarity = if identical {
                100
            } else {
                set.iter()
                    .flat_map(|a| set.iter().map(move |b| (*a.min(b), *a.max(b))))
                    .filter_map(|key| pair_similarity.get(&key).copied())
                    .filter(|s| *s >= min_similarity)
                    .min()
                    .unwrap_or(min_similarity)
            };
            let tokens = set
                .iter()
                .filter_map(|i| prints.get(*i))
                .map(|p| p.tokens)
                .max()
                .unwrap_or(0);
            let mut group_members: Vec<DupMember> = set
                .iter()
                .filter_map(|i| members.get(*i).cloned())
                .collect();
            sort_members(&mut group_members);
            DupGroup {
                similarity,
                tokens,
                more: 0,
                members: group_members,
            }
        })
        .collect();
    groups.sort_by_key(|g| {
        let all_tests = g.members.iter().all(|m| is_test_path(&m.path));
        let repeated = u64::from(g.tokens) * u64::try_from(g.members.len() - 1).unwrap_or(1);
        (
            all_tests,
            std::cmp::Reverse(repeated),
            g.members.first().map(|m| m.path.clone()),
        )
    });
    groups
}

#[cfg(test)]
mod tests;
