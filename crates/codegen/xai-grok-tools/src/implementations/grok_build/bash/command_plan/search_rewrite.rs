//! Shell searches that the code index answers.

use super::{Op, Segment, Stage, Word, command_word, is_assignment, parse};

/// A shell search, as the arguments of a `code_nav` call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeSearch {
    /// `"search"` or `"files"`.
    pub action: &'static str,
    pub query: String,
    pub scope: Option<String>,
    pub glob: Option<String>,
    pub ignore_case: bool,
    pub context: Option<u64>,
    /// `"files"` or `"count"`. `None` for matching lines.
    pub output: Option<&'static str>,
    pub limit: Option<u64>,
}

/// The index search that answers `command`, when it is one search this module can read whole.
pub fn native_search(command: &str) -> Option<NativeSearch> {
    let segments = parse(command)?;
    let (search, lead) = segments.split_last()?;
    let base = lead_dir(lead)?;
    let (first, rest) = search.stages.split_first()?;
    // A head stage only limits the count. Any other stage reads the lines themselves.
    let limit = match rest {
        [] => None,
        [head] if first.pipe_after == Some(Op::Pipe) => Some(head_limit(head)?),
        _ => return None,
    };
    if is_assignment(first.words.first()?.text.as_str()) {
        return None;
    }
    let mut words = literals(&first.words)?;
    // The common `2>/dev/null` hides errors the index does not print.
    words.retain(|w| w != "2>/dev/null" && w != "2>&1");
    let (program, args) = words.split_first()?;
    let mut found = match command_word(&first.words)? {
        "rg" => ripgrep(args)?,
        "grep" | "egrep" | "fgrep" => grep(program, args)?,
        "find" => find(args)?,
        "fd" | "fdfind" => fd(args)?,
        _ => return None,
    };
    if let Some(base) = base {
        found.scope = Some(join_dir(Some(&base), found.scope.as_deref().unwrap_or(".")));
    }
    if found.scope.as_deref() == Some(".") {
        found.scope = None;
    }
    found.limit = limit;
    Some(found)
}

/// The directory that the commands in front of the last one change to.
/// Only `cd DIR` and a label may stand there. Any other state belongs to the shell.
/// The outer `None` refuses the command.
fn lead_dir(lead: &[Segment]) -> Option<Option<String>> {
    let mut base: Option<String> = None;
    for segment in lead {
        // The result of the call names the whole command, so the label text is not lost.
        if segment.is_label() {
            continue;
        }
        let [stage] = segment.stages.as_slice() else {
            return None;
        };
        let words = literals(&stage.words)?;
        let [cd, dir] = words.as_slice() else {
            return None;
        };
        if cd != "cd" {
            return None;
        }
        base = Some(join_dir(base.as_deref(), dir));
    }
    Some(base)
}

/// A shell command that only prints lines of one file, as the arguments of a read call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeRead {
    pub path: String,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
}

pub fn native_read(command: &str) -> Option<NativeRead> {
    let segments = parse(command)?;
    let (read, lead) = segments.split_last()?;
    let base = lead_dir(lead)?;
    let [stage] = read.stages.as_slice() else {
        return None;
    };
    if is_assignment(stage.words.first()?.text.as_str()) {
        return None;
    }
    let mut words = literals(&stage.words)?;
    words.retain(|w| w != "2>/dev/null");
    let (program, args) = words.split_first()?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut found = match (program.as_str(), args.as_slice()) {
        // `cat -n` numbers the lines, and so does the read tool.
        ("cat", [file] | ["-n", file]) => NativeRead {
            path: (*file).to_owned(),
            ..Default::default()
        },
        ("sed", ["-n", script, file]) => {
            let (offset, limit) = sed_print_range(script)?;
            NativeRead {
                path: (*file).to_owned(),
                offset: Some(offset),
                limit,
            }
        }
        ("head", [file]) => NativeRead {
            path: (*file).to_owned(),
            offset: None,
            limit: Some(10),
        },
        ("head", ["-n", count, file]) => NativeRead {
            path: (*file).to_owned(),
            offset: None,
            limit: Some(digits(count)?),
        },
        ("head", [flag, file]) => NativeRead {
            path: (*file).to_owned(),
            offset: None,
            limit: Some(digits(
                flag.strip_prefix("-n").or_else(|| flag.strip_prefix('-'))?,
            )?),
        },
        _ => return None,
    };
    // A file name that starts with `-` is a flag this module did not read.
    if found.path.starts_with('-') || found.path.is_empty() || found.limit == Some(0) {
        return None;
    }
    if let Some(base) = base {
        found.path = join_dir(Some(&base), &found.path);
    }
    Some(found)
}

