//! `config.toml` (the daemon) and `bots/<id>/bot.toml` (one bot).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::paths::Paths;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("{path}: {source}")]
    Parse {
        path: String,
        source: toml::de::Error,
    },
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

/// Daemon-wide settings. Every field has a default, so the file is optional.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// The `hc` program (herdr-core).
    pub hc: String,
    pub gh: String,
    /// Seconds between GitHub / Linear polls.
    pub poll_seconds: u64,
    /// Who may trigger bots from GitHub/Linear when a bot doesn't say. Empty = only `gh api user`.
    pub allow_authors: Vec<String>,
    /// Where workers' git worktrees go: `<dir>/<repo>/<branch>`. Same default as Herdr.
    pub worktrees_dir: Option<String>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            hc: "hc".into(),
            gh: "gh".into(),
            poll_seconds: 120,
            allow_authors: Vec::new(),
            worktrees_dir: None,
        }
    }
}

impl DaemonConfig {
    pub fn load(paths: &Paths) -> Result<Self, ConfigError> {
        let path = paths.config();
        if !path.exists() {
            return Ok(Self::default());
        }
        let config: Self = parse_file(&path)?;
        if config.poll_seconds < 30 {
            return Err(invalid(&path, "poll_seconds must be at least 30"));
        }
        Ok(config)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    /// Asks before every tool call.
    Ask,
    /// Edits files freely, asks before commands.
    AcceptEdits,
    /// Never asks.
    #[default]
    FullAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleEntry {
    /// 5-field cron (`30 8 * * 1-5`) or `every 30m` (s, m, h, d).
    pub when: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GithubEvent {
    /// A PR asks for my review.
    ReviewRequested,
    /// An open issue is assigned to me.
    Assigned,
    /// A check failed on one of my open PRs.
    CiFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GithubConfig {
    /// `owner/repo`. Empty = every repo the events find.
    #[serde(default)]
    pub repos: Vec<String>,
    pub events: Vec<GithubEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LinearConfig {
    /// Team key (`ENG`). None = every team.
    pub team: Option<String>,
}

/// Which open GitHub issues fill a backlog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BacklogKind {
    /// Assigned to me: queued as they are.
    Assigned,
    /// Assigned to nobody: candidates the bot keeps or drops at triage.
    Unassigned,
}

impl BacklogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BacklogKind::Assigned => "assigned",
            BacklogKind::Unassigned => "unassigned",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BacklogGithub {
    pub kind: BacklogKind,
    /// `owner/repo`. Empty = every repo (only for `assigned`).
    #[serde(default)]
    pub repos: Vec<String>,
}

/// Work the bot picks up by itself when it is idle.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BacklogConfig {
    /// How often the backlog is refreshed from GitHub: `every 30m` or a cron line.
    #[serde(default = "default_heartbeat")]
    pub heartbeat: String,
    /// Nothing is taken off the backlog while this many of the bot's items are planned or working.
    #[serde(default = "default_max_working")]
    pub max_working: usize,
    /// Nothing is taken off the backlog while this many of the bot's items wait for an answer.
    #[serde(default = "default_max_waiting")]
    pub max_waiting: usize,
    #[serde(default)]
    pub github: Vec<BacklogGithub>,
}

fn default_heartbeat() -> String {
    "every 30m".into()
}

fn default_max_working() -> usize {
    1
}

fn default_max_waiting() -> usize {
    3
}

/// One bot, read from `bots/<id>/bot.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BotConfig {
    #[serde(skip)]
    pub id: String,
    #[serde(default)]
    pub agent: AgentKind,
    #[serde(default)]
    pub permission: Permission,
    pub model: Option<String>,
    #[serde(default)]
    pub schedule: Vec<ScheduleEntry>,
    pub github: Option<GithubConfig>,
    pub linear: Option<LinearConfig>,
    pub backlog: Option<BacklogConfig>,
    /// GitHub logins (and Linear emails) whose items this bot acts on. Empty = the daemon default.
    #[serde(default)]
    pub allow_authors: Vec<String>,
}

impl BotConfig {
    pub fn load(path: &Path, id: &str) -> Result<Self, ConfigError> {
        let mut bot: Self = parse_file(path)?;
        bot.id = id.to_owned();
        for entry in &bot.schedule {
            crate::schedule::Schedule::parse(&entry.when)
                .map_err(|e| invalid(path, &format!("schedule `{}`: {e}", entry.when)))?;
        }
        if bot.github.as_ref().is_some_and(|g| g.events.is_empty()) {
            return Err(invalid(path, "[github] needs at least one event"));
        }
        if let Some(backlog) = &bot.backlog {
            check_backlog(backlog, bot.github.as_ref()).map_err(|m| invalid(path, &m))?;
        }
        Ok(bot)
    }
}

fn check_backlog(backlog: &BacklogConfig, github: Option<&GithubConfig>) -> Result<(), String> {
    crate::schedule::Schedule::parse(&backlog.heartbeat)
        .map_err(|e| format!("[backlog] heartbeat `{}`: {e}", backlog.heartbeat))?;
    if backlog.max_working == 0 || backlog.max_waiting == 0 {
        return Err("[backlog] max_working and max_waiting must be at least 1".into());
    }
    if backlog
        .github
        .iter()
        .any(|g| g.kind == BacklogKind::Unassigned && g.repos.is_empty())
    {
        return Err(
            "[[backlog.github]] kind = \"unassigned\" needs repos (otherwise it is all of GitHub)"
                .into(),
        );
    }
    let assigned_twice = backlog
        .github
        .iter()
        .any(|g| g.kind == BacklogKind::Assigned)
        && github.is_some_and(|g| g.events.contains(&GithubEvent::Assigned));
    if assigned_twice {
        return Err("assigned issues come from either [github] events = [\"assigned\"] or [[backlog.github]] kind = \"assigned\", not both".into());
    }
    Ok(())
}

/// Bot ids become terminal names (`bot-<id>`) and folder names, so keep them to hc's alphabet.
pub fn valid_bot_id(id: &str) -> bool {
    (1..=24).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Every bot folder with a valid `bot.toml`; broken ones come back as errors, keyed by id.
pub fn load_bots(paths: &Paths) -> (BTreeMap<String, BotConfig>, BTreeMap<String, String>) {
    let mut bots = BTreeMap::new();
    let mut errors = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(paths.bots_dir()) else {
        return (bots, errors);
    };
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        let file = entry.path().join("bot.toml");
        if !valid_bot_id(&id) || !file.is_file() {
            continue;
        }
        match BotConfig::load(&file, &id) {
            Ok(bot) => {
                bots.insert(id, bot);
            }
            Err(e) => {
                errors.insert(id, e.to_string());
            }
        }
    }
    (bots, errors)
}

fn parse_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: path.display().to_string(),
        source,
    })
}

