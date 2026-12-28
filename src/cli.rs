//! Command-line surface: `serve` (run the server), `set-auth` (configure creds and
//! revoke existing sessions), and the local admin commands.
use std::path::PathBuf;

use clap::builder::NonEmptyStringValueParser;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "mcp-ssh",
    version,
    about = "Remote shell + file access for AI agents over MCP-HTTP"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the MCP server (default).
    Serve {
        /// Listen port (default 1337; overrides MCP_SSH_BIND / config).
        #[arg(long, short)]
        port: Option<u16>,
    },
    /// Set the login (one username and password) and end every session. Prompts for
    /// the password.
    SetAuth {
        /// Username.
        user: String,
    },
    /// List jobs (running only by default; `--all` includes finished ones).
    Jobs {
        /// Include finished/failed jobs, not just the running ones.
        #[arg(long)]
        all: bool,
    },
    /// Manage a background job.
    Job {
        #[command(subcommand)]
        action: JobCommand,
    },
    /// Summarise OAuth sessions (durable access/refresh tokens).
    Sessions {
        /// End sessions instead: every client's, or only AGENT's (a label as listed
        /// by `mcp-ssh sessions`; quote one that has spaces).
        // Three states: absent, alone (everyone), with a label. The parser refuses
        // an empty label, so `--revoke="$UNSET"` can't end up meaning everyone.
        #[arg(long, value_name = "AGENT", value_parser = NonEmptyStringValueParser::new())]
        revoke: Option<Option<String>>,
    },
    /// Copy the server's state (logins, clients, job history) to a new file, while
    /// it runs. The copy is private to you and never overwrites a file.
    Backup {
        /// File to create.
        dest: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum JobCommand {
    /// Kill a running job by id (SIGTERM, then SIGKILL after a short grace).
    Kill {
        /// Job id, as shown by `mcp-ssh jobs`.
        id: String,
    },
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
