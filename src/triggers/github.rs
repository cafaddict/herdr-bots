//! GitHub through the `gh` CLI (it already holds the user's auth).

use anyhow::{Context, bail};
use serde::Deserialize;
use tokio::process::Command;

use super::Found;
use crate::config::{BacklogGithub, BacklogKind, GithubConfig, GithubEvent};
use crate::store::{BacklogHit, DEFAULT_RANK, ORIGIN_ASSIGNED, ORIGIN_UNASSIGNED};

#[derive(Debug, Deserialize)]
struct Login {
    login: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    name_with_owner: String,
}

/// One row of `gh search prs|issues --json ...`.
#[derive(Debug, Deserialize)]
struct SearchHit {
    number: u64,
    title: String,
    url: String,
    #[serde(default)]
    body: String,
    author: Login,
    repository: Repo,
    #[serde(default)]
    labels: Vec<Label>,
    #[serde(default, rename = "updatedAt")]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Label {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrChecks {
    head_ref_oid: String,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
}

#[derive(Debug, Deserialize)]
struct Check {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context: Option<String>,
    /// CheckRun
    #[serde(default)]
    conclusion: Option<String>,
    /// StatusContext
    #[serde(default)]
    state: Option<String>,
}

impl Check {
    fn failed(&self) -> bool {
        let bad = |s: &Option<String>| {
            s.as_deref()
                .is_some_and(|v| matches!(v, "FAILURE" | "TIMED_OUT" | "ERROR" | "STARTUP_FAILURE"))
        };
        bad(&self.conclusion) || bad(&self.state)
    }

    fn label(&self) -> &str {
        self.name
            .as_deref()
            .or(self.context.as_deref())
            .unwrap_or("check")
    }
}

const SEARCH_FIELDS: &str = "number,title,url,body,author,repository";
const BACKLOG_FIELDS: &str = "number,title,url,body,author,repository,labels,updatedAt";
/// GitHub search returns at most this many; a backlog that reaches it is cut short.
const BACKLOG_LIMIT: usize = 1000;

pub async fn whoami(gh: &str) -> anyhow::Result<String> {
    Ok(run(gh, &["api", "user", "--jq", ".login"])
        .await?
        .trim()
        .to_owned())
}

pub async fn poll(gh: &str, cfg: &GithubConfig) -> anyhow::Result<Vec<Found>> {
    let mut found = Vec::new();
    for event in &cfg.events {
        match event {
            GithubEvent::ReviewRequested => {
                for hit in search(gh, "prs", "--review-requested=@me", &cfg.repos).await? {
                    found.push(hit_to_found(hit, "review", "Review requested"));
                }
            }
            GithubEvent::Assigned => {
                for hit in search(gh, "issues", "--assignee=@me", &cfg.repos).await? {
                    found.push(hit_to_found(hit, "assigned", "Assigned to you"));
                }
            }
            GithubEvent::CiFailed => {
                for hit in search(gh, "prs", "--author=@me", &cfg.repos).await? {
                    if let Some(f) = ci_failure(gh, hit).await? {
                        found.push(f);
                    }
                }
            }
        }
    }
    Ok(found)
}

async fn search(
    gh: &str,
    kind: &str,
    filter: &str,
    repos: &[String],
) -> anyhow::Result<Vec<SearchHit>> {
    search_with(gh, kind, filter, repos, 50, SEARCH_FIELDS).await
}

async fn search_with(
    gh: &str,
    kind: &str,
    filter: &str,
    repos: &[String],
    limit: usize,
    fields: &str,
) -> anyhow::Result<Vec<SearchHit>> {
    let limit = format!("--limit={limit}");
    let mut args = vec![
        "search",
        kind,
        filter,
        "--state=open",
        &limit,
        "--json",
        fields,
    ];
    for repo in repos {
        args.extend(["--repo", repo.as_str()]);
    }
    let out = run(gh, &args).await?;
    parse_hits(&out)
}

