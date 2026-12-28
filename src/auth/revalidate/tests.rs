use super::*;
use crate::agent::Agent;
use crate::db::Db;
use crate::oauth::{hash_token, revoke_agent};

const EVERY: Duration = Duration::from_millis(20);

/// An event stream that never ends by itself, held open by `token`.
fn open_stream(store: &Arc<Store>, token: &str) -> Body {
    let response = Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .body(Body::new(Endless))
        .unwrap();
    end_when_revoked(response, store.clone(), hash_token(token), EVERY).into_body()
}

struct Endless;

impl http_body::Body for Endless {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Poll::Pending
    }
}

async fn ends_within(body: &mut Body, wait: Duration) -> bool {
    use http_body::Body as _;
    let next = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx));
    matches!(tokio::time::timeout(wait, next).await, Ok(None))
}

/// Revoking one agent closes the stream it already has open, and only that one.
#[tokio::test]
async fn revoking_an_agent_ends_its_open_stream_and_leaves_the_others() {
    let db = Db::memory();
    let store = Arc::new(Store::new(db.clone()));
    db.call(|c| {
        for (token, client) in [("bearer-a", "agent-a"), ("bearer-b", "agent-b")] {
            c.execute(
                "INSERT INTO access_tokens VALUES (?1, ?2, ?2, ?3)",
                (hash_token(token), client, i64::MAX),
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let mut revoked = open_stream(&store, "bearer-a");
    let mut kept = open_stream(&store, "bearer-b");
    assert!(!ends_within(&mut revoked, EVERY * 5).await, "still live");

    let label = Agent::new("agent-a".into(), None).label();
    assert_eq!(revoke_agent(&db, &label).await.unwrap(), 1);

    assert!(ends_within(&mut revoked, Duration::from_secs(5)).await);
    assert!(!ends_within(&mut kept, EVERY * 5).await);
}
