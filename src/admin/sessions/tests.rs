use super::*;
use crate::agent::Agent;

#[tokio::test]
async fn render_sessions_counts_without_leaking_tokens() {
    let db = Db::memory();
    let now = now_unix();
    let (active_exp, expired_exp) = (now + 3_600, now - 1);
    db.call(move |conn| {
        conn.execute(
            "INSERT INTO access_tokens (token_hash, client_id, family_id, expires_unix) \
             VALUES ('AAA', 'c', 'f', ?1)",
            [active_exp],
        )?;
        conn.execute(
            "INSERT INTO access_tokens (token_hash, client_id, family_id, expires_unix) \
             VALUES ('BBB', 'c', 'f', ?1)",
            [expired_exp],
        )?;
        conn.execute(
            "INSERT INTO refresh_tokens \
             (token_hash, client_id, family_id, expires_unix, family_expires_unix) \
             VALUES ('CCC', 'c', 'f', ?1, ?1)",
            [active_exp],
        )
    })
    .await
    .unwrap();

    let access = token_stats(&db, "access_tokens", now).await.unwrap();
    let refresh = token_stats(&db, "refresh_tokens", now).await.unwrap();
    assert_eq!((access.active, access.expired), (1, 1));
    assert_eq!((refresh.active, refresh.expired), (1, 0));

    let out = render_sessions("/tmp/x.db", &access, &refresh, now);
    assert!(out.contains("access tokens : 1 active, 1 expired"), "{out}");
    assert!(out.contains("refresh tokens: 1 active, 0 expired"), "{out}");
    // The whole point: token values never appear.
    for secret in ["AAA", "BBB", "CCC"] {
        assert!(
            !out.contains(secret),
            "token value leaked into output: {out}"
        );
    }
}

#[test]
fn render_agents_shows_label_and_last_active_never_the_client_id() {
    let now = 1_700_000_000;
    let agents = vec![
        AgentActivity {
            agent: Agent::new("client-a".into(), Some("Claude Code")),
            last_used_unix: Some(now - 180),
        },
        AgentActivity {
            agent: Agent::new("client-b".into(), None),
            last_used_unix: None,
        },
    ];
    let out = render_agents(&agents, now);
    assert!(
        out.contains("Claude Code#") && out.contains("(3m ago)"),
        "{out}"
    );
    assert!(
        out.contains("client#") && out.contains("not active since"),
        "{out}"
    );
    assert!(
        !out.contains("client-a") && !out.contains("client-b"),
        "{out}"
    );
    assert_eq!(render_agents(&[], now), "agents: none logged in\n");
}

/// A client named `name` with one live login: an access and a refresh token.
async fn logged_in(db: &Db, client_id: &'static str, name: &'static str) -> String {
    let expires = now_unix() + 3_600;
    db.call(move |conn| {
        conn.execute(
            "INSERT INTO clients (client_id, redirect_uri, client_name) VALUES (?1, 'u', ?2)",
            [client_id, name],
        )?;
        conn.execute(
            "INSERT INTO access_tokens VALUES ('a-' || ?1, ?1, 'f-' || ?1, ?2)",
            rusqlite::params![client_id, expires],
        )?;
        conn.execute(
            "INSERT INTO refresh_tokens VALUES ('r-' || ?1, ?1, 'f-' || ?1, ?2, ?2)",
            rusqlite::params![client_id, expires],
        )
    })
    .await
    .unwrap();
    Agent::new(client_id.into(), Some(name)).label()
}

async fn agents(db: &Db) -> Vec<String> {
    let mut labels: Vec<String> = Store::new(db.clone())
        .logged_in_agents()
        .await
        .unwrap()
        .iter()
        .map(|a| a.agent.label())
        .collect();
    labels.sort();
    labels
}

#[tokio::test]
async fn revoking_one_agent_leaves_the_others_logged_in() {
    let db = Db::memory();
    let alpha = logged_in(&db, "client-a", "Alpha").await;
    let beta = logged_in(&db, "client-b", "Beta").await;

    let said = revoke_in(&db, Some(&alpha)).await.unwrap();

    assert_eq!(said, format!("revoked 2 tokens: {alpha} must log in again"));
    assert_eq!(agents(&db).await, [beta]);
}

#[tokio::test]
async fn an_unknown_label_revokes_nobody_and_is_an_error() {
    let db = Db::memory();
    let alpha = logged_in(&db, "client-a", "Alpha").await;
    // A typo, the name without its tag, whitespace, and a terminal escape.
    for label in ["Alhpa#0000", "Alpha", "", " ", "\u{1b}[2J"] {
        let error = revoke_in(&db, Some(label)).await.unwrap_err();
        assert!(error.is::<NotDone>(), "{label:?}: {error:?}");
        assert!(!error.to_string().contains('\u{1b}'));
        assert_eq!(agents(&db).await, [alpha.as_str()], "{label:?}");
    }
}

#[tokio::test]
async fn revoking_without_a_label_logs_everyone_out() {
    let db = Db::memory();
    logged_in(&db, "client-a", "Alpha").await;
    logged_in(&db, "client-b", "Beta").await;
    let said = revoke_in(&db, None).await.unwrap();
    assert_eq!(said, "revoked 4 tokens: every client must log in again");
    assert!(agents(&db).await.is_empty());
}
