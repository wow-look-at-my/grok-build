// tests.rs holds many_functions.

use std::fs;

use super::*;
use crate::render::{self, View};

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("mkdir");
    fs::write(full, text).expect("write");
}

const LIB: &str = r#"pub struct Parser {
    pos: usize,
}

impl Parser {
    /// Reads one token.
    pub fn next_token(&mut self) -> Option<Token> {
        self.pos += 1;
        helper(self.pos)
    }
}

pub fn helper(pos: usize) -> Option<Token> {
    // helper is called by next_token
    let label = "helper";
    None
}

pub fn parse_all(p: &mut Parser) {
    while p.next_token().is_some() {}
    helper(0);
}
"#;

const OTHER: &str = r#"package main

type Parser struct{}

func (p *Parser) NextToken() string { return "" }

func HelperThing() {}
"#;

fn repo() -> (tempfile::TempDir, Arc<Index>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir(root.join(".git")).expect("git dir");
    write(root, "src/lib.rs", LIB);
    write(root, "go/other.go", OTHER);
    write(root, "tests/lib_test.rs", "fn helper() {}\n");
    write(
        root,
        "docs/notes.md",
        "# helper notes\n\nCall helper first.\n",
    );
    let index = Index::with_cache_file(root, None);
    (dir, index)
}

fn find_names(index: &Index, root: &Path, name: &str) -> Vec<String> {
    let output = find(
        index,
        &FindRequest {
            name: name.to_owned(),
            scope: WalkSpec::new(root),
            kinds: Vec::new(),
        },
    )
    .expect("find");
    output
        .found
        .iter()
        .map(|f| {
            let file = f.path.strip_prefix(root).expect("under root");
            format!(
                "{:?} {} {}:{}",
                f.tier,
                f.symbol.qualified,
                file.to_string_lossy().replace('\\', "/"),
                f.symbol.start_line
            )
        })
        .collect()
}

#[test]
fn find_ranks_the_exact_name_first_and_tests_last() {
    let (dir, index) = repo();
    let root = dir.path();
    assert_eq!(
        find_names(&index, root, "helper"),
        [
            "Exact helper src/lib.rs:13",
            "Exact helper tests/lib_test.rs:1",
            "Prefix HelperThing go/other.go:7",
            "Prefix helper notes docs/notes.md:1",
        ]
    );
}

#[test]
fn find_takes_a_container_and_any_separator_and_any_case() {
    let (dir, index) = repo();
    let root = dir.path();
    assert_eq!(
        find_names(&index, root, "Parser::next_token"),
        ["Exact Parser::next_token src/lib.rs:7"]
    );
    assert_eq!(
        find_names(&index, root, "Parser.next_token"),
        ["Exact Parser::next_token src/lib.rs:7"]
    );
    assert_eq!(
        find_names(&index, root, "next_token"),
        ["Suffix Parser::next_token src/lib.rs:7"]
    );
    // The struct, its impl block, and the Go type share the name.
    assert_eq!(
        find_names(&index, root, "parser"),
        [
            "CaseFold Parser go/other.go:3",
            "CaseFold Parser src/lib.rs:1",
            "CaseFold Parser src/lib.rs:5",
        ]
    );
    assert_eq!(
        find_names(&index, root, "nexttoken"),
        ["CaseFold Parser.NextToken go/other.go:5"]
    );
    assert!(find_names(&index, root, "no_such_symbol").is_empty());
}

#[test]
fn find_filters_by_kind_and_by_one_file() {
    let (dir, index) = repo();
    let root = dir.path();
    let output = find(
        &index,
        &FindRequest {
            name: "Parser".to_owned(),
            scope: WalkSpec::new(root),
            kinds: vec![SymbolKind::Struct],
        },
    )
    .expect("find");
    assert_eq!(output.found.len(), 2);
    let output = find(
        &index,
        &FindRequest {
            name: "Parser".to_owned(),
            scope: WalkSpec::new(root.join("go/other.go")),
            kinds: Vec::new(),
        },
    )
    .expect("find");
    assert_eq!(output.found.len(), 1);
    assert_eq!(output.found[0].lang, Lang::Go);
}