fn invalid(path: &Path, message: &str) -> ConfigError {
    ConfigError::Invalid {
        path: path.display().to_string(),
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, id: &str, text: &str) {
        let home = dir.join("bots").join(id);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("bot.toml"), text).unwrap();
    }

    #[test]
    fn minimal_bot_uses_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "scout", "");
        let (bots, errors) = load_bots(&Paths::new(tmp.path()));
        assert!(errors.is_empty(), "{errors:?}");
        let bot = &bots["scout"];
        assert_eq!(bot.agent, AgentKind::Claude);
        assert_eq!(bot.permission, Permission::FullAccess);
    }

    #[test]
    fn full_bot_parses() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "rev",
            r#"
agent = "codex"
permission = "accept-edits"
model = "gpt-5"
allow_authors = ["me"]
[[schedule]]
when = "30 8 * * 1-5"
prompt = "morning"
[github]
repos = ["o/r"]
events = ["review-requested", "ci-failed"]
[linear]
team = "ENG"
"#,
        );
        let (bots, errors) = load_bots(&Paths::new(tmp.path()));
        assert!(errors.is_empty(), "{errors:?}");
        let bot = &bots["rev"];
        assert_eq!(bot.agent, AgentKind::Codex);
        assert_eq!(bot.github.as_ref().unwrap().events.len(), 2);
    }

    #[test]
    fn bad_schedule_and_unknown_key_are_errors_not_panics() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "a",
            "[[schedule]]\nwhen = \"every\"\nprompt = \"x\"\n",
        );
        write(tmp.path(), "b", "colour = \"red\"\n");
        write(tmp.path(), "c", "[github]\nevents = []\n");
        let (bots, errors) = load_bots(&Paths::new(tmp.path()));
        assert!(bots.is_empty());
        assert_eq!(errors.len(), 3, "{errors:?}");
    }

    #[test]
    fn backlog_parses_with_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "fixer",
            r#"
[backlog]
[[backlog.github]]
kind = "assigned"
repos = ["o/r"]
[[backlog.github]]
kind = "unassigned"
repos = ["o/r"]
"#,
        );
        let (bots, errors) = load_bots(&Paths::new(tmp.path()));
        assert!(errors.is_empty(), "{errors:?}");
        let backlog = bots["fixer"].backlog.as_ref().unwrap();
        assert_eq!(backlog.heartbeat, "every 30m");
        assert_eq!((backlog.max_working, backlog.max_waiting), (1, 3));
        assert_eq!(backlog.github[1].kind, BacklogKind::Unassigned);
    }

    #[test]
    fn bad_backlogs_are_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let cases = [
            ("heartbeat", "[backlog]\nheartbeat = \"every\"\n"),
            ("zero", "[backlog]\nmax_working = 0\n"),
            ("unknown", "[backlog]\nmax_wroking = 2\n"),
            (
                "everywhere",
                "[backlog]\n[[backlog.github]]\nkind = \"unassigned\"\n",
            ),
            (
                "twice",
                "[github]\nevents = [\"assigned\"]\n[backlog]\n[[backlog.github]]\nkind = \"assigned\"\n",
            ),
        ];
        for (id, text) in cases {
            write(tmp.path(), id, text);
        }
        let (bots, errors) = load_bots(&Paths::new(tmp.path()));
        assert!(bots.is_empty(), "{bots:?}");
        assert_eq!(errors.len(), cases.len(), "{errors:?}");
        assert!(errors["everywhere"].contains("needs repos"));
        assert!(errors["twice"].contains("not both"));
    }

    #[test]
    fn bot_ids() {
        assert!(valid_bot_id("scout-2"));
        assert!(!valid_bot_id("Scout"));
        assert!(!valid_bot_id("a/b"));
        assert!(!valid_bot_id(""));
    }
}
