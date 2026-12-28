//! The MCP tool surface. Per the resource principle (Claude Code bible): expose
//! a tiny, constant set of tools grouped by *resource* and push everything else
//! into *parameters*. Three tools — `bash`, `job`, `file`. Real work lives in
//! `crate::jobs` and `files`.
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{
        common::RequestId, router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters,
    },
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Extensions,
        Implementation, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
// `RequestId` above is rmcp's extractor for the per-call JSON-RPC request id.
use tracing::Instrument;

use std::sync::Arc;
use std::time::Duration;

use crate::jobs::{JobId, JobMeta, JobStore};
use crate::oauth::Store;

mod args;
mod caller;
mod file_action;
mod files;
mod job_render;
mod reject;
mod render;

use args::{BashArgs, FileArgs, JobAction, JobArgs};
use caller::{caller, label};
pub use files::FileGuards;

#[derive(Clone)]
pub struct Tools {
    jobs: JobStore,
    /// Who else is on the host: the OAuth store's record of recent bearer use.
    agents: Arc<Store>,
    /// What keeps `file` ops off the live database and out of each other's way.
    guards: FileGuards,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Tools {
    pub fn new(jobs: JobStore, agents: Arc<Store>, guards: FileGuards) -> Self {
        Self {
            jobs,
            agents,
            guards,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Run a shell command on the host as the service user. If it finishes within the inline window (default 2s) the reply is its status and newest page of output; otherwise a job id to follow with `job`. A job is killed once its output passes 256 MiB, and forgotten 24h after it finishes.",
        annotations(
            title = "Run a shell command",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn bash(
        &self,
        Parameters(BashArgs {
            cmd,
            cwd,
            timeout,
            bg,
            interactive,
            title,
        }): Parameters<BashArgs>,
        RequestId(request_id): RequestId,
        extensions: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let caller = caller(&extensions);
        let span =
            tracing::info_span!("tool", tool = "bash", %request_id, agent = label(caller.as_ref()));
        async move {
            // Emit inside the span so the prod subscriber (FmtSpan::NONE) logs the
            // dispatch with the span's `tool`/`request_id`; a bare span logs nothing.
            tracing::info!("dispatch");
            let result = if cmd.trim().is_empty() {
                err("bash requires a non-empty `cmd`")
            } else {
                let background = bg.unwrap_or(false);
                let timeout = timeout.map(|t| t.min(args::MAX_WAIT_SECS));
                let run = self
                    .jobs
                    .run(
                        cmd,
                        cwd,
                        timeout,
                        background,
                        interactive.unwrap_or(false),
                        JobMeta {
                            title,
                            owner: caller,
                        },
                    )
                    .await;
                job_render::run(run, background)
            };
            log_outcome(&result);
            Ok(result)
        }
        .instrument(span)
        .await
    }

    #[tool(
        description = "Follow, list or kill the jobs `bash` started. poll: status and the newest page of output (lines in chronological order); the reply names the cursor for older output. Pass wait=N to have it wait up to N seconds for the job to finish, instead of polling in a loop. list: newest first, headed by the agents active on this host in the last 15 min; `by` is who started the job. kill: the job's whole process group, or what a finished job left running. Jobs are shared: you can poll or kill another agent's, and the reply says whose it is.",
        // A second identical kill finds nothing left to do.
        annotations(
            title = "Follow and kill jobs",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn job(
        &self,
        Parameters(args): Parameters<JobArgs>,
        RequestId(request_id): RequestId,
        extensions: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let caller = caller(&extensions);
        // `action` is a fixed word only — never the raw string an unknown one carried.
        let span = tracing::info_span!(
            "tool",
            tool = "job",
            action = args.action.name(),
            %request_id,
            agent = label(caller.as_ref())
        );
        async move {
            tracing::info!("dispatch");
            let id = non_empty(args.id).map(JobId::from);
            let result = match args.action {
                JobAction::Poll => match id {
                    Some(id) => {
                        if let Some(secs) = args.wait {
                            let limit = Duration::from_secs(secs.min(args::MAX_WAIT_SECS));
                            self.jobs.wait(&id, limit).await;
                        }
                        let polled = self.jobs.poll(&id, args.cursor, args.limit).await;
                        let foreign = self.foreign_owner(&id, caller.as_ref()).await;
                        job_render::poll(&id, polled, foreign.as_deref())
                    }
                    None => err("poll requires `id`"),
                },
                JobAction::List => {
                    let cursor = args
                        .cursor
                        .map_or(0, |c| usize::try_from(c).unwrap_or(usize::MAX));
                    let page = self.jobs.list(cursor, args.limit).await;
                    let active = self.agents.active_agents().await;
                    job_render::list(page, caller.as_ref(), active)
                }
                JobAction::Kill => match id {
                    Some(id) => {
                        // Read the owner first: a kill can't change it, but the
                        // reaper may drop a finished row right after.
                        let foreign = self.foreign_owner(&id, caller.as_ref()).await;
                        job_render::kill(&id, self.jobs.kill(&id).await, foreign.as_deref())
                    }
                    None => err("kill requires `id`"),
                },
                JobAction::Unknown(action) => job_render::unknown_action(&action),
            };
            log_outcome(&result);
            Ok(result)
        }
        .instrument(span)
        .await
    }

    #[tool(
        description = "Read and change files on the host as the service user. read: a regular file, a page of lines at a time. edit: replace the exact text `old` with `new`; prefer it to rewriting a file you only change in places. write: replace the whole file with `content`, atomically. append: add `content` at the end. delete: a file, a symlink (never its target) or a directory. list: `ls -la`, or the whole tree with recursive=true. grep: search `path` for `pattern`. move: `src` to `dest`, never overwriting.",
        annotations(
            title = "Read and change files",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn file(
        &self,
        Parameters(args): Parameters<FileArgs>,
        RequestId(request_id): RequestId,
        extensions: Extensions,
    ) -> Result<CallToolResult, McpError> {
        // `action` is the enum name only — never a path, pattern or content.
        let span = tracing::info_span!(
            "tool",
            tool = "file",
            action = ?args.action,
            %request_id,
            agent = label(caller(&extensions).as_ref())
        );
        async move {
            tracing::info!("dispatch");
            let result = file_action::run(args, &self.guards).await;
            log_outcome(&result);
            Ok(result)
        }
        .instrument(span)
        .await
    }
}

#[tool_handler]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            // rmcp's default is its own name and version.
            .with_server_info(
                Implementation::new("mcp-ssh", env!("CARGO_PKG_VERSION"))
                    .with_title("mcp-ssh: remote shell and files"),
            )
            .with_instructions(
                "Shell and files on one remote host. `bash` runs a command; a slow one becomes a \
                 background job. `job` polls, lists and kills jobs. `file` reads, edits, writes, \
                 searches, moves and deletes files. Other agents may be using the same host.",
            )
    }

    /// The router's own dispatch, plus the one thing it can't do: tell the
    /// operator about a call it refuses before any tool body (and its span) runs.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        reject::log_if_rejected(&request, &context.id);
        self.tool_router
            .call(ToolCallContext::new(self, request, context))
            .await
    }
}

// ---- helpers ----

fn ok(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text.into())])
}

fn err(text: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text.into())])
}

/// A string argument that is absent *or empty* is missing.
fn non_empty(arg: Option<String>) -> Option<String> {
    arg.filter(|s| !s.is_empty())
}

/// The one outcome event a dispatch closes with.
fn log_outcome(result: &CallToolResult) {
    let outcome = if result.is_error == Some(true) {
        "error"
    } else {
        "ok"
    };
    tracing::info!(outcome, "done");
}

#[cfg(test)]
mod tests;
