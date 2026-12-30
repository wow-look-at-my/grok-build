// collect_tests.rs holds Home.

use super::*;

/// A grok home with sessions, skills, a plugin and a config.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        home.write("sessions/.keep", "");
        home
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn session(&self, id: &str, summary: Value, items: &[Value]) {
        let mut full = json!({
            "info": { "id": id, "cwd": "/work/app" },
            "updated_at": Utc::now().to_rfc3339(),
        });
        full.as_object_mut()
            .unwrap()
            .extend(summary.as_object().unwrap().clone());
        let lines: Vec<String> = items.iter().map(Value::to_string).collect();
        self.write(
            &format!("sessions/app/{id}/summary.json"),
            &full.to_string(),
        );
        self.write(
            &format!("sessions/app/{id}/chat_history.jsonl"),
            &lines.join("\n"),
        );
    }

    fn collect(&self, args: CollectArgs) -> Run {
        let out = self.path().join("out");
        let args = CollectArgs {
            batch: 10,
            out: Some(out.clone()),
            ..args
        };
        assert_eq!(run(self.path(), &args).unwrap(), 0);
        Run(out)
    }
}

struct Run(PathBuf);

impl Run {
    fn json(&self, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.0.join(name)).unwrap()).unwrap()
    }

    fn item(&self, kind: &str, name: &str) -> Value {
        self.json("usage.json")["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == kind && item["name"] == name)
            .unwrap_or_else(|| panic!("no {kind} {name}"))
            .clone()
    }
}

fn prompt(text: &str) -> Value {
    json!({ "type": "user", "content": [{ "type": "text", "text": format!("<user_query>\n{text}\n</user_query>") }] })
}

fn call(name: &str, arguments: Value) -> Value {
    json!({ "type": "assistant", "content": "", "tool_calls": [{ "id": "c", "name": name, "arguments": arguments.to_string() }] })
}

#[test]
fn only_sessions_a_person_sat_at_are_kept() {
    let home = Home::new();
    let work = [prompt("please fix the login test")];
    home.session("real", json!({}), &work);
    home.session("child", json!({ "session_kind": "subagent_fork" }), &work);
    home.session("bot", json!({ "session_kind": "headless" }), &work);
    home.session("scratch", json!({ "info": { "cwd": "/tmp/x" } }), &work);
    home.session("smoke", json!({}), &[prompt("hi")]);
    let reminder = json!({ "type": "user", "synthetic_reason": "system_reminder", "content": work[0]["content"] });
    home.session("silent", json!({}), &[reminder]);
    home.write("sessions/app/broken/summary.json", "{");
    home.write("sessions/app/empty/chat_history.jsonl", "");

    let manifest = home
        .collect(CollectArgs {
            exclude_subagents: true,
            exclude_headless: true,
            ..CollectArgs::default()
        })
        .json("manifest.json");

    assert_eq!(manifest["sessions_seen"], 8);
    assert_eq!(manifest["kept"][0]["id"], "real");
    assert_eq!(
        manifest["dropped"],
        json!({
            "subagent": 1, "headless": 1, "excluded_cwd": 1, "smoke_test": 1,
            "no_human_turns": 1, "summary_unreadable": 1, "no_summary": 1,
        })
    );
    assert_eq!(manifest["disuse_evidence"]["sufficient"], false);
}

