// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Explicit actions of hosted clients (`docs/client-activation.md`, "Hosted
//! actions"). Hosted clients hold no keys: they ask, and the server signs.
//!
//! All hosted clients of one Bond submit into one order, because every
//! submission runs in a `BEGIN IMMEDIATE` transaction on the owner's rows.
//! The client-generated `action_id` makes a submission idempotent: its
//! outcome is stored, a repeat returns the same outcome and signs nothing.
//! The signing key sits behind [`HostedSigner`]; this module never sees it.

use nilxone_api::activation::is_action_id;
use sha2::{Digest, Sha256};

use super::{AuthenticatedProfile, PublicInfoError, PublicInfoRepository, activation};

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// The most bytes one action payload may hold.
pub const MAX_ACTION_PAYLOAD_BYTES: usize = 64 * 1024;

/// The signing service of the hosted device. A real one holds the key and
/// exports nothing; a test double counts calls.
pub trait HostedSigner {
    /// Signs the digest of one action of one owner, or reports the service
    /// down.
    ///
    /// # Errors
    /// [`SignerDown`] when the service cannot sign now.
    fn sign(
        &self,
        owner: &str,
        action_id: &str,
        payload_digest: &[u8; 32],
    ) -> Result<Vec<u8>, SignerDown>;
}

/// The signing service could not sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignerDown;

/// What one submitted action came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedActionOutcome {
    pub action_id: String,
    pub signature: Vec<u8>,
    /// Whether this was a repeat of an earlier submission: nothing was
    /// signed again.
    pub repeated: bool,
}

impl PublicInfoRepository {
    /// Submit one explicit action from a hosted client.
    ///
    /// # Errors
    /// `InvalidAction` for a malformed id or payload, `ActionIdReused` when
    /// the id was used for another payload, `SessionInactive` unless the
    /// caller is an active session, `ActivationFrozen` while a handoff is
    /// frozen, `SignerUnavailable` when the signer is down.
    pub async fn submit_hosted_action(
        &self,
        owner: &AuthenticatedProfile,
        action_id: &str,
        payload: &[u8],
        signer: &dyn HostedSigner,
        now: u64,
    ) -> Result<HostedActionOutcome, PublicInfoError> {
        if !is_action_id(action_id)
            || payload.is_empty()
            || payload.len() > MAX_ACTION_PAYLOAD_BYTES
        {
            return Err(PublicInfoError::InvalidAction);
        }
        let now = i64::try_from(now).map_err(|_| PublicInfoError::InvalidSession)?;
        let session = owner
            .session
            .as_deref()
            .ok_or(PublicInfoError::SessionInactive)?;
        let digest: [u8; 32] = Sha256::digest(payload).into();
        let digest_hex = hex_lower(&digest);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM product_sessions \
             WHERE token_hash = ? AND issuer = ? AND subject = ? AND active = 1 \
               AND profile_id = ? AND expires_at > ?)",
        )
        .bind(session)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .bind(&owner.profile.profile_id)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(PublicInfoError::SessionInactive);
        }
        let stored = sqlx::query_as::<_, (String, Vec<u8>)>(
            "SELECT payload_digest, signature FROM product_hosted_actions \
             WHERE issuer = ? AND subject = ? AND action_id = ?",
        )
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .bind(action_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((stored_digest, signature)) = stored {
            if stored_digest != digest_hex {
                return Err(PublicInfoError::ActionIdReused);
            }
            return Ok(HostedActionOutcome {
                action_id: action_id.to_owned(),
                signature,
                repeated: true,
            });
        }
        if activation::is_frozen(&mut tx, &owner.issuer, &owner.subject, now).await? {
            return Err(PublicInfoError::ActivationFrozen);
        }
        let owner_key = format!("{}\n{}", owner.issuer, owner.subject);
        let signature = signer
            .sign(&owner_key, action_id, &digest)
            .map_err(|SignerDown| PublicInfoError::SignerUnavailable)?;
        sqlx::query(
            "INSERT INTO product_hosted_actions \
             (issuer, subject, action_id, payload_digest, signature, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .bind(action_id)
        .bind(&digest_hex)
        .bind(&signature)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(HostedActionOutcome {
            action_id: action_id.to_owned(),
            signature,
            repeated: false,
        })
    }
}

#[cfg(test)]
mod tests;
