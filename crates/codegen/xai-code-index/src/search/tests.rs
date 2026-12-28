// tests.rs holds rendered.

use std::fs;

use super::*;

fn tree(files: &[(&str, &[u8])]) -> (tempfile::TempDir, Vec<PathBuf>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut paths = Vec::new();
    for (name, text) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(&path, text).expect("write");
        paths.push(path);
    }
    paths.sort();
    (dir, paths)
}

/// Each hit as `file:line:text` for a match and `file-line-text` for context.
fn rendered(output: &SearchOutput) -> Vec<String> {
    output
        .files
        .iter()
        .flat_map(|file| {
            let name = file
                .path
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .into_owned();
            file.lines.iter().map(move |line| {
                let sep = if line.is_match { ':' } else { '-' };
                format!(
                    "{name}{sep}{}{sep}{}",
                    line.line_no,
                    String::from_utf8_lossy(&line.text)
                )
            })
        })
        .collect()
}

#[test]
fn lines_match_with_their_numbers_and_context() {
    let (_dir, paths) = tree(&[
        ("a.txt", b"one\ntwo needle\nthree\nfour\nfive needle\n"),
        ("b.txt", b"nothing here\n"),
    ]);
    let mut spec = SearchSpec::new("needle");
    let output = search_files(&paths, true, &spec).expect("search");
    assert_eq!(
        rendered(&output),
        ["a.txt:2:two needle", "a.txt:5:five needle"]
    );
    assert_eq!(output.outcome, Outcome::Complete);
    assert_eq!(output.searched, 2);

    spec.before = 1;
    spec.after = 1;
    let output = search_files(&paths, true, &spec).expect("search");
    assert_eq!(
        rendered(&output),
        [
            "a.txt-1-one",
            "a.txt:2:two needle",
            "a.txt-3-three",
            "a.txt-4-four",
            "a.txt:5:five needle",
        ]
    );
}

#[test]
fn the_pattern_is_a_line_regex_unless_told_otherwise() {
    let (_dir, paths) = tree(&[("a.txt", b"Foo(x)\nfoo(y)\nfood\na.b\naxb\nstart\n  end\n")]);
    let find = |spec: &SearchSpec| rendered(&search_files(&paths, true, spec).expect("search"));

    assert_eq!(find(&SearchSpec::new(r"foo\(")), ["a.txt:2:foo(y)"]);

    let mut spec = SearchSpec::new("foo");
    spec.case_insensitive = true;
    assert_eq!(
        find(&spec),
        ["a.txt:1:Foo(x)", "a.txt:2:foo(y)", "a.txt:3:food"]
    );
    spec.word = true;
    assert_eq!(find(&spec), ["a.txt:1:Foo(x)", "a.txt:2:foo(y)"]);

    let mut spec = SearchSpec::new("a.b");
    assert_eq!(find(&spec), ["a.txt:4:a.b", "a.txt:5:axb"]);
    spec.fixed = true;
    assert_eq!(find(&spec), ["a.txt:4:a.b"]);

    // Without the multi-line mode a pattern never crosses a line end.
    let mut spec = SearchSpec::new(r"start\s+end");
    assert!(find(&spec).is_empty());
    spec.multiline = true;
    assert_eq!(find(&spec), ["a.txt:6:start", "a.txt:7:  end"]);

    assert!(matches!(
        search_files(&paths, true, &SearchSpec::new("(")),
        Err(SearchError::Pattern(_))
    ));
}

#[test]
fn files_and_count_modes_report_no_lines() {
    let (_dir, paths) = tree(&[
        ("a.txt", b"x\nx\ny\n"),
        ("b.txt", b"x\n"),
        ("c.txt", b"y\n"),
    ]);
    let mut spec = SearchSpec::new("x");
    spec.mode = SearchMode::Files;
    let output = search_files(&paths, true, &spec).expect("search");
    let found: Vec<_> = output
        .files
        .iter()
        .map(|f| (f.matches, f.lines.len()))
        .collect();
    assert_eq!(found, [(1, 0), (1, 0)]);

    spec.mode = SearchMode::Count;
    let output = search_files(&paths, true, &spec).expect("search");
    let counts: Vec<u64> = output.files.iter().map(|f| f.matches).collect();
    assert_eq!(counts, [2, 1]);
}

