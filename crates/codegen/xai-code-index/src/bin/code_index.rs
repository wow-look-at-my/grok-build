//! A command line over the code index, for timing and for looking at what a query returns.

use std::path::{Path, PathBuf};
use std::time::Instant;

use xai_code_index::catalog::WalkSpec;
use xai_code_index::index::Index;
use xai_code_index::lang::Lang;
use xai_code_index::outline::{outline, syntax_tree};
use xai_code_index::query::{self, DupsRequest, FilesRequest, FindRequest, RefsRequest};
use xai_code_index::render::{self, View};
use xai_code_index::search::{SearchMode, SearchSpec};

const USAGE: &str = "usage: code-index <outline|tree> <file>
       code-index <find|refs|search|files> <root> <query> [times]
       code-index <warm|dups> <root>
       code-index edit <root> <file> [times]";

/// Run one query against the workspace at `root`, `times` times, and print the last answer with each duration.
fn run_query(command: &str, root: &str, query_text: &str, times: usize) {
    let root = PathBuf::from(root);
    let index = Index::with_cache_file(&root, None);
    let view = View::new(&root, 40_000);
    let scope = WalkSpec::new(&root);
    let mut answer = String::new();
    for round in 0..times.max(1) {
        let started = Instant::now();
        let result = match command {
            "find" => query::find(
                &index,
                &FindRequest {
                    name: query_text.to_owned(),
                    scope: scope.clone(),
                    kinds: Vec::new(),
                },
            )
            .map(|output| render::find(&view, &[output], 3, true)),
            "refs" => query::refs(
                &index,
                &RefsRequest {
                    name: query_text.to_owned(),
                    scope: scope.clone(),
                    max_lines: 500,
                },
            )
            .map(|output| render::refs(&view, &output)),
            "search" => {
                let mut spec = SearchSpec::new(query_text);
                spec.mode = SearchMode::Lines;
                spec.max_results = 200;
                query::search(&index, &scope, &spec, true)
                    .map(|result| render::search(&view, &result, query_text))
            }
            "files" => query::files(
                &index,
                &FilesRequest {
                    pattern: query_text.to_owned(),
                    scope: scope.clone(),
                    limit: 50,
                },
            )
            .map(|output| render::files(&view, &output, query_text)),
            "dups" => query::dups(
                &index,
                &DupsRequest {
                    scope: scope.clone(),
                    min_similarity: 85,
                    min_tokens: 60,
                },
            )
            .map(|output| render::dups(&view, &output, 15)),
            // The check that runs after an edit of one file.
            "edit" => {
                if !index.is_warm()
                    && let Err(error) = index.warm(&[], &root)
                {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
                let file = root.join(query_text);
                let started = Instant::now();
                let groups = query::dups_of_file(&index, &file, 90, 60, &|p| p.exists());
                eprintln!("round {round}: the check took {:?}", started.elapsed());
                Ok(render::dup_warning(&view, &groups, 1000).unwrap_or_default())
            }
            "warm" => index
                .warm(&[], &root)
                .map(|report| format!("{report:?}"))
                .map_err(query::QueryError::Walk),
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        };
        let took = started.elapsed();
        match result {
            Ok(text) => answer = text,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        eprintln!("round {round}: {took:?}");
    }
    println!("{answer}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(path)) = (args.first(), args.get(1)) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if !matches!(command.as_str(), "outline" | "tree") {
        let times = args.get(3).and_then(|t| t.parse().ok()).unwrap_or(1);
        run_query(command, path, args.get(2).map_or("", String::as_str), times);
        return;
    }
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{path}: {error}");
            std::process::exit(1);
        }
    };
    let lang = Lang::detect(Path::new(path), &text);
    match command.as_str() {
        "tree" => println!("{}", syntax_tree(lang, &text).unwrap_or_default()),
        _ => {
            let outline = outline(lang, &text);
            println!(
                "{path}: {} lines, {} symbols, lang {}, errors {}",
                outline.lines,
                outline.symbols.len(),
                lang.name(),
                outline.has_errors
            );
            for s in &outline.symbols {
                println!(
                    "{}{} {} [{}-{}] doc {} body {} print {} :: {}",
                    "  ".repeat(usize::from(s.depth)),
                    s.kind.label(),
                    s.qualified,
                    s.start_line,
                    s.end_line,
                    s.doc_line,
                    s.has_body,
                    s.print.as_ref().map_or(0, |p| p.tokens),
                    s.signature
                );
            }
        }
    }
}
