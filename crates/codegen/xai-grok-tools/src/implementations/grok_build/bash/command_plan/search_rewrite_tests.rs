use super::*;

fn search(query: &str) -> NativeSearch {
    NativeSearch {
        action: "search",
        query: query.to_owned(),
        ..NativeSearch::default()
    }
}

fn files(query: &str) -> NativeSearch {
    NativeSearch {
        action: "files",
        query: query.to_owned(),
        ..NativeSearch::default()
    }
}

#[test]
fn ripgrep_calls_become_index_searches() {
    assert_eq!(native_search("rg split_call"), Some(search("split_call")));
    assert_eq!(
        native_search(r#"rg -n "fn \w+_config\(" crates/agent"#),
        Some(NativeSearch {
            scope: Some("crates/agent".to_owned()),
            ..search(r"fn \w+_config\(")
        })
    );
    assert_eq!(
        native_search("rg -il TODO src --glob '*.rs'"),
        Some(NativeSearch {
            scope: Some("src".to_owned()),
            glob: Some("*.rs".to_owned()),
            ignore_case: true,
            output: Some("files"),
            ..search("TODO")
        })
    );
    assert_eq!(
        native_search("rg -c -t rust -C3 needle ."),
        Some(NativeSearch {
            glob: Some("*.rs".to_owned()),
            context: Some(3),
            output: Some("count"),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search("rg -wF 'a.b' -g'!*.md'"),
        Some(NativeSearch {
            glob: Some("!*.md".to_owned()),
            ..search(r"\b(?:a\.b)\b")
        })
    );
    assert_eq!(
        native_search("rg -e foo -e 'bar baz' --color=never"),
        Some(search("(?:foo)|(?:bar baz)"))
    );
    // Smart case follows the pattern's own letters.
    assert_eq!(
        native_search("rg -S needle").map(|s| s.ignore_case),
        Some(true)
    );
    assert_eq!(
        native_search("rg -S Needle").map(|s| s.ignore_case),
        Some(false)
    );
    assert_eq!(
        native_search("rg --files crates -g '*.toml'"),
        Some(NativeSearch {
            scope: Some("crates".to_owned()),
            ..files("*.toml")
        })
    );
}

#[test]
fn a_head_stage_a_cd_and_a_dropped_error_stream_are_read() {
    assert_eq!(
        native_search("rg needle src | head -20"),
        Some(NativeSearch {
            scope: Some("src".to_owned()),
            limit: Some(20),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search("rg needle | head -n 5").and_then(|s| s.limit),
        Some(5)
    );
    assert_eq!(
        native_search("rg needle | head").and_then(|s| s.limit),
        Some(10)
    );
    assert_eq!(
        native_search("cd crates/tools && rg needle src 2>/dev/null"),
        Some(NativeSearch {
            scope: Some("crates/tools/src".to_owned()),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search("cd crates; grep -rn needle ."),
        Some(NativeSearch {
            scope: Some("crates".to_owned()),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search("cd /abs/dir && fd -e rs"),
        Some(NativeSearch {
            scope: Some("/abs/dir".to_owned()),
            ..files("*.rs")
        })
    );
}

#[test]
fn grep_is_read_only_where_its_pattern_means_the_same() {
    assert_eq!(
        native_search(r#"grep -rn "needle" --include="*.rs" ."#),
        Some(NativeSearch {
            glob: Some("*.rs".to_owned()),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search("grep -rIl --exclude-dir=node_modules needle src"),
        Some(NativeSearch {
            scope: Some("src".to_owned()),
            glob: Some("!**/node_modules/**".to_owned()),
            output: Some("files"),
            ..search("needle")
        })
    );
    assert_eq!(
        native_search(r"grep -rE 'fn (a|b)\(' src"),
        Some(NativeSearch {
            scope: Some("src".to_owned()),
            ..search(r"fn (a|b)\(")
        })
    );
    assert_eq!(
        native_search("grep -n -A2 needle src/lib.rs"),
        Some(NativeSearch {
            scope: Some("src/lib.rs".to_owned()),
            context: Some(2),
            ..search("needle")
        })
    );
    assert_eq!(native_search("grep -rF 'a(b)' ."), Some(search(r"a\(b\)")));
    assert_eq!(native_search("fgrep -r 'a+b' ."), Some(search(r"a\+b")));
    // In grep's basic syntax these characters are plain text, and in the index they are operators.
    for command in [
        "grep -r 'a+b' .",
        "grep -r 'f(x)' .",
        r"grep -r 'a\|b' .",
        "grep -r 'a{2}' .",
        r"grep -rE '(a)\1' .",
        "grep -rP 'a(?=b)' .",
    ] {
        assert_eq!(native_search(command), None, "{command}");
    }
    // With no file and no walk, grep reads its standard input.
    assert_eq!(native_search("grep needle"), None);
}

#[test]
fn find_and_fd_become_file_lookups() {
    assert_eq!(native_search("find . -name '*.rs'"), Some(files("*.rs")));
    assert_eq!(
        native_search(r#"find crates -type f -name "Cargo.toml" | head -3"#),
        Some(NativeSearch {
            scope: Some("crates".to_owned()),
            limit: Some(3),
            ..files("Cargo.toml")
        })
    );
    assert_eq!(
        native_search("fd session_actor"),
        Some(files("session_actor"))
    );
    assert_eq!(native_search("fd -e proto"), Some(files("*.proto")));
    assert_eq!(
        native_search("fd -g '*.md' docs"),
        Some(NativeSearch {
            scope: Some("docs".to_owned()),
            ..files("*.md")
        })
    );
    assert_eq!(
        native_search("fd config -e toml"),
        Some(files("*config*.toml"))
    );
    for command in [
        "find . -name '*.rs' -maxdepth 2",
        "find . -type d -name src",
        "find . -iname '*.RS'",
        "find . -name '*.rs' -exec wc -l {} +",
        "find . -name a -name b",
        "fd -H secret",
        r"fd '^a.*\.rs$'",
    ] {
        assert_eq!(native_search(command), None, "{command}");
    }
}

#[test]
fn anything_the_shell_must_do_stays_in_the_shell() {
    for command in [
        // The shell expands these.
        "rg $PATTERN src",
        "rg needle $(git ls-files)",
        "rg needle src/*.rs",
        "rg needle ~/code",
        "rg `cat pattern`",
        "rg needle {a,b}",
        // These read or write beyond the search.
        "rg needle > out.txt",
        "rg needle | wc -l",
        "rg needle | sort | head",
        "rg needle |& head",
        "rg needle src && echo found",
        "rg needle; ls",
        "export X=1 && rg needle",
        "FOO=1 rg needle",
        // These change which files are read, or what is printed.
        "rg --hidden needle",
        "rg -u needle",
        "rg -v needle",
        "rg -o needle",
        "rg needle a b",
        "rg -g '*.rs' -g '*.md' needle",
        "rg -t nosuchtype needle",
        "rg",
        "rg --files src extra",
        // Other programs.
        "ls -R",
        "cat file | grep needle",
        "git grep needle",
        "echo rg needle",
    ] {
        assert_eq!(native_search(command), None, "{command}");
    }
}

#[test]
fn quotes_are_read_as_the_shell_reads_them() {
    assert_eq!(
        native_search(r#"rg "say \"hi\" \$now" 'it''s'"#),
        Some(NativeSearch {
            scope: Some("its".to_owned()),
            ..search(r#"say "hi" $now"#)
        })
    );
    assert_eq!(native_search(r"rg a\ b"), Some(search("a b")));
    assert_eq!(native_search(r#"rg "a\d+b""#), Some(search(r"a\d+b")));
    // A dollar inside double quotes is an expansion.
    assert_eq!(native_search(r#"rg "$HOME""#), None);
}
