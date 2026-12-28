//! `mcp-ssh sessions`: who is logged in, and ending logins with `--revoke`.
use super::{NotDone, fmt_time, humanize_duration, open_db, printable};
use crate::db::{Db, now_unix};
use crate::oauth::{AgentActivity, Store};

/// Active/expired token counts for one table, plus the soonest upcoming expiry.
/// Token *values* are never read — only counts and expiry timestamps.
struct TokenStats {
    active: i64,
    expired: i64,
    next_expiry: Option<i64>,
}

/// `mcp-ssh sessions` — summarise the durable OAuth login state (access + refresh
/// tokens). Never prints token material, only counts and expiries. Opens the
/// database with `Db::open_existing` (no create, no migration), so running this
/// before the server's first start creates nothing.
pub async fn sessions() -> anyhow::Result<()> {
    let path = crate::config::db_path()?;
    let db = Db::open_existing(&path)?;
    let now = now_unix();
    let access = token_stats(&db, "access_tokens", now).await?;
    let refresh = token_stats(&db, "refresh_tokens", now).await?;
    let agents = Store::new(db).logged_in_agents().await?;
    print!(
        "{}",
        render_sessions(&path.display().to_string(), &access, &refresh, now)
    );
    print!("{}", render_agents(&agents, now));
    Ok(())
}

/// `mcp-ssh sessions --revoke [AGENT]` — end every login, or only those of the agent
/// `mcp-ssh sessions` lists under that label. Prints a count, never a token.
pub async fn revoke(agent: Option<String>) -> anyhow::Result<()> {
    println!("{}", revoke_in(&open_db()?, agent.as_deref()).await?);
    Ok(())
}

/// The revocation itself, as the sentence to print. A label nobody is logged in
/// under is [`NotDone`]: a typo must not read as a successful revocation.
async fn revoke_in(db: &Db, agent: Option<&str>) -> anyhow::Result<String> {
    let Some(label) = agent else {
        let revoked = crate::oauth::revoke_all(db).await?;
        return Ok(format!(
            "revoked {revoked} tokens: every client must log in again"
        ));
    };
    let shown = printable(label);
    match crate::oauth::revoke_agent(db, label).await? {
        0 => Err(NotDone(format!(
            "no agent is logged in as \"{shown}\": nothing revoked \
             (`mcp-ssh sessions` lists the agents)"
        ))
        .into()),
        revoked => Ok(format!(
            "revoked {revoked} tokens: {shown} must log in again"
        )),
    }
}

async fn token_stats(db: &Db, table: &'static str, now: i64) -> anyhow::Result<TokenStats> {
    // `table` is a compile-time constant from the caller, never user input.
    let sql = format!(
        "SELECT COALESCE(SUM(expires_unix > ?1), 0), \
                COALESCE(SUM(expires_unix <= ?1), 0), \
                MIN(CASE WHEN expires_unix > ?1 THEN expires_unix END) \
         FROM {table}"
    );
    let stats = db
        .call(move |conn| {
            conn.query_row(&sql, [now], |r| {
                Ok(TokenStats {
                    active: r.get(0)?,
                    expired: r.get(1)?,
                    next_expiry: r.get(2)?,
                })
            })
        })
        .await?;
    Ok(stats)
}

fn render_sessions(db_path: &str, access: &TokenStats, refresh: &TokenStats, now: i64) -> String {
    let line = |label: &str, s: &TokenStats| {
        let next = match s.next_expiry {
            Some(exp) => format!(
                "; next expiry {} (in {})",
                fmt_time(exp),
                humanize_duration(exp - now)
            ),
            None => String::new(),
        };
        format!(
            "  {label}: {} active, {} expired{next}\n",
            s.active, s.expired
        )
    };
    let mut out = format!("OAuth sessions (durable tokens in {db_path}):\n");
    out.push_str(&line("access tokens ", access));
    out.push_str(&line("refresh tokens", refresh));
    out.push_str("(authorization codes are short-lived and held in memory — not shown)\n");
    out
}

/// One line per client holding a live login, with when it last used a bearer.
fn render_agents(agents: &[AgentActivity], now: i64) -> String {
    if agents.is_empty() {
        return "agents: none logged in\n".to_string();
    }
    let labels: Vec<String> = agents.iter().map(|a| a.agent.label()).collect();
    let w = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let mut out = "agents (logged in, most recently active first):\n".to_string();
    for (activity, label) in agents.iter().zip(&labels) {
        let seen = match activity.last_used_unix {
            Some(at) => format!(
                "last active {} ({} ago)",
                fmt_time(at),
                humanize_duration(now - at)
            ),
            None => "not active since this was tracked".to_string(),
        };
        out.push_str(&format!("  {label:<w$}  {seen}\n"));
    }
    out
}

#[cfg(test)]
mod tests;