#[test]
fn find_renders_the_body_with_its_doc_comment() {
    let (dir, index) = repo();
    let root = dir.path();
    let output = find(
        &index,
        &FindRequest {
            name: "next_token".to_owned(),
            scope: WalkSpec::new(root),
            kinds: Vec::new(),
        },
    )
    .expect("find");
    let text = render::find(&View::new(root, 10_000), &[output], 3, true);
    assert!(
        text.contains("── src/lib.rs:7-10  method Parser::next_token"),
        "{text}"
    );
    assert!(text.contains("6→    /// Reads one token."), "{text}");
    assert!(text.contains("10→    }"), "{text}");
}

#[test]
fn refs_group_by_holder_and_leave_out_comments_and_strings() {
    let (dir, index) = repo();
    let root = dir.path();
    let output = refs(
        &index,
        &RefsRequest {
            name: "helper".to_owned(),
            scope: WalkSpec::new(root.join("src")),
            max_lines: 100,
        },
    )
    .expect("refs");
    assert_eq!(
        (output.uses, output.definitions, output.non_code),
        (3, 1, 2)
    );
    let text = render::refs(&View::new(root, 10_000), &output);
    let expected = "\
src/lib.rs
  method Parser::next_token [7-10]
    9→helper(self.pos)
  fn helper [13-17]
    13→pub fn helper(pos: usize) -> Option<Token> {  ← declared here
  fn parse_all [19-22]
    21→helper(0);
";
    assert!(text.ends_with(expected), "{text}");
}

#[test]
fn search_names_the_declaration_that_holds_each_hit() {
    let (dir, index) = repo();
    let root = dir.path();
    let mut spec = SearchSpec::new(r"self\.pos");
    spec.max_file_bytes = Some(MAX_PARSE_BYTES);
    let result = search(&index, &WalkSpec::new(root), &spec, true).expect("search");
    let text = render::search(&View::new(root, 10_000), &result, r"self\.pos");
    let expected = "\
src/lib.rs
  method Parser::next_token [7-10]
    8→        self.pos += 1;
    9→        helper(self.pos)
";
    assert!(text.ends_with(expected), "{text}");
}

#[test]
fn files_fit_a_name_or_a_glob() {
    let (dir, index) = repo();
    let root = dir.path();
    let fit = |pattern: &str| -> Vec<String> {
        files(
            &index,
            &FilesRequest {
                pattern: pattern.to_owned(),
                scope: WalkSpec::new(root),
                limit: 10,
            },
        )
        .expect("files")
        .paths
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
    };
    // The file whose name is the word comes before one that only holds it.
    assert_eq!(fit("lib"), ["src/lib.rs", "tests/lib_test.rs"]);
    assert_eq!(fit("*.go"), ["go/other.go"]);
    assert_eq!(fit("src/*.rs"), ["src/lib.rs"]);
    assert_eq!(fit("GO/"), ["go/other.go"]);
    assert!(fit("nothing-like-this").is_empty());
}

const DUPLICATES: &str = r#"
pub fn total(items: &[Item], rate: f64) -> f64 {
    let mut sum = 0.0;
    for item in items {
        if item.price > 10.0 {
            sum += item.price * rate;
        } else {
            sum += item.price;
        }
    }
    sum.round()
}

pub fn unrelated(rows: &[Row]) -> usize {
    let mut seen = Vec::new();
    for row in rows {
        if !seen.contains(&row.id) {
            seen.push(row.id);
        }
    }
    seen.len() + rows.iter().filter(|r| r.cost > 1.0).count()
}
"#;

const COPY: &str = r#"
pub fn amount(rows: &[Row], factor: f64) -> f64 {
    let mut acc = 0.0;
    for row in rows {
        if row.cost > 10.0 {
            acc += row.cost * factor;
        } else {
            acc += row.cost;
        }
    }
    acc.round()
}
"#;

#[test]
fn a_renamed_copy_is_a_duplicate_and_other_code_is_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(root, "a.rs", DUPLICATES);
    write(root, "b.rs", COPY);
    let index = Index::with_cache_file(root, None);
    let output = dups(
        &index,
        &DupsRequest {
            scope: WalkSpec::new(root),
            min_similarity: 85,
            min_tokens: 30,
        },
    )
    .expect("dups");
    assert_eq!(output.functions, 3);
    assert_eq!(output.groups.len(), 1);
    let group = &output.groups[0];
    assert_eq!(group.similarity, 100);
    let members: Vec<&str> = group
        .members
        .iter()
        .map(|m| m.symbol.name.as_str())
        .collect();
    assert_eq!(members, ["total", "amount"]);

    // The same check for one file reads only the outlines the index already holds.
    let own = dups_of_file(&index, &root.join("b.rs"), 85, 30, &|_| true);
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].members[1].symbol.name, "total");
    let warning = render::dup_warning(&View::new(root, 2000), &own, 3).expect("a warning");
    assert!(warning.contains("fn amount (b.rs:2-12)"), "{warning}");
    assert!(warning.contains("total at a.rs:2-12"), "{warning}");
    assert!(dups_of_file(&index, &root.join("none.rs"), 85, 30, &|_| true).is_empty());
    // A file the caller may not hear about is never named.
    assert!(
        dups_of_file(&index, &root.join("b.rs"), 85, 30, &|p| !p
            .ends_with("a.rs"))
        .is_empty()
    );
}

