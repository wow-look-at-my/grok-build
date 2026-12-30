use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::v2::V2MemoryScope;
use crate::{
    ExportOptions, ImportOptions, ensure_scope_initialized, export_scopes, import_scopes,
    scope_names,
};

const SCOPE: &str = "workspaces/ws";

struct Host {
    _temp: TempDir,
    root: PathBuf,
}

impl Host {
    fn empty() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("memory-v2");
        std::fs::create_dir_all(root.join("workspaces")).unwrap();
        ensure_scope_initialized(&root, &root.join("global"), V2MemoryScope::Global).unwrap();
        Self { _temp: temp, root }
    }

    fn new() -> Self {
        let host = Self::empty();
        ensure_scope_initialized(&host.root, &host.scope(), V2MemoryScope::Workspace).unwrap();
        host
    }

    fn scope(&self) -> PathBuf {
        self.root.join(SCOPE)
    }

    fn add(&self, text: &str, now: i64) -> FactEditOutcome {
        add_fact(
            &self.scope(),
            &NewFact {
                topic: "build",
                title: Some("Build"),
                section: "Commands",
                text,
                source: Some("learn:run-1"),
            },
            now,
        )
        .unwrap()
    }

    fn topic(&self) -> String {
        std::fs::read_to_string(self.scope().join("topics/build.md")).unwrap_or_default()
    }

    fn live(&self) -> Vec<String> {
        list_facts(&self.scope(), None, false, 0)
            .unwrap()
            .into_iter()
            .flat_map(|topic| topic.sections)
            .flat_map(|section| section.facts)
            .map(|fact| fact.statement)
            .collect()
    }

    fn export(&self, out: &Path, now: i64) {
        export_scopes(
            &self.root,
            out,
            &ExportOptions {
                topics_only: true,
                scopes: vec!["workspace:ws".to_owned()],
            },
            now,
        )
        .unwrap();
    }

    fn merge(&self, from: &Path, now: i64) -> Vec<crate::ImportedScope> {
        import_scopes(
            &self.root,
            from,
            &ImportOptions {
                topics_only: true,
                merge: true,
                create_missing_scopes: true,
                scopes: Vec::new(),
            },
            now,
        )
        .unwrap()
    }
}

#[test]
fn a_direct_edit_changes_the_rows_and_draws_the_topic() {
    let host = Host::new();
    let first = host.add("`cargo check` compiles one crate.", 100);
    assert_eq!(first.topic, "build");
    assert_eq!(first.superseded_id, None);
    assert_eq!(
        first.rendered_path.as_deref(),
        Some(host.scope().join("topics/build.md").as_path())
    );
    assert_eq!(
        host.topic(),
        "# Build\n\n## Commands\n- `cargo check` compiles one crate.\n"
    );
    assert_eq!(
        host.add("`cargo  CHECK` compiles one crate.", 110).fact_id,
        first.fact_id,
        "a fact that the topic states is not added again"
    );

    let replaced = replace_fact(
        &host.scope(),
        first.fact_id,
        "`cargo check -p` compiles one crate.",
        None,
        120,
    )
    .unwrap();
    assert_eq!(replaced.superseded_id, Some(first.fact_id));
    assert_eq!(
        host.topic(),
        "# Build\n\n## Commands\n- `cargo check -p` compiles one crate.\n"
    );

    let retired = retire_fact_by_id(
        &host.scope(),
        replaced.fact_id,
        Some("out of date"),
        None,
        130,
    )
    .unwrap();
    assert_eq!(retired.rendered_path, None);
    assert!(!host.scope().join("topics/build.md").exists());
    assert!(host.live().is_empty());

    let restored = restore_fact(&host.scope(), replaced.fact_id, None, 140).unwrap();
    assert_eq!(restored.superseded_id, Some(replaced.fact_id));
    assert_eq!(host.live(), ["`cargo check -p` compiles one crate."]);

    let listed = list_facts(&host.scope(), Some("build"), true, 150).unwrap();
    let facts = &listed[0].sections[0].facts;
    assert_eq!(facts.len(), 3);
    assert_eq!(
        facts
            .iter()
            .filter(|fact| fact.retired_at.is_some())
            .count(),
        2
    );
    assert_eq!(listed[0].path.as_deref(), Some("topics/build.md"));
    assert_eq!(
        facts[0].statement_key,
        statement_key_hash("`CARGO check`  compiles one crate.")
    );

    assert!(retire_fact_by_id(&host.scope(), 999, None, None, 160).is_err());
    assert!(
        replace_fact(&host.scope(), first.fact_id, "New text.", None, 170).is_err(),
        "a retired fact takes no new text"
    );
}

