//! Which language a file is written in.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// A language the outline parser knows. `Other` gets the line heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Lang {
    Rust,
    Go,
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    C,
    Cpp,
    Java,
    CSharp,
    Bash,
    Ruby,
    Markdown,
    Other,
}

impl Lang {
    /// The language of `path`, from its extension or its file name.
    #[must_use]
    pub fn from_path(path: &Path) -> Lang {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let lang = Lang::from_extension(&ext.to_ascii_lowercase());
            if lang != Lang::Other {
                return lang;
            }
        }
        match path.file_name().and_then(|n| n.to_str()) {
            Some("Rakefile" | "Gemfile" | "Vagrantfile" | "Podfile") => Lang::Ruby,
            Some("BUILD" | "WORKSPACE" | "Tiltfile") => Lang::Python,
            _ => Lang::Other,
        }
    }

    fn from_extension(ext: &str) -> Lang {
        match ext {
            "rs" => Lang::Rust,
            "go" => Lang::Go,
            "py" | "pyi" | "pyw" | "bzl" | "star" => Lang::Python,
            "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
            "c" => Lang::C,
            // A `.h` file parses as C++, which reads C too.
            "h" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "ipp" | "inl"
            | "tpp" | "cu" | "cuh" | "ino" => Lang::Cpp,
            "java" => Lang::Java,
            "cs" => Lang::CSharp,
            "sh" | "bash" | "zsh" | "ksh" => Lang::Bash,
            "rb" | "rake" | "gemspec" => Lang::Ruby,
            "md" | "markdown" | "mdx" => Lang::Markdown,
            _ => Lang::Other,
        }
    }

    /// The language of a script with no extension, from its `#!` line.
    #[must_use]
    pub fn from_shebang(first_line: &str) -> Lang {
        let Some(rest) = first_line.strip_prefix("#!") else {
            return Lang::Other;
        };
        let mut words = rest.split_whitespace();
        let mut program = words.next().unwrap_or("");
        if program.ends_with("/env") {
            program = words.find(|w| !w.starts_with('-')).unwrap_or("");
        }
        let name = program.rsplit('/').next().unwrap_or("");
        let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        match name {
            "sh" | "bash" | "zsh" | "ksh" | "dash" => Lang::Bash,
            "python" | "pypy" => Lang::Python,
            "node" | "nodejs" | "bun" | "deno" => Lang::JavaScript,
            "ruby" => Lang::Ruby,
            _ => Lang::Other,
        }
    }

    /// The language of `path`, reading the `#!` line of `text` when the name says nothing.
    #[must_use]
    pub fn detect(path: &Path, text: &[u8]) -> Lang {
        let lang = Lang::from_path(path);
        if lang != Lang::Other || path.extension().is_some() {
            return lang;
        }
        let end = memchr::memchr(b'\n', text).unwrap_or(text.len()).min(200);
        text.get(..end)
            .and_then(|line| std::str::from_utf8(line).ok())
            .map_or(Lang::Other, Lang::from_shebang)
    }

    /// True when a grammar parses this language. The others get a heuristic outline.
    #[must_use]
    pub fn has_grammar(self) -> bool {
        !matches!(self, Lang::Markdown | Lang::Other)
    }

    /// The separator between a container and its member in a qualified name.
    #[must_use]
    pub fn separator(self) -> &'static str {
        match self {
            Lang::Rust | Lang::C | Lang::Cpp | Lang::Ruby => "::",
            _ => ".",
        }
    }

    /// A short lower-case name, as the `lang` filter spells it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::Go => "go",
            Lang::Python => "python",
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
            Lang::C => "c",
            Lang::Cpp => "cpp",
            Lang::Java => "java",
            Lang::CSharp => "csharp",
            Lang::Bash => "bash",
            Lang::Ruby => "ruby",
            Lang::Markdown => "markdown",
            Lang::Other => "text",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_and_file_name_pick_the_language() {
        assert_eq!(Lang::from_path(Path::new("a/b.RS")), Lang::Rust);
        assert_eq!(Lang::from_path(Path::new("x.h")), Lang::Cpp);
        assert_eq!(Lang::from_path(Path::new("x.tsx")), Lang::Tsx);
        assert_eq!(Lang::from_path(Path::new("Rakefile")), Lang::Ruby);
        assert_eq!(Lang::from_path(Path::new("notes.txt")), Lang::Other);
    }

    #[test]
    fn shebang_names_the_language_of_a_script_without_extension() {
        assert_eq!(
            Lang::detect(Path::new("run"), b"#!/usr/bin/env bash\necho"),
            Lang::Bash
        );
        assert_eq!(
            Lang::detect(Path::new("run"), b"#!/usr/bin/python3.11\n"),
            Lang::Python
        );
        assert_eq!(
            Lang::detect(Path::new("run"), b"#!/usr/bin/env -S node\n"),
            Lang::JavaScript
        );
        assert_eq!(Lang::detect(Path::new("run"), b"plain text"), Lang::Other);
        // An extension the table does not know stays unknown, whatever the first line says.
        assert_eq!(
            Lang::detect(Path::new("x.dat"), b"#!/bin/sh\n"),
            Lang::Other
        );
    }
}