/// The first line and the line count of a sed script that only prints a range.
fn sed_print_range(script: &str) -> Option<(u64, Option<u64>)> {
    let range = script.strip_suffix('p')?;
    let (first, last) = match range.split_once(',') {
        Some((first, last)) => (first, Some(last)),
        None => (range, None),
    };
    let first = digits(first).filter(|&n| n > 0)?;
    let limit = match last {
        None => Some(1),
        Some("$") => None,
        Some(last) => {
            let last = digits(last)?;
            Some(last.checked_sub(first)?.checked_add(1)?)
        }
    };
    Some((first, limit))
}

/// A number of plain digits. `str::parse` also takes a sign, and `+5` means another thing to `sed`.
fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn join_dir(base: Option<&str>, dir: &str) -> String {
    match base {
        Some(base) if !dir.starts_with('/') && dir != "." => {
            format!(
                "{}/{}",
                base.trim_end_matches('/'),
                dir.trim_start_matches("./")
            )
        }
        Some(base) if dir == "." => base.to_owned(),
        _ => dir.to_owned(),
    }
}

/// Every word as the text the shell would pass. `None` when a word needs the shell to expand it.
fn literals(words: &[Word]) -> Option<Vec<String>> {
    words.iter().map(|w| literal(&w.text)).collect()
}

fn literal(raw: &str) -> Option<String> {
    // These redirects are plain text to this module. Every other redirect is refused below.
    if raw == "2>/dev/null" || raw == "2>&1" {
        return Some(raw.to_owned());
    }
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => out.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        c @ ('"' | '\\' | '$' | '`') => out.push(c),
                        '\n' => {}
                        c => {
                            out.push('\\');
                            out.push(c);
                        }
                    },
                    '$' | '`' => return None,
                    c => out.push(c),
                }
            },
            '\\' => out.push(chars.next()?),
            // An expansion, a glob, a brace list, a home directory or a redirect.
            '$' | '`' | '*' | '?' | '[' | '{' | '~' | '<' | '>' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

fn head_limit(stage: &Stage) -> Option<u64> {
    let words = literals(&stage.words)?;
    match words
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["head"] => Some(10),
        ["head", "-n", count] => count.parse().ok(),
        ["head", flag] => flag
            .strip_prefix("-n")
            .or_else(|| flag.strip_prefix('-'))?
            .parse()
            .ok(),
        _ => None,
    }
}

/// What the flags of a content search said.
#[derive(Default)]
struct Flags {
    patterns: Vec<String>,
    globs: Vec<String>,
    ignore_case: bool,
    smart_case: bool,
    word: bool,
    fixed: bool,
    files: bool,
    count: bool,
    context: Option<u64>,
    recursive: bool,
    /// `grep -E` or `-P`: the pattern is not a basic regular expression.
    extended: bool,
    list_files: bool,
    positional: Vec<String>,
}

impl Flags {
    fn context(&mut self, value: &str) -> Option<()> {
        let lines: u64 = value.parse().ok()?;
        self.context = Some(self.context.map_or(lines, |c| c.max(lines)));
        Some(())
    }

    /// The query, the scope and the options of the search these flags describe.
    fn finish(mut self, pattern_is_positional: bool) -> Option<NativeSearch> {
        if self.patterns.is_empty() && pattern_is_positional && !self.positional.is_empty() {
            self.patterns.push(self.positional.remove(0));
        }
        let scope = match self.positional.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            // Several roots are several searches.
            _ => return None,
        };
        let glob = match self.globs.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            _ => return None,
        };
        let query = match self.patterns.as_slice() {
            [] => return None,
            [one] => shape(one, self.fixed, self.word),
            many => many
                .iter()
                .map(|p| format!("(?:{})", shape(p, self.fixed, false)))
                .collect::<Vec<_>>()
                .join("|"),
        };
        let has_upper = self
            .patterns
            .iter()
            .any(|p| p.chars().any(char::is_uppercase));
        Some(NativeSearch {
            action: "search",
            query,
            scope,
            glob,
            ignore_case: self.ignore_case || (self.smart_case && !has_upper),
            context: self.context.filter(|c| *c > 0),
            output: if self.files {
                Some("files")
            } else if self.count {
                Some("count")
            } else {
                None
            },
            limit: None,
        })
    }
}

fn shape(pattern: &str, fixed: bool, word: bool) -> String {
    let pattern = if fixed {
        regex::escape(pattern)
    } else {
        pattern.to_owned()
    };
    if word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    }
}

/// The value of an option: the text after `=`, or the next argument.
fn value<'a>(inline: Option<&'a str>, rest: &mut std::slice::Iter<'a, String>) -> Option<&'a str> {
    inline.or_else(|| rest.next().map(String::as_str))
}

