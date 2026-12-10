//! End to end: the real daemon binary, a fake `hc`, a temporary home.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_herdr-bots");

struct Daemon {
    child: Child,
    root: PathBuf,
    fake: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(tmp: &Path) -> Self {
        Self::start_with(tmp, "")
    }

    fn start_with(tmp: &Path, extra_config: &str) -> Self {
        // `gh = "false"`: triggers fail fast and quietly; these tests are about chat and schedules.
        Self::start_with_gh(tmp, "false", extra_config)
    }

    /// With tests/fake-gh.sh as `gh`, serving the issues in `<tmp>/gh-state`.
    fn start_with_fake_gh(tmp: &Path) -> Self {
        let gh = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-gh.sh");
        Self::start_with_gh(tmp, gh.to_str().unwrap(), "")
    }

    fn start_with_gh(tmp: &Path, gh: &str, extra_config: &str) -> Self {
        let root = tmp.join("home");
        let fake = tmp.join("hc-state");
        std::fs::create_dir_all(&root).unwrap();
        let hc = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-hc.sh");
        std::fs::write(
            root.join("config.toml"),
            format!(
                "hc = \"{}\"\ngh = \"{gh}\"\npoll_seconds = 3600\n{extra_config}",
                hc.display()
            ),
        )
        .unwrap();
        let child = Command::new(BIN)
            .arg("daemon")
            .env("HERDR_BOTS_HOME", &root)
            .env("FAKE_HC_DIR", &fake)
            .env("FAKE_GH_DIR", tmp.join("gh-state"))
            .env("HERDR_BOTS_BIN", BIN)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let d = Self { child, root, fake };
        d.until("daemon socket", || d.cli(&["status", "--json"]).is_ok());
        d
    }

    fn cli(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new(BIN)
            .args(args)
            .env("HERDR_BOTS_HOME", &self.root)
            .output()
            .unwrap();
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    fn status(&self) -> Value {
        serde_json::from_str(&self.cli(&["status", "--json"]).unwrap()).unwrap()
    }

    fn item(&self, id: i64) -> Value {
        self.status()["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn until(&self, what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("timed out waiting for {what}");
    }
}

#[test]
fn chat_turn_runs_and_collects_the_outbox() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "echo"]).unwrap();
    d.until("bot loaded", || {
        d.status()["bots"].as_array().is_some_and(|b| b.len() == 1)
    });
    let home = d.root.join("bots/echo");
    assert!(
        home.join("HERDR-BOTS.md").is_file(),
        "rules written on load"
    );

    let filed: Value =
        serde_json::from_str(&d.cli(&["ask", "echo", "hello there"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    d.until("item done", || d.item(id)["status"] == "done");
    assert_eq!(
        d.item(id)["reply"].as_str().unwrap().trim(),
        format!("fake reply {id}")
    );

    // The agent was started in the bot's home with full-access flags, then given the message.
    let term = d.fake.join("bot-echo");
    assert_eq!(
        std::fs::read_to_string(term.join("cwd")).unwrap(),
        home.to_string_lossy()
    );
    assert!(
        std::fs::read_to_string(term.join("argv"))
            .unwrap()
            .contains("claude --dangerously-skip-permissions")
    );
    assert!(
        std::fs::read_to_string(term.join("log"))
            .unwrap()
            .contains("[herdr-bots item #")
    );

    // status.json for the panel follows.
    let snap = d.root.join("state/status.json");
    d.until("status.json", || {
        std::fs::read_to_string(&snap).is_ok_and(|s| s.contains("\"done\""))
    });
}

#[test]
fn needs_you_then_answer_reruns_the_item() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "ops"]).unwrap();
    d.until("bot loaded", || {
        !d.status()["bots"].as_array().unwrap().is_empty()
    });

    // Paused: the item is filed but no turn runs.
    d.cli(&["pause", "ops"]).unwrap();
    let filed: Value =
        serde_json::from_str(&d.cli(&["ask", "ops", "ASKME deploy"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(d.item(id)["status"], "planned");
    // planned -> needs_you is refused: a bot only asks during its turn.
    assert!(d.cli(&["needs-you", &id.to_string(), "?"]).is_err());

    // Resumed: the fake bot asks a question instead of answering.
    d.cli(&["resume", "ops"]).unwrap();
    d.until("question", || d.item(id)["status"] == "needs_you");
    assert_eq!(d.item(id)["question"], "which env?");

    // My answer goes back to the same item and a second turn finishes it.
    d.cli(&["ask", "ops", "staging", "--item", &id.to_string()])
        .unwrap();
    d.until("answered turn done", || d.item(id)["status"] == "done");
    let log = std::fs::read_to_string(d.fake.join("bot-ops/log")).unwrap();
    assert!(log.contains("[answer] staging"));
    // A finished item can't be answered again.
    assert!(
        d.cli(&["ask", "ops", "again", "--item", &id.to_string()])
            .is_err()
    );
}

#[test]
fn a_message_that_never_starts_a_turn_asks_me_and_frees_the_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "ops"]).unwrap();
    d.until("bot loaded", || {
        !d.status()["bots"].as_array().unwrap().is_empty()
    });
    let ask = |text: &str| {
        let filed: Value = serde_json::from_str(&d.cli(&["ask", "ops", text]).unwrap()).unwrap();
        filed["id"].as_i64().unwrap()
    };

    let lost = ask("LOSTME tracker logs");
    let next = ask("are you on it?");
    d.until("lost item asks me", || {
        d.item(lost)["status"] == "needs_you"
    });
    assert!(
        d.item(lost)["question"]
            .as_str()
            .unwrap()
            .contains("never started a turn")
    );
    d.until("next item done", || d.item(next)["status"] == "done");
}