/// `count` functions. `swapped` statements of each differ from the ones another `swapped` gives.
fn many_functions(count: usize, swapped: usize) -> String {
    let mut text = String::new();
    for n in 0..count {
        text.push_str(&format!(
            "fn work_{n}(a: u32, b: u32) -> u32 {{\n    let mut t = {n};\n"
        ));
        for line in 0..24 {
            let op =
                ["+", "*", "^", "|", "&", "-", "%"][(n / 7usize.pow(line % 4) + line as usize) % 7];
            if (line as usize) < swapped {
                text.push_str(&format!("    if t {op} {line} > b {{ t = a {op} b; }}\n"));
            } else {
                text.push_str(&format!("    t = t {op} (a {op} {line}) + b;\n"));
            }
        }
        text.push_str("    t\n}\n");
    }
    text
}

/// What `dups_of_file` found: each function with its percent and the copies it names.
fn found(index: &Index, path: &Path) -> Vec<(String, u32, Vec<(PathBuf, u32)>)> {
    dups_of_file(index, path, 90, 30, &|_| true)
        .into_iter()
        .map(|group| {
            let own = group.members[0].symbol.name.clone();
            let copies = group.members[1..]
                .iter()
                .map(|m| (m.path.clone(), m.symbol.start_line))
                .collect();
            (own, group.similarity, copies)
        })
        .collect()
}

#[test]
fn the_body_table_finds_what_a_comparison_with_every_body_finds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for swapped in 0..12 {
        write(
            root,
            &format!("m{swapped}.rs"),
            &many_functions(60, swapped),
        );
    }
    write(root, "same.rs", &many_functions(30, 1));
    let edited = root.join("m1.rs");
    let table = Index::with_cache_file(root, None);
    table.warm(&[], root).expect("warm");
    // This index has no table, so it compares each held body.
    let every = Index::with_cache_file(root, None);
    let (files, _) = every.catalog.list(&WalkSpec::new(root)).expect("files");
    every.store.outlines(&files.files);

    let want = found(&every, &edited);
    assert!(want.iter().any(|(_, percent, _)| *percent == 100));
    assert!(want.iter().any(|(_, percent, _)| *percent < 100));
    assert_eq!(found(&table, &edited), want);
}