/// The glob that stands for an `rg --type` name.
fn type_glob(name: &str) -> Option<&'static str> {
    Some(match name {
        "rust" | "rs" => "*.rs",
        "py" | "python" => "*.{py,pyi}",
        "js" => "*.{js,mjs,cjs,jsx}",
        "ts" | "typescript" => "*.{ts,tsx,mts,cts}",
        "go" => "*.go",
        "c" => "*.{c,h}",
        "cpp" => "*.{cc,cpp,cxx,h,hh,hpp,hxx}",
        "java" => "*.java",
        "md" | "markdown" => "*.{md,markdown,mdx}",
        "json" => "*.json",
        "toml" => "*.toml",
        "yaml" => "*.{yml,yaml}",
        "sh" => "*.{sh,bash,zsh}",
        "ruby" | "rb" => "*.rb",
        "cs" | "csharp" => "*.cs",
        "kotlin" => "*.{kt,kts}",
        "swift" => "*.swift",
        "proto" | "protobuf" => "*.proto",
        "sql" => "*.sql",
        "html" => "*.{html,htm}",
        "css" => "*.css",
        _ => return None,
    })
}

fn ripgrep(args: &[String]) -> Option<NativeSearch> {
    let mut flags = Flags::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            flags.positional.extend(rest.by_ref().cloned());
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, v)) => (name, Some(v)),
                None => (long, None),
            };
            match name {
                "line-number" | "no-heading" | "heading" | "with-filename" | "case-sensitive"
                | "no-messages" | "column" | "no-column" => {}
                "color" | "colour" | "sort" | "threads" => {
                    value(inline, &mut rest)?;
                }
                "ignore-case" => flags.ignore_case = true,
                "smart-case" => flags.smart_case = true,
                "word-regexp" => flags.word = true,
                "fixed-strings" => flags.fixed = true,
                "files-with-matches" => flags.files = true,
                "count" => flags.count = true,
                "files" => flags.list_files = true,
                "glob" => flags.globs.push(value(inline, &mut rest)?.to_owned()),
                "type" => flags
                    .globs
                    .push(type_glob(value(inline, &mut rest)?)?.to_owned()),
                "regexp" => flags.patterns.push(value(inline, &mut rest)?.to_owned()),
                "context" | "after-context" | "before-context" => {
                    flags.context(value(inline, &mut rest)?)?;
                }
                // Anything else can change which files are read or what is printed.
                _ => return None,
            }
            continue;
        }
        let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) else {
            flags.positional.push(arg.clone());
            continue;
        };
        let mut letters = cluster.char_indices();
        while let Some((at, letter)) = letters.next() {
            let tail = cluster
                .get(at + letter.len_utf8()..)
                .filter(|t| !t.is_empty());
            match letter {
                'n' | 'H' | 'N' | 's' => {}
                'i' => flags.ignore_case = true,
                'S' => flags.smart_case = true,
                'w' => flags.word = true,
                'F' => flags.fixed = true,
                'l' => flags.files = true,
                'c' => flags.count = true,
                'g' | 't' | 'e' | 'A' | 'B' | 'C' | 'j' => {
                    let v = value(tail, &mut rest)?;
                    match letter {
                        'g' => flags.globs.push(v.to_owned()),
                        't' => flags.globs.push(type_glob(v)?.to_owned()),
                        'e' => flags.patterns.push(v.to_owned()),
                        'j' => {}
                        _ => flags.context(v)?,
                    }
                    break;
                }
                _ => return None,
            }
        }
    }
    if flags.list_files {
        // `rg --files [PATH]` lists the files a search would read.
        if !flags.patterns.is_empty() || flags.positional.len() > 1 {
            return None;
        }
        return Some(NativeSearch {
            action: "files",
            query: flags.globs.first().cloned().unwrap_or_default(),
            scope: flags.positional.first().cloned(),
            ..NativeSearch::default()
        });
    }
    flags.finish(true)
}

/// True when a basic regular expression means the same to grep and to the
/// index.
fn basic_pattern_is_portable(pattern: &str) -> bool {
    !pattern.contains(['+', '?', '|', '(', ')', '{', '}', '\\'])
}

