use super::*;

const NOW: Limits = Limits {
    timeout: Duration::ZERO,
    stall: Duration::from_secs(3600),
    poll: Duration::ZERO,
};

struct Fixture {
    dir: tempfile::TempDir,
    run: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("learn/runs/r1");
        std::fs::create_dir_all(run.join("reduce")).unwrap();
        Self { dir, run }
    }

    fn home(&self) -> &Path {
        self.dir.path()
    }

    fn report(&self) {
        std::fs::write(self.run.join("report.md"), "r").unwrap();
        std::fs::write(self.run.join("actions.json"), "{}").unwrap();
    }

    fn recorded(&self) -> Status {
        load(self.home()).unwrap().pending.unwrap().status
    }

    fn wait_for_workflow(&self, status: &str) -> (i32, Value) {
        let file = self.home().join("workflow.json");
        let state = json!({ "state": { "status": status, "pause_message": "no balance" } });
        std::fs::write(&file, state.to_string()).unwrap();
        wait(self.home(), &self.run, Some(&file), &NOW).unwrap()
    }

    fn trash(&self, path: &Path) -> Result<i32> {
        let args = TrashArgs {
            run_dir: self.run.clone(),
            paths: vec![path.to_path_buf()],
        };
        trash(self.home(), &args)
    }
}

#[test]
fn a_run_is_pending_until_it_is_done() {
    let f = Fixture::new();
    assert_eq!(status(f.home()).unwrap(), 0);
    mark(f.home(), &f.run, Status::Running, Notes::default()).unwrap();
    assert_eq!(status(f.home()).unwrap(), PENDING_EXIT);
    f.report();
    assert_eq!(status(f.home()).unwrap(), PENDING_EXIT);
    assert_eq!(f.recorded(), Status::ReportReady);
    assert!(last_completed(f.home()).unwrap().is_none());
    mark(f.home(), &f.run, Status::Done, Notes::default()).unwrap();
    assert_eq!(status(f.home()).unwrap(), 0);
    assert!(last_completed(f.home()).unwrap().is_some());
}

#[test]
fn a_malformed_state_file_is_an_error() {
    let f = Fixture::new();
    std::fs::write(state_path(f.home()), "{").unwrap();
    assert!(status(f.home()).is_err());
}

#[test]
fn wait_returns_when_the_report_exists() {
    let f = Fixture::new();
    f.report();
    let (code, last) = wait(f.home(), &f.run, None, &NOW).unwrap();
    assert_eq!((code, &last["status"]), (0, &json!("report_ready")));
    assert_eq!(f.recorded(), Status::ReportReady);
}

#[test]
fn wait_tells_a_held_workflow_from_an_ended_one() {
    let f = Fixture::new();
    std::fs::write(f.run.join("reduce/r1-0000.md"), "s").unwrap();
    let (code, last) = f.wait_for_workflow("infra_paused");
    assert_eq!((code, f.recorded()), (6, Status::Held));
    assert_eq!(last["detail"], "infra_paused: no balance");
    let (code, last) = f.wait_for_workflow("failed");
    assert_eq!((code, f.recorded()), (7, Status::WorkflowEnded));
    assert_eq!(last["synthesis"], json!(f.run.join("reduce/r1-0000.md")));
    assert_eq!(f.wait_for_workflow("active").0, 2);
}

#[test]
fn wait_stops_when_no_file_changes() {
    let f = Fixture::new();
    let limits = Limits {
        timeout: Duration::from_secs(60),
        stall: Duration::ZERO,
        poll: Duration::ZERO,
    };
    let (code, _) = wait(f.home(), &f.run, None, &limits).unwrap();
    assert_eq!((code, f.recorded()), (4, Status::Stalled));
}

#[test]
fn trash_moves_a_skill_only_after_the_report() {
    let f = Fixture::new();
    let skill = f.home().join("skills/old");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "x").unwrap();
    assert!(f.trash(&skill).is_err());
    f.report();
    f.trash(&skill).unwrap();
    assert!(!skill.exists());
    let moved = f.home().join("learn/trash/r1/old/SKILL.md");
    assert_eq!(std::fs::read_to_string(moved).unwrap(), "x");
}

#[test]
fn trash_refuses_everything_else() {
    let f = Fixture::new();
    f.report();
    let config = f.home().join("config.json");
    std::fs::write(&config, "{}").unwrap();
    std::fs::create_dir_all(f.home().join("skills")).unwrap();
    std::fs::create_dir_all(f.home().join("bundled/skills/design")).unwrap();
    for path in [
        "config.json",
        "skills",
        "bundled/skills/design",
        "learn/runs/r1",
    ] {
        let path = f.home().join(path);
        assert!(f.trash(&path).is_err(), "{}", path.display());
        assert!(path.exists());
    }
}

#[test]
fn each_decision_is_one_line_of_the_ledger() {
    let f = Fixture::new();
    for id in ["A1", "A2"] {
        let args = DecideArgs {
            run_dir: f.run.clone(),
            id: id.into(),
            kind: "skill".into(),
            action: "delete".into(),
            target: "old".into(),
            path: "p".into(),
            decision: Decision::Deferred,
            undo: None,
        };
        decide(f.home(), &args).unwrap();
    }
    let text = std::fs::read_to_string(ledger(f.home())).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        (&lines[1]["id"], &lines[1]["decision"]),
        (&json!("A2"), &json!("deferred"))
    );
}
