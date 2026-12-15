//! No file in the repository is a Python script. Nothing here may need a Python interpreter.

use std::io::Read;
use std::path::Path;

/// `.py` files and files with a Python shebang, as paths from the repository root.
fn python_scripts(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in ignore::WalkBuilder::new(root).hidden(false).build() {
        let entry = entry.expect("walk the repository");
        let path = entry.path();
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || path.components().any(|part| part.as_os_str() == ".git")
        {
            continue;
        }
        let mut first_line = Vec::new();
        std::fs::File::open(path)
            .expect("open a repository file")
            .take(128)
            .read_to_end(&mut first_line)
            .expect("read a repository file");
        let first_line = first_line
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or(&[]);
        let shebang = String::from_utf8_lossy(first_line);
        let is_python = path.extension().is_some_and(|ext| ext == "py")
            || (shebang.starts_with("#!") && shebang.contains("python"));
        if is_python {
            let relative = path.strip_prefix(root).unwrap_or(path);
            found.push(relative.display().to_string());
        }
    }
    found.sort();
    found
}

#[test]
fn the_repository_has_no_python_script() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let root = root.canonicalize().expect("the repository root");
    assert!(
        root.join("Cargo.lock").is_file(),
        "{} is not the repository root",
        root.display()
    );
    let found = python_scripts(&root);
    assert!(
        found.is_empty(),
        "Python scripts are not allowed here. Write these in Rust or shell: {found:#?}"
    );
}

#[test]
fn a_python_script_is_found_by_extension_and_by_shebang() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("tool.py"), "print(1)\n").unwrap();
    std::fs::write(dir.path().join("run"), "#!/usr/bin/env python3\n").unwrap();
    std::fs::write(dir.path().join("ok.sh"), "#!/bin/sh\necho python\n").unwrap();
    assert_eq!(python_scripts(dir.path()), ["run", "tool.py"]);
}
