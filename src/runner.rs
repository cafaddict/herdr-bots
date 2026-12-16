//! One actor per bot: takes turns off its queue one at a time, so a bot never has two
//! conversations going in the same terminal.

use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::agent::{Readiness, TurnEnd, agent_argv, drive_turn, ensure_agent};
use crate::app::{App, Turn, terminal_name};
use crate::store::{Item, Status};
use crate::{backlog, templates};

/// How the needs-you question starts when the agent's turn ended in an error.
const AGENT_ERROR: &str = "The bot's agent reported an error";
/// How the needs-you question starts when the pasted message never started a turn.
const NOT_STARTED: &str = "The message never started a turn";

/// Starts the bot's actor if it has none, and queues its planned items.
pub fn ensure_actor(app: &Arc<App>, bot: &str) {
    let store = app.store();
    if app.bot(bot).is_none() || app.has_actor(bot) {
        return;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    app.register_actor(bot, tx);
    drop(store);
    tokio::spawn(actor(Arc::clone(app), bot.to_owned(), rx));
    requeue_planned(app, bot);
}

pub fn requeue_planned(app: &App, bot: &str) {
    let planned = app
        .store()
        .items_with_status(Status::Planned)
        .unwrap_or_default();
    for item in planned.into_iter().filter(|i| i.bot == bot) {
        app.enqueue(
            bot,
            Turn {
                item: item.id,
                note: None,
            },
        );
    }
}

async fn actor(app: Arc<App>, bot: String, mut rx: mpsc::UnboundedReceiver<Turn>) {
    while let Some(turn) = rx.recv().await {
        if let Err(e) = run_turn(&app, &bot, &turn).await {
            warn!(bot, item = turn.item, "turn failed: {e:#}");
            let store = app.store();
            if let Ok(item) = store.item(turn.item)
                && item.status == Status::Working
            {
                let _ = store.ask(
                    turn.item,
                    &format!("herdr-bots couldn't run this turn: {e:#}"),
                );
            }
        }
        // The turn may have made room (done, or now waiting on me): take the next backlog entry.
        backlog::promote_if_idle(&app, &bot);
        app.changed.notify_one();
    }
}

async fn run_turn(app: &App, bot_id: &str, turn: &Turn) -> anyhow::Result<()> {
    let (bot, item) = {
        let store = app.store();
        let Some(bot) = app.bot(bot_id) else {
            return Ok(());
        };
        if store.paused(bot_id)? {
            return Ok(()); // stays planned; `resume` queues it again
        }
        let item = store.item(turn.item)?;
        let item = match item.status {
            Status::Planned => store.transition(item.id, Status::Working, "turn")?,
            // A continuation (a worker reported back) on an item that's still open.
            Status::Working if turn.note.is_some() => item,
            _ => return Ok(()), // answered twice, canceled meanwhile, ...
        };
        (bot, item)
    };
    app.changed.notify_one();
    info!(bot = bot_id, item = item.id, "turn");

    let name = terminal_name(bot_id);
    let home = app.paths.bot_home(bot_id);
    std::fs::create_dir_all(home.join("outbox"))?;
    let argv = agent_argv(bot.agent, bot.permission, bot.model.as_deref());
    let readiness = ensure_agent(&app.hc, &name, &home, &[("herdr-bot", bot_id)], &argv).await?;
    if readiness == Readiness::Blocked {
        app.store().ask(
            item.id,
            "The bot's agent is waiting on a first-start dialog (folder trust or permissions). \
             Open the bot from the panel, answer it, then reply here to continue.",
        )?;
        return Ok(());
    }

    let outbox = app.paths.outbox(bot_id, item.id);
    let _ = std::fs::remove_file(&outbox); // only this turn's answer counts
    let answers = app.store().answers(item.id)?;
    let _running = app.mark_running(bot_id, item.id);
    let still_working = || {
        app.store()
            .item(item.id)
            .is_ok_and(|i| i.status == Status::Working)
    };
    let end = drive_turn(
        &app.hc,
        &name,
        &templates::turn_message(&item, &answers, turn.note.as_deref()),
        still_working,
    )
    .await?;
    finish_turn(app, &item, &name, &end, &outbox).await
}

async fn finish_turn(
    app: &App,
    item: &Item,
    terminal: &str,
    end: &TurnEnd,
    outbox: &std::path::Path,
) -> anyhow::Result<()> {
    let reply = match std::fs::read_to_string(outbox) {
        Ok(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    };
    let reply = match reply {
        Some(r) => r,
        None => {
            let tail = app.hc.read(terminal, 40).await.unwrap_or_default();
            format!(
                "(no outbox/{}.md; last lines of the terminal)\n\n{}",
                item.id,
                tail.trim_end()
            )
        }
    };
    let store = app.store();
    store.set_reply(item.id, &reply)?;
    let current = store.item(item.id)?;
    if current.status != Status::Working {
        return Ok(()); // the bot asked a question (needs-you) or someone canceled it
    }
    match end {
        TurnEnd::Finished if store.running_workers_for(item.id)? > 0 => {} // workers will report back
        TurnEnd::Finished => {
            store.transition(item.id, Status::Done, "turn finished")?;
        }
        TurnEnd::Blocked => {
            store.ask(item.id, "The bot is waiting for a permission answer in its terminal. Open it from the panel.")?;
        }
        TurnEnd::Exited(code) => {
            store.ask(
                item.id,
                &format!("The bot's agent exited (code {code:?}). Reply to start it again."),
            )?;
        }
        TurnEnd::Failed => {
            let cause = limit_line(&reply)
                .map(|line| format!(" ({line})"))
                .unwrap_or_default();
            store.ask(
                item.id,
                &format!("{AGENT_ERROR}{cause}. Check its terminal, then reply to retry."),
            )?;
        }
        TurnEnd::NotStarted => {
            store.ask(
                item.id,
                &format!(
                    "{NOT_STARTED}: the bot's agent stayed idle after it was pasted in. Its \
                     terminal may be showing a dialog or prompt. Open the bot from the panel, \
                     clear it, then reply here to send it again."
                ),
            )?;
        }
    }
    // A later run of the same schedule did (or retried) the work of the runs that never ran, so
    // at most one stalled run waits on me, and none once a run gets through.
    if item.source == "schedule"
        && matches!(
            end,
            TurnEnd::Finished | TurnEnd::Failed | TurnEnd::NotStarted
        )
    {
        let closed = store.supersede_stalled(item, &[AGENT_ERROR, NOT_STARTED])?;
        if !closed.is_empty() {
            info!(
                bot = item.bot,
                item = item.id,
                ?closed,
                "superseded stalled schedule runs"
            );
        }
    }
    Ok(())
}

/// The usage-limit message on an agent's screen, if it shows one: the last line that names a
/// limit and says it was hit or reached, or when it resets.
fn limit_line(screen: &str) -> Option<String> {
    const MAX_CHARS: usize = 160;
    const SAYS_HIT: [&str; 4] = ["hit your", "reached", "resets", "try again"];
    screen.lines().rev().find_map(|line| {
        let lower = line.to_lowercase();
        if !lower.contains("limit") || !SAYS_HIT.iter().any(|w| lower.contains(w)) {
            return None;
        }
        let text = line
            .trim_start_matches(|c: char| c.is_whitespace() || "⎿⚠●■".contains(c))
            .trim_end();
        Some(text.chars().take(MAX_CHARS).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::limit_line;

    #[test]
    fn limit_line_finds_the_usage_limit_message() {
        let status_bar = "  ⏳ 5h 100%  7d 74%\n  ⏵⏵ auto mode on (shift+tab to cycle)\n\
                          [hc] only its screen: it is error; history is not scrolled in this state";
        let claude_reached = format!(
            "  ⎿ \u{a0}You've hit your individual spend limit · your 5-hour limit resets 7pm \
             (Asia/Seoul)\n\n  ⚠ Usage limit reached · limit resets 7pm\n    Continuing \
             automatically at 7pm · Esc to cancel\n{status_bar}"
        );
        assert_eq!(
            limit_line(&claude_reached).as_deref(),
            Some("Usage limit reached · limit resets 7pm")
        );
        let claude_again = format!(
            "● Usage limit reached again · set to continue automatically at 7pm\n  ⎿ \u{a0}You've \
             hit your individual spend limit · your 5-hour limit resets 7pm (Asia/Seoul)\n\n❯\n\
             {status_bar}"
        );
        assert_eq!(
            limit_line(&claude_again).as_deref(),
            Some(
                "You've hit your individual spend limit · your 5-hour limit resets 7pm \
                 (Asia/Seoul)"
            )
        );
        let codex = "■ You've hit your usage limit. Upgrade to Pro or try again at 7:05 PM.\n› ";
        assert_eq!(
            limit_line(codex).as_deref(),
            Some("You've hit your usage limit. Upgrade to Pro or try again at 7:05 PM.")
        );
        assert_eq!(limit_line(status_bar), None);
        assert_eq!(
            limit_line("the limit of the loop is 10\nreached the end"),
            None
        );
        assert_eq!(
            limit_line(&"limit reached ".repeat(40)).map(|l| l.chars().count()),
            Some(160)
        );
    }
}
