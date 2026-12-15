//! The ahead and behind counts between commits.

use std::collections::{BinaryHeap, HashMap};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use gix::revwalk::graph::Commit;

/// The most commits one count reads. A count that needs more gives [`AheadBehind::OverBudget`].
pub const COMMIT_BUDGET: usize = 2_000_000;

/// The divergence between a local commit and its upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AheadBehind {
    /// The commits only the local commit reaches, and the commits only the upstream reaches.
    Counted { ahead: usize, behind: usize },
    /// The count stopped at the commit budget. The counts are not known.
    OverBudget,
}

impl AheadBehind {
    /// `(ahead, behind)`, or `None` for a count that stopped at the budget.
    pub fn counts(self) -> Option<(usize, usize)> {
        match self {
            Self::Counted { ahead, behind } => Some((ahead, behind)),
            Self::OverBudget => None,
        }
    }
}

const LOCAL: u8 = 1;
const UPSTREAM: u8 = 2;
const BOTH: u8 = LOCAL | UPSTREAM;

/// The walk state of one commit.
#[derive(Default, Clone, Copy)]
struct Paint {
    /// `LOCAL`, `UPSTREAM`, or both: each tip that reaches the commit.
    sides: u8,
    queued: bool,
    /// The parents hold the sides of an earlier pop.
    popped: bool,
}

impl Paint {
    /// A live commit can still change a count. The walk ends when the queue
    /// holds none.
    fn is_live(self) -> bool {
        self.queued && (self.sides != BOTH || self.popped)
    }
}

/// Newest first: the generation number, then the commit time.
type Queue = BinaryHeap<(u32, i64, gix::ObjectId)>;

/// Add `sides` to `commit`. Put the commit in the queue when its sides change.
fn paint(
    commit: &mut Commit<Paint>,
    id: gix::ObjectId,
    sides: u8,
    queue: &mut Queue,
    live: &mut usize,
) {
    if commit.data.sides & sides == sides {
        return;
    }
    let was_live = commit.data.is_live();
    commit.data.sides |= sides;
    if !commit.data.queued {
        commit.data.queued = true;
        let generation = commit
            .generation
            .unwrap_or(gix::commitgraph::GENERATION_NUMBER_INFINITY);
        queue.push((generation, commit.commit_time, id));
    }
    match (was_live, commit.data.is_live()) {
        (false, true) => *live += 1,
        (true, false) => *live -= 1,
        _ => {}
    }
}

