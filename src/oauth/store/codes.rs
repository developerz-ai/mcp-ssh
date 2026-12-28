//! One login, from the consent page to its first tokens: the request parked until the
//! operator logs in, the code issued for it, and the code's exchange. Both wait in
//! memory; only the tokens reach the database.
use rusqlite::{Transaction, TransactionBehavior};

use super::clients::{keep_until_redeemed, registered_at};
use super::pair::{Grant, hashes, insert_pair, new_tokens};
use super::{CodeError, ConsentRequest, FAMILY_TTL, GrantError, Store, Tokens, secs, unavailable};
use crate::db::now_unix;
use crate::oauth::secret::{random_token, verify_pkce};

/// A request the operator approved, waiting for its code to be redeemed.
#[derive(Debug)]
pub(super) struct Approval {
    request: ConsentRequest,
    /// [`registered_at`] when it was approved, kept in step when a later approval renews
    /// it. Redemption requires the same value: a revocation changes only the client's,
    /// and a client dropped since then has none.
    registered_at: i64,
}

impl Approval {
    pub(super) fn client_id(&self) -> &str {
        &self.request.client_id
    }
}

impl Store {
    /// Park a validated request until the operator logs in; returns the single-use
    /// nonce the consent form posts back.
    pub async fn begin_consent(&self, request: ConsentRequest) -> String {
        self.consents.insert(request).await
    }

    /// The request a consent nonce was issued for — once, and only within its TTL.
    pub async fn take_consent(&self, nonce: &str) -> Option<ConsentRequest> {
        self.consents.take(nonce).await
    }

    /// Issue an authorization code for an approved request — unless its client was
    /// dropped while the login page was open: a revocation reaches a pending code only
    /// through the client's registration, so without one it could not be called back.
    pub async fn new_code(&self, request: ConsentRequest) -> Result<String, CodeError> {
        self.new_code_at(request, now_unix()).await
    }

    /// [`Store::new_code`] at a given time.
    pub(super) async fn new_code_at(
        &self,
        request: ConsentRequest,
        now: i64,
    ) -> Result<String, CodeError> {
        let codes = self.codes.clone();
        self.db
            .call(move |conn| {
                // Immediate: no revocation lands between reading the time and renewing it.
                let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
                let Some(found) = registered_at(&tx, &request.client_id)? else {
                    return Ok(None);
                };
                let registered_at = keep_until_redeemed(&tx, &request.client_id, found, now)?;
                tx.commit()?;
                if registered_at != found {
                    // A renewal is not a revocation: the codes good until now stay good,
                    // and one that a revocation voided doesn't match `found`.
                    codes.blocking_update(|earlier| {
                        if earlier.client_id() == request.client_id
                            && earlier.registered_at == found
                        {
                            earlier.registered_at = registered_at;
                        }
                    });
                }
                Ok(Some(codes.blocking_insert(Approval {
                    request,
                    registered_at,
                })))
            })
            .await
            .map_err(|e| {
                unavailable("new_code", e);
                CodeError::Unavailable
            })?
            .ok_or(CodeError::Unregistered)
    }

    /// Exchange a code (with its PKCE verifier) for a new login's token pair. The
    /// code is bound to its redirect URI and client (RFC 6749 §4.1.3); a token
    /// request that names a different `client_id` is refused, as is a code whose client
    /// was revoked or dropped since the approval.
    pub async fn redeem(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        client_id: Option<&str>,
    ) -> Result<Tokens, GrantError> {
        let codes = self.codes.clone();
        let (code, verifier) = (code.to_owned(), verifier.to_owned());
        let (redirect_uri, client_id) = (redirect_uri.to_owned(), client_id.map(str::to_owned));
        let tokens = new_tokens();
        let pair = hashes(&tokens);
        let now = now_unix();
        let issued = self
            .db
            .call(move |conn| {
                let Some(Approval {
                    request,
                    registered_at: approved_under,
                }) = codes.blocking_take(&code)
                else {
                    return Ok(false);
                };
                if request.redirect_uri != redirect_uri
                    || client_id.is_some_and(|id| id != request.client_id)
                    || !verify_pkce(&request.challenge, &verifier)
                {
                    return Ok(false);
                }
                // Immediate: a revocation lands wholly before this check or after the
                // insert, where it finds the tokens.
                let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
                if registered_at(&tx, &request.client_id)? != Some(approved_under) {
                    return Ok(false);
                }
                let family_id = random_token();
                let grant = Grant {
                    client_id: &request.client_id,
                    family_id: &family_id,
                    family_expires: now.saturating_add(secs(FAMILY_TTL)),
                };
                insert_pair(&tx, &pair, &grant, now)?;
                tx.commit()?;
                Ok(true)
            })
            .await
            .map_err(|e| {
                unavailable("redeem", e);
                GrantError::ServerError
            })?;
        if issued {
            Ok(tokens)
        } else {
            Err(GrantError::InvalidGrant)
        }
    }
}