/// Every open issue one `[[backlog.github]]` entry covers. `gh` pages through the results.
/// Refuses a result as big as GitHub's search cap: some issues would be missing, and sync would
/// drop their entries as if they had closed.
pub async fn backlog_hits(gh: &str, entry: &BacklogGithub) -> anyhow::Result<Vec<BacklogHit>> {
    let (filter, origin) = match entry.kind {
        BacklogKind::Assigned => ("--assignee=@me", ORIGIN_ASSIGNED),
        BacklogKind::Unassigned => ("--no-assignee", ORIGIN_UNASSIGNED),
    };
    let hits = search_with(
        gh,
        "issues",
        filter,
        &entry.repos,
        BACKLOG_LIMIT,
        BACKLOG_FIELDS,
    )
    .await?;
    if hits.len() >= BACKLOG_LIMIT {
        bail!(
            "{} {} issues is GitHub's search limit; name fewer repos",
            hits.len(),
            entry.kind.as_str()
        );
    }
    Ok(hits
        .into_iter()
        .map(|h| hit_to_backlog(h, origin))
        .collect())
}

/// Priority labels first (`priority:urgent`, then `p1`..`p3`), then everything else.
fn label_rank(labels: &[Label]) -> i64 {
    labels
        .iter()
        .filter_map(|l| {
            let name = l.name.to_ascii_lowercase().replace(' ', "");
            let name = name.strip_prefix("priority:").unwrap_or(&name);
            match name {
                "urgent" | "p0" => Some(0),
                "p1" => Some(1),
                "p2" => Some(2),
                "p3" => Some(3),
                _ => None,
            }
        })
        .min()
        .unwrap_or(DEFAULT_RANK)
}

fn hit_to_backlog(hit: SearchHit, origin: &'static str) -> BacklogHit {
    let repo = hit.repository.name_with_owner;
    let rank = label_rank(&hit.labels);
    let sort_at = hit
        .updated_at
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.timestamp_millis())
        .unwrap_or(0);
    let labels: Vec<&str> = hit.labels.iter().map(|l| l.name.as_str()).collect();
    let mut facts = vec![format!("opened by {}", hit.author.login)];
    if !labels.is_empty() {
        facts.push(format!("labels: {}", labels.join(", ")));
    }
    if let Some(updated) = &hit.updated_at {
        facts.push(format!("updated {updated}"));
    }
    BacklogHit {
        external_id: format!("issue:{repo}#{}", hit.number),
        origin,
        title: format!("Issue {repo}#{}: {}", hit.number, hit.title),
        body: format!("{}\n\n{}", facts.join(" · "), hit.body),
        url: hit.url,
        rank,
        sort_at,
    }
}

fn parse_hits(json: &str) -> anyhow::Result<Vec<SearchHit>> {
    serde_json::from_str(json).context("gh search output")
}

fn hit_to_found(hit: SearchHit, kind: &str, what: &str) -> Found {
    let repo = hit.repository.name_with_owner;
    Found {
        key: format!("{kind}:{repo}#{}", hit.number),
        source: "github",
        title: format!("{what}: {repo}#{} {}", hit.number, hit.title),
        body: hit.body,
        url: hit.url,
        author: hit.author.login,
    }
}

/// A failed check on the PR's current head; keyed by head SHA so a new push can fail again.
async fn ci_failure(gh: &str, hit: SearchHit) -> anyhow::Result<Option<Found>> {
    let repo = hit.repository.name_with_owner.clone();
    let number = hit.number.to_string();
    let out = run(
        gh,
        &[
            "pr",
            "view",
            &number,
            "-R",
            &repo,
            "--json",
            "headRefOid,statusCheckRollup",
        ],
    )
    .await?;
    let checks: PrChecks = serde_json::from_str(&out).context("gh pr view output")?;
    let failed: Vec<&str> = checks
        .status_check_rollup
        .iter()
        .filter(|c| c.failed())
        .map(Check::label)
        .collect();
    if failed.is_empty() {
        return Ok(None);
    }
    let sha = &checks.head_ref_oid[..checks.head_ref_oid.len().min(12)];
    Ok(Some(Found {
        key: format!("ci:{repo}#{}@{sha}", hit.number),
        source: "github",
        title: format!("CI failed: {repo}#{} {}", hit.number, hit.title),
        body: format!("Failed checks on {sha}: {}", failed.join(", ")),
        url: hit.url,
        author: hit.author.login,
    }))
}

