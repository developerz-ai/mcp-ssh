//! `require_auth` around a request whose body arrives over time: the token has to be
//! good when the last byte is in, not only when the headers were.
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::Extension;
use axum::middleware::from_fn_with_state;
use axum::{Router, routing::any};
use http_body::{Frame, SizeHint};
use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tower::ServiceExt;

use super::*;
use crate::agent::Agent;
use crate::db::Db;
use crate::oauth::{Store, revoke_all};

/// What the guarded service answers, followed by the body it was handed.
const REACHED: &str = "reached:";

/// The guard over a service that echoes what reaches it, and a live bearer.
async fn guarded() -> (Router, Db) {
    let db = Db::memory();
    let store = Store::new(db.clone());
    store.insert_token("bearer").await;
    let state = AuthState {
        creds: Credentials {
            user: "admin".into(),
            pass: Password::new("secret"),
        },
        store: Arc::new(store),
        public_url: None,
        revalidate_every: STREAM_REVALIDATE,
    };
    let echo = |Extension(_): Extension<Agent>, body: Body| async move {
        let body = to_bytes(body, usize::MAX).await.unwrap_or_default();
        [REACHED.as_bytes(), &body].concat()
    };
    let app = Router::new()
        .route("/mcp", any(echo))
        .layer(from_fn_with_state(state, require_auth));
    (app, db)
}

fn request(body: Body) -> Request {
    Request::post("/mcp")
        .header(AUTHORIZATION, "Bearer bearer")
        .body(body)
        .unwrap()
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A body sent piece by piece. `reading` fires once the server asks for it, which is
/// after the headers were let in.
struct Trickle {
    pieces: mpsc::UnboundedReceiver<Result<Bytes, axum::Error>>,
    reading: Arc<Notify>,
    announced: Option<u64>,
}

impl http_body::Body for Trickle {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        self.reading.notify_one();
        self.pieces
            .poll_recv(cx)
            .map(|piece| piece.map(|p| p.map(Frame::data)))
    }

    fn size_hint(&self) -> SizeHint {
        self.announced.map(SizeHint::with_exact).unwrap_or_default()
    }
}

type Sender = mpsc::UnboundedSender<Result<Bytes, axum::Error>>;

/// Send a request whose headers have been accepted and whose body has not arrived.
async fn opened(app: &Router) -> (Sender, JoinHandle<Response>) {
    let (send, pieces) = mpsc::unbounded_channel();
    let reading = Arc::new(Notify::new());
    let body = Body::new(Trickle {
        pieces,
        reading: reading.clone(),
        announced: None,
    });
    let call = tokio::spawn(app.clone().oneshot(request(body)));
    reading.notified().await;
    let response = tokio::spawn(async move { call.await.unwrap().unwrap() });
    (send, response)
}

#[tokio::test]
async fn a_request_still_arriving_when_its_token_is_revoked_never_runs() {
    let (app, db) = guarded().await;
    let (body, response) = opened(&app).await;
    body.send(Ok("{".into())).unwrap();
    revoke_all(&db).await.unwrap();
    body.send(Ok("}".into())).unwrap();
    drop(body);

    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(WWW_AUTHENTICATE));
    assert_eq!(text(response).await, "");
}

#[tokio::test]
async fn a_body_that_arrives_slowly_reaches_the_service_whole() {
    let (app, _db) = guarded().await;
    let (body, response) = opened(&app).await;
    for piece in ["one ", "two ", "three"] {
        tokio::time::sleep(Duration::from_millis(10)).await;
        body.send(Ok(piece.into())).unwrap();
    }
    drop(body);
    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, format!("{REACHED}one two three"));
}

/// The second check follows the first one's rule: an outage is a 503, not a 401.
#[tokio::test]
async fn a_store_outage_while_the_body_arrives_is_a_503() {
    let (app, db) = guarded().await;
    let (body, response) = opened(&app).await;
    db.call(|c| c.execute_batch("DROP TABLE access_tokens"))
        .await
        .unwrap();
    drop(body);
    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key(RETRY_AFTER));
}

/// A request that breaks off is not a shorter request.
#[tokio::test]
async fn a_body_that_breaks_off_never_reaches_the_service() {
    let (app, _db) = guarded().await;
    let (body, response) = opened(&app).await;
    body.send(Ok("{}".into())).unwrap();
    body.send(Err(axum::Error::new("connection reset")))
        .unwrap();
    drop(body);
    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_body_past_the_limit_is_a_413_and_one_at_the_limit_is_not() {
    let (app, _db) = guarded().await;
    let full = "x".repeat(MAX_BODY);
    let at_the_limit = app.clone().oneshot(request(full.clone().into())).await;
    let at_the_limit = at_the_limit.unwrap();
    assert_eq!(at_the_limit.status(), StatusCode::OK);
    assert_eq!(text(at_the_limit).await.len(), REACHED.len() + MAX_BODY);

    // Of unknown length: refused once it goes over, though it never ended.
    let (body, response) = opened(&app).await;
    body.send(Ok(full.into())).unwrap();
    body.send(Ok("x".into())).unwrap();
    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(text(response).await.contains(&MAX_BODY.to_string()));

    // Announced as too long: refused before a byte of it is sent.
    let (_body, pieces) = mpsc::unbounded_channel();
    let announced = Body::new(Trickle {
        pieces,
        reading: Arc::default(),
        announced: Some(MAX_BODY as u64 + 1),
    });
    let refused = app.oneshot(request(announced));
    let refused = tokio::time::timeout(Duration::from_secs(5), refused).await;
    let refused = refused.expect("answered at once").unwrap();
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// rmcp has a limit of its own, which it doesn't export as a constant. Ours must not
/// refuse what it takes: `file(action="write")` sends whole files.
#[test]
fn the_body_limit_is_the_mcp_transports_own() {
    let transport = StreamableHttpServerConfig::default().max_request_body_bytes;
    assert_eq!(MAX_BODY, transport);
}
