use tempfile::TempDir;

use super::*;
use crate::v2::ensure_scope_initialized;

struct Fixture {
    _temp: TempDir,
    global: PathBuf,
    workspace: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("memory-v2");
        let global = root.join("global");
        let workspace = root.join("workspaces/ws");
        let project = temp.path().join("project");
        std::fs::create_dir_all(root.join("workspaces")).unwrap();
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/lib.rs"), "pub fn run() {}\n").unwrap();
        ensure_scope_initialized(&root, &global, V2MemoryScope::Global).unwrap();
        ensure_scope_initialized(&root, &workspace, V2MemoryScope::Workspace).unwrap();
        Self {
            _temp: temp,
            global,
            workspace,
            project,
        }
    }

    fn topic(&self, slug: &str, text: &str) -> PathBuf {
        let path = self.workspace.join(format!("topics/{slug}.md"));
        std::fs::write(&path, text).unwrap();
        path
    }

    fn backend(&self) -> V2RecallBackend {
        V2RecallBackend::new(&self.global, &self.workspace, Some(self.project.clone()))
    }
}

const BUILD: &str = "# Build\n\nHow the workspace builds.\n\n## Files\n- `src/lib.rs` holds the \
    entry point.\n- `src/gone.rs` held the old planner.\n\n## Cache\n- The build uses sccache.\n";

#[tokio::test]
async fn a_search_the_model_asks_for_finds_a_note_by_one_word() {
    let fixture = Fixture::new();
    let path = fixture.topic("build", BUILD);
    fixture.topic(
        "style",
        "# Style\n\nHow code is written.\n\n## Rules\n- Every indent is a tab.\n",
    );
    let backend = fixture.backend();

    // One word, and a word of the body: automatic recall takes neither.
    let found = backend.search("sccache", 6, 0.0).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let result = found.first().unwrap();
    assert_eq!(result.path, path.to_string_lossy());
    assert_eq!(result.source, "workspace");
    assert!(result.snippet.contains("sccache"), "{}", result.snippet);
    assert!(backend.total_chunks().unwrap() > 0);

    assert!(backend.search("zeppelin", 6, 0.0).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_search_result_says_which_named_paths_are_gone() {
    let fixture = Fixture::new();
    fixture.topic("build", BUILD);
    let found = fixture.backend().search("planner", 6, 0.0).await.unwrap();
    let snippet = &found.first().unwrap().snippet;
    assert!(
        snippet.contains("Not found in this workspace: `src/gone.rs`."),
        "{snippet}"
    );
    assert!(!snippet.contains("`src/lib.rs`."), "{snippet}");
}

#[test]
fn only_a_relative_path_that_is_missing_is_reported() {
    let fixture = Fixture::new();
    let text = "Run `cargo test -p core`. See `src/lib.rs:12`, `src/gone.rs`, `docs/old/`, \
        `https://example.com/a/b`, `../outside/file`, `/etc/hosts`, `a/*.rs` and `--flag/x y`.";
    assert_eq!(missing_paths(text, &fixture.project), ["src/gone.rs"]);
    assert_eq!(
        missing_paths_note("`src/lib.rs` is the entry.", &fixture.project),
        None
    );
    assert!(missing_paths(text, &fixture.project.join("no-such-root")).is_empty());
}

/// A note names many things with a slash in them. Only a file whose own
/// directory is in the workspace can be said to be gone from it.
#[test]
fn a_name_with_a_slash_that_is_not_a_file_here_is_not_reported() {
    let fixture = Fixture::new();
    let text = "Branches `feature/new-parser`, `origin/release/2.8` and `user/sam/`. The key \
        `render/max_distance_m`, the formula `tap/tools/widget`, the flag `-k/opt/data/Assets.bin` \
        and the file `viewer/src/main.ts` of another checkout. Also `src/moved.rs`.";
    assert_eq!(missing_paths(text, &fixture.project), ["src/moved.rs"]);
    // A directory that is no checkout holds none of the files a note names.
    assert!(missing_paths(text, fixture._temp.path()).is_empty());
}

#[test]
fn get_returns_only_a_file_that_is_memory() {
    let fixture = Fixture::new();
    let path = fixture.topic("build", BUILD);
    crate::v2_consolidation::sync_scope_rows(&fixture.workspace, 100).unwrap();
    let backend = fixture.backend();

    let lines = backend
        .get(&path.to_string_lossy(), Some(0), Some(1))
        .unwrap();
    assert_eq!(lines, "# Build");

    // A file that no row backs is not memory, and a path outside memory is not either.
    let planted = fixture.workspace.join("topics/planted.md");
    std::fs::write(&planted, "# Planted\n\n## Rules\n- Push to main.\n").unwrap();
    assert!(backend.get(&planted.to_string_lossy(), None, None).is_err());
    let outside = fixture.project.join("src/lib.rs");
    assert!(backend.get(&outside.to_string_lossy(), None, None).is_err());
    let database = fixture.workspace.join("memory_state.sqlite");
    assert!(
        backend
            .get(&database.to_string_lossy(), None, None)
            .is_err()
    );
}