#[test]
fn cancel_interrupts_the_running_turn_and_frees_the_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "ops"]).unwrap();
    d.until("bot loaded", || {
        !d.status()["bots"].as_array().unwrap().is_empty()
    });
    let ask = |text: &str| {
        let filed: Value = serde_json::from_str(&d.cli(&["ask", "ops", text]).unwrap()).unwrap();
        filed["id"].as_i64().unwrap()
    };

    let hung = ask("HANGME long job");
    let next = ask("are you on it?");
    let log = d.fake.join("bot-ops/log");
    d.until("hung turn sent", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("HANGME"))
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        d.item(next)["status"],
        "planned",
        "queued behind the hung turn"
    );

    d.cli(&["cancel", &hung.to_string()]).unwrap();
    assert!(d.fake.join("bot-ops/interrupted").exists());
    d.until("next item done", || d.item(next)["status"] == "done");
    assert_eq!(d.item(hung)["status"], "canceled");
}

#[test]
fn every_schedule_files_items() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "tick"]).unwrap();
    // Not a real minute: patch the parsed schedule through the config file with the shortest
    // allowed interval and check that the next run is computed and shown.
    let toml = d.root.join("bots/tick/bot.toml");
    std::fs::write(
        &toml,
        "[[schedule]]\nwhen = \"every 1m\"\nprompt = \"tick\"\n",
    )
    .unwrap();
    d.cli(&["reload"]).unwrap();
    let next = d.status()["bots"][0]["schedule"][0]["next"]
        .as_str()
        .map(str::to_owned);
    assert!(next.is_some(), "next run shown");
    // Broken config shows up as an error instead of killing the daemon.
    std::fs::write(&toml, "[[schedule]]\nwhen = \"every\"\nprompt = \"x\"\n").unwrap();
    d.cli(&["reload"]).unwrap();
    assert!(d.status()["bot_errors"]["tick"].is_string());
}

#[test]
fn second_daemon_refuses_to_start() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    let out = Command::new(BIN)
        .arg("daemon")
        .env("HERDR_BOTS_HOME", &d.root)
        .env("FAKE_HC_DIR", &d.fake)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(d.cli(&["status"]).is_ok(), "the first one keeps running");
}