async fn run(gh: &str, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new(gh)
        .args(args)
        .output()
        .await
        .with_context(|| format!("could not run {gh}"))?;
    if !out.status.success() {
        bail!(
            "gh {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HITS: &str = r#"[{"number":12,"title":"Fix login","url":"https://github.com/o/r/pull/12",
        "body":"please","author":{"login":"alice","type":"User"},
        "repository":{"name":"r","nameWithOwner":"o/r"}}]"#;

    #[test]
    fn search_hit_becomes_found() {
        let hit = parse_hits(HITS).unwrap().into_iter().next().unwrap();
        let f = hit_to_found(hit, "review", "Review requested");
        assert_eq!(f.key, "review:o/r#12");
        assert_eq!(f.author, "alice");
        assert_eq!(f.title, "Review requested: o/r#12 Fix login");
    }

    const ISSUES: &str = r#"[
        {"number":881,"title":"reset hangs","url":"https://github.com/o/r/issues/881","body":"steps",
         "author":{"login":"alice"},"repository":{"name":"r","nameWithOwner":"o/r"},
         "labels":[{"name":"bug"},{"name":"P2"}],"updatedAt":"2026-11-30T05:56:27Z"},
        {"number":14,"title":"docs","url":"https://github.com/o/r/issues/14",
         "author":{"login":"bob"},"repository":{"name":"r","nameWithOwner":"o/r"},"labels":[]}]"#;

    #[test]
    fn issues_become_backlog_hits() {
        let hits: Vec<BacklogHit> = parse_hits(ISSUES)
            .unwrap()
            .into_iter()
            .map(|h| hit_to_backlog(h, ORIGIN_ASSIGNED))
            .collect();
        let first = &hits[0];
        assert_eq!(first.external_id, "issue:o/r#881");
        assert_eq!(first.title, "Issue o/r#881: reset hangs");
        assert_eq!(first.rank, 2);
        assert_eq!(first.sort_at, 1_796_018_187_000);
        assert!(first.body.starts_with(
            "opened by alice · labels: bug, P2 · updated 2026-11-30T05:56:27Z\n\nsteps"
        ));
        let second = &hits[1];
        assert_eq!((second.rank, second.sort_at), (DEFAULT_RANK, 0));
        assert_eq!(second.body, "opened by bob\n\n");
    }

    #[test]
    fn priority_labels_rank_first() {
        let labels = |names: &[&str]| -> Vec<Label> {
            names.iter().map(|n| Label { name: (*n).into() }).collect()
        };
        assert_eq!(label_rank(&labels(&["p3", "p1"])), 1);
        assert_eq!(label_rank(&labels(&["priority:urgent", "p1"])), 0);
        assert_eq!(label_rank(&labels(&["Priority: P2"])), 2);
        assert_eq!(label_rank(&labels(&["bug", "p10"])), DEFAULT_RANK);
    }

    #[test]
    fn check_failure_detection() {
        let checks: PrChecks = serde_json::from_str(
            r#"{"headRefOid":"abc","statusCheckRollup":[
                {"__typename":"CheckRun","name":"build","conclusion":"SUCCESS"},
                {"__typename":"CheckRun","name":"test","conclusion":"FAILURE"},
                {"__typename":"StatusContext","context":"ci/lint","state":"ERROR"},
                {"__typename":"CheckRun","name":"slow","conclusion":""}]}"#,
        )
        .unwrap();
        let failed: Vec<&str> = checks
            .status_check_rollup
            .iter()
            .filter(|c| c.failed())
            .map(Check::label)
            .collect();
        assert_eq!(failed, ["test", "ci/lint"]);
    }
}