#[test]
fn a_statement_key_is_the_sha256_of_the_folded_statement() {
    assert_eq!(
        statement_key_hash("  Hello   World "),
        "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
    );
}

#[test]
fn a_merge_adds_what_the_tree_states_and_retires_what_it_lists() {
    let a = Host::new();
    let b = Host::empty();
    let tree = a.root.join("tree");
    let one = a.add("The linker is mold.", 100);
    a.add("The tests run under nextest.", 100);
    a.export(&tree, 150);
    assert!(tree.join(SCOPE).join("tombstones.json").is_file());
    assert!(!tree.join(SCOPE).join("observations").exists());
    assert!(!tree.join("global").exists());

    let imported = b.merge(&tree, 200);
    assert_eq!(imported.len(), 1);
    assert!(imported[0].created);
    assert_eq!(imported[0].facts_added, 2);
    assert_eq!(b.topic(), a.topic());

    b.add("The cache is sccache.", 250);
    retire_fact_by_id(&a.scope(), one.fact_id, None, None, 300).unwrap();
    a.export(&tree, 350);
    let imported = b.merge(&tree, 400);
    assert_eq!(imported[0].facts_added, 0);
    assert_eq!(imported[0].facts_retired, 1);
    assert_eq!(
        b.live(),
        ["The tests run under nextest.", "The cache is sccache."]
    );

    // The tree of B still lacks the retired fact, so A keeps it retired and takes the new one.
    let back = b.root.join("tree");
    b.export(&back, 450);
    a.merge(&back, 460);
    assert_eq!(
        a.live(),
        ["The tests run under nextest.", "The cache is sccache."]
    );

    // B states the fact again after the retirement, so A takes it back.
    let retired = list_facts(&b.scope(), None, true, 470)
        .unwrap()
        .into_iter()
        .flat_map(|topic| topic.sections)
        .flat_map(|section| section.facts)
        .find(|fact| fact.retired_at.is_some())
        .unwrap();
    restore_fact(&b.scope(), retired.id, None, 500).unwrap();
    b.export(&back, 550);
    a.merge(&back, 600);
    assert!(a.live().contains(&"The linker is mold.".to_owned()));
    assert_eq!(a.live().len(), 3);
}

#[test]
fn an_import_without_create_skips_a_scope_that_is_not_there() {
    let a = Host::new();
    let b = Host::empty();
    let tree = a.root.join("tree");
    a.add("The linker is mold.", 100);
    a.export(&tree, 150);
    let imported = import_scopes(
        &b.root,
        &tree,
        &ImportOptions {
            merge: true,
            ..ImportOptions::default()
        },
        200,
    )
    .unwrap();
    assert!(imported.is_empty());
    assert!(!b.scope().exists());
}

#[test]
fn a_scope_name_is_global_or_one_workspace() {
    assert_eq!(
        scope_names(&["global".to_owned(), "workspace:ws".to_owned()]).unwrap(),
        ["global", SCOPE]
    );
    assert!(scope_names(&["workspace:../x".to_owned()]).is_err());
    assert!(scope_names(&["other".to_owned()]).is_err());
    let host = Host::new();
    let missing = export_scopes(
        &host.root,
        &host.root.join("tree"),
        &ExportOptions {
            topics_only: true,
            scopes: vec!["workspace:none".to_owned()],
        },
        100,
    );
    assert!(missing.is_err());
}