#[cfg(test)]
thread_local! {
    /// The walks this thread ran.
    static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count the divergence with one walk that reads at most `budget` commits.
///
/// The walk paints each commit with the tips that reach it, newest commit first.
/// It ends when no commit in the queue can change a count. It keeps the number of
/// such commits, so the end test does not read the queue.
fn count(
    repo: &gix::Repository,
    local: gix::ObjectId,
    upstream: gix::ObjectId,
    budget: usize,
) -> anyhow::Result<AheadBehind> {
    #[cfg(test)]
    WALKS.with(|walks| walks.set(walks.get() + 1));
    if local == upstream {
        return Ok(AheadBehind::Counted {
            ahead: 0,
            behind: 0,
        });
    }
    let cache = repo.commit_graph_if_enabled()?;
    let mut graph = repo.revision_graph::<Commit<Paint>>(cache.as_ref());
    let mut queue = Queue::new();
    let mut live = 0usize;
    for (tip, side) in [(local, LOCAL), (upstream, UPSTREAM)] {
        graph
            .get_or_insert_full_commit(tip, |commit| {
                paint(commit, tip, side, &mut queue, &mut live)
            })?
            .ok_or_else(|| anyhow::anyhow!("commit {tip} is not in the repository"))?;
    }
    while live > 0 {
        let Some((_, _, id)) = queue.pop() else {
            break;
        };
        let Some(commit) = graph.get_mut(&id) else {
            continue;
        };
        if commit.data.is_live() {
            live -= 1;
        }
        commit.data.queued = false;
        commit.data.popped = true;
        let sides = commit.data.sides;
        let parents = commit.parents.clone();
        for parent in parents {
            // A shallow clone does not have the parent. The walk stops there.
            graph.get_or_insert_full_commit(parent, |commit| {
                paint(commit, parent, sides, &mut queue, &mut live)
            })?;
        }
        if graph.len() > budget {
            return Ok(AheadBehind::OverBudget);
        }
    }
    let (mut ahead, mut behind) = (0, 0);
    for commit in graph.detach().into_values() {
        match commit.data.sides {
            LOCAL => ahead += 1,
            UPSTREAM => behind += 1,
            _ => {}
        }
    }
    Ok(AheadBehind::Counted { ahead, behind })
}

/// One repository, its commits, and the change time of its `shallow` file.
type MemoKey = (PathBuf, gix::ObjectId, gix::ObjectId, Option<SystemTime>);

static MEMO: LazyLock<Mutex<HashMap<MemoKey, AheadBehind>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const MEMO_CAP: usize = 64;

/// The commits only `local` reaches and the commits only `upstream` reaches, counted. The
/// result is kept for both commits, so a caller that polls walks the graph one time.
pub fn graph_ahead_behind(
    repo: &gix::Repository,
    local: gix::ObjectId,
    upstream: gix::ObjectId,
) -> anyhow::Result<AheadBehind> {
    let shallow = std::fs::metadata(repo.shallow_file())
        .and_then(|meta| meta.modified())
        .ok();
    let key = (super::common_dir(repo), local, upstream, shallow);
    let known = MEMO.lock().ok().and_then(|memo| memo.get(&key).copied());
    if let Some(known) = known {
        return Ok(known);
    }
    let counted = count(repo, local, upstream, COMMIT_BUDGET)?;
    if counted == AheadBehind::OverBudget {
        tracing::warn!(
            repo = %key.0.display(),
            %local,
            %upstream,
            budget = COMMIT_BUDGET,
            "the ahead/behind count stopped at the commit budget; the counts are not known"
        );
    }
    if let Ok(mut memo) = MEMO.lock() {
        if memo.len() >= MEMO_CAP {
            memo.clear();
        }
        memo.insert(key, counted);
    }
    Ok(counted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// One commit of a `git fast-import` stream. Each commit has its own time, in stream order.
    fn commit(stream: &mut String, time: &mut i64, branch: &str, parents: &[&str]) {
        *time += 1;
        stream.push_str(&format!(
            "commit refs/heads/{branch}\ncommitter t <t@t> {time} +0000\ndata 1\nc\n"
        ));
        for (n, parent) in parents.iter().enumerate() {
            if n > 0 {
                stream.push_str(&format!("merge refs/heads/{parent}\n"));
            } else if *parent != branch {
                stream.push_str(&format!("from refs/heads/{parent}\n"));
            }
        }
        stream.push('\n');
    }

    fn import(stream: &str) -> (tempfile::TempDir, gix::Repository) {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", "-b", "trunk"]);
        let mut child = Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(tmp.path())
            .stdin(Stdio::piped())
            .spawn()
            .expect("git fast-import runs");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success(), "git fast-import failed");
        let repo = crate::git_repo::open(tmp.path()).unwrap();
        (tmp, repo)
    }

    /// A root commit, then `local` commits on `feature` and `upstream` commits on `trunk`.
    fn fork(local: usize, upstream: usize) -> (tempfile::TempDir, gix::Repository) {
        let (mut stream, mut time) = (String::new(), 1_000_000_000);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "feature", &["trunk"]);
        for _ in 1..local {
            commit(&mut stream, &mut time, "feature", &[]);
        }
        for _ in 0..upstream {
            commit(&mut stream, &mut time, "trunk", &[]);
        }
        import(&stream)
    }

    fn tip(repo: &gix::Repository, branch: &str) -> gix::ObjectId {
        repo.find_reference(format!("refs/heads/{branch}").as_str())
            .unwrap()
            .target()
            .try_id()
            .unwrap()
            .to_owned()
    }

    fn walks() -> usize {
        WALKS.with(|walks| walks.get())
    }

    /// What `git rev-list --left-right --count` gives for both branches.
    fn git_counts(dir: &Path, local: &str, upstream: &str) -> AheadBehind {
        let range = format!("{local}...{upstream}");
        let out = git(dir, &["rev-list", "--left-right", "--count", &range]);
        let mut counts = out.split_whitespace().map(|n| n.parse().unwrap());
        AheadBehind::Counted {
            ahead: counts.next().unwrap(),
            behind: counts.next().unwrap(),
        }
    }

    #[test]
    fn a_fork_counts_each_side() {
        let (_tmp, repo) = fork(3, 5);
        let counted = count(&repo, tip(&repo, "feature"), tip(&repo, "trunk"), 1000).unwrap();
        assert_eq!(
            counted,
            AheadBehind::Counted {
                ahead: 3,
                behind: 5
            }
        );
    }

    #[test]
    fn the_counts_match_git_on_a_history_with_merges() {
        let (mut stream, mut time) = (String::new(), 1_000_000_000);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "feature", &["trunk"]);
        commit(&mut stream, &mut time, "side", &["trunk"]);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "side", &[]);
        // Each branch merges the other one, so the history has merge bases.
        commit(&mut stream, &mut time, "feature", &["feature", "side"]);
        commit(&mut stream, &mut time, "trunk", &["trunk", "side"]);
        commit(&mut stream, &mut time, "feature", &[]);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "trunk", &["trunk", "feature"]);
        commit(&mut stream, &mut time, "feature", &[]);
        commit(&mut stream, &mut time, "feature", &[]);
        commit(&mut stream, &mut time, "trunk", &[]);
        let (tmp, repo) = import(&stream);

        for (local, upstream) in [
            ("feature", "trunk"),
            ("trunk", "feature"),
            ("side", "trunk"),
        ] {
            let counted = count(&repo, tip(&repo, local), tip(&repo, upstream), 1000).unwrap();
            assert_eq!(
                counted,
                git_counts(tmp.path(), local, upstream),
                "{local} against {upstream}"
            );
        }
    }

    #[test]
    fn a_commit_older_than_its_parent_is_still_counted_right() {
        // The fork point is newer than each commit after it, so the walk reads it too early.
        let (mut stream, mut time) = (String::new(), 1_000_000_000);
        commit(&mut stream, &mut time, "trunk", &[]);
        time += 10_000;
        commit(&mut stream, &mut time, "trunk", &[]);
        time -= 9_000;
        commit(&mut stream, &mut time, "feature", &["trunk"]);
        commit(&mut stream, &mut time, "feature", &[]);
        time -= 500;
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "trunk", &[]);
        commit(&mut stream, &mut time, "trunk", &[]);
        let (tmp, repo) = import(&stream);

        let counted = count(&repo, tip(&repo, "feature"), tip(&repo, "trunk"), 1000).unwrap();
        assert_eq!(counted, git_counts(tmp.path(), "feature", "trunk"));
        assert_eq!(
            counted,
            AheadBehind::Counted {
                ahead: 2,
                behind: 3
            }
        );
    }

    #[test]
    fn the_same_commit_on_both_sides_has_no_divergence() {
        let (_tmp, repo) = fork(1, 1);
        let trunk = tip(&repo, "trunk");
        assert_eq!(
            count(&repo, trunk, trunk, 1000).unwrap(),
            AheadBehind::Counted {
                ahead: 0,
                behind: 0
            }
        );
    }

    #[test]
    fn a_deep_divergence_stops_at_the_commit_budget() {
        let (_tmp, repo) = fork(3000, 3000);
        let (feature, trunk) = (tip(&repo, "feature"), tip(&repo, "trunk"));
        assert_eq!(
            count(&repo, feature, trunk, 100).unwrap(),
            AheadBehind::OverBudget
        );
        assert_eq!(
            count(&repo, feature, trunk, 10_000).unwrap(),
            AheadBehind::Counted {
                ahead: 3000,
                behind: 3000
            }
        );
    }

    #[test]
    fn a_wide_divergence_is_counted_in_linear_time() {
        // Each side is longer than the square root of the work a quadratic count needs in a minute.
        let (_tmp, repo) = fork(40_000, 40_000);
        let started = std::time::Instant::now();
        let counted = count(
            &repo,
            tip(&repo, "feature"),
            tip(&repo, "trunk"),
            COMMIT_BUDGET,
        );
        assert_eq!(
            counted.unwrap(),
            AheadBehind::Counted {
                ahead: 40_000,
                behind: 40_000
            }
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the count took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn unchanged_commits_are_not_walked_again() {
        let (tmp, repo) = fork(2, 4);
        let (feature, trunk) = (tip(&repo, "feature"), tip(&repo, "trunk"));
        let expected = AheadBehind::Counted {
            ahead: 2,
            behind: 4,
        };

        let before = walks();
        assert_eq!(graph_ahead_behind(&repo, feature, trunk).unwrap(), expected);
        assert_eq!(walks(), before + 1);
        for _ in 0..5 {
            // A poll opens the repository again each time.
            let repo = crate::git_repo::open(tmp.path()).unwrap();
            assert_eq!(graph_ahead_behind(&repo, feature, trunk).unwrap(), expected);
        }
        assert_eq!(walks(), before + 1, "the same two commits walk one time");

        git(tmp.path(), &["commit", "-q", "--allow-empty", "-m", "more"]);
        let trunk = tip(&repo, "trunk");
        assert_eq!(
            graph_ahead_behind(&repo, feature, trunk).unwrap(),
            AheadBehind::Counted {
                ahead: 2,
                behind: 5
            }
        );
        assert_eq!(walks(), before + 2, "a moved ref walks again");
    }

    #[test]
    fn an_over_budget_count_is_kept_too() {
        let (_tmp, repo) = fork(2, 2);
        let (feature, trunk) = (tip(&repo, "feature"), tip(&repo, "trunk"));
        let key = (crate::git_repo::common_dir(&repo), feature, trunk, None);
        MEMO.lock().unwrap().insert(key, AheadBehind::OverBudget);

        let before = walks();
        assert_eq!(
            graph_ahead_behind(&repo, feature, trunk).unwrap(),
            AheadBehind::OverBudget
        );
        assert_eq!(walks(), before, "a kept result starts no walk");
    }
}
