//! Local admin subcommands: inspect and manage the server's durable state from a
//! shell on the host — `mcp-ssh jobs`, `mcp-ssh job kill <id>`, `mcp-ssh sessions`,
//! `mcp-ssh backup <dest>`.
//!
//! They read/write the same SQLite database the running server uses (concurrent
//! WAL access is safe) and deliberately never construct a [`JobStore`]: doing so
//! would start a reaper and a startup reconcile that flips the live server's
//! `running` rows to `failed`. Here we only ever touch the database directly.
use crate::db::Db;
use crate::jobs::{JobId, JobRepo, JobRow, JobStatus, KillOutcome, kill_persisted};

mod backup;
mod sessions;

pub use backup::backup;
pub use sessions::{revoke, sessions};

/// Open the database the running server uses — only if it exists and carries this
/// binary's schema: no file is created and nothing is migrated, so a typo'd
/// `MCP_SSH_DB` or a `sudo` run before the server's first start changes nothing.
fn open_db() -> anyhow::Result<Db> {
    Ok(Db::open_existing(&crate::config::db_path()?)?)
}

/// The `jobs` table, through the same typed repository the server uses — these
/// commands never write their own SQL.
fn open_repo() -> anyhow::Result<JobRepo> {
    Ok(JobRepo::new(open_db()?))
}

/// A command that ran and changed nothing: no such job or agent, a file already
/// there. Its message is the operator's sentence.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NotDone(String);

/// Exit 1 with the sentence of a [`NotDone`]: an outcome for the operator, not a
/// fault, so it stays out of error tracking. Every other result passes through.
pub fn exit_if_not_done(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error) if error.is::<NotDone>() => {
            eprintln!("{error}");
            std::process::exit(1);
        }
        other => other,
    }
}

// ---- jobs ----

/// `mcp-ssh jobs [--all]` — list running jobs (or every job, most-recent first).
pub async fn jobs(all: bool) -> anyhow::Result<()> {
    let rows = open_repo()?.listing(all).await?;
    if rows.is_empty() {
        println!("{}", if all { "no jobs" } else { "no active jobs" });
    } else {
        print!("{}", render_jobs(&rows));
    }
    Ok(())
}

fn render_jobs(rows: &[JobRow]) -> String {
    let id_w = rows.iter().map(|r| r.id.len()).max().unwrap_or(2).max(2);
    // Who started each job (an agent's label); `-` for rows from before that was
    // recorded. Labels are cleaned on read, so they are already printable.
    let owners: Vec<String> = rows
        .iter()
        .map(|r| {
            r.owner
                .as_ref()
                .map_or_else(|| "-".to_string(), |a| a.label())
        })
        .collect();
    let by_w = owners
        .iter()
        .map(|o| o.chars().count())
        .max()
        .unwrap_or(2)
        .max(2);
    let mut out = format!(
        "{:<id_w$}  {:<8}  {:>4}  {:<19}  {:<by_w$}  {}\n",
        "ID", "STATUS", "CODE", "STARTED", "BY", "TITLE / ERROR"
    );
    for (r, by) in rows.iter().zip(&owners) {
        let code = r.code.map(|c| c.to_string()).unwrap_or_else(|| "-".into());
        // For a failure the error is the useful column; otherwise the title.
        let note = match (r.status.parse::<JobStatus>(), r.error.as_deref()) {
            (Ok(JobStatus::Failed), Some(e)) => e,
            _ => r.title.as_deref().unwrap_or("-"),
        };
        out.push_str(&format!(
            "{:<id_w$}  {:<8}  {:>4}  {:<19}  {:<by_w$}  {}\n",
            printable(&r.id),
            printable(&r.status),
            code,
            fmt_time(r.started_unix),
            by,
            printable(note),
        ));
    }
    out
}

/// A DB string made safe for the operator's terminal (often a root one): control
/// characters — escape sequences, a newline that would forge a row — become `?`.
/// New rows hold a normalized title already; rows written before that did not.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

// ---- job kill ----

/// `mcp-ssh job kill <id>` — signal a job's process group dead. Exits zero only
/// when something was killed (the running job, or what a finished one left
/// running); every other outcome is a [`NotDone`] error.
pub async fn kill(id: &str) -> anyhow::Result<()> {
    let (done, message) = kill_job(&open_repo()?, id).await?;
    if !done {
        return Err(NotDone(message).into());
    }
    println!("{message}");
    Ok(())
}

/// The CLI is pure rendering: the kill itself is [`kill_persisted`], the same code
/// path the server takes for a job it doesn't track, so both agree on what a kill
/// means. Returns whether something was killed, and the sentence saying what.
async fn kill_job(repo: &JobRepo, id: &str) -> anyhow::Result<(bool, String)> {
    let outcome = kill_persisted(repo, &JobId::from(id), "killed via mcp-ssh kill").await?;
    let id = printable(id);
    Ok(match outcome {
        KillOutcome::Killed => (true, format!("killed {id}")),
        KillOutcome::KilledLeftovers => (
            true,
            format!("job {id} had already finished; killed the processes it left running"),
        ),
        KillOutcome::Unknown => (false, format!("no such job: {id}")),
        KillOutcome::NotRunning { status } => (
            false,
            format!("job {id} is not running (status: {})", printable(&status)),
        ),
        KillOutcome::NoProcessGroup => (
            false,
            format!(
                "job {id} has no recorded process group (started before pgid tracking) — cannot kill from the CLI"
            ),
        ),
        KillOutcome::CorruptProcessGroup { pgid } => (
            false,
            format!("job {id} has a corrupt pgid ({pgid}) — refusing to signal"),
        ),
        KillOutcome::Survived { pgid } => (
            false,
            format!(
                "job {id} (pgid {}) outlived TERM then KILL — left running",
                pgid.get()
            ),
        ),
        KillOutcome::NotSignalled { error } => (
            false,
            format!("could not signal job {id}: {error} — it may still be running"),
        ),
    })
}

// ---- shared formatting ----

/// A Unix timestamp as local `YYYY-MM-DD HH:MM:SS`; the raw number if it's out of range.
fn fmt_time(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| ts.to_string())
}

/// A positive duration in seconds, rendered compactly: `45s`, `12m`, `1h 12m`, `3d 4h`.
fn humanize_duration(secs: i64) -> String {
    if secs <= 0 {
        return "0s".into();
    }
    let (d, h, m, s) = (
        secs / 86_400,
        (secs % 86_400) / 3_600,
        (secs % 3_600) / 60,
        secs % 60,
    );
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests;
