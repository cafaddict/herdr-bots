//! The work list: items (one job for one bot), their history, workers, and trigger cursors.
//!
//! SQLite in WAL mode. Every status change goes through [`Store::transition`], which refuses
//! moves the state machine doesn't allow, so a bug elsewhere can't quietly reopen a finished item.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Planned,
    Working,
    NeedsYou,
    Done,
    Canceled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Planned => "planned",
            Status::Working => "working",
            Status::NeedsYou => "needs_you",
            Status::Done => "done",
            Status::Canceled => "canceled",
        }
    }

    fn parse(s: &str) -> rusqlite::Result<Self> {
        Ok(match s {
            "planned" => Status::Planned,
            "working" => Status::Working,
            "needs_you" => Status::NeedsYou,
            "done" => Status::Done,
            "canceled" => Status::Canceled,
            other => {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    format!("unknown status {other}").into(),
                ));
            }
        })
    }

    pub fn is_final(self) -> bool {
        matches!(self, Status::Done | Status::Canceled)
    }

    /// The state machine. `Working -> Planned` is the requeue after a daemon restart.
    pub fn can_become(self, next: Status) -> bool {
        use Status::*;
        matches!(
            (self, next),
            (Planned, Working | Canceled)
                | (Working, Done | NeedsYou | Canceled | Planned)
                | (NeedsYou, Planned | Done | Canceled)
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: i64,
    pub bot: String,
    pub source: String,
    pub external_id: Option<String>,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    pub status: Status,
    pub question: Option<String>,
    pub reply: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Worker {
    pub name: String,
    pub item_id: i64,
    pub bot: String,
    pub repo: String,
    pub worktree: String,
    pub branch: String,
    pub status: String,
    pub pr_url: Option<String>,
    pub summary: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct NewItem<'a> {
    pub bot: &'a str,
    pub source: &'a str,
    /// Dedupe key for triggers: the same (bot, source, external_id) is only ever filed once.
    pub external_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub url: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BacklogStatus {
    /// Found, not picked yet: the bot keeps or drops it at triage.
    Candidate,
    /// Waiting its turn.
    Queued,
    /// Taken off the backlog; `item_id` is the item it became.
    Promoted,
    Dropped,
}

impl BacklogStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BacklogStatus::Candidate => "candidate",
            BacklogStatus::Queued => "queued",
            BacklogStatus::Promoted => "promoted",
            BacklogStatus::Dropped => "dropped",
        }
    }

    fn parse(s: &str) -> rusqlite::Result<Self> {
        Ok(match s {
            "candidate" => BacklogStatus::Candidate,
            "queued" => BacklogStatus::Queued,
            "promoted" => BacklogStatus::Promoted,
            "dropped" => BacklogStatus::Dropped,
            other => {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    format!("unknown backlog status {other}").into(),
                ));
            }
        })
    }
}

/// What filed a backlog entry. Sync only touches entries it filed itself.
pub const ORIGIN_ASSIGNED: &str = "assigned";
pub const ORIGIN_UNASSIGNED: &str = "unassigned";
pub const ORIGIN_MANUAL: &str = "manual";

/// The rank of an entry nobody ranked: after p1-p3, see `triggers::github::label_rank`.
pub const DEFAULT_RANK: i64 = 4;