fn grep(program: &str, args: &[String]) -> Option<NativeSearch> {
    let mut flags = Flags {
        extended: program == "egrep",
        fixed: program == "fgrep",
        ..Flags::default()
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            flags.positional.extend(rest.by_ref().cloned());
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, v)) => (name, Some(v)),
                None => (long, None),
            };
            match name {
                "line-number" | "with-filename" | "no-messages" => {}
                "color" | "colour" => {
                    if inline.is_none() {
                        return None;
                    }
                }
                "binary-files" if inline == Some("without-match") => {}
                "recursive" | "dereference-recursive" => flags.recursive = true,
                "ignore-case" => flags.ignore_case = true,
                "word-regexp" => flags.word = true,
                "fixed-strings" => flags.fixed = true,
                "extended-regexp" | "perl-regexp" => flags.extended = true,
                "files-with-matches" => flags.files = true,
                "count" => flags.count = true,
                "include" => flags.globs.push(inline?.to_owned()),
                "exclude" => flags.globs.push(format!("!{}", inline?)),
                "exclude-dir" => flags.globs.push(format!("!**/{}/**", inline?)),
                "regexp" => flags.patterns.push(value(inline, &mut rest)?.to_owned()),
                "context" | "after-context" | "before-context" => {
                    flags.context(value(inline, &mut rest)?)?;
                }
                _ => return None,
            }
            continue;
        }
        let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) else {
            flags.positional.push(arg.clone());
            continue;
        };
        let mut letters = cluster.char_indices();
        while let Some((at, letter)) = letters.next() {
            let tail = cluster
                .get(at + letter.len_utf8()..)
                .filter(|t| !t.is_empty());
            match letter {
                'n' | 'H' | 'I' | 's' => {}
                'r' | 'R' => flags.recursive = true,
                'i' => flags.ignore_case = true,
                'w' => flags.word = true,
                'F' => flags.fixed = true,
                'E' | 'P' => flags.extended = true,
                'l' => flags.files = true,
                'c' => flags.count = true,
                'e' | 'A' | 'B' | 'C' => {
                    let v = value(tail, &mut rest)?;
                    match letter {
                        'e' => flags.patterns.push(v.to_owned()),
                        _ => flags.context(v)?,
                    }
                    break;
                }
                // A bare number is a context count: `-3`.
                d if d.is_ascii_digit() && at == 0 => {
                    flags.context(cluster)?;
                    break;
                }
                _ => return None,
            }
        }
    }
    if flags.patterns.is_empty() && !flags.positional.is_empty() {
        flags.patterns.push(flags.positional.remove(0));
    }
    // With no file, grep reads its standard input unless it walks the tree.
    if flags.positional.is_empty() && !flags.recursive {
        return None;
    }
    let portable = flags.patterns.iter().all(|pattern| {
        if flags.fixed {
            true
        } else if flags.extended {
            // A back-reference and a look-around have no meaning in the index's syntax.
            !pattern.contains("(?") && !(1..=9).any(|n| pattern.contains(&format!("\\{n}")))
        } else {
            basic_pattern_is_portable(pattern)
        }
    });
    if !portable {
        return None;
    }
    flags.finish(false)
}

fn find(args: &[String]) -> Option<NativeSearch> {
    let mut roots: Vec<&str> = Vec::new();
    let mut name: Option<&str> = None;
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        match arg {
            "-type" => {
                // The index lists files. Any other type is the shell's.
                if rest.next()? != "f" {
                    return None;
                }
            }
            "-name" => {
                if name.replace(rest.next()?).is_some() {
                    return None;
                }
            }
            "-print" => {}
            other if other.starts_with('-') || other == "!" || other == "(" => return None,
            root if name.is_none() => roots.push(root),
            _ => return None,
        }
    }
    let scope = match roots.as_slice() {
        [] => None,
        [one] => Some((*one).to_owned()),
        _ => return None,
    };
    Some(NativeSearch {
        action: "files",
        query: name?.to_owned(),
        scope,
        ..NativeSearch::default()
    })
}

fn fd(args: &[String]) -> Option<NativeSearch> {
    let mut extension: Option<&str> = None;
    let mut glob: Option<&str> = None;
    let mut positional: Vec<&str> = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        match arg {
            "-e" | "--extension" => extension = Some(rest.next()?),
            "-g" | "--glob" => glob = Some(rest.next()?),
            "-t" | "--type" => {
                if !matches!(rest.next()?, "f" | "file") {
                    return None;
                }
            }
            other if other.starts_with('-') => return None,
            other => positional.push(other),
        }
    }
    let (pattern, scope) = match (glob, positional.as_slice()) {
        (Some(glob), []) => (Some(glob), None),
        (Some(glob), [scope]) => (Some(glob), Some(*scope)),
        (None, []) => (None, None),
        (None, [pattern]) => (Some(*pattern), None),
        (None, [pattern, scope]) => (Some(*pattern), Some(*scope)),
        _ => return None,
    };
    // A plain word is a part of the name. Anything else is a regular expression over names.
    let is_plain = |p: &str| {
        p.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
    };
    let query = match (pattern, extension, glob.is_some()) {
        (Some(glob), None, true) => glob.to_owned(),
        (Some(pattern), None, false) if is_plain(pattern) => pattern.to_owned(),
        (Some(pattern), Some(ext), false) if is_plain(pattern) => format!("*{pattern}*.{ext}"),
        (None, Some(ext), false) => format!("*.{ext}"),
        _ => return None,
    };
    Some(NativeSearch {
        action: "files",
        query,
        scope: scope.map(str::to_owned),
        ..NativeSearch::default()
    })
}

#[cfg(test)]
#[path = "search_rewrite_tests.rs"]
mod tests;
