//! The supervisor: owns a launched job from spawn to its recorded final state,
//! enforcing the live log cap on the way — and after it, for as long as the job's
//! group still holds a process that can write to the log.
use std::{collections::HashMap, os::unix::process::ExitStatusExt, sync::Arc, time::Duration};

use tokio::sync::{Mutex, oneshot, watch};

use super::signal::{self, Escalation, Kill, escalate};
use super::{Job, JobError, JobId, JobMeta, JobRepo, JobState, ProcessGroupId, store};

/// Most bytes a job's live log may reach. Past it the job's group is killed and it
/// finishes `failed` — a runaway writer must not fill the volume the database
/// shares (one was measured at 150 GB a minute).
pub(super) const LOG_CAP: u64 = 256 * 1024 * 1024;
pub(super) const LOG_CAP_REASON: &str = "output exceeded the 256 MiB log cap — killed";
/// The same breach by what a finished job left running (`server &`).
pub(super) const LEFTOVERS_LOG_CAP_REASON: &str =
    "output of processes it left running exceeded the 256 MiB log cap — killed";
/// How often a job's log size is checked against the cap.
const LOG_CAP_EVERY: Duration = Duration::from_millis(100);

/// What the supervisor needs to own a launched job.
pub(super) struct Supervised {
    pub(super) id: JobId,
    pub(super) job: Arc<Job>,
    /// The normalized title and the owning agent, as the row records them.
    pub(super) meta: JobMeta,
    pub(super) log_cap: u64,
    pub(super) done: watch::Sender<bool>,
}

/// Own a launched job to the end: track it, persist its row (reporting the
/// outcome to `run` through `started`), enforce the live log cap, reap the child,
/// and record its final state — then watch whatever the job left running. Runs as its
/// own task, so it finishes even when the request that launched it is cancelled.
///
/// The map insert precedes the row insert: the reaper's reconcile snapshots the
/// map under its lock before querying `running` rows, so a row this process
/// creates is either in that snapshot or written after the query.
pub(super) async fn supervise(
    s: Supervised,
    mut child: tokio::process::Child,
    jobs: Arc<Mutex<HashMap<JobId, Arc<Job>>>>,
    repo: JobRepo,
    started: oneshot::Sender<Result<(), JobError>>,
) {
    let Supervised {
        id,
        job,
        meta,
        log_cap,
        done,
    } = s;
    let pgid = *job.pgid.lock().await;
    jobs.lock().await.insert(id.clone(), job.clone());
    let inserted = repo
        .insert_running(
            &id,
            &meta,
            crate::db::now_unix(),
            pgid,
            signal::boot_id(),
            job.interactive,
        )
        .await;
    if let Err(error) = inserted {
        // A job with no row is invisible to `list`, never evicted, and its finish
        // updates nothing — refuse it rather than run it untracked.
        tracing::warn!(%error, id = %id, "failed to persist job row — stopping the job");
        match pgid {
            Some(pgid) => {
                let _ = escalate(pgid, Kill::Immediate).await;
            }
            None => {
                let _ = child.start_kill();
            }
        }
        let _ = child.wait().await;
        jobs.lock().await.remove(&id);
        let _ = tokio::fs::remove_file(&job.log_path).await;
        let _ = started.send(Err(JobError::Store(error)));
        return;
    }
    let _ = started.send(Ok(()));

    let (exit, capped) = tokio::select! {
        exit = child.wait() => (exit, false),
        pgid = past_cap(&job, pgid, log_cap) => {
            // First reason wins: a kill already under way stays the cause.
            job.kill_reason.lock().await.get_or_insert(LOG_CAP_REASON);
            // Both at once: the group is gone only once its leader is reaped.
            let (_, exit) = tokio::join!(kill_over_cap(pgid), child.wait());
            (exit, true)
        }
    };
    let kill_reason = *job.kill_reason.lock().await;
    let result = final_state(kill_reason, exit);
    let left = {
        let mut state = job.state.lock().await;
        // The leader is reaped, so with nothing left behind the number is free now.
        let left = job.leftovers().await;
        *state = result.clone();
        left
    };
    // Wake the inline waiter BEFORE the DB write: a slow DB must never delay the
    // inline window (which would misreport a fast command as backgrounded).
    let _ = done.send(true);
    repo.finish(&id, &job.log_path, &result, left).await;
    if left.is_some() {
        // A group already killed for the cap gets no second kill.
        let cap = (!capped).then_some(log_cap);
        watch_leftovers(&id, &job, cap, &repo).await;
    }
}

