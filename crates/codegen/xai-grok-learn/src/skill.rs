//! Installs the skill files that this binary carries.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// The text of the skill file.
pub const SKILL: &str = include_str!("../skill/SKILL.md");

pub(crate) const FILES: &[(&str, &str)] = &[
    ("SKILL.md", include_str!("../skill/SKILL.md")),
    ("signals.md", include_str!("../skill/signals.md")),
    (
        "report-format.md",
        include_str!("../skill/report-format.md"),
    ),
];

/// The `learn-traces` workflow, which reads the files that `grok learn collect` writes.
pub const WORKFLOW: &str = include_str!("../skill/learn-traces.rhai");
pub const WORKFLOW_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/skill/learn-traces.rhai");

/// The checksums of the files this module wrote.
const MANIFEST: &str = "learn-manifest.json";

type Checksums = BTreeMap<String, String>;

fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Writes the skill to `<grok home>/bundled/skills/learn`.
///
/// The first call moves an earlier copy to the trash whole, because the copy
/// that the server published runs helper scripts in an interpreter. A later
/// call updates each file that the user did not edit.
pub fn install_skill(home: &Path) -> Result<()> {
    let bundled = home.join("bundled");
    let dir = bundled.join("skills").join("learn");
    let manifest_path = bundled.join(MANIFEST);
    let written: Option<Checksums> = crate::read_json(&manifest_path)?
        .map(serde_json::from_value)
        .transpose()
        .with_context(|| format!("parse {}", manifest_path.display()))?;
    if written.is_none() {
        let trash = home.join("learn").join("trash");
        std::fs::create_dir_all(&trash)?;
        let workflow = bundled.join("workflows").join("learn-traces.rhai");
        for (from, name) in [
            (&dir, "server-learn-skill"),
            (&workflow, "server-learn-traces.rhai"),
        ] {
            let to = crate::state::free_name(&trash, name);
            match std::fs::rename(from, &to) {
                Ok(()) => {
                    tracing::info!(to = %to.display(), "moved the server copy of /learn to the trash");
                }
                // There is no server copy, or another grok process moved it first.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("move {}", from.display()));
                }
            }
        }
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let written = written.unwrap_or_default();
    let mut next = Checksums::new();
    for (name, content) in FILES {
        let path = dir.join(name);
        let new = checksum(content.as_bytes());
        let current = match std::fs::read(&path) {
            Ok(bytes) => Some(checksum(&bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let recorded = written.get(*name);
        if current.as_ref() == Some(&new) {
            next.insert((*name).to_owned(), new);
            continue;
        }
        if let Some(recorded) = recorded
            && current.as_ref().is_some_and(|current| current != recorded)
        {
            tracing::warn!(path = %path.display(), "the user edited this /learn file, so it stays as it is");
            next.insert((*name).to_owned(), recorded.clone());
            continue;
        }
        std::fs::write(&path, content).with_context(|| format!("write {}", path.display()))?;
        next.insert((*name).to_owned(), new);
    }
    if next != written {
        crate::write_json(&manifest_path, &next)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(home: &Path, name: &str) -> String {
        std::fs::read_to_string(home.join("bundled/skills/learn").join(name)).unwrap()
    }

    #[test]
    fn the_skill_needs_no_interpreter() {
        for (name, content) in FILES {
            let lower = content.to_lowercase();
            for word in ["python", ".py", "node ", "ruby", "perl"] {
                assert!(!lower.contains(word), "{name} names {word:?}");
            }
        }
    }

    /// Clap parses every `grok learn` line in the skill, so a renamed flag fails here.
    #[test]
    fn every_command_in_the_skill_parses() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: crate::LearnArgs,
        }
        let (_, skill) = FILES[0];
        let mut parsed = 0;
        for line in skill.lines() {
            let Some(rest) = line.strip_prefix("\"${GROK_BIN}\" learn ") else {
                continue;
            };
            let words = rest.split_whitespace().map(|word| word.trim_matches('"'));
            let result =
                <Cli as clap::Parser>::try_parse_from(std::iter::once("learn").chain(words));
            if let Err(error) = result {
                panic!("{line}\n{error}");
            }
            parsed += 1;
        }
        assert!(parsed >= 7, "only {parsed} commands were found");
    }

    #[test]
    fn the_first_install_replaces_the_server_copy_and_keeps_it_in_the_trash() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("bundled/skills/learn");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "server").unwrap();
        std::fs::write(dir.join("state.script"), "server").unwrap();

        install_skill(home.path()).unwrap();

        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["SKILL.md", "report-format.md", "signals.md"]);
        assert_eq!(read(home.path(), "SKILL.md"), FILES[0].1);
        let trash = home.path().join("learn/trash/server-learn-skill");
        assert_eq!(
            std::fs::read_to_string(trash.join("SKILL.md")).unwrap(),
            "server"
        );
    }

    #[test]
    fn a_later_install_updates_old_files_and_keeps_edited_ones() {
        let home = tempfile::tempdir().unwrap();
        install_skill(home.path()).unwrap();
        let dir = home.path().join("bundled/skills/learn");
        std::fs::write(dir.join("signals.md"), "my edit").unwrap();
        // An older binary wrote this, and its manifest records it.
        std::fs::write(dir.join("SKILL.md"), "older").unwrap();
        let manifest = home.path().join("bundled").join(MANIFEST);
        let mut recorded: Checksums =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        recorded.insert("SKILL.md".into(), checksum(b"older"));
        crate::write_json(&manifest, &recorded).unwrap();

        install_skill(home.path()).unwrap();
        install_skill(home.path()).unwrap();

        assert_eq!(read(home.path(), "SKILL.md"), FILES[0].1);
        assert_eq!(read(home.path(), "signals.md"), "my edit");
    }
}