#[derive(Debug, Clone, Serialize)]
pub struct BacklogEntry {
    pub id: i64,
    pub bot: String,
    pub source: String,
    pub external_id: String,
    pub origin: String,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    /// Smaller runs first.
    pub rank: i64,
    /// Set with `backlog rank`: sync no longer changes it.
    pub rank_set: bool,
    /// Second sort key: the issue's last update (ms), or when the entry was added.
    pub sort_at: i64,
    pub status: BacklogStatus,
    pub reason: Option<String>,
    /// Kept or dropped with `backlog keep|drop`: sync doesn't undo that.
    pub decided: bool,
    pub item_id: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl BacklogEntry {
    /// The item this entry becomes: GitHub issues stay `github` (fenced, deduped per issue).
    fn item_source(&self) -> &str {
        if self.source == "github" {
            "github"
        } else {
            "backlog"
        }
    }

    fn item_external_id(&self) -> String {
        if self.source == "github" {
            self.external_id.clone()
        } else {
            format!("backlog:{}", self.id)
        }
    }
}

/// One open issue a backlog sync found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogHit {
    /// `issue:o/r#N`
    pub external_id: String,
    /// [`ORIGIN_ASSIGNED`] or [`ORIGIN_UNASSIGNED`].
    pub origin: &'static str,
    pub title: String,
    pub body: String,
    pub url: String,
    pub rank: i64,
    pub sort_at: i64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub added: usize,
    pub reopened: usize,
    pub dropped: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OpenCounts {
    pub planned: usize,
    pub working: usize,
    pub needs_you: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("item {0} not found")]
    NotFound(i64),
    #[error("item {id} is {from}, it can't become {to}")]
    BadTransition {
        id: i64,
        from: &'static str,
        to: &'static str,
    },
    #[error("item {id} is {status}; progress is only for an item being worked on")]
    NotWorking { id: i64, status: &'static str },
    #[error("backlog entry {0} not found")]
    BacklogNotFound(i64),
    #[error("backlog entry {id} is {status}; it can't be {action}")]
    BacklogState {
        id: i64,
        status: &'static str,
        action: &'static str,
    },
}

pub struct Store {
    conn: Connection,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id          INTEGER PRIMARY KEY,
    bot         TEXT NOT NULL,
    source      TEXT NOT NULL,             -- chat | schedule | github | linear | backlog | triage
    external_id TEXT,
    title       TEXT NOT NULL,
    body        TEXT NOT NULL,
    url         TEXT,
    status      TEXT NOT NULL CHECK (status IN ('planned','working','needs_you','done','canceled')),
    question    TEXT,                      -- what the bot asks me while needs_you
    reply       TEXT,                      -- the bot's last answer (outbox)
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    UNIQUE (bot, source, external_id)
);
CREATE INDEX IF NOT EXISTS items_by_status ON items (status, bot);
CREATE TABLE IF NOT EXISTS item_events (
    id      INTEGER PRIMARY KEY,
    item_id INTEGER NOT NULL REFERENCES items (id),
    kind    TEXT NOT NULL,
    data    TEXT NOT NULL,
    at      INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS workers (
    name       TEXT PRIMARY KEY,
    item_id    INTEGER NOT NULL REFERENCES items (id),
    bot        TEXT NOT NULL,
    repo       TEXT NOT NULL,
    worktree   TEXT NOT NULL,
    branch     TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('running','done','failed')),
    pr_url     TEXT,
    summary    TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS bot_state (
    bot    TEXT PRIMARY KEY,
    paused INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS seen (
    bot TEXT NOT NULL,
    key TEXT NOT NULL,
    at  INTEGER NOT NULL,
    PRIMARY KEY (bot, key)
);
CREATE TABLE IF NOT EXISTS cursors (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

const BACKLOG_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS backlog (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    bot         TEXT NOT NULL,
    source      TEXT NOT NULL,             -- github | manual
    external_id TEXT NOT NULL,             -- issue:o/r#N | manual:<ms>
    origin      TEXT NOT NULL,             -- assigned | unassigned | manual
    title       TEXT NOT NULL,
    body        TEXT NOT NULL,
    url         TEXT,
    rank        INTEGER NOT NULL,
    rank_set    INTEGER NOT NULL DEFAULT 0,
    sort_at     INTEGER NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('candidate','queued','promoted','dropped')),
    reason      TEXT,
    decided     INTEGER NOT NULL DEFAULT 0,
    item_id     INTEGER REFERENCES items (id),
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    UNIQUE (bot, source, external_id)
);
CREATE INDEX IF NOT EXISTS backlog_by_bot ON backlog (bot, status, rank, sort_at);
"#;

const BACKLOG_COLUMNS: &str = "id, bot, source, external_id, origin, title, body, url, rank, rank_set, sort_at, status, reason, decided, item_id, created_at, updated_at";

/// Backlog order: what runs next first.
const BACKLOG_ORDER: &str = "CASE status WHEN 'queued' THEN 0 WHEN 'candidate' THEN 1 WHEN 'promoted' THEN 2 ELSE 3 END, rank, sort_at, id";

fn row_to_backlog(row: &rusqlite::Row<'_>) -> rusqlite::Result<BacklogEntry> {
    Ok(BacklogEntry {
        id: row.get(0)?,
        bot: row.get(1)?,
        source: row.get(2)?,
        external_id: row.get(3)?,
        origin: row.get(4)?,
        title: row.get(5)?,
        body: row.get(6)?,
        url: row.get(7)?,
        rank: row.get(8)?,
        rank_set: row.get::<_, i64>(9)? != 0,
        sort_at: row.get(10)?,
        status: BacklogStatus::parse(&row.get::<_, String>(11)?)?,
        reason: row.get(12)?,
        decided: row.get::<_, i64>(13)? != 0,
        item_id: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

/// Where an issue goes when sync first sees it under `origin`.
fn default_status(origin: &str) -> BacklogStatus {
    if origin == ORIGIN_ASSIGNED {
        BacklogStatus::Queued
    } else {
        BacklogStatus::Candidate
    }
}

const ITEM_COLUMNS: &str = "id, bot, source, external_id, title, body, url, status, question, reply, created_at, updated_at";

/// How [`Store::answer`] appends an answer to an item's body. The panel splits on it too.
pub const ANSWER_PREFIX: &str = "\n\n[answer] ";

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        bot: row.get(1)?,
        source: row.get(2)?,
        external_id: row.get(3)?,
        title: row.get(4)?,
        body: row.get(5)?,
        url: row.get(6)?,
        status: Status::parse(&row.get::<_, String>(7)?)?,
        question: row.get(8)?,
        reply: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn retire(tx: &rusqlite::Transaction<'_>, bot: &str, tag: &str) -> Result<(), StoreError> {
    let archived = format!("{bot}~{tag}");
    tx.execute("DELETE FROM backlog WHERE bot = ?1", [bot])?;
    for table in ["items", "workers"] {
        tx.execute(
            &format!("UPDATE {table} SET bot = ?2 WHERE bot = ?1"),
            params![bot, archived],
        )?;
    }
    tx.execute("DELETE FROM bot_state WHERE bot = ?1", [bot])?;
    tx.execute("DELETE FROM seen WHERE bot = ?1", [bot])?;
    tx.execute(
        "DELETE FROM cursors WHERE substr(key, 1, length('baseline:' || ?1 || ':')) = 'baseline:' || ?1 || ':'",
        [bot],
    )?;
    Ok(())
}

fn row_to_worker(row: &rusqlite::Row<'_>) -> rusqlite::Result<Worker> {
    Ok(Worker {
        name: row.get(0)?,
        item_id: row.get(1)?,
        bot: row.get(2)?,
        repo: row.get(3)?,
        worktree: row.get(4)?,
        branch: row.get(5)?,
        status: row.get(6)?,
        pr_url: row.get(7)?,
        summary: row.get(8)?,
        created_at: row.get(9)?,
    })
}

const WORKER_COLUMNS: &str =
    "name, item_id, bot, repo, worktree, branch, status, pr_url, summary, created_at";

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        // A backlog ID in a panel or CLI command must never point to a different entry after rm.
        let legacy_backlog = tx
            .query_row(
                "SELECT instr(upper(sql), 'AUTOINCREMENT') = 0 FROM sqlite_schema
                 WHERE type = 'table' AND name = 'backlog'",
                [],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        if legacy_backlog {
            tx.execute_batch("ALTER TABLE backlog RENAME TO legacy_backlog; DROP INDEX IF EXISTS backlog_by_bot;")?;
        }
        tx.execute_batch(BACKLOG_SCHEMA)?;
        if legacy_backlog {
            tx.execute_batch(&format!(
                "INSERT INTO backlog ({BACKLOG_COLUMNS}) SELECT {BACKLOG_COLUMNS} FROM legacy_backlog;
                 DROP TABLE legacy_backlog;"
            ))?;
        }
        tx.commit()?;
        Ok(Self { conn })
    }

    /// Files a new item, or returns `None` when a trigger already filed this one.
    pub fn add_item(&self, new: &NewItem<'_>) -> Result<Option<Item>, StoreError> {
        let at = now();
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO items (bot, source, external_id, title, body, url, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'planned', ?7, ?7)",
            params![new.bot, new.source, new.external_id, new.title, new.body, new.url, at],
        )?;
        if inserted == 0 {
            return Ok(None);
        }
        let id = self.conn.last_insert_rowid();
        self.event(id, "filed", new.source)?;
        self.item(id).map(Some)
    }

    pub fn item(&self, id: i64) -> Result<Item, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1"),
                [id],
                row_to_item,
            )
            .optional()?
            .ok_or(StoreError::NotFound(id))
    }

    pub fn transition(&self, id: i64, to: Status, note: &str) -> Result<Item, StoreError> {
        let item = self.item(id)?;
        if !item.status.can_become(to) {
            return Err(StoreError::BadTransition {
                id,
                from: item.status.as_str(),
                to: to.as_str(),
            });
        }
        self.conn.execute(
            "UPDATE items SET status = ?2, updated_at = ?3,
                 question = CASE WHEN ?2 = 'needs_you' THEN question ELSE NULL END
             WHERE id = ?1",
            params![id, to.as_str(), now()],
        )?;
        self.event(id, to.as_str(), note)?;
        self.item(id)
    }

    /// Moves to needs_you with the question the bot is asking.
    pub fn ask(&self, id: i64, question: &str) -> Result<Item, StoreError> {
        self.transition(id, Status::NeedsYou, question)?;
        self.conn.execute(
            "UPDATE items SET question = ?2 WHERE id = ?1",
            params![id, question],
        )?;
        self.item(id)
    }

    /// My answer to a needs_you item: appended to its body, and back in the queue. Also kept as
    /// its own `answer` event, so a turn can tell my answers from text that only looks like one.
    pub fn answer(&self, id: i64, answer: &str) -> Result<Item, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let item = self.transition(id, Status::Planned, answer)?;
        let body = format!("{}{ANSWER_PREFIX}{answer}", item.body);
        self.conn.execute(
            "UPDATE items SET body = ?2 WHERE id = ?1",
            params![id, body],
        )?;
        self.event(id, "answer", answer)?;
        tx.commit()?;
        self.item(id)
    }

    /// My answers to an item, oldest first (those given since answers were recorded as events).
    pub fn answers(&self, id: i64) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT data FROM item_events WHERE item_id = ?1 AND kind = 'answer' ORDER BY id",
        )?;
        let rows = stmt.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// A one-line update from a bot mid-turn, or from its worker: the item's reply until the
    /// turn's own answer replaces it. Only while the item is working.
    pub fn progress(&self, id: i64, text: &str) -> Result<Item, StoreError> {
        let item = self.item(id)?;
        if item.status != Status::Working {
            return Err(StoreError::NotWorking {
                id,
                status: item.status.as_str(),
            });
        }
        self.conn.execute(
            "UPDATE items SET reply = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, text, now()],
        )?;
        self.event(id, "progress", text)?;
        self.item(id)
    }

