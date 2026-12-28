//! Registered clients: `/register` binds a `client_id` to the redirect URIs it
//! may receive auth codes at, and `/authorize` checks that binding.
use std::collections::HashSet;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::codes::Approval;
use super::{CLIENT_GRACE, CODE_TTL, RegisterError, Store, StoreUnavailable, secs, unavailable};
use crate::agent::ClientName;
use crate::db::now_unix;
use crate::oauth::redirect::redirect_matches;
use crate::oauth::secret::random_token;

/// Registered clients held at once. `/register` is unauthenticated (it bootstraps
/// auth), so the table is bounded: at the cap, an unused client makes room.
pub(super) const MAX_CLIENTS: i64 = 1000;

impl Store {
    /// Register a client: mint an id and bind it to the redirect URIs that may
    /// receive its auth codes, recording the (already cleaned) name it goes by.
    /// Duplicate URIs collapse to one row. The returned `client_id` is public
    /// data, but it is still never logged.
    pub async fn register_client(
        &self,
        redirect_uris: &[String],
        name: Option<ClientName>,
    ) -> Result<String, RegisterError> {
        let client_id = random_token();
        let id = client_id.clone(); // the closure must own its inputs ('static)
        let uris = redirect_uris.to_vec();
        let name = name.map(|n| n.as_str().to_string());
        let now = now_unix();
        let codes = self.codes.clone();
        let registered = self
            .db
            .call(move |conn| {
                // Immediate: the count and the insert see the same table.
                let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
                let clients: i64 =
                    tx.query_row("SELECT COUNT(DISTINCT client_id) FROM clients", [], |r| {
                        r.get(0)
                    })?;
                if clients >= MAX_CLIENTS {
                    let approved = codes.blocking_collect(|a: &Approval| a.client_id().to_owned());
                    if !drop_an_unused_client(&tx, &approved, now)? {
                        return Ok(false);
                    }
                }
                for uri in &uris {
                    tx.execute(
                        "INSERT OR IGNORE INTO clients \
                         (client_id, redirect_uri, created_unix, client_name) \
                         VALUES (?1, ?2, ?3, ?4)",
                        (&id, uri, now, &name),
                    )?;
                }
                tx.commit()?;
                Ok(true)
            })
            .await
            .map_err(|e| {
                unavailable("register_client", e);
                RegisterError::Unavailable
            })?;
        if registered {
            Ok(client_id)
        } else {
            tracing::warn!(
                event = "register_refused",
                "every registered client is in use"
            );
            Err(RegisterError::Full)
        }
    }

    /// True only if `client_id` is registered and `redirect_uri` is one of the URIs
    /// it registered — exactly, but for a loopback URI's port ([`redirect_matches`]).
    pub async fn client_allows_redirect(
        &self,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<bool, StoreUnavailable> {
        let (client_id, redirect_uri) = (client_id.to_owned(), redirect_uri.to_owned());
        self.db
            .call(move |conn| {
                let mut stmt =
                    conn.prepare("SELECT redirect_uri FROM clients WHERE client_id = ?1")?;
                let registered = stmt
                    .query_map([client_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(registered
                    .iter()
                    .any(|uri| redirect_matches(uri, &redirect_uri)))
            })
            .await
            .map_err(|e| unavailable("client_allows_redirect", e))
    }
}

/// Make room for a new client by dropping one that holds no live token: never-used
/// ones first, then the oldest — so a flood of junk registrations displaces itself,
/// not the clients agents log in with. `rowid` orders those of the same second.
///
/// A client in `approved` stays: its login has a code, which took the password. An open
/// login page counts for nothing, since anyone can open one for a client of their own.
/// False when that leaves none to drop.
fn drop_an_unused_client(
    tx: &Transaction,
    approved: &HashSet<String>,
    now: i64,
) -> rusqlite::Result<bool> {
    let mut stmt = tx.prepare(
        "SELECT client_id FROM clients WHERE client_id NOT IN ( \
             SELECT client_id FROM access_tokens WHERE expires_unix > ?1 \
             UNION SELECT client_id FROM refresh_tokens WHERE expires_unix > ?1) \
         GROUP BY client_id \
         ORDER BY MAX(last_used_unix) NULLS FIRST, MIN(created_unix), MIN(rowid)",
    )?;
    for client_id in stmt.query_map([now], |r| r.get::<_, String>(0))? {
        let client_id = client_id?;
        if !approved.contains(&client_id) {
            tx.execute("DELETE FROM clients WHERE client_id = ?1", [client_id])?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Renew a registration (of time `registered_at`) that the stale-client sweep could drop
/// before a code issued now expires: the sweep looks for live tokens, and a login has
/// none until it is redeemed. Returns the registration time now in effect.
pub(super) fn keep_until_redeemed(
    tx: &Transaction,
    client_id: &str,
    registered_at: i64,
    now: i64,
) -> rusqlite::Result<i64> {
    if registered_at > now.saturating_sub(secs(CLIENT_GRACE) - secs(CODE_TTL)) {
        return Ok(registered_at);
    }
    tx.execute(
        "UPDATE clients SET created_unix = ?1 WHERE client_id = ?2",
        (now, client_id),
    )?;
    Ok(now)
}

/// When `client_id`'s registration took effect; `None` if it isn't registered. A
/// revocation renews it (see [`super::revoke`]), which is how a code still in the
/// server's memory is known to be older than one: the admin CLI that revokes is
/// another process and shares only the database.
pub(super) fn registered_at(conn: &Connection, client_id: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT MAX(created_unix) FROM clients WHERE client_id = ?1",
        [client_id],
        |r| r.get(0),
    )
}