#[test]
fn worker_gets_its_own_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "init",
    ]);

    let wt = tmp.path().join("worktrees");
    let d = Daemon::start_with(
        tmp.path(),
        &format!("worktrees_dir = \"{}\"\n", wt.display()),
    );
    d.cli(&["new", "dev"]).unwrap();
    d.until("bot loaded", || {
        !d.status()["bots"].as_array().unwrap().is_empty()
    });
    d.cli(&["pause", "dev"]).unwrap();
    let filed: Value = serde_json::from_str(&d.cli(&["ask", "dev", "fix it"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap().to_string();

    let w: Value = serde_json::from_str(
        &d.cli(&[
            "worker-start",
            "--item",
            &id,
            "--repo",
            repo.to_str().unwrap(),
            "--spec",
            "do the fix",
        ])
        .unwrap(),
    )
    .unwrap();
    let branch = format!("bot/dev-{id}-1");
    assert_eq!(w["branch"], branch.as_str());
    let worktree = PathBuf::from(w["worktree"].as_str().unwrap());
    assert!(worktree.starts_with(&wt));
    d.until("worker finished", || {
        d.status()["workers"][0]["status"] == "done"
    });
    // Its terminal is ended and its clean worktree removed; the branch stays.
    let name = format!("w{id}-1");
    assert!(!d.fake.join(&name).exists(), "terminal removed");
    let terminal = d.fake.join(".removed").join(&name);
    let cwd = std::fs::read_to_string(terminal.join("cwd")).unwrap();
    assert_eq!(Path::new(&cwd), worktree);
    let log = std::fs::read_to_string(terminal.join("log")).unwrap();
    assert!(log.contains("do the fix") && log.contains(&format!("worker-done {name}")));
    assert!(!worktree.exists(), "clean worktree removed");
    git(&[
        "rev-parse",
        "--verify",
        "-q",
        &format!("refs/heads/{branch}"),
    ]);
    // A finished item can't get workers.
    d.cli(&["cancel", &id]).unwrap();
    assert!(
        d.cli(&[
            "worker-start",
            "--item",
            &id,
            "--repo",
            repo.to_str().unwrap(),
            "--spec",
            "x"
        ])
        .is_err()
    );
}

#[test]
fn rm_cancels_items_and_moves_the_bot_to_trash() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "gone"]).unwrap();
    d.until("bot loaded", || {
        !d.status()["bots"].as_array().unwrap().is_empty()
    });
    d.cli(&["pause", "gone"]).unwrap();
    let filed: Value = serde_json::from_str(&d.cli(&["ask", "gone", "later"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    std::fs::write(d.root.join("bots/gone/MEMORY.md"), "- keep me\n").unwrap();

    let out: Value = serde_json::from_str(&d.cli(&["rm", "gone"]).unwrap()).unwrap();
    assert_eq!(out["canceled_items"], 1);
    assert_eq!(d.item(id)["status"], "canceled");
    assert!(!d.root.join("bots/gone").exists());
    let trash = PathBuf::from(out["trash"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(trash.join("MEMORY.md")).unwrap(),
        "- keep me\n"
    );
    assert!(d.status()["bots"].as_array().unwrap().is_empty());
    assert!(d.cli(&["rm", "gone"]).is_err(), "already gone");
    assert!(d.cli(&["rm", "../etc"]).is_err(), "not a bot id");
    // The same name can be used again.
    d.cli(&["new", "gone"]).unwrap();
}

#[test]
fn rm_blocks_backlog_promotion_and_clears_the_backlog() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "gone"]).unwrap();
    std::fs::write(
        d.root.join("bots/gone/bot.toml"),
        "[backlog]\nmax_waiting = 1\n",
    )
    .unwrap();
    d.cli(&["reload"]).unwrap();

    let filed: Value = serde_json::from_str(&d.cli(&["ask", "gone", "ASKME"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    d.until("item waiting for an answer", || {
        d.item(id)["status"] == "needs_you"
    });
    d.cli(&["backlog", "add", "--bot", "gone", "--title", "next"])
        .unwrap();
    assert_eq!(d.backlog()[0]["status"], "queued");

    let hold = d.fake.join("hold-kill-bot-gone");
    std::fs::write(&hold, "").unwrap();
    let (removed, during_remove, after_reload, refresh) = std::thread::scope(|scope| {
        let remove = scope.spawn(|| d.cli(&["rm", "gone"]));
        d.until("rm closing the terminal", || {
            d.fake.join("killing-bot-gone").exists()
        });
        let refresh = d.cli(&["backlog", "sync", "gone"]);
        let during_remove = d.status();
        let reload = d.cli(&["reload"]);
        let after_reload = d.status();
        std::fs::remove_file(&hold).unwrap();
        reload.unwrap();
        (
            remove.join().unwrap().unwrap(),
            during_remove,
            after_reload,
            refresh,
        )
    });

    let items = during_remove["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "rm filed a new item: {items:?}");
    assert!(after_reload["bots"].as_array().unwrap().is_empty());
    let removed: Value = serde_json::from_str(&removed).unwrap();
    assert_eq!(removed["canceled_items"], 1);
    assert_eq!(d.item(id)["status"], "canceled");
    let status = d.status();
    let items = status["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "rm filed a new item: {items:?}");
    assert!(d.backlog().is_empty());
    assert!(refresh.unwrap_err().contains("no bot `gone`"));
}

#[test]
fn backlog_refresh_cannot_write_to_a_recreated_bot() {
    let tmp = tempfile::tempdir().unwrap();
    write_issues(tmp.path(), "assigned.json", &[issue(1, "ASKME", &[])]);
    let d = Daemon::start_with_fake_gh(tmp.path());
    let config = "[backlog]\nheartbeat = \"every 1d\"\n[[backlog.github]]\nkind = \"assigned\"\nrepos = [\"o/r\"]\n";
    let create_bot = || {
        d.cli(&["new", "gone"]).unwrap();
        std::fs::write(d.root.join("bots/gone/bot.toml"), config).unwrap();
        d.cli(&["reload"]).unwrap();
    };
    create_bot();
    d.until("initial heartbeat promoted an issue", || {
        d.entry("issue:o/r#1")["status"] == "promoted"
    });

    write_issues(tmp.path(), "assigned.json", &[issue(2, "stale", &[])]);
    let gh = tmp.path().join("gh-state");
    let hold = gh.join("hold-assigned");
    std::fs::write(&hold, "").unwrap();
    let refresh: Value = std::thread::scope(|scope| {
        let sync = scope.spawn(|| d.cli(&["backlog", "sync", "gone"]));
        d.until("GitHub search waiting", || {
            gh.join("searching-assigned").exists()
        });
        d.cli(&["rm", "gone"]).unwrap();
        write_issues(tmp.path(), "assigned.json", &[]);
        create_bot();
        std::fs::remove_file(&hold).unwrap();
        serde_json::from_str(&sync.join().unwrap().unwrap()).unwrap()
    });
    assert_eq!(refresh["added"], 0);
    assert!(d.backlog().is_empty());
    assert_eq!(d.items_of("github").len(), 1);
}

#[test]
fn rename_moves_the_folder_and_its_items() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    d.cli(&["new", "old"]).unwrap();
    d.cli(&["new", "taken"]).unwrap();
    d.until("bots loaded", || {
        d.status()["bots"].as_array().unwrap().len() == 2
    });
    d.cli(&["pause", "old"]).unwrap();
    let filed: Value = serde_json::from_str(&d.cli(&["ask", "old", "later"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    std::fs::write(d.root.join("bots/old/MEMORY.md"), "- keep me\n").unwrap();

    assert!(d.cli(&["rename", "old", "taken"]).is_err(), "name in use");
    assert!(d.cli(&["rename", "old", "../etc"]).is_err(), "not a bot id");
    assert!(d.cli(&["rename", "nobody", "x"]).is_err(), "no such bot");

    let out: Value = serde_json::from_str(&d.cli(&["rename", "old", "new"]).unwrap()).unwrap();
    assert_eq!(out["to"], "new");
    assert!(!d.root.join("bots/old").exists());
    assert_eq!(
        std::fs::read_to_string(d.root.join("bots/new/MEMORY.md")).unwrap(),
        "- keep me\n"
    );
    assert_eq!(d.item(id)["bot"], "new", "its item follows");
    d.until("renamed bot loaded", || {
        let ids: Vec<String> = d.status()["bots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["id"].as_str().unwrap().to_string())
            .collect();
        ids.contains(&"new".to_string()) && !ids.contains(&"old".to_string())
    });
    // Paused stays paused under the new name.
    let bot = d.status()["bots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == "new")
        .cloned()
        .unwrap();
    assert_eq!(bot["paused"], true);
}

#[test]
fn rename_keeps_pause_and_does_not_inherit_a_deleted_bot() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start(tmp.path());
    for id in ["old", "keep"] {
        d.cli(&["new", id]).unwrap();
    }
    d.until("bots loaded", || {
        d.status()["bots"].as_array().unwrap().len() == 2
    });
    // `old` is paused and deleted; `keep` is renamed to `old` and must not come back paused.
    d.cli(&["pause", "old"]).unwrap();
    d.cli(&["rm", "old"]).unwrap();
    d.cli(&["rename", "keep", "old"]).unwrap();
    d.until("renamed", || d.status()["bots"][0]["id"] == "old");
    assert_eq!(d.status()["bots"][0]["paused"], false);
    // A paused bot stays paused through a rename, and its queued item moves with it.
    d.cli(&["pause", "old"]).unwrap();
    let filed: Value = serde_json::from_str(&d.cli(&["ask", "old", "hi"]).unwrap()).unwrap();
    let id = filed["id"].as_i64().unwrap();
    d.cli(&["rename", "old", "newer"]).unwrap();
    d.until("renamed again", || d.status()["bots"][0]["id"] == "newer");
    assert_eq!(d.status()["bots"][0]["paused"], true);
    assert_eq!(d.item(id)["bot"], "newer");
    assert_eq!(d.item(id)["status"], "planned");
    // Resumed under the new name, the item runs.
    d.cli(&["resume", "newer"]).unwrap();
    d.until("item done", || d.item(id)["status"] == "done");
}

fn issue(n: u32, body: &str, labels: &[&str]) -> Value {
    serde_json::json!({
        "number": n,
        "title": format!("problem {n}"),
        "url": format!("https://github.com/o/r/issues/{n}"),
        "body": body,
        // A teammate opened them: the backlog doesn't check the allow list.
        "author": { "login": "alice" },
        "repository": { "name": "r", "nameWithOwner": "o/r" },
        "labels": labels.iter().map(|l| serde_json::json!({ "name": l })).collect::<Vec<_>>(),
        "updatedAt": format!("2026-11-{:02}T00:00:00Z", n),
    })
}

fn write_issues(tmp: &Path, file: &str, issues: &[Value]) {
    let dir = tmp.join("gh-state");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), serde_json::to_string(issues).unwrap()).unwrap();
}

impl Daemon {
    fn backlog(&self) -> Vec<Value> {
        serde_json::from_str::<Value>(&self.cli(&["backlog", "list", "--all", "--json"]).unwrap())
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }

    fn entry(&self, external_id: &str) -> Value {
        self.backlog()
            .into_iter()
            .find(|e| e["external_id"] == external_id)
            .unwrap_or(Value::Null)
    }

    fn items_of(&self, source: &str) -> Vec<Value> {
        self.status()["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["source"] == source)
            .cloned()
            .collect()
    }
}

#[test]
fn backlog_feeds_an_idle_bot_and_keeps_going_while_plans_wait() {
    let tmp = tempfile::tempdir().unwrap();
    // The fake bot asks a question (a plan to approve) for every issue whose text says ASKME.
    let assigned = [
        issue(1, "ASKME one", &[]),
        issue(2, "ASKME two", &["p1"]),
        issue(3, "ASKME three", &[]),
        issue(5, "ASKME five", &[]),
    ];
    write_issues(tmp.path(), "assigned.json", &assigned);
    write_issues(
        tmp.path(),
        "unassigned.json",
        &[issue(4, "maybe mine", &[])],
    );
    let d = Daemon::start_with_fake_gh(tmp.path());
    d.cli(&["new", "fixer"]).unwrap();
    std::fs::write(
        d.root.join("bots/fixer/bot.toml"),
        r#"
[backlog]
heartbeat = "every 30m"
max_working = 1
max_waiting = 2
[[backlog.github]]
kind = "assigned"
repos = ["o/r"]
[[backlog.github]]
kind = "unassigned"
repos = ["o/r"]
"#,
    )
    .unwrap();
    d.cli(&["reload"]).unwrap();

    // Filled at once: assigned issues queued (p1 first), the unassigned one a candidate.
    d.until("backlog filled", || d.backlog().len() == 5);
    assert_eq!(d.entry("issue:o/r#4")["status"], "candidate");
    // A triage item lists the candidate; the fake bot answers it.
    d.until("triage done", || {
        d.items_of("triage")
            .first()
            .is_some_and(|i| i["status"] == "done")
    });
    let log = || std::fs::read_to_string(d.fake.join("bot-fixer/log")).unwrap();
    assert!(log().contains("Issue o/r#4: problem 4"));

    // Then issues one at a time: #2 (p1) asks, so #1 is taken while #2 waits; two waiting
    // (max_waiting 2) is the limit, so #3 and #5 stay queued.
    d.until("two plans wait", || {
        d.items_of("github")
            .iter()
            .filter(|i| i["status"] == "needs_you")
            .count()
            == 2
    });
    let github = d.items_of("github");
    let titles: Vec<&str> = github
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert!(
        titles.contains(&"Issue o/r#2: problem 2") && titles.contains(&"Issue o/r#1: problem 1")
    );
    assert_eq!(d.entry("issue:o/r#3")["status"], "queued");
    assert_eq!(d.entry("issue:o/r#2")["status"], "promoted");
    // The issue's title and body are fenced; the daemon's note is not.
    assert!(log().contains("<external>\nIssue o/r#2: problem 2\nopened by alice"));
    assert!(log().contains("[update] From your backlog (entry #"));

    // #5 closes: the next sync drops it.
    write_issues(tmp.path(), "assigned.json", &assigned[..3]);
    let report: Value =
        serde_json::from_str(&d.cli(&["backlog", "sync", "fixer"]).unwrap()).unwrap();
    assert_eq!(report["dropped"], 1);
    let five = d.entry("issue:o/r#5");
    assert_eq!(five["status"], "dropped");
    assert!(five["reason"].as_str().unwrap().contains("closed"));

    // I approve #2's plan: it runs again with my answer outside the fence, finishes, and that
    // makes room for #3 (not #5, which closed).
    let two = github
        .iter()
        .find(|i| i["title"] == "Issue o/r#2: problem 2")
        .unwrap();
    let two_id = two["id"].as_i64().unwrap();
    d.cli(&["ask", "fixer", "go ahead", "--item", &two_id.to_string()])
        .unwrap();
    d.until("approved item done", || d.item(two_id)["status"] == "done");
    assert!(log().contains("</external>\n\n[answer] go ahead"));
    d.until("#3 taken", || {
        d.entry("issue:o/r#3")["status"] == "promoted"
    });
    assert_eq!(d.entry("issue:o/r#5")["status"], "dropped");

    // Keeping the candidate queues it; the panel's numbers follow.
    let four = d.entry("issue:o/r#4")["id"].as_i64().unwrap();
    d.cli(&["backlog", "keep", &four.to_string(), "--reason", "my area"])
        .unwrap();
    assert_eq!(d.entry("issue:o/r#4")["status"], "queued");
    d.until("status.json counts", || {
        let bot = &d.status()["bots"][0];
        bot["backlog_queued"] == 1 && bot["backlog_candidates"] == 0
    });
    let listed: Vec<Value> = d.status()["backlog"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["reason"], "my area");
    // A bot without [backlog] can't get entries.
    d.cli(&["new", "plain"]).unwrap();
    d.until("plain loaded", || {
        d.status()["bots"].as_array().unwrap().len() == 2
    });
    assert!(
        d.cli(&["backlog", "add", "--bot", "plain", "--title", "x"])
            .is_err()
    );
}
