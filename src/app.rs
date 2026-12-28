//! Builds the axum app: `/mcp` (auth-guarded) merged with the public OAuth routes,
//! both behind the `Host` allowlist; `/healthz` (can the database be read?) outside
//! it for local probes.
//! Kept separate from `main` so it can be exercised without binding a socket.
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header, uri::Authority};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{auth, db::Db, jobs::JobStore, oauth, tools};

/// How long `/healthz` waits for the database. Below the 5s the Docker
/// `HEALTHCHECK` gives the whole probe.
const HEALTH_DEADLINE: Duration = Duration::from_secs(3);

/// `shutdown`, once cancelled, ends every open MCP session and its SSE stream, so
/// a graceful shutdown isn't held open by long-lived client connections.
pub fn build(
    auth_state: oauth::AuthState,
    store: JobStore,
    database: Db,
    allowed_hosts: Vec<String>,
    shutdown: CancellationToken,
) -> Router {
    let mut http = StreamableHttpServerConfig::default();
    http.legacy_session_mode = true;
    http.allowed_hosts = allowed_hosts.clone();
    http.cancellation_token = shutdown;

    let agents = auth_state.store.clone();
    let guards = tools::FileGuards::new(database.live_files());
    let service = StreamableHttpService::new(
        move || {
            Ok(tools::Tools::new(
                store.clone(),
                agents.clone(),
                guards.clone(),
            ))
        },
        Arc::new(LocalSessionManager::default()),
        http,
    );

    let mcp = axum::Router::new()
        .nest_service("/mcp", service)
        .layer(from_fn_with_state(auth_state.clone(), auth::require_auth));
    // The OAuth routes build their issuer and endpoint URLs (and `/mcp`'s 401 its
    // challenge) from `Host` when no `public_url` is set, so the allowlist guards
    // them all — rmcp's own check only covers `/mcp`, and only after auth.
    let guarded = mcp
        .merge(oauth::router(auth_state))
        .layer(from_fn_with_state(
            Arc::<[String]>::from(allowed_hosts),
            host_guard,
        ));
    let health = axum::Router::new()
        .route("/healthz", get(healthz))
        .with_state(Health {
            database,
            turn: Arc::default(),
        });
    guarded.merge(health)
}

#[derive(Clone)]
struct Health {
    database: Db,
    turn: Arc<Mutex<()>>,
}

/// 503 when the database can't be read: every bearer check then fails, so the
/// server refuses every request. Anyone can ask, so the body says no more than that
/// and probes read one at a time — in a task of its own, which keeps its turn when
/// the probe gives up: a wedged database holds one blocking thread, not one a probe.
async fn healthz(State(health): State<Health>) -> (StatusCode, &'static str) {
    let read = async {
        let turn = health.turn.lock_owned().await;
        tokio::spawn(async move {
            let _turn = turn;
            health.database.ping().await
        })
        .await
    };
    match tokio::time::timeout(HEALTH_DEADLINE, read).await {
        Ok(Ok(Ok(()))) => (StatusCode::OK, "ok"),
        failed => {
            tracing::warn!(?failed, "health check: the database did not answer");
            (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
    }
}

/// Refuse a request whose `Host` (or HTTP/2 `:authority`) isn't on the allowlist:
/// 403, or 400 when there is no parseable host at all. Same matching as rmcp's
/// guard: case-insensitive host, and the port only when the entry names one.
async fn host_guard(State(allowed): State<Arc<[String]>>, req: Request, next: Next) -> Response {
    let authority = match req.headers().get(header::HOST) {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|h| h.parse::<Authority>().ok()),
        None => req.uri().authority().cloned(),
    };
    match authority {
        Some(a) if host_allowed(&a, &allowed) => next.run(req).await,
        Some(_) => (
            StatusCode::FORBIDDEN,
            "Forbidden: Host header is not allowed",
        )
            .into_response(),
        None => (
            StatusCode::BAD_REQUEST,
            "Bad Request: missing or invalid Host header",
        )
            .into_response(),
    }
}

fn host_allowed(request: &Authority, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        // rmcp's semantics; config never produces an empty list (see `config.rs`).
        return true;
    }
    let host = normalize_host(request.host());
    allowed
        .iter()
        .any(|entry| match entry.trim().parse::<Authority>() {
            Ok(a) => {
                normalize_host(a.host()) == host
                    && a.port_u16().is_none_or(|p| request.port_u16() == Some(p))
            }
            Err(_) => normalize_host(entry.trim()) == host,
        })
}

fn normalize_host(host: &str) -> String {
    host.trim_matches(['[', ']']).to_ascii_lowercase()
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