    pub fn set_reply(&self, id: i64, reply: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE items SET reply = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, reply, now()],
        )?;
        self.event(id, "reply", reply)
    }

    pub fn event(&self, id: i64, kind: &str, data: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO item_events (item_id, kind, data, at) VALUES (?1, ?2, ?3, ?4)",
            params![id, kind, data, now()],
        )?;
        Ok(())
    }

    pub fn items_with_status(&self, status: Status) -> Result<Vec<Item>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE status = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([status.as_str()], row_to_item)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Open items first (needs_you, working, planned), then the latest finished ones.
    pub fn recent_items(&self, finished_limit: usize) -> Result<Vec<Item>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE status NOT IN ('done','canceled')
             ORDER BY CASE status WHEN 'needs_you' THEN 0 WHEN 'working' THEN 1 ELSE 2 END, id"
        ))?;
        let mut items: Vec<Item> = stmt.query_map([], row_to_item)?.collect::<Result<_, _>>()?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE status IN ('done','canceled') ORDER BY updated_at DESC LIMIT ?1"
        ))?;
        let limit = i64::try_from(finished_limit).unwrap_or(i64::MAX);
        items.extend(
            stmt.query_map([limit], row_to_item)?
                .collect::<Result<Vec<_>, _>>()?,
        );
        Ok(items)
    }

    pub fn add_worker(&self, w: &Worker) -> Result<(), StoreError> {
        self.conn.execute(
            &format!("INSERT INTO workers ({WORKER_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
            params![w.name, w.item_id, w.bot, w.repo, w.worktree, w.branch, w.status, w.pr_url, w.summary, w.created_at],
        )?;
        self.event(w.item_id, "worker", &w.name)
    }

    pub fn finish_worker(
        &self,
        name: &str,
        status: &str,
        pr_url: Option<&str>,
        summary: Option<&str>,
    ) -> Result<Option<Worker>, StoreError> {
        self.conn.execute(
            "UPDATE workers SET status = ?2, pr_url = COALESCE(?3, pr_url), summary = COALESCE(?4, summary)
             WHERE name = ?1",
            params![name, status, pr_url, summary],
        )?;
        self.worker(name)
    }

    /// Records what a worker reports without ending it (the daemon ends it when its turn stops).
    pub fn report_worker(
        &self,
        name: &str,
        pr_url: Option<&str>,
        summary: &str,
    ) -> Result<Option<Worker>, StoreError> {
        self.conn.execute(
            "UPDATE workers SET pr_url = COALESCE(?2, pr_url), summary = ?3 WHERE name = ?1",
            params![name, pr_url, summary],
        )?;
        self.worker(name)
    }

    pub fn worker(&self, name: &str) -> Result<Option<Worker>, StoreError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {WORKER_COLUMNS} FROM workers WHERE name = ?1"),
                [name],
                row_to_worker,
            )
            .optional()?)
    }

    pub fn workers(&self, only_running: bool, limit: usize) -> Result<Vec<Worker>, StoreError> {
        let filter = if only_running {
            "WHERE status = 'running'"
        } else {
            ""
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKER_COLUMNS} FROM workers {filter} ORDER BY created_at DESC LIMIT ?1"
        ))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map([limit], row_to_worker)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn running_workers_for(&self, item_id: i64) -> Result<usize, StoreError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM workers WHERE item_id = ?1 AND status = 'running'",
            [item_id],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    pub fn workers_for_item(&self, item_id: i64) -> Result<usize, StoreError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM workers WHERE item_id = ?1",
            [item_id],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    pub fn paused(&self, bot: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT paused FROM bot_state WHERE bot = ?1", [bot], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .is_some_and(|p| p != 0))
    }

    pub fn set_paused(&self, bot: &str, paused: bool) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO bot_state (bot, paused) VALUES (?1, ?2)
             ON CONFLICT (bot) DO UPDATE SET paused = excluded.paused",
            params![bot, i64::from(paused)],
        )?;
        Ok(())
    }

    /// Marks a trigger key as seen; true when it was new.
    pub fn mark_seen(&self, bot: &str, key: &str) -> Result<bool, StoreError> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO seen (bot, key, at) VALUES (?1, ?2, ?3)",
            params![bot, key, now()],
        )?;
        Ok(n == 1)
    }

    /// Moves everything the store keeps under one bot id to another: items, workers, backlog,
    /// pause state, seen trigger keys and trigger baselines. One transaction: all of it or none.
    /// Whatever a deleted bot of the target name left behind is retired first, so the renamed
    /// bot neither collides with it nor inherits it.
    pub fn rename_bot(&self, from: &str, to: &str, tag: &str) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        retire(&tx, to, tag)?;
        for table in ["items", "workers", "bot_state", "seen", "backlog"] {
            tx.execute(
                &format!("UPDATE {table} SET bot = ?2 WHERE bot = ?1"),
                params![from, to],
            )?;
        }
        // Trigger baselines are keyed "baseline:<bot>:<source>".
        tx.execute(
            "UPDATE cursors SET key = 'baseline:' || ?2 || substr(key, length('baseline:' || ?1) + 1)
             WHERE substr(key, 1, length('baseline:' || ?1 || ':')) = 'baseline:' || ?1 || ':'",
            params![from, to],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Frees a deleted bot's id: its pause state, seen trigger keys, baselines and backlog go.
    /// Its item and worker history is relabeled `<bot>~<tag>`.
    pub fn retire_bot(&self, bot: &str, tag: &str) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        retire(&tx, bot, tag)?;
        tx.commit()?;
        Ok(())
    }

    /// How many of the bot's items are planned, working and waiting on me.
    pub fn open_counts(&self, bot: &str) -> Result<OpenCounts, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT status, COUNT(*) FROM items WHERE bot = ?1
             AND status IN ('planned','working','needs_you') GROUP BY status",
        )?;
        let mut counts = OpenCounts::default();
        for row in stmt.query_map([bot], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (status, n) = row?;
            let n = usize::try_from(n).unwrap_or(0);
            match status.as_str() {
                "planned" => counts.planned = n,
                "working" => counts.working = n,
                _ => counts.needs_you = n,
            }
        }
        Ok(counts)
    }

    /// When the bot's newest item from `source` was filed.
    pub fn last_filed(&self, bot: &str, source: &str) -> Result<Option<i64>, StoreError> {
        Ok(self.conn.query_row(
            "SELECT MAX(created_at) FROM items WHERE bot = ?1 AND source = ?2",
            params![bot, source],
            |r| r.get(0),
        )?)
    }

    /// Whether the bot has an open item from `source`.
    pub fn has_open(&self, bot: &str, source: &str) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM items WHERE bot = ?1 AND source = ?2
             AND status IN ('planned','working','needs_you'))",
            params![bot, source],
            |r| r.get(0),
        )?)
    }

    /// Cancels the bot's older items from `by`'s schedule entry that wait on me only because
    /// their turn never ran (their question starts with one of `question_prefixes`): `by`, a
    /// later run of the same schedule, did or retried the same work. Returns their ids.
    pub fn supersede_stalled(
        &self,
        by: &Item,
        question_prefixes: &[&str],
    ) -> Result<Vec<i64>, StoreError> {
        let Some(entry) = by.external_id.as_deref().and_then(schedule_entry) else {
            return Ok(Vec::new());
        };
        let waiting: Vec<(i64, Option<String>, Option<String>)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, external_id, question FROM items
                 WHERE bot = ?1 AND source = 'schedule' AND status = 'needs_you' AND id < ?2",
            )?;
            let rows = stmt.query_map(params![by.bot, by.id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let stalled: Vec<i64> = waiting
            .into_iter()
            .filter(|(_, key, question)| {
                key.as_deref().and_then(schedule_entry) == Some(entry)
                    && question
                        .as_deref()
                        .is_some_and(|q| question_prefixes.iter().any(|p| q.starts_with(p)))
            })
            .map(|(id, ..)| id)
            .collect();
        let note = format!("superseded by #{} from the same schedule", by.id);
        let tx = self.conn.unchecked_transaction()?;
        for &id in &stalled {
            self.transition(id, Status::Canceled, &note)?;
        }
        tx.commit()?;
        Ok(stalled)
    }

    pub fn backlog_entry(&self, id: i64) -> Result<BacklogEntry, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {BACKLOG_COLUMNS} FROM backlog WHERE id = ?1"),
                [id],
                row_to_backlog,
            )
            .optional()?
            .ok_or(StoreError::BacklogNotFound(id))
    }

    /// The bot's backlog (every bot's with `None`), next first. `open_only`: queued and candidates.
    pub fn backlog(
        &self,
        bot: Option<&str>,
        open_only: bool,
    ) -> Result<Vec<BacklogEntry>, StoreError> {
        let open = if open_only {
            "AND status IN ('queued','candidate')"
        } else {
            ""
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BACKLOG_COLUMNS} FROM backlog WHERE (?1 IS NULL OR bot = ?1) {open}
             ORDER BY bot, {BACKLOG_ORDER}"
        ))?;
        let rows = stmt.query_map([bot], row_to_backlog)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The newest change to any of the bot's candidates.
    pub fn candidates_changed_at(&self, bot: &str) -> Result<Option<i64>, StoreError> {
        Ok(self.conn.query_row(
            "SELECT MAX(updated_at) FROM backlog WHERE bot = ?1 AND status = 'candidate'",
            [bot],
            |r| r.get(0),
        )?)
    }

    /// Adds an entry by hand (or by the bot): queued, never touched by sync.
    pub fn add_backlog(
        &self,
        bot: &str,
        title: &str,
        body: &str,
        url: Option<&str>,
        rank: Option<i64>,
    ) -> Result<BacklogEntry, StoreError> {
        let at = now();
        let tx = self.conn.unchecked_transaction()?;
        let n: i64 = tx.query_row(
            "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'backlog'), 0)",
            [],
            |r| r.get(0),
        )?;
        tx.execute(
            &format!(
                "INSERT INTO backlog (bot, source, external_id, origin, title, body, url, rank, rank_set,
                     sort_at, status, decided, created_at, updated_at)
                 VALUES (?1, 'manual', ?2, '{ORIGIN_MANUAL}', ?3, ?4, ?5, ?6, ?7, ?8, 'queued', 1, ?8, ?8)"
            ),
            params![
                bot,
                format!("manual:{at}-{n}"),
                title,
                body,
                url,
                rank.unwrap_or(DEFAULT_RANK),
                i64::from(rank.is_some()),
                at
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        self.backlog_entry(id)
    }

    /// `keep`: queue it (a candidate, or one dropped earlier). Else drop it. Either way sync
    /// leaves the decision alone while the issue stays what it was (assigned or not).
    pub fn decide_backlog(
        &self,
        id: i64,
        keep: bool,
        reason: Option<&str>,
    ) -> Result<BacklogEntry, StoreError> {
        let entry = self.backlog_entry(id)?;
        if entry.status == BacklogStatus::Promoted {
            return Err(StoreError::BacklogState {
                id,
                status: entry.status.as_str(),
                action: if keep { "kept" } else { "dropped" },
            });
        }
        let to = if keep {
            BacklogStatus::Queued
        } else {
            BacklogStatus::Dropped
        };
        self.conn.execute(
            "UPDATE backlog SET status = ?2, decided = 1, reason = COALESCE(?3, reason), updated_at = ?4
             WHERE id = ?1",
            params![id, to.as_str(), reason, now()],
        )?;
        self.backlog_entry(id)
    }

    pub fn rank_backlog(&self, id: i64, rank: i64) -> Result<BacklogEntry, StoreError> {
        let entry = self.backlog_entry(id)?;
        if entry.status == BacklogStatus::Promoted {
            return Err(StoreError::BacklogState {
                id,
                status: entry.status.as_str(),
                action: "ranked",
            });
        }
        self.conn.execute(
            "UPDATE backlog SET rank = ?2, rank_set = 1, updated_at = ?3 WHERE id = ?1",
            params![id, rank, now()],
        )?;
        self.backlog_entry(id)
    }

    /// Brings the bot's `source` entries in line with the open issues a sync found: new ones
    /// are added, ones that came back are reopened, and the ones not found any more (closed, or
    /// no longer assigned the way they were) are dropped. Promoted entries are left alone: their
    /// item has the issue now. One transaction.
    pub fn sync_backlog(
        &self,
        bot: &str,
        source: &str,
        hits: &[BacklogHit],
    ) -> Result<SyncReport, StoreError> {
        let at = now();
        let tx = self.conn.unchecked_transaction()?;
        let mut report = SyncReport::default();
        for hit in hits {
            let current = tx
                .query_row(
                    &format!(
                        "SELECT {BACKLOG_COLUMNS} FROM backlog WHERE bot = ?1 AND source = ?2 AND external_id = ?3"
                    ),
                    params![bot, source, hit.external_id],
                    row_to_backlog,
                )
                .optional()?;
            let Some(entry) = current else {
                tx.execute(
                    "INSERT INTO backlog (bot, source, external_id, origin, title, body, url, rank,
                         sort_at, status, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                    params![
                        bot,
                        source,
                        hit.external_id,
                        hit.origin,
                        hit.title,
                        hit.body,
                        hit.url,
                        hit.rank,
                        hit.sort_at,
                        default_status(hit.origin).as_str(),
                        at
                    ],
                )?;
                report.added += 1;
                continue;
            };
            if entry.status == BacklogStatus::Promoted {
                continue;
            }
            // Assigned to me now, or not any more: the earlier decision was about the other case.
            let (status, decided, reason) = if entry.origin != hit.origin {
                let why = if hit.origin == ORIGIN_ASSIGNED {
                    "assigned to you"
                } else {
                    "no longer assigned to you"
                };
                (default_status(hit.origin), false, Some(why))
            } else if entry.status == BacklogStatus::Dropped && !entry.decided {
                report.reopened += 1;
                (default_status(hit.origin), false, Some("open again"))
            } else {
                (entry.status, entry.decided, None)
            };
            let rank = if entry.rank_set { entry.rank } else { hit.rank };
            tx.execute(
                "UPDATE backlog SET origin = ?2, title = ?3, body = ?4, url = ?5, rank = ?6, sort_at = ?7,
                     status = ?8, decided = ?9, reason = COALESCE(?10, reason), updated_at = ?11
                 WHERE id = ?1 AND (origin, title, body, url, rank, sort_at, status, decided)
                     IS NOT (?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    entry.id,
                    hit.origin,
                    hit.title,
                    hit.body,
                    hit.url,
                    rank,
                    hit.sort_at,
                    status.as_str(),
                    decided,
                    reason,
                    at
                ],
            )?;
        }
        let found: std::collections::HashSet<&str> =
            hits.iter().map(|h| h.external_id.as_str()).collect();
        let open: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, external_id FROM backlog WHERE bot = ?1 AND source = ?2
                 AND status IN ('queued','candidate') AND origin IN ('assigned','unassigned')",
            )?;
            stmt.query_map(params![bot, source], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (id, key) in open {
            if found.contains(key.as_str()) {
                continue;
            }
            tx.execute(
                "UPDATE backlog SET status = 'dropped', decided = 0, updated_at = ?2,
                     reason = 'closed, or no longer matches [[backlog.github]]'
                 WHERE id = ?1",
                params![id, at],
            )?;
            report.dropped += 1;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Takes the bot's next queued entry off the backlog and files it as a planned item. One
    /// transaction. `None` when nothing is queued. An entry whose item already exists (filed
    /// before) is marked promoted to that item and the next one is tried.
    pub fn promote_next(&self, bot: &str) -> Result<Option<(BacklogEntry, Item)>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        loop {
            let next = tx
                .query_row(
                    &format!(
                        "SELECT {BACKLOG_COLUMNS} FROM backlog WHERE bot = ?1 AND status = 'queued'
                         ORDER BY rank, sort_at, id LIMIT 1"
                    ),
                    [bot],
                    row_to_backlog,
                )
                .optional()?;
            let Some(entry) = next else {
                tx.commit()?;
                return Ok(None);
            };
            let key = entry.item_external_id();
            let new = NewItem {
                bot,
                source: entry.item_source(),
                external_id: Some(&key),
                title: &entry.title,
                body: &entry.body,
                url: entry.url.as_deref(),
            };
            let (item, reason) = match self.add_item(&new)? {
                Some(item) => (Some(item), "picked up"),
                None => (None, "already an item"),
            };
            let item_id: i64 = match &item {
                Some(i) => i.id,
                None => tx.query_row(
                    "SELECT id FROM items WHERE bot = ?1 AND source = ?2 AND external_id = ?3",
                    params![bot, new.source, key],
                    |r| r.get(0),
                )?,
            };
            tx.execute(
                "UPDATE backlog SET status = 'promoted', item_id = ?2, reason = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![entry.id, item_id, reason, now()],
            )?;
            if let Some(item) = item {
                self.event(item.id, "backlog", &entry.id.to_string())?;
                tx.commit()?;
                let entry = self.backlog_entry(entry.id)?;
                return Ok(Some((entry, item)));
            }
        }
    }

    pub fn cursor(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT value FROM cursors WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_cursor(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO cursors (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

/// The `schedule:<index>:` part of a scheduled item's key `schedule:<index>:<time>`, which
/// `daemon::scheduler` files: the schedule entry it came from.
fn schedule_entry(key: &str) -> Option<&str> {
    let index_and_time = key.strip_prefix("schedule:")?;
    let end = "schedule:".len() + index_and_time.find(':')? + 1;
    Some(&key[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat<'a>(bot: &'a str, title: &'a str) -> NewItem<'a> {
        NewItem {
            bot,
            source: "chat",
            external_id: None,
            title,
            body: title,
            url: None,
        }
    }

    #[test]
    fn supersede_closes_only_stalled_runs_of_the_same_schedule() {
        let s = Store::open_in_memory().unwrap();
        let file = |bot: &str, source: &str, key: Option<&str>| {
            let new = NewItem {
                bot,
                source,
                external_id: key,
                title: "tick",
                body: "tick",
                url: None,
            };
            let id = s.add_item(&new).unwrap().unwrap().id;
            s.transition(id, Status::Working, "turn").unwrap();
            id
        };
        let stalled = |bot: &str, source: &str, key: Option<&str>, question: &str| {
            let id = file(bot, source, key);
            s.ask(id, question).unwrap();
            id
        };
        let error = "The bot's agent reported an error (limit resets 7pm). Check its terminal.";
        let lost = "The message never started a turn: its terminal may show a dialog.";
        let prefixes = [
            "The bot's agent reported an error",
            "The message never started a turn",
        ];

        let failed = stalled(
            "a",
            "schedule",
            Some("schedule:0:2026-12-15T18:43:00+09:00"),
            error,
        );
        let never = stalled(
            "a",
            "schedule",
            Some("schedule:0:2026-12-15T18:48:00+09:00"),
            lost,
        );
        let other_entry = stalled(
            "a",
            "schedule",
            Some("schedule:1:2026-12-15T18:48:00+09:00"),
            error,
        );
        let chat = stalled("a", "chat", None, error);
        let asked = stalled(
            "a",
            "schedule",
            Some("schedule:0:2026-12-15T18:49:00+09:00"),
            "which env?",
        );
        let other_bot = stalled(
            "b",
            "schedule",
            Some("schedule:0:2026-12-15T18:50:00+09:00"),
            error,
        );
        let by = s
            .item(file(
                "a",
                "schedule",
                Some("schedule:0:2026-12-15T18:53:00+09:00"),
            ))
            .unwrap();
        let later = stalled(
            "a",
            "schedule",
            Some("schedule:0:2026-12-15T18:58:00+09:00"),
            error,
        );

        assert_eq!(
            s.supersede_stalled(&by, &prefixes).unwrap(),
            vec![failed, never]
        );
        for id in [failed, never] {
            let item = s.item(id).unwrap();
            assert_eq!(item.status, Status::Canceled);
            let note: String = s
                .conn
                .query_row(
                    "SELECT data FROM item_events WHERE item_id = ?1 ORDER BY id DESC LIMIT 1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                note,
                format!("superseded by #{} from the same schedule", by.id)
            );
        }
        for id in [other_entry, chat, asked, other_bot, later] {
            assert_eq!(s.item(id).unwrap().status, Status::NeedsYou, "item {id}");
        }
        assert!(s.supersede_stalled(&by, &prefixes).unwrap().is_empty());

        let not_scheduled = s.item(file("a", "chat", None)).unwrap();
        assert!(
            s.supersede_stalled(&not_scheduled, &prefixes)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn happy_path() {
        let s = Store::open_in_memory().unwrap();
        let item = s.add_item(&chat("a", "hello")).unwrap().unwrap();
        assert_eq!(item.status, Status::Planned);
        s.transition(item.id, Status::Working, "").unwrap();
        s.set_reply(item.id, "hi").unwrap();
        let done = s.transition(item.id, Status::Done, "").unwrap();
        assert_eq!(done.reply.as_deref(), Some("hi"));
    }

    #[test]
    fn finished_items_stay_finished() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_item(&chat("a", "x")).unwrap().unwrap().id;
        s.transition(id, Status::Working, "").unwrap();
        s.transition(id, Status::Done, "").unwrap();
        for to in [Status::Planned, Status::Working, Status::NeedsYou] {
            assert!(matches!(
                s.transition(id, to, ""),
                Err(StoreError::BadTransition { .. })
            ));
        }
        assert!(matches!(
            s.transition(99, Status::Done, ""),
            Err(StoreError::NotFound(99))
        ));
    }

    #[test]
    fn needs_you_round_trip_keeps_answer() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_item(&chat("a", "deploy?")).unwrap().unwrap().id;
        s.transition(id, Status::Working, "").unwrap();
        let asked = s.ask(id, "which env?").unwrap();
        assert_eq!(asked.question.as_deref(), Some("which env?"));
        let answered = s.answer(id, "staging").unwrap();
        assert_eq!(answered.status, Status::Planned);
        assert!(answered.question.is_none());
        assert!(answered.body.ends_with("[answer] staging"));
    }

    #[test]
    fn triggers_dedupe_on_external_id() {
        let s = Store::open_in_memory().unwrap();
        let new = NewItem {
            bot: "a",
            source: "github",
            external_id: Some("o/r#1"),
            title: "t",
            body: "b",
            url: None,
        };
        assert!(s.add_item(&new).unwrap().is_some());
        assert!(s.add_item(&new).unwrap().is_none());
        let other_bot = NewItem {
            bot: "b",
            ..new.clone()
        };
        assert!(s.add_item(&other_bot).unwrap().is_some());
    }

    #[test]
    fn recent_items_puts_needs_you_first() {
        let s = Store::open_in_memory().unwrap();
        let a = s.add_item(&chat("a", "1")).unwrap().unwrap().id;
        let b = s.add_item(&chat("a", "2")).unwrap().unwrap().id;
        s.transition(b, Status::Working, "").unwrap();
        s.ask(b, "?").unwrap();
        let ids: Vec<i64> = s.recent_items(10).unwrap().iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![b, a]);
    }

    #[test]
    fn a_deleted_bots_name_is_free_for_a_rename() {
        let s = Store::open_in_memory().unwrap();
        let trig = |bot: &'static str| NewItem {
            bot,
            source: "github",
            external_id: Some("o/r#1"),
            title: "t",
            body: "b",
            url: None,
        };
        // `foo` saw a trigger, was paused, then was deleted.
        let old = s.add_item(&trig("foo")).unwrap().unwrap().id;
        s.mark_seen("foo", "o/r#1").unwrap();
        s.set_paused("foo", true).unwrap();
        s.set_cursor("baseline:foo:github", "x").unwrap();
        s.retire_bot("foo", "t1").unwrap();
        // `bar` has the same trigger (same unique key) and is renamed to `foo`.
        s.add_item(&trig("bar")).unwrap().unwrap();
        s.rename_bot("bar", "foo", "t2").unwrap();
        assert!(!s.paused("foo").unwrap(), "no inherited pause");
        assert!(
            s.mark_seen("foo", "o/r#1").unwrap(),
            "no inherited seen keys"
        );
        assert!(s.cursor("baseline:foo:github").unwrap().is_none());
        assert_eq!(
            s.item(old).unwrap().bot,
            "foo~t1",
            "old history kept, relabeled"
        );
    }

    #[test]
    fn rename_over_leftovers_from_before_retire_existed() {
        // Rows a deleted bot left behind before deletes retired them: rename still succeeds.
        let s = Store::open_in_memory().unwrap();
        let new = |bot: &'static str| NewItem {
            bot,
            source: "github",
            external_id: Some("k"),
            title: "t",
            body: "b",
            url: None,
        };
        s.add_item(&new("foo")).unwrap();
        s.set_paused("foo", true).unwrap();
        s.add_item(&new("bar")).unwrap();
        s.set_paused("bar", false).unwrap();
        s.rename_bot("bar", "foo", "t").unwrap();
        assert!(!s.paused("foo").unwrap());
    }

    fn hit(n: u32, origin: &'static str, rank: i64, sort_at: i64) -> BacklogHit {
        BacklogHit {
            external_id: format!("issue:o/r#{n}"),
            origin,
            title: format!("Issue o/r#{n}"),
            body: format!("body {n}"),
            url: format!("https://github.com/o/r/issues/{n}"),
            rank,
            sort_at,
        }
    }

    fn open_backlog(s: &Store, bot: &str) -> Vec<(String, BacklogStatus)> {
        s.backlog(Some(bot), true)
            .unwrap()
            .into_iter()
            .map(|e| (e.external_id, e.status))
            .collect()
    }

    #[test]
    fn sync_queues_assigned_lists_candidates_and_drops_what_is_gone() {
        let s = Store::open_in_memory().unwrap();
        let first = [
            hit(1, ORIGIN_ASSIGNED, 4, 30),
            hit(2, ORIGIN_ASSIGNED, 1, 50),
            hit(3, ORIGIN_UNASSIGNED, 4, 10),
            hit(4, ORIGIN_ASSIGNED, 4, 20),
        ];
        let r = s.sync_backlog("a", "github", &first).unwrap();
        assert_eq!(
            r,
            SyncReport {
                added: 4,
                reopened: 0,
                dropped: 0
            }
        );
        // Queued first, by rank (p1 before none), then oldest update first; then candidates.
        assert_eq!(
            open_backlog(&s, "a"),
            [
                ("issue:o/r#2".to_string(), BacklogStatus::Queued),
                ("issue:o/r#4".to_string(), BacklogStatus::Queued),
                ("issue:o/r#1".to_string(), BacklogStatus::Queued),
                ("issue:o/r#3".to_string(), BacklogStatus::Candidate),
            ]
        );
        // The same result again changes nothing.
        let before = s.backlog(Some("a"), false).unwrap();
        assert_eq!(
            s.sync_backlog("a", "github", &first).unwrap(),
            SyncReport::default()
        );
        let after = s.backlog(Some("a"), false).unwrap();
        assert_eq!(
            before.iter().map(|e| e.updated_at).collect::<Vec<_>>(),
            after.iter().map(|e| e.updated_at).collect::<Vec<_>>()
        );
        // #4 closed, #3 assigned to me: #4 is dropped with a reason, #3 is queued.
        let second = [
            hit(1, ORIGIN_ASSIGNED, 4, 30),
            hit(2, ORIGIN_ASSIGNED, 1, 50),
            hit(3, ORIGIN_ASSIGNED, 4, 10),
        ];
        let r = s.sync_backlog("a", "github", &second).unwrap();
        assert_eq!(r.dropped, 1);
        let all = s.backlog(Some("a"), false).unwrap();
        let four = all.iter().find(|e| e.external_id == "issue:o/r#4").unwrap();
        assert_eq!(four.status, BacklogStatus::Dropped);
        assert!(four.reason.as_deref().unwrap().contains("closed"));
        let three = all.iter().find(|e| e.external_id == "issue:o/r#3").unwrap();
        assert_eq!(
            (three.status, three.reason.as_deref()),
            (BacklogStatus::Queued, Some("assigned to you"))
        );
        // #4 reopened: back in the queue.
        let r = s.sync_backlog("a", "github", &first[..]).unwrap();
        assert_eq!(r.reopened, 1);
        assert!(open_backlog(&s, "a").contains(&("issue:o/r#4".into(), BacklogStatus::Queued)));
        // Another bot's backlog is its own.
        assert!(open_backlog(&s, "b").is_empty());
    }

    #[test]
    fn sync_keeps_decisions_and_hand_set_ranks() {
        let s = Store::open_in_memory().unwrap();
        let hits = [
            hit(1, ORIGIN_UNASSIGNED, 4, 1),
            hit(2, ORIGIN_UNASSIGNED, 4, 2),
            hit(3, ORIGIN_ASSIGNED, 2, 3),
        ];
        s.sync_backlog("a", "github", &hits).unwrap();
        let id = |n: u32| {
            s.backlog(Some("a"), false)
                .unwrap()
                .into_iter()
                .find(|e| e.external_id == format!("issue:o/r#{n}"))
                .unwrap()
                .id
        };
        s.decide_backlog(id(1), true, Some("touches my reset code"))
            .unwrap();
        s.decide_backlog(id(2), false, Some("python bindings"))
            .unwrap();
        s.rank_backlog(id(3), 0).unwrap();
        s.sync_backlog("a", "github", &hits).unwrap();
        let one = s.backlog_entry(id(1)).unwrap();
        assert_eq!(
            (one.status, one.reason.as_deref()),
            (BacklogStatus::Queued, Some("touches my reset code"))
        );
        assert_eq!(
            s.backlog_entry(id(2)).unwrap().status,
            BacklogStatus::Dropped
        );
        assert_eq!(
            s.backlog_entry(id(3)).unwrap().rank,
            0,
            "hand-set rank kept"
        );
        // A kept candidate that disappears (closed) is dropped like any other.
        s.sync_backlog("a", "github", &hits[1..]).unwrap();
        assert_eq!(
            s.backlog_entry(id(1)).unwrap().status,
            BacklogStatus::Dropped
        );
        // A dropped candidate assigned to me later is queued: assignment overrides triage.
        s.sync_backlog("a", "github", &[hit(2, ORIGIN_ASSIGNED, 4, 2)])
            .unwrap();
        assert_eq!(
            s.backlog_entry(id(2)).unwrap().status,
            BacklogStatus::Queued
        );
    }

    #[test]
    fn promote_takes_the_top_entry_once() {
        let s = Store::open_in_memory().unwrap();
        s.sync_backlog(
            "a",
            "github",
            &[hit(1, ORIGIN_ASSIGNED, 4, 1), hit(2, ORIGIN_ASSIGNED, 1, 2)],
        )
        .unwrap();
        let manual = s
            .add_backlog("a", "write docs", "the README", None, Some(9))
            .unwrap();
        assert_eq!(manual.status, BacklogStatus::Queued);

        let (entry, item) = s.promote_next("a").unwrap().unwrap();
        assert_eq!(entry.external_id, "issue:o/r#2", "p1 first");
        assert_eq!(entry.status, BacklogStatus::Promoted);
        assert_eq!(entry.item_id, Some(item.id));
        assert_eq!(
            (item.source.as_str(), item.external_id.as_deref()),
            ("github", Some("issue:o/r#2"))
        );
        assert_eq!(item.status, Status::Planned);
        assert_eq!(item.title, "Issue o/r#2");

        let (_, second) = s.promote_next("a").unwrap().unwrap();
        assert_eq!(second.external_id.as_deref(), Some("issue:o/r#1"));
        let (_, third) = s.promote_next("a").unwrap().unwrap();
        assert_eq!(third.source, "backlog", "manual entries are not GitHub's");
        assert!(s.promote_next("a").unwrap().is_none());
        // A promoted entry is left alone by sync and can't be kept, dropped or ranked.
        s.sync_backlog("a", "github", &[]).unwrap();
        assert_eq!(
            s.backlog_entry(entry.id).unwrap().status,
            BacklogStatus::Promoted
        );
        assert!(s.decide_backlog(entry.id, false, None).is_err());
        assert!(s.rank_backlog(entry.id, 0).is_err());
    }

    #[test]
    fn promote_skips_an_issue_that_is_already_an_item() {
        let s = Store::open_in_memory().unwrap();
        let existing = s
            .add_item(&NewItem {
                bot: "a",
                source: "github",
                external_id: Some("issue:o/r#1"),
                title: "t",
                body: "b",
                url: None,
            })
            .unwrap()
            .unwrap();
        s.sync_backlog(
            "a",
            "github",
            &[hit(1, ORIGIN_ASSIGNED, 1, 1), hit(2, ORIGIN_ASSIGNED, 2, 1)],
        )
        .unwrap();
        let (_, item) = s.promote_next("a").unwrap().unwrap();
        assert_eq!(item.external_id.as_deref(), Some("issue:o/r#2"));
        let one = s
            .backlog(Some("a"), false)
            .unwrap()
            .into_iter()
            .find(|e| e.external_id == "issue:o/r#1")
            .unwrap();
        assert_eq!(
            (one.status, one.item_id, one.reason.as_deref()),
            (
                BacklogStatus::Promoted,
                Some(existing.id),
                Some("already an item")
            )
        );
    }

    #[test]
    fn progress_shows_only_while_working() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_item(&chat("a", "long job")).unwrap().unwrap().id;
        assert!(matches!(
            s.progress(id, "reading code"),
            Err(StoreError::NotWorking { .. })
        ));
        s.transition(id, Status::Working, "").unwrap();
        assert_eq!(
            s.progress(id, "reading code").unwrap().reply.as_deref(),
            Some("reading code")
        );
        s.set_reply(id, "the answer").unwrap();
        s.transition(id, Status::Done, "").unwrap();
        assert!(s.progress(id, "late").is_err());
        assert_eq!(s.item(id).unwrap().reply.as_deref(), Some("the answer"));
    }

    #[test]
    fn open_counts_and_answers() {
        let s = Store::open_in_memory().unwrap();
        let a = s.add_item(&chat("a", "1")).unwrap().unwrap().id;
        let b = s.add_item(&chat("a", "2")).unwrap().unwrap().id;
        s.add_item(&chat("other", "3")).unwrap();
        s.transition(b, Status::Working, "").unwrap();
        s.ask(b, "ok?").unwrap();
        assert_eq!(
            s.open_counts("a").unwrap(),
            OpenCounts {
                planned: 1,
                working: 0,
                needs_you: 1
            }
        );
        s.answer(b, "yes").unwrap();
        s.transition(b, Status::Working, "").unwrap();
        s.ask(b, "sure?").unwrap();
        s.answer(b, "very").unwrap();
        assert_eq!(s.answers(b).unwrap(), ["yes", "very"]);
        assert!(s.answers(a).unwrap().is_empty());
    }

    #[test]
    fn retire_clears_the_backlog_and_rename_moves_it() {
        let s = Store::open_in_memory().unwrap();
        s.sync_backlog("foo", "github", &[hit(1, ORIGIN_ASSIGNED, 4, 1)])
            .unwrap();
        s.retire_bot("foo", "t1").unwrap();
        assert!(open_backlog(&s, "foo").is_empty(), "a new foo starts clean");
        assert!(s.backlog(None, false).unwrap().is_empty());
        s.sync_backlog("bar", "github", &[hit(1, ORIGIN_ASSIGNED, 4, 1)])
            .unwrap();
        s.rename_bot("bar", "baz", "t2").unwrap();
        assert_eq!(open_backlog(&s, "baz").len(), 1);
        assert!(open_backlog(&s, "bar").is_empty());
    }

    #[test]
    fn upgrading_a_backlog_preserves_ids_and_never_reuses_deleted_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(&BACKLOG_SCHEMA.replace(" AUTOINCREMENT", ""))
            .unwrap();
        let legacy = Store { conn };
        legacy
            .sync_backlog("old", "github", &[hit(1, ORIGIN_ASSIGNED, 4, 1)])
            .unwrap();
        let (entry, item) = legacy.promote_next("old").unwrap().unwrap();

        let s = Store::init(legacy.conn).unwrap();
        assert_eq!(s.backlog_entry(entry.id).unwrap().item_id, Some(item.id));
        s.retire_bot("old", "t1").unwrap();
        let next = s.add_backlog("new", "next", "", None, None).unwrap();
        assert!(next.id > entry.id);
        assert!(s.backlog_entry(entry.id).is_err());
        assert_eq!(s.item(item.id).unwrap().bot, "old~t1");
    }

    #[test]
    fn workers_and_pause() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_item(&chat("a", "fix")).unwrap().unwrap().id;
        s.add_worker(&Worker {
            name: "w-1".into(),
            item_id: id,
            bot: "a".into(),
            repo: "/r".into(),
            worktree: "/w".into(),
            branch: "bot/a-1".into(),
            status: "running".into(),
            pr_url: None,
            summary: None,
            created_at: 0,
        })
        .unwrap();
        assert_eq!(s.running_workers_for(id).unwrap(), 1);
        s.finish_worker("w-1", "done", Some("https://x/pull/1"), None)
            .unwrap();
        assert_eq!(s.running_workers_for(id).unwrap(), 0);
        assert!(!s.paused("a").unwrap());
        s.set_paused("a", true).unwrap();
        assert!(s.paused("a").unwrap());
    }
}
