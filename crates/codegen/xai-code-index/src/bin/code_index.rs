use std::path::Path;

use xai_code_index::lang::Lang;
use xai_code_index::outline::{outline, syntax_tree};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(path)) = (args.first(), args.get(1)) else {
        eprintln!("usage: code-index <outline|tree> <file>");
        std::process::exit(2);
    };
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
