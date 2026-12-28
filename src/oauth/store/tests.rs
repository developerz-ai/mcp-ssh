use super::*;
use crate::agent::{Agent, ClientName};
use crate::oauth::secret::random_token;
use clients::MAX_CLIENTS;

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const CB: &str = "http://localhost/cb";

fn store() -> Store {
    Store::new(Db::memory())
}

fn request(client_id: &str) -> ConsentRequest {
    ConsentRequest {
        client_id: client_id.into(),
        redirect_uri: CB.into(),
        challenge: CHALLENGE.into(),
        state: None,
    }
}

/// A code approved for `client_id`, which is registered under that id first.
async fn code_for(store: &Store, client_id: &str) -> String {
    let id = client_id.to_owned();
    store
        .db
        .call(move |c| {
            c.execute(
                "INSERT OR IGNORE INTO clients (client_id, redirect_uri, created_unix) \
                 VALUES (?1, ?2, ?3)",
                (id, CB, now_unix()),
            )
        })
        .await
        .unwrap();
    store.new_code(request(client_id)).await.unwrap()
}

async fn mint(store: &Store) -> Tokens {
    let code = code_for(store, "c1").await;
    store.redeem(&code, VERIFIER, CB, Some("c1")).await.unwrap()
}

async fn valid(store: &Store, token: &str) -> bool {
    store.validate(token).await.unwrap()
}

/// Rows in `table` — counted, never read.
async fn row_count(db: &Db, table: &'static str) -> i64 {
    db.call(move |conn| conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)))
        .await
        .unwrap()
}

