//! Ending logins on the operator's word: everyone's, or one agent's. Counts only — no
//! token value is ever read.
//!
//! Runs in the admin CLI, a different process from the server, so the database is all
//! it can change. That is enough: tokens live there, and open streams re-check theirs.
//! An authorization code does not — it waits in the server's memory for up to ten
//! minutes — so a revocation also renews the client's registration time, and
//! [`super::Store::redeem`] refuses a code approved under an earlier one.
//!
//! The registration itself stays: it holds no credential, the client can't log in
//! again without the operator's password, and a client whose id was forgotten would be
//! refused at `/authorize` with no way to know why.
use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::agent::Agent;
use crate::db::{Db, now_unix};

/// End every login: all access and refresh tokens (and tombstones), and every code
/// not yet redeemed. Returns how many tokens went away. Used by `set-auth` and
/// `sessions --revoke`.
pub async fn revoke_all(db: &Db) -> rusqlite::Result<usize> {
    let now = now_unix();
    db.call(move |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let access = tx.execute("DELETE FROM access_tokens", [])?;
        let refresh = tx.execute("DELETE FROM refresh_tokens", [])?;
        tx.execute("DELETE FROM refresh_tombstones", [])?;
        tx.execute(
            "UPDATE clients SET created_unix = MAX(created_unix + 1, ?1)",
            [now],
        )?;
        tx.commit()?;
        Ok(access + refresh)
    })
    .await
}

/// [`revoke_all`] for the agent `mcp-ssh sessions` lists as `label`. Two clients can
/// share a label (its tag is 16 bits); every one that does is revoked, since leaving
/// the wrong one logged in is the worse mistake. Zero when no token was held under it.
pub async fn revoke_agent(db: &Db, label: &str) -> rusqlite::Result<usize> {
    let label = label.to_owned(); // moves into the blocking DB call
    let now = now_unix();
    db.call(move |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let mut revoked = 0;
        for client_id in clients_labelled(&tx, &label)? {
            // Tombstones first: they name only their login, found through its tokens.
            tx.execute(
                "DELETE FROM refresh_tombstones WHERE family_id IN ( \
                     SELECT family_id FROM access_tokens WHERE client_id = ?1 \
                     UNION SELECT family_id FROM refresh_tokens WHERE client_id = ?1)",
                [&client_id],
            )?;
            for table in ["access_tokens", "refresh_tokens"] {
                revoked += tx.execute(
                    &format!("DELETE FROM {table} WHERE client_id = ?1"),
                    [&client_id],
                )?;
            }
            tx.execute(
                "UPDATE clients SET created_unix = MAX(created_unix + 1, ?1) WHERE client_id = ?2",
                (now, &client_id),
            )?;
        }
        tx.commit()?;
        Ok(revoked)
    })
    .await
}

/// The clients [`Agent::label`] calls `label`, among all that are registered or hold
/// a token (a registration row can be gone while its login lives on).
fn clients_labelled(conn: &Connection, label: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT known.client_id, MAX(client_name) FROM ( \
             SELECT client_id FROM clients \
             UNION SELECT client_id FROM access_tokens \
             UNION SELECT client_id FROM refresh_tokens \
         ) AS known LEFT JOIN clients ON clients.client_id = known.client_id \
         GROUP BY known.client_id",
    )?;
    let agents = stmt
        .query_map([], |r| {
            Ok(Agent::new(
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.as_deref(),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(agents
        .into_iter()
        .filter(|agent| agent.label() == label)
        .map(|agent| agent.client_id().to_owned())
        .collect())
}
