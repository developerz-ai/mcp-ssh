//! Polling a job: status + one newest-first page of its output, from the live
//! log while it exists, else from the tail saved in its row. And waiting for one
//! to finish, so a caller need not poll in a loop.
use std::{io, time::Duration};

use super::log::{DEFAULT_PAGE, TailBudget, read_tail};
use super::{JobError, JobId, JobState, JobStore, TailPage, store};

impl JobStore {
    /// Wait until job `id` has finished, or `limit` has passed. Returns at once for
    /// an unknown id, or a job this process doesn't track (nothing here would see
    /// it end). Finished means the command itself: what it left running
    /// (`server &`) is not waited for. A [`poll`](Self::poll) right after reports
    /// the final state. Dropping the future leaves nothing behind.
    pub async fn wait(&self, id: &JobId, limit: Duration) {
        // Bind the lookup to a local so the `jobs` guard is released at this `;`.
        let tracked = self.jobs.lock().await.get(id).cloned();
        let Some(job) = tracked else {
            return;
        };
        let mut done = job.done.clone();
        // An error is a supervisor that is gone: nothing left to wait for.
        let _ = tokio::time::timeout(limit, done.wait_for(|&done| done)).await;
    }

    /// Status + one newest-first page of a job's log ending at byte `cursor`
    /// (`None` = the latest output). `Ok(None)` means the id is unknown.
    pub async fn poll(
        &self,
        id: &JobId,
        cursor: Option<u64>,
        limit: Option<usize>,
    ) -> Result<Option<(JobState, TailPage)>, JobError> {
        let budget = TailBudget::page(limit.unwrap_or(DEFAULT_PAGE));
        // Bind the lookup to a local so the `jobs` guard is released at this `;`.
        let tracked = self.jobs.lock().await.get(id).cloned();
        let Some(job) = tracked else {
            // Not live here — the durable row keeps finished jobs (and jobs from a
            // previous process) pollable.
            let Some(row) = self.repo.find(id).await? else {
                return Ok(None);
            };
            let log_path = self.dir.join(format!("{id}.log"));
            let page = match read_tail(&log_path, cursor, budget).await {
                Ok(page) => page,
                Err(error) => saved_page(&row, error, cursor, budget)?,
            };
            return Ok(Some((row.state, page)));
        };
        let state = job.state.lock().await.clone();
        match read_tail(&job.log_path, cursor, budget).await {
            Ok(page) => {
                let state = match state {
                    JobState::Running => state,
                    finished => match self.repo.find(id).await {
                        Ok(Some(row)) => settled(row.state, finished),
                        _ => finished,
                    },
                };
                Ok(Some((state, page)))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(row) = self.repo.find(id).await? else {
                    // A reaper pass can evict this id between the lookup and the
                    // read. It drops the row, the entry, then the log: once the id is
                    // gone that's "unknown job", not a read fault.
                    if self.jobs.lock().await.contains_key(id) {
                        return Err(JobError::Log(error));
                    }
                    return Ok(None);
                };
                let page = saved_page(&row, error, cursor, budget)?;
                Ok(Some((settled(row.state, state), page)))
            }
            Err(error) => Err(JobError::Log(error)),
        }
    }
}

/// The page for a log that couldn't be read. One that is gone is stood in for by the
/// tail saved in the row when the job finished. `cursor` is taken as an offset in
/// that tail: one from the longer live log reads as its end.
///
/// No tail was saved for a job still running, or one whose finish could not be
/// written. That is an error: an empty page would say the job printed nothing.
fn saved_page(
    row: &store::PersistedJob,
    error: io::Error,
    cursor: Option<u64>,
    budget: TailBudget,
) -> Result<TailPage, JobError> {
    if error.kind() != io::ErrorKind::NotFound {
        return Err(JobError::Log(error));
    }
    let page = match &row.tail {
        Some(tail) => store::page_from_tail(tail, cursor, budget.lines),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the log file is gone, and no output was saved in its place",
        )),
    };
    page.map_err(JobError::Log)
}

/// The state of a job this process tracks. Once finished, the row is the record:
/// another writer (`mcp-ssh job kill`) may have decided the final state. Memory
/// answers while the row still says `running`: the supervisor wakes waiters before
/// it writes the row, and that write can fail.
fn settled(row: JobState, memory: JobState) -> JobState {
    match row {
        JobState::Running => memory,
        recorded => recorded,
    }
}