#[test]
fn a_warm_index_follows_edits_new_files_and_files_that_go() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(root, "a.rs", DUPLICATES);
    write(root, "z.rs", "fn small() {}\n");
    let index = Index::with_cache_file(root, None);
    index.warm(&[], root).expect("warm");
    let copy = root.join("z.rs");
    assert!(found(&index, &copy).is_empty());

    // An edit adds a copy.
    write(root, "z.rs", COPY);
    assert_eq!(found(&index, &copy).len(), 1);

    // A file this process did not write itself: the copy in it is found at its new place.
    write(root, "a.rs", &format!("// one more line\n{DUPLICATES}"));
    let moved = found(&index, &copy);
    assert_eq!(moved[0].2, [(root.join("a.rs"), 3)]);

    // Many changes ask for a new table, and the new table knows them.
    assert!(!index.store.needs_new_table());
    for n in 0..300 {
        write(root, &format!("n{n}.rs"), "fn small() {}\n");
        index
            .store
            .outline(&root.join(format!("n{n}.rs")))
            .expect("outline");
    }
    assert!(index.store.needs_new_table());
    assert_eq!(found(&index, &copy), moved);
    index.warm(&[], root).expect("warm");
    assert!(!index.store.needs_new_table());
    assert_eq!(found(&index, &copy), moved);

    fs::remove_file(root.join("a.rs")).expect("remove");
    assert!(found(&index, &copy).is_empty());
}

#[test]
fn an_edit_finds_copies_in_files_the_store_has_no_room_for() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for swapped in 0..12 {
        write(
            root,
            &format!("m{swapped}.rs"),
            &many_functions(60, swapped),
        );
    }
    let edited = root.join("m1.rs");
    let large = Index::with_cache_file(root, None);
    large.warm(&[], root).expect("warm");
    let small = Index::with_max_bytes(root, None, 1);
    let report = small.warm(&[], root).expect("warm");
    assert_eq!((report.files, report.functions, report.held), (12, 720, 0));

    let want = found(&large, &edited);
    assert!(!want.is_empty());
    assert_eq!(found(&small, &edited), want);

    // An edit of a file that is not held is seen too.
    write(root, "m1.rs", COPY);
    write(root, "late.rs", DUPLICATES);
    small.warm(&[], root).expect("warm");
    let after = found(&small, &edited);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].2, [(root.join("late.rs"), 2)]);
}

/// Each group as its similarity, its size and its places.
fn shapes(output: &DupsOutput) -> Vec<(u32, u32, Vec<(PathBuf, u32)>)> {
    let mut all: Vec<_> = output
        .groups
        .iter()
        .map(|group| {
            let places = group
                .members
                .iter()
                .map(|m| (m.path.clone(), m.symbol.start_line))
                .collect();
            (group.similarity, group.tokens, places)
        })
        .collect();
    all.sort();
    all
}

#[test]
fn a_scope_too_large_for_memory_gives_the_same_groups() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(root, "a.rs", DUPLICATES);
    write(root, "sub/b.rs", COPY);
    write(root, "sub/tests/c.rs", &format!("\n{COPY}"));
    write(root, "sub/skipped/d.rs", COPY);
    write(root, "e.go", OTHER);
    for swapped in 0..3 {
        write(root, &format!("m{swapped}.rs"), &many_functions(5, swapped));
    }
    let index = Index::with_cache_file(root, None);
    let mut request = DupsRequest {
        scope: WalkSpec::new(root),
        min_similarity: 85,
        min_tokens: 30,
    };
    request.scope.globs = vec!["!**/skipped".to_owned()];
    for scope_root in [root.to_path_buf(), root.join("sub")] {
        request.scope.root = scope_root;
        let in_memory = dups_with_limit(&index, &request, usize::MAX).expect("dups");
        let in_table = dups_with_limit(&index, &request, 0).expect("dups");
        assert!(!in_memory.groups.is_empty());
        assert_eq!(shapes(&in_table), shapes(&in_memory));
        assert_eq!(in_table.functions, in_memory.functions);
        assert_eq!(in_table.files, in_memory.files);
        assert_eq!(in_table.total, in_memory.total);
    }
    request.scope.file_type = Some("go".to_owned());
    let none = dups_with_limit(&index, &request, 0).expect("dups");
    assert_eq!((none.files, none.total), (0, 0));
}

#[test]
fn test_paths_are_told_apart() {
    for path in [
        "tests/a.rs",
        "src/a_test.go",
        "x/__tests__/a.ts",
        "a.spec.ts",
        "FooTest.java",
    ] {
        assert!(is_test_path(Path::new(path)), "{path}");
    }
    for path in ["src/a.rs", "src/latest.rs", "contest/main.go"] {
        assert!(!is_test_path(Path::new(path)), "{path}");
    }
}