/// Resolve once the job's live log passes `cap`, to the group to kill for it.
/// Never resolves for a job with no group to kill.
async fn past_cap(job: &Job, pgid: Option<ProcessGroupId>, cap: u64) -> ProcessGroupId {
    let Some(pgid) = pgid else {
        return std::future::pending().await;
    };
    loop {
        tokio::time::sleep(LOG_CAP_EVERY).await;
        if over_cap(job, cap).await {
            return pgid;
        }
    }
}

/// The leader has exited, but processes it left in its group (`server &`) still
/// hold the log open. Watch them until the group is gone, then drop its id from the
/// row, as [`Job::leftovers`] has from the job: the number may be reused from then on.
///
/// Meanwhile `cap` is kept on them. Past it they are killed like a running job, and
/// the job is re-recorded `failed` with the reason: nothing else would say where
/// they went. One attempt: a group `SIGKILL` could not end is not signalled in a
/// loop.
///
/// This is the supervisor's kill, not the reaper's (which never kills), and it
/// ends with this process: leftovers that outlive a restart are not watched.
async fn watch_leftovers(id: &JobId, job: &Job, mut cap: Option<u64>, repo: &JobRepo) {
    while let Some(pgid) = job.leftovers().await {
        if let Some(limit) = cap
            && over_cap(job, limit).await
        {
            cap = None;
            if matches!(kill_over_cap(pgid).await, Escalation::Gone) {
                record_leftovers_killed(id, job, repo).await;
            }
            continue;
        }
        tokio::time::sleep(LOG_CAP_EVERY).await;
    }
    if let Err(error) = repo.forget_groups(vec![id.clone()]).await {
        tracing::warn!(%error, id = %id, "failed to forget a finished job's group");
    }
}

async fn record_leftovers_killed(id: &JobId, job: &Job, repo: &JobRepo) {
    *job.state.lock().await = JobState::Failed {
        error: LEFTOVERS_LOG_CAP_REASON.to_string(),
    };
    if let Err(error) = repo
        .mark_leftovers_killed(id, LEFTOVERS_LOG_CAP_REASON)
        .await
    {
        tracing::warn!(%error, id = %id, "failed to record the leftovers' kill");
    }
}

/// Whether the job's log has grown past `cap`. A log that can't be read (reaped,
/// say) is not over it.
async fn over_cap(job: &Job, cap: u64) -> bool {
    tokio::fs::metadata(&job.log_path)
        .await
        .is_ok_and(|meta| meta.len() > cap)
}

async fn kill_over_cap(pgid: ProcessGroupId) -> Escalation {
    tracing::warn!(
        pgid = pgid.get(),
        "job output passed the log cap — killing its group"
    );
    escalate(pgid, Kill::Immediate).await
}

/// A finished child's state. A kill's recorded reason wins; otherwise an exit
/// code, or the signal that ended it — never a made-up code for a signal death.
fn final_state(
    kill_reason: Option<&'static str>,
    exit: std::io::Result<std::process::ExitStatus>,
) -> JobState {
    let status = match exit {
        Ok(status) => status,
        Err(e) => {
            return JobState::Failed {
                error: e.to_string(),
            };
        }
    };
    if let Some(reason) = kill_reason {
        return JobState::Failed {
            error: reason.to_string(),
        };
    }
    match (status.code(), status.signal()) {
        (Some(code), _) => JobState::Exited { code },
        (None, Some(signal)) => JobState::Failed {
            error: store::signal_death(signal),
        },
        (None, None) => JobState::Failed {
            error: "exited without a status".to_string(),
        },
    }
}