async fn drop_table(db: &Db, table: &'static str) {
    db.call(move |conn| conn.execute_batch(&format!("DROP TABLE {table}")))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_client_is_bound_to_exactly_the_uris_it_registered() {
    let store = store();
    let uris = ["http://localhost/cb".to_string(), "https://app/cb".into()];
    let client_id = store.register_client(&uris, None).await.unwrap();
    let other = store
        .register_client(&["https://other/cb".into()], None)
        .await
        .unwrap();
    let unknown = "never-registered".to_string();

    for (id, uri, allowed) in [
        (&client_id, "http://localhost/cb", true),
        (&client_id, "https://app/cb", true),
        (&client_id, "https://app/cb/x", false),
        (&client_id, "https://app", false),
        (&client_id, "https://other/cb", false),
        (&other, "https://app/cb", false),
        (&unknown, "https://app/cb", false),
    ] {
        assert_eq!(
            store.client_allows_redirect(id, uri).await.unwrap(),
            allowed,
            "redirect {uri} should be allowed={allowed}"
        );
    }
}

/// RFC 8252 §7.3: a native app keeps its registration but listens on whatever port
/// the OS hands it, so a loopback redirect may name any port — and nothing else.
#[tokio::test]
async fn only_the_port_of_a_loopback_redirect_may_vary() {
    let store = store();
    let uris = [
        "http://127.0.0.1:1111/cb?k=v".to_string(),
        "http://[::1]/v6".into(),
        "https://app.example:8443/cb".into(),
        "https://127.0.0.1:8443/tls".into(),
    ];
    let client_id = store.register_client(&uris, None).await.unwrap();
    let named = store
        .register_client(&["http://localhost:1111/cb".into()], None)
        .await
        .unwrap();

    for (id, uri, allowed) in [
        (&client_id, "http://127.0.0.1:2222/cb?k=v", true),
        (&client_id, "http://127.0.0.1/cb?k=v", true),
        (&client_id, "http://[::1]:61023/v6", true),
        (&named, "http://localhost:2222/cb", true),
        // Path and query stay exact.
        (&client_id, "http://127.0.0.1:2222/cb", false),
        (&client_id, "http://127.0.0.1:2222/cb/?k=v", false),
        (&client_id, "http://127.0.0.1:2222/CB?k=v", false),
        (&client_id, "http://127.0.0.1:2222/cb?k=v&x=1", false),
        (&client_id, "http://127.0.0.1:2222", false),
        // So does the host: one loopback name is not another.
        (&client_id, "http://localhost:2222/cb?k=v", false),
        (&client_id, "http://[::1]:2222/cb?k=v", false),
        (&client_id, "http://127.0.0.2:2222/cb?k=v", false),
        (&named, "http://127.0.0.1:2222/cb", false),
        (&named, "http://LOCALHOST:2222/cb", false),
        // And the scheme.
        (&client_id, "https://127.0.0.1:2222/cb?k=v", false),
        (&client_id, "https://127.0.0.1:9443/tls", false),
        // A loopback registration never reaches another host, however it is spelled.
        (&client_id, "http://evil.example:2222/cb?k=v", false),
        (&client_id, "http://127.0.0.1.evil.example/cb?k=v", false),
        (
            &client_id,
            "http://127.0.0.1:2222@evil.example/cb?k=v",
            false,
        ),
        (
            &client_id,
            "http://127.0.0.1:2222.evil.example/cb?k=v",
            false,
        ),
        (&named, "http://localhost.evil.example:2222/cb", false),
        // Nor does any other registration get a free port.
        (&client_id, "https://app.example:9443/cb", false),
        (&client_id, "https://app.example/cb", false),
        // Something that is not a port is not "any port".
        (&client_id, "http://127.0.0.1:/cb?k=v", false),
        (&client_id, "http://127.0.0.1:+80/cb?k=v", false),
        (&client_id, "http://127.0.0.1:99999/cb?k=v", false),
        // Another client's loopback registration is its own.
        (&named, "http://127.0.0.1:1111/cb?k=v", false),
    ] {
        assert_eq!(
            store.client_allows_redirect(id, uri).await.unwrap(),
            allowed,
            "redirect {uri} should be allowed={allowed}"
        );
    }
}

#[tokio::test]
async fn registering_the_same_uri_twice_is_one_binding() {
    let store = store();
    let uri = "https://app/cb".to_string();
    let client_id = store
        .register_client(&[uri.clone(), uri.clone()], None)
        .await
        .unwrap();
    assert!(
        store
            .client_allows_redirect(&client_id, &uri)
            .await
            .unwrap()
    );
    assert_eq!(row_count(&store.db, "clients").await, 1);
}

/// Fill the client table to its cap with `c0`, `c1`, … registered one a second up to
/// now: recent, as a flood is, so that an approval has no reason to renew them.
async fn fill_clients(db: &Db) {
    let first = now_unix() - MAX_CLIENTS;
    db.call(move |conn| {
        for i in 0..MAX_CLIENTS {
            conn.execute(
                "INSERT INTO clients (client_id, redirect_uri, created_unix) VALUES (?1, 'https://a/cb', ?2)",
                (format!("c{i}"), first + i),
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
}

async fn is_registered(store: &Store, client_id: &str) -> bool {
    store
        .client_allows_redirect(client_id, "https://a/cb")
        .await
        .unwrap()
}

/// `/register` is open to anyone, so junk registrations must not be able to keep a
/// new client out until the sweep days later: the oldest one nobody uses makes room.
#[tokio::test]
async fn a_full_client_table_makes_room_by_dropping_the_oldest_unused_client() {
    let store = store();
    fill_clients(&store.db).await;
    store
        .db
        .call(|c| {
            // c0 is logged in; c1 has been used, though its login has ended.
            c.execute(
                "INSERT INTO access_tokens VALUES ('h', 'c0', 'f', ?1)",
                [i64::MAX],
            )?;
            c.execute(
                "UPDATE clients SET last_used_unix = 5 WHERE client_id = 'c1'",
                [],
            )
        })
        .await
        .unwrap();

    let new = store
        .register_client(&["https://a/cb".into()], None)
        .await
        .unwrap();

    assert_eq!(row_count(&store.db, "clients").await, MAX_CLIENTS, "capped");
    for (id, kept) in [
        ("c0", true),
        ("c1", true),
        ("c2", false),
        ("c3", true),
        (&new, true),
    ] {
        assert_eq!(is_registered(&store, id).await, kept, "{id}");
    }
}

/// An approved login is the operator's word, given with the password; someone else's
/// registration must not undo it before the client redeems its code. An open login page
/// is nobody's word, and protects nothing.
#[tokio::test]
async fn a_full_client_table_never_drops_a_client_with_an_approved_login() {
    let store = store();
    fill_clients(&store.db).await;
    let code = store.new_code(request("c0")).await.unwrap();
    store.begin_consent(request("c1")).await;

    for _ in 0..2 {
        store
            .register_client(&["https://a/cb".into()], None)
            .await
            .unwrap();
    }

    for (id, kept) in [("c0", true), ("c1", false), ("c2", false), ("c3", true)] {
        assert_eq!(is_registered(&store, id).await, kept, "{id}");
    }
    assert!(store.redeem(&code, VERIFIER, CB, None).await.is_ok());
}

/// Run two calls that both need the database, holding it until both wait for it. The
/// first is then first in line, with the other already as far as it gets without it.
async fn contending<A, B>(
    db: &Db,
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> (A, B) {
    let (locked, is_locked) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = db.call(move |_| {
        locked.send(()).unwrap();
        released.recv().unwrap();
        Ok(())
    });
    let calls = async {
        is_locked.await.unwrap();
        tokio::join!(first, second, async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            release.send(()).unwrap();
        })
    };
    let (held, (a, b, ())) = tokio::join!(holder, calls);
    held.unwrap();
    (a, b)
}

/// The same while the registration and the login run at once: whichever comes first, a
/// login that got its code completes.
#[tokio::test]
async fn a_registration_never_slips_between_the_steps_of_a_login() {
    let store = store();
    fill_clients(&store.db).await;
    let junk = ["https://a/cb".to_string()];
    let mut completed = 0;
    for round in 0..40 {
        let next_in_line: String = store
            .db
            .call(|c| {
                c.query_row(
                    "SELECT client_id FROM clients \
                     WHERE client_id NOT IN (SELECT client_id FROM access_tokens) \
                     ORDER BY created_unix, rowid LIMIT 1",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        let approve = store.new_code(request(&next_in_line));
        let register = store.register_client(&junk, None);
        let code = if round % 2 == 0 {
            contending(&store.db, approve, register).await.0
        } else {
            contending(&store.db, register, approve).await.1
        };
        let Ok(code) = code else {
            continue; // displaced first: the operator is told, and no code exists
        };
        let redeem = store.redeem(&code, VERIFIER, CB, None);
        let register = store.register_client(&junk, None);
        let redeemed = if round % 4 < 2 {
            contending(&store.db, redeem, register).await.0
        } else {
            contending(&store.db, register, redeem).await.1
        };
        assert!(redeemed.is_ok(), "{next_in_line} lost its approved login");
        completed += 1;
    }
    assert!(completed > 0, "no login ever got a code");
}

/// Nor does the stale-client sweep, which would find the client old and without a token.
#[tokio::test]
async fn the_sweep_keeps_a_client_whose_login_was_just_approved() {
    let store = store();
    let now = now_unix();
    let due = now - secs(CLIENT_GRACE);
    fill_clients(&store.db).await;
    store
        .db
        .call(move |c| c.execute("UPDATE clients SET created_unix = ?1", [due]))
        .await
        .unwrap();
    let first = store.new_code(request("c0")).await.unwrap();
    let second = store.new_code(request("c0")).await.unwrap();

    let swept = sweep_stale_clients(&store.db, now + secs(CODE_TTL)).await;
    assert_eq!(swept as i64, MAX_CLIENTS - 1, "all but c0");
    for code in [first, second] {
        assert!(store.redeem(&code, VERIFIER, CB, None).await.is_ok());
    }
}

/// Clients `a` and `b`, registered so that approving a login of theirs starts to renew
/// the registration just now. Returns the store and that time.
async fn clients_about_to_be_renewed() -> (Store, i64) {
    let store = store();
    let window = now_unix();
    let registered = window - secs(CLIENT_GRACE) + secs(CODE_TTL);
    store
        .db
        .call(move |c| {
            for id in ["a", "b"] {
                c.execute(
                    "INSERT INTO clients (client_id, redirect_uri, created_unix) VALUES (?1, ?2, ?3)",
                    (id, CB, registered),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    (store, window)
}

async fn redeems(store: &Store, code: &str) -> bool {
    store.redeem(code, VERIFIER, CB, None).await.is_ok()
}

/// The registration time also tells a revocation, but renewing it is not one: codes
/// approved before the renewal stay good, that client's and any other's.
#[tokio::test]
async fn renewing_a_registration_keeps_the_codes_approved_before_it() {
    let (store, window) = clients_about_to_be_renewed().await;
    let before = store.new_code_at(request("a"), window - 1).await.unwrap();
    let others = store.new_code_at(request("b"), window - 1).await.unwrap();
    let renewing = store.new_code_at(request("a"), window).await.unwrap();

    assert!(redeems(&store, &others).await);
    let swept = sweep_stale_clients(&store.db, window + secs(CODE_TTL)).await;
    assert_eq!(swept, 0, "`a` was renewed, `b` is logged in");
    assert!(redeems(&store, &before).await);
    assert!(redeems(&store, &renewing).await);
}

/// Nor does a renewal bring back a code that a revocation voided, whenever it comes.
#[tokio::test]
async fn a_revocation_voids_every_code_approved_before_it_renewal_or_not() {
    // Between two approvals; the second one renews nothing, or (much later) does.
    for second_after in [0, secs(CLIENT_GRACE)] {
        let (store, window) = clients_about_to_be_renewed().await;
        let first = store.new_code_at(request("a"), window - 1).await.unwrap();
        revoke_all(&store.db).await.unwrap();
        let second = store
            .new_code_at(request("a"), window + second_after)
            .await
            .unwrap();
        assert!(!redeems(&store, &first).await, "{second_after}");
        assert!(redeems(&store, &second).await, "{second_after}");
    }

    // After an approval that renewed.
    let (store, window) = clients_about_to_be_renewed().await;
    let first = store.new_code_at(request("a"), window - 1).await.unwrap();
    let second = store.new_code_at(request("a"), window).await.unwrap();
    let label = Agent::new("a".into(), None).label();
    revoke_agent(&store.db, &label).await.unwrap();
    assert!(!redeems(&store, &first).await);
    assert!(!redeems(&store, &second).await);
}

#[tokio::test]
async fn registration_is_refused_once_every_client_is_logged_in_or_about_to_be() {
    let store = store();
    fill_clients(&store.db).await;
    store
        .db
        .call(|c| {
            c.execute(
                "INSERT INTO refresh_tokens \
                 SELECT client_id, client_id, client_id, ?1, ?1 FROM clients \
                 WHERE client_id <> 'c7'",
                [i64::MAX],
            )
        })
        .await
        .unwrap();
    store.new_code(request("c7")).await.unwrap();
    assert_eq!(
        store.register_client(&["https://b/cb".into()], None).await,
        Err(RegisterError::Full)
    );
}

#[tokio::test]
async fn no_stored_row_holds_a_token_value() {
    let store = store();
    let tokens = mint(&store).await;
    let stored: Vec<String> = store
        .db
        .call(|c| {
            let mut stmt = c.prepare(
                "SELECT token_hash FROM access_tokens UNION ALL SELECT token_hash FROM refresh_tokens",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect()
        })
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);
    for value in &stored {
        assert_ne!(value, &tokens.access);
        assert_ne!(value, &tokens.refresh);
    }
    assert!(valid(&store, &tokens.access).await, "looked up by hash");
}

#[tokio::test]
async fn redeem_requires_matching_pkce_redirect_and_client() {
    let store = store();
    for (verifier, uri, client) in [
        (VERIFIER, "http://wrong", Some("c1")),
        (
            "wrong-verifier-wrong-verifier-wrong-verifier",
            CB,
            Some("c1"),
        ),
        (VERIFIER, CB, Some("someone-else")),
    ] {
        let code = code_for(&store, "c1").await;
        assert_eq!(
            store
                .redeem(&code, verifier, uri, client)
                .await
                .unwrap_err(),
            GrantError::InvalidGrant
        );
        // A failed attempt still consumed the code.
        assert!(store.redeem(&code, VERIFIER, CB, Some("c1")).await.is_err());
    }
    // No client_id in the token request is accepted (public client, bound by PKCE).
    let code = code_for(&store, "c1").await;
    let tokens = store.redeem(&code, VERIFIER, CB, None).await.unwrap();
    assert!(valid(&store, &tokens.access).await);
    assert!(!valid(&store, "nope").await);
}

#[tokio::test]
async fn a_failed_refresh_insert_rolls_the_access_row_back() {
    let store = store();
    drop_table(&store.db, "refresh_tokens").await;
    let code = code_for(&store, "c1").await;
    assert_eq!(
        store.redeem(&code, VERIFIER, CB, None).await.unwrap_err(),
        GrantError::ServerError,
        "a database failure is a server error, not an invalid grant"
    );
    assert_eq!(row_count(&store.db, "access_tokens").await, 0);
}

#[tokio::test]
async fn validate_reports_an_unavailable_store_as_an_error() {
    let store = store();
    drop_table(&store.db, "access_tokens").await;
    assert_eq!(store.validate("whatever").await, Err(StoreUnavailable));
}

#[tokio::test]
async fn expired_access_token_is_rejected_and_evicted() {
    let store = store();
    let token = random_token();
    let (hash, exp) = (hash_token(&token), now_unix() - 1);
    store
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO access_tokens VALUES (?1, 'c', 'f', ?2)",
                (hash, exp),
            )
        })
        .await
        .unwrap();
    assert!(!valid(&store, &token).await);
    assert_eq!(row_count(&store.db, "access_tokens").await, 0, "evicted");
}

#[tokio::test]
async fn refresh_rotates_and_issues_a_working_access_token() {
    let store = store();
    let first = mint(&store).await;
    let second = store.refresh(&first.refresh, Some("c1")).await.unwrap();
    assert!(valid(&store, &second.access).await);
    assert_ne!(first.access, second.access);
    assert_ne!(first.refresh, second.refresh);
}

#[tokio::test]
async fn replaying_a_rotated_refresh_token_revokes_the_whole_login() {
    let store = store();
    let first = mint(&store).await;
    let other = mint(&store).await;
    let second = store.refresh(&first.refresh, None).await.unwrap();

    assert_eq!(
        store.refresh(&first.refresh, None).await.unwrap_err(),
        GrantError::InvalidGrant
    );
    assert!(
        !valid(&store, &second.access).await,
        "successor access revoked"
    );
    assert!(
        !valid(&store, &first.access).await,
        "original access revoked"
    );
    assert!(
        store.refresh(&second.refresh, None).await.is_err(),
        "successor refresh revoked"
    );
    // A different login is untouched.
    assert!(valid(&store, &other.access).await);
    assert!(store.refresh(&other.refresh, None).await.is_ok());
}

#[tokio::test]
async fn refresh_by_another_client_is_refused_without_burning_the_token() {
    let store = store();
    let tokens = mint(&store).await;
    assert!(
        store
            .refresh(&tokens.refresh, Some("intruder"))
            .await
            .is_err()
    );
    assert!(store.refresh(&tokens.refresh, Some("c1")).await.is_ok());
}

#[tokio::test]
async fn a_failed_refresh_leaves_the_refresh_token_usable() {
    let store = store();
    let tokens = mint(&store).await;
    // The insert of the new pair fails after the presented row was deleted: the
    // whole rotation rolls back, so the client's only refresh token survives.
    drop_table(&store.db, "access_tokens").await;
    assert_eq!(
        store.refresh(&tokens.refresh, None).await.unwrap_err(),
        GrantError::ServerError
    );
    assert_eq!(row_count(&store.db, "refresh_tokens").await, 1);
}

#[tokio::test]
async fn refresh_and_access_tokens_are_not_interchangeable() {
    let store = store();
    let tokens = mint(&store).await;
    assert!(
        !valid(&store, &tokens.refresh).await,
        "refresh used as access"
    );
    assert!(
        store.refresh(&tokens.access, None).await.is_err(),
        "access used as refresh"
    );
}

#[tokio::test]
async fn a_login_ends_at_its_family_cap_however_often_refreshed() {
    let store = store();
    let tokens = mint(&store).await;
    // Age the family past its absolute lifetime.
    store
        .db
        .call(|c| c.execute("UPDATE refresh_tokens SET family_expires_unix = 1", []))
        .await
        .unwrap();
    assert_eq!(
        store.refresh(&tokens.refresh, None).await.unwrap_err(),
        GrantError::InvalidGrant
    );
}

#[tokio::test]
async fn revoke_all_ends_every_login() {
    let store = store();
    let a = mint(&store).await;
    let b = mint(&store).await;
    assert_eq!(revoke_all(&store.db).await.unwrap(), 4);
    for t in [&a, &b] {
        assert!(!valid(&store, &t.access).await);
        assert!(store.refresh(&t.refresh, None).await.is_err());
    }
}

/// A login held by the client `client`.
struct Login {
    client: &'static str,
    label: String,
    tokens: Tokens,
}

/// Log in as the client `client`, registered as `name`. The id is the test's: a label's
/// tag is 16 bits of its hash, so ids drawn at random now and then share one.
async fn log_in(store: &Store, client: &'static str, name: &'static str) -> Login {
    store
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO clients (client_id, redirect_uri, created_unix, client_name) \
                 VALUES (?1, ?2, ?3, ?4)",
                (client, CB, now_unix(), name),
            )
        })
        .await
        .unwrap();
    let code = store.new_code(request(client)).await.unwrap();
    let tokens = store.redeem(&code, VERIFIER, CB, None).await.unwrap();
    let label = Agent::new(client.into(), Some(name)).label();
    Login {
        client,
        label,
        tokens,
    }
}

#[tokio::test]
async fn revoke_agent_ends_every_login_of_that_agent_and_no_other() {
    let store = store();
    let (gone, kept) = (
        log_in(&store, "id-1", "cursor").await,
        log_in(&store, "id-2", "cursor").await,
    );
    assert_ne!(gone.label, kept.label, "one name, two tags");
    // A second login of the same client, and a rotation of the first.
    let code = store.new_code(request(gone.client)).await.unwrap();
    let second = store.redeem(&code, VERIFIER, CB, None).await.unwrap();
    let rotated = store.refresh(&gone.tokens.refresh, None).await.unwrap();
    let kept_rotated = store.refresh(&kept.tokens.refresh, None).await.unwrap();

    // 3 access (the rotated-away one is still live) + 2 refresh tokens.
    assert_eq!(revoke_agent(&store.db, &gone.label).await.unwrap(), 5);

    for tokens in [&gone.tokens, &second, &rotated] {
        assert!(!valid(&store, &tokens.access).await);
        assert_eq!(
            store.refresh(&tokens.refresh, None).await.unwrap_err(),
            GrantError::InvalidGrant
        );
    }
    assert!(
        valid(&store, &kept_rotated.access).await,
        "same name, other agent"
    );
    assert_eq!(row_count(&store.db, "refresh_tombstones").await, 1);
    assert_eq!(
        revoke_agent(&store.db, &gone.label).await.unwrap(),
        0,
        "idempotent"
    );
    // The other agent's reuse detection still works.
    assert!(store.refresh(&kept.tokens.refresh, None).await.is_err());
    assert!(!valid(&store, &kept_rotated.access).await);
}

/// The label is matched whole: nothing that merely resembles it is revoked, and a
/// name is text, not a pattern.
#[tokio::test]
async fn revoke_agent_ignores_a_label_that_is_not_exactly_one() {
    let store = store();
    let login = log_in(&store, "id-1", "cursor").await;
    let tag = login.label.strip_prefix("cursor#").unwrap();
    for label in [
        "",
        "cursor",
        "cursor#",
        "%",
        tag,
        &format!("Cursor#{tag}"),
        &format!("client#{tag}"),
        &format!("{} ", login.label),
        login.client,
    ] {
        assert_eq!(
            revoke_agent(&store.db, label).await.unwrap(),
            0,
            "{label:?}"
        );
    }
    assert!(valid(&store, &login.tokens.access).await);
}

/// Two clients can share a label (its tag is 16 bits). Which one the operator meant
/// can't be told, so both go.
#[tokio::test]
async fn revoke_agent_revokes_every_client_that_shares_the_label() {
    let store = store();
    let mut seen = std::collections::HashMap::new();
    let (a, b) = (0..)
        .find_map(|i: u32| {
            let id = format!("c{i}");
            let label = Agent::new(id.clone(), None).label();
            seen.insert(label, id.clone()).map(|first| (first, id))
        })
        .unwrap();
    let mut logins = Vec::new();
    for id in [&a, &b] {
        let code = code_for(&store, id).await;
        logins.push(store.redeem(&code, VERIFIER, CB, None).await.unwrap());
    }
    let label = Agent::new(a, None).label();
    assert_eq!(revoke_agent(&store.db, &label).await.unwrap(), 4);
    for tokens in &logins {
        assert!(!valid(&store, &tokens.access).await);
    }
}

/// A code lives in the server's memory, out of the admin CLI's reach, for up to ten
/// minutes. One approved before a revocation must not open a login after it.
#[tokio::test]
async fn a_code_approved_before_a_revocation_is_worthless_after_it() {
    for revoke_everyone in [true, false] {
        let store = store();
        let login = log_in(&store, "id-1", "cursor").await;
        let other = log_in(&store, "id-2", "other").await;
        let code = store.new_code(request(login.client)).await.unwrap();
        let others_code = store.new_code(request(other.client)).await.unwrap();

        if revoke_everyone {
            revoke_all(&store.db).await.unwrap();
        } else {
            revoke_agent(&store.db, &login.label).await.unwrap();
        }

        assert_eq!(
            store.redeem(&code, VERIFIER, CB, None).await.unwrap_err(),
            GrantError::InvalidGrant
        );
        assert_eq!(
            store.redeem(&others_code, VERIFIER, CB, None).await.is_ok(),
            !revoke_everyone,
            "another agent's login in progress is untouched"
        );
        // The client is still registered, and a new approval logs it in again.
        assert!(
            store
                .client_allows_redirect(login.client, CB)
                .await
                .unwrap()
        );
        let code = store.new_code(request(login.client)).await.unwrap();
        assert!(store.redeem(&code, VERIFIER, CB, None).await.is_ok());
    }
}

async fn delete_client(store: &Store, client_id: &str) {
    let id = client_id.to_owned();
    store
        .db
        .call(move |c| c.execute("DELETE FROM clients WHERE client_id = ?1", [id]))
        .await
        .unwrap();
}

/// A client can be dropped (swept, or displaced from a full table) at any point of its
/// login. Without a registration it gets no code, and a code it holds is no good.
#[tokio::test]
async fn a_client_dropped_during_its_login_gets_no_tokens() {
    let store = store();
    let client = store.register_client(&[CB.into()], None).await.unwrap();
    let code = store.new_code(request(&client)).await.unwrap();
    delete_client(&store, &client).await;

    assert_eq!(
        store.new_code(request(&client)).await,
        Err(CodeError::Unregistered)
    );
    assert_eq!(
        store.redeem(&code, VERIFIER, CB, None).await.unwrap_err(),
        GrantError::InvalidGrant
    );
    assert_eq!(row_count(&store.db, "access_tokens").await, 0);
}

/// Every live login must be listed, or the operator has no label to revoke it by —
/// one whose registration row is gone included.
#[tokio::test]
async fn a_login_without_a_registration_is_still_listed_and_revocable() {
    let store = store();
    let tokens = mint(&store).await;
    delete_client(&store, "c1").await;
    let listed = store.logged_in_agents().await.unwrap();
    let labels: Vec<_> = listed.iter().map(|a| a.agent.label()).collect();
    assert_eq!(labels, [Agent::new("c1".into(), None).label()]);
    assert_eq!(revoke_agent(&store.db, &labels[0]).await.unwrap(), 2);
    assert!(!valid(&store, &tokens.access).await);
}

#[tokio::test]
async fn sweep_deletes_expired_rows_and_keeps_live_ones() {
    let store = store();
    const NOW: i64 = 1_000_000;
    store
        .db
        .call(|c| {
            for (hash, exp) in [
                ("a-past", NOW - 1),
                ("a-boundary", NOW),
                ("a-live", NOW + 1),
            ] {
                c.execute(
                    "INSERT INTO access_tokens VALUES (?1, 'c', 'f', ?2)",
                    (hash, exp),
                )?;
            }
            for (hash, exp) in [("r-past", NOW - 1), ("r-live", NOW + 1)] {
                c.execute(
                    "INSERT INTO refresh_tokens VALUES (?1, 'c', 'f', ?2, ?2)",
                    (hash, exp),
                )?;
            }
            c.execute(
                "INSERT INTO refresh_tombstones VALUES ('t-past', 'f', ?1)",
                [NOW - 1],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(sweep_expired_access(&store.db, NOW).await, 2);
    assert_eq!(
        sweep_expired_refresh(&store.db, NOW).await,
        2,
        "refresh + tombstone"
    );
    assert_eq!(row_count(&store.db, "access_tokens").await, 1);
    assert_eq!(row_count(&store.db, "refresh_tokens").await, 1);
    assert_eq!(row_count(&store.db, "refresh_tombstones").await, 0);
    assert_eq!(sweep_expired_access(&store.db, NOW).await, 0);
    assert_eq!(sweep_expired_refresh(&store.db, NOW).await, 0);
}

#[tokio::test]
async fn stale_clients_without_a_live_token_are_swept() {
    let store = store();
    let now = now_unix();
    let old = now - secs(CLIENT_GRACE) - 1;
    let tokens = mint(&store).await; // live tokens for client `c1`
    store
        .db
        .call(move |c| {
            for (id, created) in [("c1", old), ("abandoned", old), ("fresh", now)] {
                c.execute(
                    "INSERT INTO clients (client_id, redirect_uri, created_unix) VALUES (?1, 'https://a/cb', ?2)",
                    (id, created),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(sweep_stale_clients(&store.db, now).await, 1);
    for (id, kept) in [("c1", true), ("abandoned", false), ("fresh", true)] {
        assert_eq!(
            store
                .client_allows_redirect(id, "https://a/cb")
                .await
                .unwrap(),
            kept,
            "{id}"
        );
    }
    assert!(valid(&store, &tokens.access).await);
}

#[tokio::test]
async fn sweep_leaves_a_freshly_issued_pair_usable() {
    let store = store();
    let tokens = mint(&store).await;
    let now = now_unix();
    assert_eq!(sweep_expired_access(&store.db, now).await, 0);
    assert_eq!(sweep_expired_refresh(&store.db, now).await, 0);
    assert!(valid(&store, &tokens.access).await);
    assert!(store.refresh(&tokens.refresh, None).await.is_ok());
}

#[tokio::test]
async fn multiple_clients_hold_independent_tokens() {
    let store = store();
    let a = mint(&store).await;
    let b = mint(&store).await;
    let c = mint(&store).await;
    assert!(store.refresh(&b.refresh, None).await.is_ok());
    assert!(valid(&store, &a.access).await);
    assert!(valid(&store, &c.access).await);
}

#[test]
fn tokens_debug_is_redacted() {
    let tokens = new_tokens();
    let shown = format!("{tokens:?}");
    assert!(!shown.contains(&tokens.access) && !shown.contains(&tokens.refresh));
}

// ---- presence ----

/// A live token for a freshly registered client named `name`; returns the bearer.
async fn login_as(store: &Store, name: Option<&str>) -> String {
    let client = store
        .register_client(&[CB.into()], name.and_then(ClientName::parse))
        .await
        .unwrap();
    let code = store
        .new_code(ConsentRequest {
            client_id: client.clone(),
            ..request(&client)
        })
        .await
        .unwrap();
    store
        .redeem(&code, VERIFIER, CB, Some(&client))
        .await
        .unwrap()
        .access
}

async fn last_used(db: &Db) -> Vec<Option<i64>> {
    db.call(|conn| {
        let mut stmt = conn.prepare("SELECT last_used_unix FROM clients")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn authenticate_names_the_agent_and_marks_it_active() {
    let db = Db::memory();
    let store = Store::new(db.clone());
    let bearer = login_as(&store, Some("cursor")).await;
    assert_eq!(last_used(&db).await, [None], "not active before any use");

    let agent = store
        .authenticate(&hash_token(&bearer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.name(), Some("cursor"));
    let first = last_used(&db).await;
    assert!(first[0].is_some(), "the use is recorded");

    // A second use within a minute is a read: the time doesn't move.
    store
        .authenticate(&hash_token(&bearer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last_used(&db).await, first);

    assert_eq!(
        store.authenticate(&hash_token("unknown")).await.unwrap(),
        None
    );
}

/// Noting the use is a courtesy to other agents. When the write fails (a full disk),
/// the bearer is still good: that is when an agent is most needed on the host.
#[tokio::test]
async fn a_bearer_still_authenticates_when_its_use_cannot_be_recorded() {
    let db = Db::memory();
    let store = Store::new(db.clone());
    let bearer = login_as(&store, Some("cursor")).await;
    db.call(|c| c.pragma_update(None, "query_only", "ON"))
        .await
        .unwrap();
    let agent = store.authenticate(&hash_token(&bearer)).await.unwrap();
    assert_eq!(agent.unwrap().name(), Some("cursor"));
}

#[tokio::test]
async fn an_expired_bearer_authenticates_no_one_and_is_evicted() {
    let db = Db::memory();
    let store = Store::new(db.clone());
    let bearer = login_as(&store, None).await;
    db.call(|c| c.execute("UPDATE access_tokens SET expires_unix = 1", []))
        .await
        .unwrap();
    assert_eq!(
        store.authenticate(&hash_token(&bearer)).await.unwrap(),
        None
    );
    assert_eq!(row_count(&db, "access_tokens").await, 0);
}

#[tokio::test]
async fn active_agents_are_those_seen_in_the_window_newest_first() {
    let db = Db::memory();
    let store = Store::new(db.clone());
    let (a, b) = (
        login_as(&store, Some("alpha")).await,
        login_as(&store, Some("beta")).await,
    );
    let _idle = login_as(&store, Some("idle")).await;
    store.authenticate(&hash_token(&a)).await.unwrap();
    store.authenticate(&hash_token(&b)).await.unwrap();
    // `alpha` was last seen long ago: outside the window.
    let stale = now_unix() - secs(PRESENCE_WINDOW) - 1;
    let alpha = store.authenticate(&hash_token(&a)).await.unwrap().unwrap();
    let id = alpha.client_id().to_string();
    db.call(move |c| {
        c.execute(
            "UPDATE clients SET last_used_unix = ?1 WHERE client_id = ?2",
            (stale, id),
        )
    })
    .await
    .unwrap();

    let active = store.active_agents().await.unwrap();
    let names: Vec<_> = active.iter().map(|a| a.name()).collect();
    assert_eq!(names, [Some("beta")]);

    let logged_in = store.logged_in_agents().await.unwrap();
    let names: Vec<_> = logged_in.iter().map(|a| a.agent.name()).collect();
    assert_eq!(
        names,
        [Some("beta"), Some("alpha"), Some("idle")],
        "most recent first, never-used last"
    );
    assert_eq!(logged_in[2].last_used_unix, None);
}

#[tokio::test]
async fn a_client_name_is_stored_cleaned() {
    let db = Db::memory();
    let store = Store::new(db.clone());
    let bearer = login_as(&store, Some("bad\u{1b}[2J\nname")).await;
    let agent = store
        .authenticate(&hash_token(&bearer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.name(), Some("bad[2J name"));
    let stored: String = db
        .call(|c| c.query_row("SELECT client_name FROM clients", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(stored, "bad[2J name");
}