#[test]
fn a_binary_file_and_a_large_file_are_skipped() {
    let big = "needle\n".repeat(2000);
    // The searcher looks for a NUL in each block it reads. This sits far past the first block.
    let late = format!("needle\n{}\0\n", "filler line\n".repeat(40_000));
    let (_dir, paths) = tree(&[
        ("a.bin", b"\0\0needle\n"),
        ("b.txt", b"needle\n"),
        ("big.txt", big.as_bytes()),
        ("late.bin", late.as_bytes()),
    ]);
    let mut spec = SearchSpec::new("needle");
    spec.max_file_bytes = Some(1000);
    let small = search_files(&paths, true, &spec).expect("search");
    assert_eq!(small.files.len(), 1, "only b.txt is under the size limit");
    spec.max_file_bytes = Some(1_000_000);
    let output = search_files(&paths, true, &spec).expect("search");
    let names: Vec<_> = output
        .files
        .iter()
        .map(|f| {
            (
                f.path
                    .file_name()
                    .expect("name")
                    .to_string_lossy()
                    .into_owned(),
                f.binary_after_match,
            )
        })
        .collect();
    // A NUL after a match is reported, so a caller can tell the file was read in part.
    assert_eq!(
        names,
        [
            ("b.txt".to_owned(), false),
            ("big.txt".to_owned(), false),
            ("late.bin".to_owned(), true)
        ]
    );
    // A file the caller named itself is read whatever its size.
    spec.max_file_bytes = Some(1000);
    let output = search_files(&paths, false, &spec).expect("search");
    assert!(output.files.iter().any(|f| f.path.ends_with("big.txt")));
}

#[test]
fn a_long_line_is_cut_and_says_so() {
    let line = format!("needle {}\n", "x".repeat(500));
    let (_dir, paths) = tree(&[("a.txt", line.as_bytes())]);
    let mut spec = SearchSpec::new("needle");
    spec.max_line_bytes = 20;
    let output = search_files(&paths, true, &spec).expect("search");
    let hit = &output.files[0].lines[0];
    assert!(hit.is_cut);
    assert_eq!(hit.text.len(), 20);
}

#[test]
fn a_result_limit_stops_at_the_same_file_every_time() {
    let files: Vec<(String, Vec<u8>)> = (0..BATCH * 3)
        .map(|i| (format!("f{i:04}.txt"), b"needle\n".to_vec()))
        .collect();
    let borrowed: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_slice()))
        .collect();
    let (_dir, paths) = tree(&borrowed);
    let mut spec = SearchSpec::new("needle");
    spec.max_results = 10;
    let first = search_files(&paths, true, &spec).expect("search");
    assert_eq!(first.outcome, Outcome::Truncated);
    // The files of one batch are searched together, so the cut falls on a batch edge.
    assert_eq!(first.files.len(), BATCH);
    assert_eq!(first.searched, BATCH);
    let again = search_files(&paths, true, &spec).expect("search");
    assert_eq!(
        first.files.iter().map(|f| &f.path).collect::<Vec<_>>(),
        again.files.iter().map(|f| &f.path).collect::<Vec<_>>()
    );

    spec.max_results = usize::MAX;
    let all = search_files(&paths, true, &spec).expect("search");
    assert_eq!(all.outcome, Outcome::Complete);
    assert_eq!(all.files.len(), BATCH * 3);
}

#[test]
fn a_passed_deadline_stops_before_the_first_file() {
    let (_dir, paths) = tree(&[("a.txt", b"needle\n")]);
    let mut spec = SearchSpec::new("needle");
    spec.deadline = Some(Instant::now());
    let output = search_files(&paths, true, &spec).expect("search");
    assert_eq!(output.outcome, Outcome::TimedOut);
    assert!(output.files.is_empty());
}

#[test]
fn an_unreadable_file_is_an_error_line_and_not_a_failed_search() {
    let (dir, mut paths) = tree(&[("a.txt", b"needle\n")]);
    paths.push(dir.path().join("missing.txt"));
    let output = search_files(&paths, true, &SearchSpec::new("needle")).expect("search");
    assert_eq!(output.files.len(), 1);
    assert_eq!(output.errors.len(), 1);
    assert!(output.errors[0].contains("missing.txt"));
}

#[test]
fn a_file_that_matches_everywhere_gives_no_more_than_the_limit() {
    let (_dir, paths) = tree(&[("a.txt", "x\n".repeat(10_000).as_bytes())]);
    let mut spec = SearchSpec::new("x");
    spec.max_results = 5;
    spec.after = 1;
    let output = search_files(&paths, true, &spec).expect("search");
    assert_eq!(output.files[0].lines.len(), 5);
    assert_eq!(output.outcome, Outcome::Truncated);

    // Exactly as many hits as the limit is a whole answer.
    spec.max_results = 10_000;
    let output = search_files(&paths, true, &spec).expect("search");
    assert_eq!(output.files[0].matches, 10_000);
    assert_eq!(output.outcome, Outcome::Complete);
}