#[test]
fn subagent_and_headless_sessions_are_kept_by_default() {
    let home = Home::new();
    let work = [prompt("please fix the login test")];
    let calls = [call(
        "read_file",
        json!({ "target_file": "/work/app/a.rs" }),
    )];
    home.session("real", json!({}), &work);
    home.session("child", json!({ "session_kind": "subagent_fork" }), &work);
    home.session("briefed", json!({ "session_kind": "subagent" }), &calls);
    home.session("bot", json!({ "session_kind": "headless" }), &work);
    home.session("nothing", json!({ "session_kind": "subagent" }), &[]);

    let run = home.collect(CollectArgs::default());
    let manifest = run.json("manifest.json");

    let mut kept: Vec<&str> = manifest["kept"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    kept.sort_unstable();
    assert_eq!(kept, ["bot", "briefed", "child", "real"]);
    assert_eq!(manifest["dropped"], json!({ "empty_trace": 1 }));
    let phrases = run.json("phrases.json").to_string();
    assert!(
        !phrases.contains("child") && !phrases.contains("bot"),
        "{phrases}"
    );
}

#[test]
fn a_record_holds_the_prompts_and_the_tools_and_no_secret() {
    let home = Home::new();
    let key = format!("sk-{}", "a1b2c3d4e5".repeat(3));
    let mut correction = prompt("no, use /ship");
    correction["synthetic_reason"] = json!("interjection");
    home.session(
        "one",
        json!({ "git_root_dir": "/work/app" }),
        &[
            prompt(&format!("deploy with {key}")),
            call("use_tool", json!({ "tool_name": "linear__list_issues" })),
            call(
                "read_file",
                json!({ "target_file": "/home/u/.grok/skills/ship/SKILL.md" }),
            ),
            call("skill", json!({ "skill": "user:ship" })),
            call(
                "search_replace",
                json!({ "file_path": "/work/app/src/web/a.rs" }),
            ),
            correction,
            prompt("The user invoked `/feedback` with a report"),
        ],
    );

    let run = home.collect(CollectArgs::default());
    let text = std::fs::read_to_string(run.0.join("sessions/0000-one.json")).unwrap();
    let record: Value = serde_json::from_str(&text).unwrap();

    assert!(!text.contains(&key));
    assert_eq!(record["turns"].as_array().unwrap().len(), 2);
    assert_eq!(record["turns"][1], "no, use /ship");
    assert_eq!(record["dropped_turns"], 1);
    assert_eq!(record["slash_commands"], json!({ "ship": 1 }));
    assert_eq!(record["skills_loaded"], json!({ "ship": 2 }));
    assert_eq!(record["mcp_servers_used"], json!({ "linear": 1 }));
    assert_eq!(record["top_dirs_touched"], json!({ "src/web": 1 }));
}

/// The config is `config.json`, so its section names go through the config layout.
#[test]
fn surfaces_and_their_use_come_from_the_json_config() {
    let home = Home::new();
    let skill = |name: &str, body: &str| format!("---\nname: {name}\ndescription: d\n---\n{body}");
    home.write("skills/ship/SKILL.md", &skill("ship", "Then run /check."));
    home.write("skills/check/SKILL.md", &skill("check", ""));
    home.write("skills/off/SKILL.md", &skill("off", ""));
    home.write("bundled/skills/design/SKILL.md", &skill("design", ""));
    let plugins = home.path().join("installed-plugins");
    home.write(
        "installed-plugins/kit/a/skills/lint/SKILL.md",
        &skill("lint", ""),
    );
    home.write(
        "installed-plugins/kit/b/skills/old/SKILL.md",
        &skill("old", ""),
    );
    home.write(
        "installed-plugins/registry.json",
        &json!({ "version": 1, "repos": { "kit": {
            "path": plugins.join("kit"),
            "plugins": { "a": { "subdir": "a" }, "b": { "subdir": "b" } },
        } } })
        .to_string(),
    );
    home.write(
        "config.json",
        &json!({
            "extensions": {
                "plugins": { "enabled": ["gone"], "disabled": ["user/0a1b2c3d/b"] },
                "skills": { "disabled": ["off"] },
            },
            "mcp": { "servers": { "linear": { "command": "x" } } },
        })
        .to_string(),
    );
    home.write("slash-mru.json", r#"{"by_command": {"check": 1}}"#);
    home.session(
        "one",
        json!({}),
        &[
            prompt("run /ship and /unknown now"),
            call("use_tool", json!({ "tool_name": "gateway__search" })),
        ],
    );

    let run = home.collect(CollectArgs::default());
    let (usage, surfaces) = (run.json("usage.json"), run.json("surfaces.json"));

    assert_eq!(run.item("skill", "ship")["count"], 1);
    assert_eq!(run.item("skill", "check")["referenced_by"], json!(["ship"]));
    assert_eq!(run.item("skill", "design")["protected"], "bundled");
    assert_eq!(run.item("skill", "lint")["loaded"], true);
    assert_eq!(run.item("skill", "old")["loaded"], false);
    assert_eq!(run.item("mcp", "linear")["count"], 0);
    // `check` is in the slash menu history, and `off` and `old` do not load.
    assert_eq!(usage["unused_loaded_skills"], json!(["design", "lint"]));
    assert_eq!(
        usage["slash_commands_with_no_loaded_skill"],
        json!({ "unknown": 1 })
    );
    assert_eq!(
        usage["mcp_servers_used_but_not_in_local_config"],
        json!({ "gateway": 1 })
    );
    assert_eq!(
        surfaces["plugins_enabled_but_not_installed"],
        json!(["gone"])
    );
}

#[test]
fn an_unreadable_config_stops_the_run() {
    let home = Home::new();
    home.write("config.json", "{");
    home.session("one", json!({}), &[prompt("please fix the login test")]);
    let args = CollectArgs {
        batch: 10,
        out: Some(home.path().join("out")),
        ..CollectArgs::default()
    };
    let error = format!("{:#}", run(home.path(), &args).unwrap_err());
    assert!(error.contains("config.json"), "{error}");
}

#[test]
fn since_last_counts_from_the_last_completed_run() {
    let home = Home::new();
    let old = json!({ "updated_at": "2020-01-01T00:00:00Z" });
    home.session("old", old, &[prompt("please fix the login test")]);
    let run_dir = home.path().join("before");
    state::mark(
        home.path(),
        &run_dir,
        state::Status::Done,
        state::Notes::default(),
    )
    .unwrap();
    let later = (Utc::now() + Duration::hours(1)).to_rfc3339();
    home.session(
        "new",
        json!({ "updated_at": later }),
        &[prompt("please fix the other test")],
    );

    let manifest = home
        .collect(CollectArgs {
            since_last: true,
            ..CollectArgs::default()
        })
        .json("manifest.json");

    assert_eq!(manifest["sessions_kept"], 1);
    assert_eq!(manifest["kept"][0]["id"], "new");
}

#[test]
fn old_runs_go_and_other_directories_stay() {
    let home = Home::new();
    for name in ["20200101-000000", "20991231-000000", "notes"] {
        home.write(&format!("learn/runs/{name}/report.md"), "");
    }
    let runs = home.path().join("learn/runs");
    prune_old_runs(&runs, Utc::now()).unwrap();
    let left = subdirectories(&runs).unwrap();
    assert_eq!(left, [runs.join("20991231-000000"), runs.join("notes")]);
}
