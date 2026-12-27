// Seeds the GROK_HOME that `scripts/bench-startup.sh` times a `--continue`
// boot from.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use xai_grok_pager_pty_harness::{ContentController, PtyExitPoll, PtyHarness};

const WELCOME_SENTINEL: &str = "Quit";
const CTRL_Q: &[u8] = b"\x11";
const EXIT_WAIT: Duration = Duration::from_secs(60);
/// The shell's per-session summary file, the one `--continue` lists.
const SUMMARY_FILE: &str = "summary.json";

#[derive(Parser, Debug)]
#[command(
    about = "Seed a session with real turns and copy its GROK_HOME out, for a timed --continue boot.",
    long_about = None
)]
struct Args {
    /// Pager binary that drives the seed turns.
    #[arg(long)]
    binary: PathBuf,
    /// Workspace the session belongs to. The timed `--continue` boot must start here.
    #[arg(long)]
    cwd: PathBuf,
    /// Empty or missing directory that receives the seeded GROK_HOME.
    #[arg(long)]
    grok_home_out: PathBuf,
    #[arg(long, default_value_t = 50)]
    rows: u16,
    #[arg(long, default_value_t = 120)]
    cols: u16,
    #[arg(long, default_value_t = 12)]
    seed_turns: usize,
    /// Words per seeded agent response; the knob that sets the resume log size.
    #[arg(long, default_value_t = 400)]
    seed_response_words: usize,
    /// Deadline for each wait (welcome, turn idle, the seeded summary on disk).
    #[arg(long, default_value_t = 120_000)]
    timeout_ms: u64,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.grok_home_out.exists()
        && std::fs::read_dir(&args.grok_home_out)
            .with_context(|| format!("read {}", args.grok_home_out.display()))?
            .next()
            .is_some()
    {
        bail!("{} is not empty", args.grok_home_out.display());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("build seeder runtime")?;
    runtime.block_on(run(&args))
}

async fn run(args: &Args) -> Result<()> {
    let content = ContentController::start()
        .await
        .context("start mock inference server")?;
    let timeout = Duration::from_millis(args.timeout_ms);
    seed_session(args, &content, timeout).context("seed the session to resume")?;
    // A quiet pty is not proof that the pager wrote anything.
    let grok_home = content.sandbox().grok_home().to_path_buf();
    let seeded = seeded_session(&grok_home, &args.cwd, timeout)
        .context("the seeding pager wrote a session for the timed boot")?;
    // The sandbox is removed when `content` drops, so copy it out first.
    copy_dir(&grok_home, &args.grok_home_out).context("copy the seeded GROK_HOME out")?;
    let copied = seeded_session(&args.grok_home_out, &args.cwd, Duration::ZERO)
        .context("the copied GROK_HOME holds the session the timed boot resumes")?;
    if copied != seeded {
        bail!(
            "the copy of {} holds session {copied}, not the seeded {seeded}",
            args.grok_home_out.display()
        );
    }
    eprintln!(
        "seeded {} turns into {} (session {seeded})",
        args.seed_turns,
        args.grok_home_out.display()
    );
    Ok(())
}

/// The id of the session in `grok_home` whose `summary.json` belongs to `cwd` and records a
/// message, once one appears within `timeout`.
///
/// [`PtyHarness::wait_for_turn_idle`] reads the screen, so a pager that never opened a session
/// still reports every turn as settled; the store is the only honest witness.
fn seeded_session(grok_home: &Path, cwd: &Path, timeout: Duration) -> Result<String> {
    let deadline = std::time::Instant::now().checked_add(timeout);
    loop {
        match seeded_session_now(grok_home, cwd) {
            Ok(Some(id)) => return Ok(id),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
        if deadline.is_none_or(|deadline| std::time::Instant::now() >= deadline) {
            bail!(
                "no summary under {} records a message for {}",
                grok_home.join("sessions").display(),
                cwd.display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A session id under `grok_home/sessions` whose summary is for `cwd` and records a message.
fn seeded_session_now(grok_home: &Path, cwd: &Path) -> Result<Option<String>> {
    let sessions = grok_home.join("sessions");
    let buckets = match std::fs::read_dir(&sessions) {
        Ok(buckets) => buckets,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(anyhow::Error::new(error)
                .context(format!("read {}", sessions.display())));
        }
    };
    let mut found: Option<String> = None;
    for bucket in buckets {
        let bucket = bucket.with_context(|| format!("read {}", sessions.display()))?;
        if !bucket.file_type()?.is_dir() {
            continue;
        }
        for session in std::fs::read_dir(bucket.path())? {
            let summary_path = session?.path().join(SUMMARY_FILE);
            let Ok(bytes) = std::fs::read(&summary_path) else {
                continue;
            };
            let Ok(summary) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            let info = summary.get("info");
            let recorded = info
                .and_then(|info| info.get("cwd"))
                .and_then(serde_json::Value::as_str);
            let messages = summary
                .get("num_messages")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if messages == 0 || !recorded.is_some_and(|recorded| same_dir(recorded, cwd)) {
                continue;
            }
            if let Some(id) = info
                .and_then(|info| info.get("id"))
                .and_then(serde_json::Value::as_str)
            {
                found = Some(id.to_owned());
            }
        }
    }
    Ok(found)
}

/// Whether a summary's recorded cwd is the directory the timed boot resumes in.
fn same_dir(recorded: &str, cwd: &Path) -> bool {
    let recorded = Path::new(recorded);
    if recorded == cwd {
        return true;
    }
    match (std::fs::canonicalize(recorded), std::fs::canonicalize(cwd)) {
        (Ok(recorded), Ok(cwd)) => recorded == cwd,
        _ => false,
    }
}

fn seed_session(args: &Args, content: &ContentController, timeout: Duration) -> Result<()> {
    let mut seeder = PtyHarness::spawn_with_content_in_dir(
        &args.binary,
        args.rows,
        args.cols,
        content,
        &[],
        Some(&args.cwd),
    )
    .context("spawn the seeding pager")?;
    seeder
        .wait_for_text(WELCOME_SENTINEL, timeout)
        .context("seeding pager reached the welcome screen")?;

    for turn in 0..args.seed_turns {
        content.set_response(seed_response(turn, args.seed_response_words));
        seeder
            .inject_keys(format!("seed turn {turn}\r").as_bytes())
            .with_context(|| format!("submit seed turn {turn}"))?;
        let last_word = format!("t{turn}w{}", args.seed_response_words.saturating_sub(1));
        seeder
            .wait_for_text(&last_word, timeout)
            .with_context(|| format!("seed turn {turn} response rendered"))?;
        seeder
            .wait_for_turn_idle(timeout)
            .with_context(|| format!("seed turn {turn} settled"))?;
    }
    quit_pager(&mut seeder).context("quit the seeding pager")
}

fn quit_pager(harness: &mut PtyHarness) -> Result<()> {
    harness.inject_keys(CTRL_Q)?;
    harness.update(Duration::from_millis(200));
    harness.inject_keys(CTRL_Q)?;
    match harness.wait_exit_code(EXIT_WAIT)? {
        PtyExitPoll::Running => harness.quit(),
        PtyExitPoll::Exited(_) | PtyExitPoll::PendingStatus => Ok(()),
    }
}

// Every word is unique to its turn, so no turns replay the same text.
fn seed_response(turn: usize, words: usize) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(words * 10);
    for word in 0..words {
        if word > 0 {
            text.push(' ');
        }
        let _ = write!(text, "t{turn}w{word}");
    }
    text
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copy {}", entry.path().display()))?;
        }
    }
    Ok(())
}
