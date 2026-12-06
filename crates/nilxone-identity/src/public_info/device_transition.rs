// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! The signing-authority transition of a completing activation (0x1
//! `documents/15-devices-and-recovery.md`, "Device Transition"). When the
//! `active` key moves to another device, the switch commits a
//! `DEVICE-TRANSITION` record in the same transaction as the session switch,
//! bound to the completed sync by its digest.
//!
//! Both devices sign, and the keys are theirs, not ours: the signatures come
//! through [`TransitionSigner`]. No native device exists yet, so the
//! repository starts with [`NoSigningAuthority`], which signs nothing and
//! leaves the record's signatures empty; a test double stands in for the real
//! port. A signer that is down fails the switch and rolls it back.

use sqlx::SqliteConnection;

/// One transition, as the devices sign it. Devices are named by the
/// `product_sessions.device` value until device public keys exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTransition {
    /// The request that completed: 32 lowercase hex.
    pub transition_id: String,
    /// Position in the owner's transitions, from 1.
    pub seq: u64,
    pub prev_device: String,
    pub next_device: String,
    /// The completed sync's digest, 64 lowercase hex.
    pub activation_digest: String,
    pub t: u64,
}

/// The two signatures of one transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionSignatures {
    pub sig_prev: Vec<u8>,
    pub sig_next: Vec<u8>,
}

/// The signing authority could not sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthorityDown;

/// Where the devices' signatures come from.
pub trait TransitionSigner: Send + Sync {
    /// Signatures for `transition`; `Ok(None)` when no signing authority is
    /// connected yet.
    ///
    /// # Errors
    /// [`AuthorityDown`] when one is connected and cannot sign now.
    fn sign(
        &self,
        transition: &DeviceTransition,
    ) -> Result<Option<TransitionSignatures>, AuthorityDown>;
}

/// The signer of a deployment with no native device yet.
#[derive(Debug, Clone, Copy)]
pub struct NoSigningAuthority;

impl TransitionSigner for NoSigningAuthority {
    fn sign(&self, _: &DeviceTransition) -> Result<Option<TransitionSignatures>, AuthorityDown> {
        Ok(None)
    }
}

/// Records the transition from `prev_device` to `next_device`, signed, as
/// part of the caller's transaction. Does nothing when the key stays on the
/// same device.
pub(super) async fn record(
    connection: &mut SqliteConnection,
    signer: &dyn TransitionSigner,
    (issuer, subject): (&str, &str),
    transition_id: &str,
    (prev_device, next_device): (&str, &str),
    activation_digest: &str,
    now: i64,
) -> Result<(), sqlx::Error> {
    if prev_device == next_device {
        return Ok(());
    }
    let seq = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM product_device_transitions \
         WHERE issuer = ? AND subject = ?",
    )
    .bind(issuer)
    .bind(subject)
    .fetch_one(&mut *connection)
    .await?;
    let transition = DeviceTransition {
        transition_id: transition_id.to_owned(),
        seq: u64::try_from(seq).map_err(|_| sqlx::Error::Protocol("transition seq".into()))?,
        prev_device: prev_device.to_owned(),
        next_device: next_device.to_owned(),
        activation_digest: activation_digest.to_owned(),
        t: u64::try_from(now).map_err(|_| sqlx::Error::Protocol("transition time".into()))?,
    };
    let signatures = signer
        .sign(&transition)
        .map_err(|AuthorityDown| sqlx::Error::Protocol("the signing authority is down".into()))?;
    let (sig_prev, sig_next) = match signatures {
        Some(signatures) => (Some(signatures.sig_prev), Some(signatures.sig_next)),
        None => (None, None),
    };
    sqlx::query(
        "INSERT INTO product_device_transitions \
         (issuer, subject, seq, transition_id, prev_device, next_device, activation_digest, \
          t, sig_prev, sig_next) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(issuer)
    .bind(subject)
    .bind(seq)
    .bind(transition_id)
    .bind(prev_device)
    .bind(next_device)
    .bind(activation_digest)
    .bind(now)
    .bind(sig_prev)
    .bind(sig_next)
    .execute(&mut *connection)
    .await?;
    Ok(())
}
