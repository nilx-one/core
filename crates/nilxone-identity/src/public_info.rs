// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! 0x1's product data attached to an AIS identity. This store has its own
//! database: no passwords, providers, issuer keys or private AIS identifiers.
//! A public profile is a projection, never evidence of a BondChain interaction.

use std::{str::FromStr, time::Duration};

use nilxone_api::bot_login::{
    ChatMembership, ChatMembershipsProfile, ChatSeedsEntry, ChatSeedsEntryKind, ChatSubscription,
    ChatSubscriptionProfile, ChatSubscriptionTier, ChatWalletProfile,
};
use nilxone_contracts::SubscriptionClock;
use serde::Serialize;
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};

use crate::{
    PubDress,
    aiaiaiai_sign_in::{
        Callback, SecurityEvent, SignInError, SignInFailure, SignInFlow, Started, VerifiedSignIn,
    },
};

mod activation;
mod avaia_walk;
mod bot_admin;
mod bot_notifications;
mod bot_speech;
mod device_transition;
mod hosted_action;
mod legacy_migration;
mod telegram_login;
pub use telegram_login::{
    ChatAvatarOutcome, TELEGRAM_CHAT_CLIENT_LABEL, TelegramChatSignedIn,
    TelegramLoginAwaitingConfirmation, TelegramLoginCallback, TelegramLoginError,
    TelegramLoginProgress, TelegramLoginVerificationError,
};

pub use activation::ActivationError;
pub use avaia_walk::{AvaiaCheckpoint, AvaiaCheckpointError, MAX_WALK_CHECKPOINT_DELTA_MS};
pub use bot_notifications::{NOTIFICATION_TTL_SECONDS, NewBotNotification};
pub use device_transition::{
    AuthorityDown, DeviceTransition, NoSigningAuthority, TransitionSignatures, TransitionSigner,
};
pub use legacy_migration::{
    BoundLegacyBond, LegacyBondMigrationRepository, LegacyMigrationAttached, LegacyMigrationError,
    LegacyMigrationProofRecorded, LegacyMigrationStarted, ProvisionError, ProvisionedBond,
};

const MAX_CARRY_XP: u64 = 1_000_000_000;

#[derive(Debug, thiserror::Error)]
pub enum PublicInfoError {
    #[error("0x1 public information requires the 0x1 OIDC client")]
    WrongClient,
    #[error("the verified identity has an invalid public address")]
    InvalidPublicAddress,
    #[error("the experience carry exceeds the publication limit")]
    InvalidExperience,
    #[error("the authenticated product profile no longer exists")]
    ProfileGone,
    #[error("the product session cannot be opened with this token, label or lifetime")]
    InvalidSession,
    #[error("only the active client of a profile may change it")]
    SessionInactive,
    #[error("the profile is moving to another client and cannot change until the transfer ends")]
    ActivationFrozen,
    #[error("the action id or payload is not valid")]
    InvalidAction,
    #[error("this action id was already used for another payload")]
    ActionIdReused,
    #[error("the hosted signing service is unavailable")]
    SignerUnavailable,
    #[error("public information storage is unavailable")]
    Storage(#[from] sqlx::Error),
    #[error("Telegram session entropy is unavailable")]
    TelegramEntropyUnavailable,
}

/// The explicit public allowlist. Never serialize a database row or OIDC
/// result as a profile: neither `issuer` nor pairwise `sub` is public data.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PublicProfile {
    pub profile_id: String,
    pub pub_dress: Option<String>,
    pub experience: PublicExperience,
}

/// Totals carried from the owner's local .bnd, labelled as owner assertions.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PublicExperience {
    pub authority: &'static str,
    pub bond_xp: u64,
    pub avaia_xp: u64,
}

/// An in-process authorization result, not a browser token or a serializable
/// public DTO. Only a successful AIS callback or a restored session can
/// construct one. It identifies its owner for reads. A write also needs the
/// session it was restored from to be the active one, which the write itself
/// checks in SQL; the result of a callback has no session yet and cannot write.
#[derive(Clone)]
pub struct AuthenticatedProfile {
    issuer: String,
    subject: String,
    profile: PublicProfile,
    session: Option<String>,
}

impl AuthenticatedProfile {
    pub fn public_profile(&self) -> &PublicProfile {
        &self.profile
    }
}

pub struct ChatBondState {
    pub seeds: u64,
    /// The human study the Bond chose; `None` while it chose none.
    pub avatar_model: Option<String>,
    pub avaia: Option<ChatBondAvaia>,
}

pub struct ChatBondAvaia {
    pub pub_dress: String,
    pub configured: bool,
    pub location_e7: Option<(i32, i32)>,
    /// The chassis its owner chose; `None` while none was.
    pub avatar_model: Option<String>,
}

/// Why a security event delivery did nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SecurityEventError {
    /// The token does not verify; a retry cannot help.
    #[error("the security event does not verify")]
    Invalid,
    /// The issuer's keys or the store did not answer; the issuer retries.
    #[error("the security event could not be applied now")]
    Unavailable,
}

impl SecurityEventError {
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::Invalid => 400,
            Self::Unavailable => 503,
        }
    }
}

pub struct PublicInfoSignedIn {
    pub owner: AuthenticatedProfile,
    pub return_path: String,
}

pub struct PublicInfoFinished {
    pub outcome: Result<PublicInfoSignedIn, SignInFailure>,
    pub clear_cookie: String,
}

/// Server-side product storage. Connect it to a separate 0x1 database, not
/// the AIS database. There is no address-based account attachment API.
#[derive(Clone)]
pub struct PublicInfoRepository {
    pool: SqlitePool,
    transitions: std::sync::Arc<dyn TransitionSigner>,
}

impl PublicInfoRepository {
    pub async fn connect(database_url: &str) -> Result<Self, PublicInfoError> {
        let max_connections = if database_url.contains(":memory:") {
            1
        } else {
            5
        };
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            // A handoff's data is deleted when its request ends; overwrite
            // the freed pages instead of leaving the bytes in the file.
            .pragma("secure_delete", "on")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options)
            .await?;
        sqlx::raw_sql(include_str!("../public_info_schema.sql"))
            .execute(&pool)
            .await?;
        add_session_activity(&pool).await?;
        add_session_device(&pool).await?;
        sqlx::raw_sql(include_str!("../public_info_activation.sql"))
            .execute(&pool)
            .await?;
        add_request_data_kind(&pool).await?;
        add_sign_in_places(&pool).await?;
        add_active_device(&pool).await?;
        retire_stateless_requests(&pool).await?;
        widen_bot_notifications(&pool).await?;
        sqlx::raw_sql(include_str!("../public_info_notifications.sql"))
            .execute(&pool)
            .await?;
        Ok(Self {
            pool,
            transitions: std::sync::Arc::new(NoSigningAuthority),
        })
    }

    /// Connect the signing authority that signs the transition of a
    /// completing activation. Without one, transitions are recorded unsigned.
    #[must_use]
    pub fn with_transition_signer(mut self, signer: std::sync::Arc<dyn TransitionSigner>) -> Self {
        self.transitions = signer;
        self
    }

    /// Read the current Bond's configured Avaia and server wallet under the
    /// same live product-session binding. Never resolve by a display address.
    pub async fn read_chat_bond_state(
        &self,
        owner: &AuthenticatedProfile,
        now: u64,
    ) -> Result<Option<ChatBondState>, PublicInfoError> {
        let (Some(session), Ok(now)) = (&owner.session, i64::try_from(now)) else {
            return Ok(None);
        };
        let row = sqlx::query(
            "SELECT COALESCE(w.balance, 0) AS seeds,
                    i.avatar_model AS bond_avatar_model,
                    a.avaia_pub_dress, a.configuration_state,
                    l.latitude_e7, l.longitude_e7,
                    v.avatar_model AS avaia_avatar_model
             FROM product_sessions s
             JOIN legacy_bond_bindings b ON b.profile_id = s.profile_id
             JOIN legacy_bond_keys k ON k.bond_id = b.bond_id
             JOIN identities i ON i.pub_dress = k.legacy_pub_dress AND i.identity_kind = 'human'
             LEFT JOIN bond_seeds w ON w.owner_pub_dress = i.pub_dress
             LEFT JOIN avaia_configuration a ON a.owner_pub_dress = i.pub_dress
             LEFT JOIN avaia_locations l ON l.owner_pub_dress = a.owner_pub_dress
             LEFT JOIN identities v
               ON v.owner_pub_dress = i.pub_dress AND v.identity_kind = 'avaia'
             WHERE s.token_hash = ? AND s.expires_at > ?
               AND s.profile_id = ? AND s.issuer = ? AND s.subject = ?",
        )
        .bind(session)
        .bind(now)
        .bind(&owner.profile.profile_id)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let seeds = u64::try_from(row.try_get::<i64, _>("seeds")?)
                .map_err(|_| sqlx::Error::Protocol("negative seeds balance".into()))?;
            let avaia = row
                .try_get::<Option<String>, _>("avaia_pub_dress")?
                .map(|pub_dress| {
                    let configured =
                        row.try_get::<String, _>("configuration_state")? == "configured";
                    let latitude = row.try_get::<Option<i32>, _>("latitude_e7")?;
                    let longitude = row.try_get::<Option<i32>, _>("longitude_e7")?;
                    Ok::<_, sqlx::Error>(ChatBondAvaia {
                        pub_dress,
                        configured,
                        location_e7: latitude.zip(longitude),
                        avatar_model: row.try_get("avaia_avatar_model")?,
                    })
                })
                .transpose()?;
            Ok(ChatBondState {
                seeds,
                avatar_model: row.try_get("bond_avatar_model")?,
                avaia,
            })
        })
        .transpose()
    }

    /// Return the current wallet and up to ten recorded movements in one
    /// database snapshot, bound to the session that authorized the read.
    /// Repairs have no immutable debit receipt and are absent from this view.
    pub async fn read_chat_wallet(
        &self,
        owner: &AuthenticatedProfile,
        now: u64,
    ) -> Result<ChatWalletProfile, PublicInfoError> {
        let mut wallet = ChatWalletProfile {
            seeds: None,
            recent: Vec::new(),
        };
        let (Some(session), Ok(now)) = (&owner.session, i64::try_from(now)) else {
            return Ok(wallet);
        };
        let rows = sqlx::query(
            "WITH owner AS (
                SELECT i.pub_dress, COALESCE(w.balance, 0) AS balance
                FROM product_sessions s
                JOIN legacy_bond_bindings b ON b.profile_id = s.profile_id
                JOIN legacy_bond_keys k ON k.bond_id = b.bond_id
                JOIN identities i ON i.pub_dress = k.legacy_pub_dress AND i.identity_kind = 'human'
                LEFT JOIN bond_seeds w ON w.owner_pub_dress = i.pub_dress
                WHERE s.token_hash = ? AND s.expires_at > ?
                  AND s.profile_id = ? AND s.issuer = ? AND s.subject = ?
             ), movements(kind, delta, at_ms, tie) AS (
                SELECT 'starter', c.amount_minor, c.committed_at_ms, c.source_id
                FROM owner o JOIN bond_seed_credits c ON c.owner_pub_dress = o.pub_dress
                WHERE c.source_kind = 'starter'
                UNION ALL
                SELECT 'find', f.pickup_credit, f.attested_at_ms, f.attestation_id
                FROM owner o JOIN find_attestations f ON f.owner_pub_dress = o.pub_dress
                WHERE f.pickup_credit > 0
                UNION ALL
                SELECT 'sale', f.sale_credit, f.sold_at_ms, f.attestation_id
                FROM owner o JOIN find_attestations f ON f.owner_pub_dress = o.pub_dress
                WHERE f.sale_credit > 0
                UNION ALL
                SELECT 'craft', -c.seeds_debited, c.started_at_ms, c.craft_id
                FROM owner o JOIN craft_receipts c ON c.owner_pub_dress = o.pub_dress
                WHERE c.seeds_debited > 0
                UNION ALL
                SELECT 'subscription', -d.amount_minor, d.committed_at_ms, d.order_id
                FROM owner o JOIN bond_seed_subscription_debits d ON d.owner_pub_dress = o.pub_dress
             ), recent AS (
                SELECT * FROM movements ORDER BY at_ms DESC, kind ASC, tie ASC LIMIT 10
             )
             SELECT o.balance, r.kind, r.delta, r.at_ms
             FROM owner o LEFT JOIN recent r ON TRUE
             ORDER BY r.at_ms DESC, r.kind ASC, r.tie ASC",
        )
        .bind(session)
        .bind(now)
        .bind(&owner.profile.profile_id)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let amount = |column| {
                u64::try_from(row.try_get::<i64, _>(column)?)
                    .map_err(|_| sqlx::Error::Protocol("negative wallet value".into()))
            };
            wallet.seeds = Some(amount("balance")?);
            if let Some(kind) = row.try_get::<Option<String>, _>("kind")? {
                let kind = match kind.as_str() {
                    "starter" => ChatSeedsEntryKind::Starter,
                    "find" => ChatSeedsEntryKind::Find,
                    "sale" => ChatSeedsEntryKind::Sale,
                    "craft" => ChatSeedsEntryKind::Craft,
                    "subscription" => ChatSeedsEntryKind::Subscription,
                    _ => {
                        return Err(
                            sqlx::Error::Protocol("unknown wallet entry kind".into()).into()
                        );
                    }
                };
                wallet.recent.push(ChatSeedsEntry {
                    kind,
                    delta: row.try_get("delta")?,
                    at_ms: amount("at_ms")?,
                });
            }
        }
        Ok(wallet)
    }

    /// The owner's subscription from the stored Core clock, bound to the
    /// session that authorized the read. A Bond without a clock has none; a
    /// clock that does not parse, belongs to someone else or runs backwards
    /// reads as `Unknown`, never as a tier. `now` is in seconds.
    pub async fn read_chat_subscription(
        &self,
        owner: &AuthenticatedProfile,
        now: u64,
    ) -> Result<ChatSubscriptionProfile, PublicInfoError> {
        let mut profile = ChatSubscriptionProfile { subscription: None };
        let (Some(session), Ok(now_s), Some(now_ms)) =
            (&owner.session, i64::try_from(now), now.checked_mul(1000))
        else {
            return Ok(profile);
        };
        let row = sqlx::query(
            "SELECT i.pub_dress, c.clock_json
             FROM product_sessions s
             JOIN legacy_bond_bindings b ON b.profile_id = s.profile_id
             JOIN legacy_bond_keys k ON k.bond_id = b.bond_id
             JOIN identities i ON i.pub_dress = k.legacy_pub_dress AND i.identity_kind = 'human'
             LEFT JOIN bond_subscription_clocks c ON c.owner_pub_dress = i.pub_dress
             WHERE s.token_hash = ? AND s.expires_at > ?
               AND s.profile_id = ? AND s.issuer = ? AND s.subject = ?",
        )
        .bind(session)
        .bind(now_s)
        .bind(&owner.profile.profile_id)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(profile);
        };
        let pub_dress: String = row.try_get("pub_dress")?;
        // No clock row: nothing was ever bought. A row that does not parse,
        // or names another owner, is unknown rather than a tier.
        profile.subscription = Some(match row.try_get::<Option<String>, _>("clock_json")? {
            None => ChatSubscription::None,
            Some(json) => serde_json::from_str::<SubscriptionClock>(&json)
                .ok()
                .filter(|clock| clock.bond_pub_dress == pub_dress)
                .map_or(ChatSubscription::Unknown, |clock| {
                    chat_subscription(&clock, now_ms)
                }),
        });
        Ok(profile)
    }

    /// The owner's own Business Bond memberships, bound to the session that
    /// authorized the read, with the same filter as the Web listing: only
    /// businesses that still hold the business role. `now` is in seconds.
    pub async fn read_chat_memberships(
        &self,
        owner: &AuthenticatedProfile,
        now: u64,
    ) -> Result<ChatMembershipsProfile, PublicInfoError> {
        let mut profile = ChatMembershipsProfile { memberships: None };
        let (Some(session), Ok(now)) = (&owner.session, i64::try_from(now)) else {
            return Ok(profile);
        };
        let rows = sqlx::query(
            "WITH owner AS (
                SELECT i.pub_dress
                FROM product_sessions s
                JOIN legacy_bond_bindings b ON b.profile_id = s.profile_id
                JOIN legacy_bond_keys k ON k.bond_id = b.bond_id
                JOIN identities i ON i.pub_dress = k.legacy_pub_dress AND i.identity_kind = 'human'
                WHERE s.token_hash = ? AND s.expires_at > ?
                  AND s.profile_id = ? AND s.issuer = ? AND s.subject = ?
             )
             SELECT m.business_pub_dress, m.role
             FROM owner o
             LEFT JOIN business_memberships m ON m.member_pub_dress = o.pub_dress
                AND EXISTS (
                    SELECT 1 FROM identities bi
                    JOIN bond_roles r ON r.pub_dress = bi.pub_dress AND r.role = 'business'
                    WHERE bi.pub_dress = m.business_pub_dress AND bi.identity_kind = 'human'
                )
             ORDER BY m.business_pub_dress COLLATE BINARY",
        )
        .bind(session)
        .bind(now)
        .bind(&owner.profile.profile_id)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let memberships = profile.memberships.get_or_insert_with(Vec::new);
            if let Some(business) = row.try_get::<Option<String>, _>("business_pub_dress")? {
                memberships.push(ChatMembership {
                    business,
                    role: row.try_get("role")?,
                });
            }
        }
        Ok(profile)
    }

    /// Discovery only. Possessing this public id grants no write access.
    pub async fn read_public(
        &self,
        profile_id: &str,
    ) -> Result<Option<PublicProfile>, PublicInfoError> {
        let row = sqlx::query("SELECT profile_id, pub_dress, bond_xp, avaia_xp FROM public_profiles WHERE profile_id = ?")
            .bind(profile_id).fetch_optional(&self.pool).await?;
        row.map(public_profile).transpose()
    }

    /// Publishes only the existing local .bnd carry semantics: monotonic
    /// owner-asserted totals. This grants no awards, seeds, subscriptions or
    /// BondChain facts. The HTTP adapter must authenticate the session and
    /// enforce CSRF before reusing its server-held authorization result.
    ///
    /// Only the active client writes. `owner` must come from
    /// `restore_session`, and that session must be the active one in the
    /// same transaction that writes; otherwise `SessionInactive`.
    ///
    /// Nobody writes while an activation is frozen: from the active client's
    /// approval until its request ends, `ActivationFrozen`
    /// (`docs/client-activation.md`). A request past its deadline no longer
    /// freezes, whether or not a read has settled it yet.
    pub async fn publish_experience_carry(
        &self,
        owner: &AuthenticatedProfile,
        bond_xp: u64,
        avaia_xp: u64,
        now: u64,
    ) -> Result<PublicProfile, PublicInfoError> {
        if bond_xp > MAX_CARRY_XP || avaia_xp > MAX_CARRY_XP {
            return Err(PublicInfoError::InvalidExperience);
        }
        let now = i64::try_from(now).map_err(|_| PublicInfoError::InvalidSession)?;
        let session = owner
            .session
            .as_deref()
            .ok_or(PublicInfoError::SessionInactive)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let profile_exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM public_profiles \
             WHERE issuer = ? AND subject = ? AND profile_id = ?)",
        )
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .bind(&owner.profile.profile_id)
        .fetch_one(&mut *tx)
        .await?;
        if !profile_exists {
            return Err(PublicInfoError::ProfileGone);
        }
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
        if activation::is_frozen(&mut tx, &owner.issuer, &owner.subject, now).await? {
            return Err(PublicInfoError::ActivationFrozen);
        }
        let row = sqlx::query(
            "UPDATE public_profiles SET bond_xp = MAX(bond_xp, ?), avaia_xp = MAX(avaia_xp, ?) \
             WHERE issuer = ? AND subject = ? AND profile_id = ? \
             RETURNING profile_id, pub_dress, bond_xp, avaia_xp",
        )
        .bind(i64::try_from(bond_xp).map_err(|_| PublicInfoError::InvalidExperience)?)
        .bind(i64::try_from(avaia_xp).map_err(|_| PublicInfoError::InvalidExperience)?)
        .bind(&owner.issuer)
        .bind(&owner.subject)
        .bind(&owner.profile.profile_id)
        .fetch_one(&mut *tx)
        .await?;
        let profile = public_profile(row)?;
        tx.commit().await?;
        Ok(profile)
    }

    /// Opens a product session for the owner a verified callback just
    /// returned. `token_hash` is the host's digest of the session token; the
    /// token itself never reaches this store. Expired rows of the same owner
    /// are dropped here, so the table needs no separate sweeper.
    ///
    /// Returns whether the session is the active client. It is active only
    /// when the owner has no other live active session; otherwise it starts
    /// inactive and only the active client can hand over to it
    /// (`docs/client-activation.md`). Signing in never takes activity away.
    ///
    /// `client_label` names the device and host to the owner's other
    /// clients, such as `iPhone · Safari`, and `client_place` where it signed
    /// in from, coarse, such as `Kyiv, UA` (empty when the host does not
    /// know). `supersede_token_hash` is the session this same browser
    /// presented: it is closed in the same transaction and before the check,
    /// so signing in again on the active client keeps it active.
    ///
    /// A session that opens inactive asks the active client at once, in the
    /// same transaction: the active client is told of the attempt and has
    /// `RESPOND_SECONDS` to answer (`docs/client-activation.md`). The hourly
    /// request limit never refuses the sign-in itself.
    ///
    /// This is a session of the hosted device (`HOSTED_DEVICE`): it can
    /// become the active client only while the hosted device holds the
    /// Bond's `active` key.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_session(
        &self,
        owner: &AuthenticatedProfile,
        token_hash: &str,
        client_label: &str,
        client_place: &str,
        supersede_token_hash: Option<&str>,
        now: u64,
        expires_at: u64,
    ) -> Result<bool, PublicInfoError> {
        self.open_session_on_device(
            owner,
            token_hash,
            nilxone_api::activation::HOSTED_DEVICE,
            client_label,
            client_place,
            supersede_token_hash,
            now,
            expires_at,
        )
        .await
    }

    /// Tests only: opens a session of a hosted client, or of a native
    /// device of its own. With no active session, a native device takes the
    /// key first, as a Bond whose key sits there would.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_session_for_test(
        &self,
        owner: &AuthenticatedProfile,
        token_hash: &str,
        native: bool,
        client_label: &str,
        client_place: &str,
        supersede_token_hash: Option<&str>,
        now: u64,
        expires_at: u64,
    ) -> Result<bool, PublicInfoError> {
        let device = if native {
            let id: String = token_hash
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_lowercase())
                .take(16)
                .collect();
            format!("native:{id}")
        } else {
            nilxone_api::activation::HOSTED_DEVICE.to_owned()
        };
        if native {
            sqlx::query(
                "UPDATE public_profiles SET active_device = ? WHERE issuer = ? AND subject = ? \
                 AND NOT EXISTS (SELECT 1 FROM product_sessions s \
                    WHERE s.issuer = public_profiles.issuer \
                      AND s.subject = public_profiles.subject AND s.active = 1)",
            )
            .bind(&device)
            .bind(&owner.issuer)
            .bind(&owner.subject)
            .execute(&self.pool)
            .await?;
        }
        self.open_session_on_device(
            owner,
            token_hash,
            &device,
            client_label,
            client_place,
            supersede_token_hash,
            now,
            expires_at,
        )
        .await
    }

    /// [`Self::open_session`] for a client on `device`, `hosted` or
    /// `native:<id>` (`nilxone_api::activation::is_device_id`).
    ///
    /// Having no active session never means having no `active` key: when
    /// every session of the Bond ended, the key stays on the device that
    /// holds it. A sign-in is therefore the active client only when no other
    /// session is active **and** `device` is the one that holds the key.
    /// Anywhere else it opens inactive, whatever the password or provider
    /// proof, and takes activity only through an activation the active device
    /// confirms, or through `REC-REQ` (`docs/client-activation.md`).
    #[allow(clippy::too_many_arguments)]
    pub async fn open_session_on_device(
        &self,
        owner: &AuthenticatedProfile,
        token_hash: &str,
        device: &str,
        client_label: &str,
        client_place: &str,
        supersede_token_hash: Option<&str>,
        now: u64,
        expires_at: u64,
    ) -> Result<bool, PublicInfoError> {
        let now = i64::try_from(now).map_err(|_| PublicInfoError::InvalidSession)?;
        let expires_at = i64::try_from(expires_at).map_err(|_| PublicInfoError::InvalidSession)?;
        if expires_at <= now
            || !nilxone_api::activation::is_device_id(device)
            || !nilxone_api::activation::is_client_label(client_label)
            || !nilxone_api::activation::is_client_place(client_place)
        {
            return Err(PublicInfoError::InvalidSession);
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active = open_session_in(
            &mut transaction,
            owner,
            &NewSession {
                token_hash,
                device,
                client_label,
                client_place,
                asks: true,
            },
            supersede_token_hash,
            now,
            expires_at,
        )
        .await?;
        transaction.commit().await?;
        Ok(active)
    }

    /// The privileged restore path for a later request or another process:
    /// the owner of a live session, re-proved in SQL. The session row must
    /// still match its profile's (issuer, subject, profile_id); nothing the
    /// browser sent other than the token digest takes part.
    ///
    /// An inactive session restores too: it identifies its owner and may
    /// read. Whether it may write is decided by the write.
    pub async fn restore_session(
        &self,
        token_hash: &str,
        now: u64,
    ) -> Result<Option<AuthenticatedProfile>, PublicInfoError> {
        let Ok(now) = i64::try_from(now) else {
            return Ok(None);
        };
        let row = sqlx::query(
            "SELECT p.issuer, p.subject, p.profile_id, p.pub_dress, p.bond_xp, p.avaia_xp \
             FROM product_sessions s JOIN public_profiles p \
               ON p.issuer = s.issuer AND p.subject = s.subject AND p.profile_id = s.profile_id \
             WHERE s.token_hash = ? AND s.expires_at > ?",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(AuthenticatedProfile {
                issuer: row.try_get("issuer")?,
                subject: row.try_get("subject")?,
                profile: public_profile(row)?,
                session: Some(token_hash.to_owned()),
            })
        })
        .transpose()
    }

    /// Sign-out. Idempotent: closing an unknown or expired session is not an
    /// error, and says nothing about whether it existed.
    ///
    /// Signing out ends the session's part in an open activation request,
    /// and when it was the active client the owner has none until a client
    /// signs in.
    pub async fn close_session(&self, token_hash: &str, now: u64) -> Result<(), PublicInfoError> {
        let now = i64::try_from(now).map_err(|_| PublicInfoError::InvalidSession)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        activation::end_session(&mut transaction, token_hash, None, now).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Applies a verified security event once per `jti`, in one transaction.
    /// A password change ends every session of the person, the Telegram
    /// chat's included, and forgets their missed sign-in attempts; the next
    /// sign-in is the active client. Answers whether it acted (false for an
    /// event applied before).
    pub async fn apply_security_event(
        &self,
        event: &SecurityEvent,
        now: u64,
    ) -> Result<bool, PublicInfoError> {
        let now = i64::try_from(now).map_err(|_| PublicInfoError::InvalidSession)?;
        let max_age =
            i64::try_from(nilxone_api::security_events::MAX_AGE_SECONDS).unwrap_or(i64::MAX);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM ais_security_events WHERE received_at < ?")
            .bind(now.saturating_sub(max_age.saturating_mul(2)))
            .execute(&mut *transaction)
            .await?;
        let fresh = sqlx::query(
            "INSERT INTO ais_security_events (jti, received_at) VALUES (?, ?) \
             ON CONFLICT (jti) DO NOTHING",
        )
        .bind(&event.jti)
        .bind(now)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;
        if fresh {
            match event.kind {
                nilxone_api::security_events::SecurityEventKind::PasswordChanged => {
                    let sessions: Vec<String> = sqlx::query_scalar(
                        "SELECT token_hash FROM product_sessions WHERE issuer = ? AND subject = ?",
                    )
                    .bind(&event.issuer)
                    .bind(&event.subject)
                    .fetch_all(&mut *transaction)
                    .await?;
                    for token_hash in &sessions {
                        activation::end_session(&mut transaction, token_hash, None, now).await?;
                    }
                    sqlx::query(
                        "DELETE FROM product_missed_sign_ins WHERE issuer = ? AND subject = ?",
                    )
                    .bind(&event.issuer)
                    .bind(&event.subject)
                    .execute(&mut *transaction)
                    .await?;
                }
            }
        }
        transaction.commit().await?;
        Ok(fresh)
    }

    // This function is deliberately private. The service calls it only with
    // the result of SignInFlow's callback verification for client 0x1.
    async fn attach(
        &self,
        identity: &VerifiedSignIn,
    ) -> Result<AuthenticatedProfile, PublicInfoError> {
        // An absent display claim preserves the stored snapshot. A supplied
        // but malformed claim is an invalid issuer response: fail closed,
        // even for a known subject or a stale callback, before changing a row.
        if let Some(address) = &identity.pub_dress {
            PubDress::from_str(address).map_err(|_| PublicInfoError::InvalidPublicAddress)?;
        }
        let auth_time = i64::try_from(identity.auth_time)
            .map_err(|_| sqlx::Error::Protocol("auth_time overflow".into()))?;
        // Atomic upsert keys only by (issuer, subject). An address claim can
        // never discover or acquire a different subject's profile. Delayed
        // callbacks cannot roll a newer display snapshot back.
        let row = sqlx::query(
            "INSERT INTO public_profiles (issuer, subject, pub_dress, last_auth_time) VALUES (?, ?, ?, ?) \
             ON CONFLICT (issuer, subject) DO UPDATE SET \
               pub_dress = CASE WHEN excluded.last_auth_time > last_auth_time \
                  THEN COALESCE(excluded.pub_dress, pub_dress) ELSE pub_dress END, \
               last_auth_time = MAX(last_auth_time, excluded.last_auth_time) \
             RETURNING profile_id, pub_dress, bond_xp, avaia_xp"
        ).bind(&identity.issuer).bind(&identity.subject).bind(&identity.pub_dress).bind(auth_time)
            .fetch_one(&self.pool).await?;
        Ok(AuthenticatedProfile {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
            profile: public_profile(row)?,
            session: None,
        })
    }
}

/// The session [`open_session_in`] opens.
struct NewSession<'a> {
    token_hash: &'a str,
    /// The device the client runs on: `hosted` or `native:<id>`.
    device: &'a str,
    client_label: &'a str,
    client_place: &'a str,
    /// Whether opening inactive asks the active client at once. The
    /// Telegram chat does not (`telegram_login`).
    asks: bool,
}

/// The body of [`PublicInfoRepository::open_session`], inside the caller's
/// `BEGIN IMMEDIATE` transaction, so another write can commit with it.
async fn open_session_in(
    transaction: &mut sqlx::SqliteConnection,
    owner: &AuthenticatedProfile,
    new: &NewSession<'_>,
    supersede_token_hash: Option<&str>,
    now: i64,
    expires_at: i64,
) -> Result<bool, PublicInfoError> {
    let token_hash = new.token_hash;
    sqlx::query(
        "DELETE FROM product_sessions WHERE issuer = ? AND subject = ? AND expires_at <= ?",
    )
    .bind(&owner.issuer)
    .bind(&owner.subject)
    .bind(now)
    .execute(&mut *transaction)
    .await?;
    if let Some(previous) = supersede_token_hash.filter(|previous| *previous != token_hash) {
        activation::end_session(
            transaction,
            previous,
            Some((&owner.issuer, &owner.subject)),
            now,
        )
        .await?;
    }
    // Expired rows are gone, so any active row left is a live one.
    let another_is_active = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM product_sessions \
         WHERE issuer = ? AND subject = ? AND active = 1)",
    )
    .bind(&owner.issuer)
    .bind(&owner.subject)
    .fetch_one(&mut *transaction)
    .await?;
    // No active session does not mean no `active` key: only the device that
    // holds it may open the active session.
    let holds_key = sqlx::query_scalar::<_, bool>(
        "SELECT active_device = ? FROM public_profiles \
         WHERE issuer = ? AND subject = ? AND profile_id = ?",
    )
    .bind(new.device)
    .bind(&owner.issuer)
    .bind(&owner.subject)
    .bind(&owner.profile.profile_id)
    .fetch_optional(&mut *transaction)
    .await?
    .unwrap_or(false);
    // The hosted clients are one client: while the hosted device holds the
    // key, a hosted sign-in joins the active ones without a request, unless
    // a transfer is in flight. A native device has one active session.
    let hosted = new.device == nilxone_api::activation::HOSTED_DEVICE;
    let active = holds_key
        && if hosted {
            let native_is_active = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM product_sessions \
                 WHERE issuer = ? AND subject = ? AND active = 1 AND device <> 'hosted')",
            )
            .bind(&owner.issuer)
            .bind(&owner.subject)
            .fetch_one(&mut *transaction)
            .await?;
            !native_is_active
                && !activation::is_frozen(transaction, &owner.issuer, &owner.subject, now).await?
        } else {
            !another_is_active
        };
    // The profile is re-read inside the insert: a session is never
    // opened for a binding that no longer exists.
    let opened = sqlx::query(
        "INSERT INTO product_sessions \
         (token_hash, issuer, subject, profile_id, created_at, expires_at, active, client_label, \
          client_place, device) \
         SELECT ?, issuer, subject, profile_id, ?, ?, ?, ?, ?, ? FROM public_profiles \
         WHERE issuer = ? AND subject = ? AND profile_id = ?",
    )
    .bind(token_hash)
    .bind(now)
    .bind(expires_at)
    .bind(active)
    .bind(new.client_label)
    .bind(new.client_place)
    .bind(new.device)
    .bind(&owner.issuer)
    .bind(&owner.subject)
    .bind(&owner.profile.profile_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| match error {
        sqlx::Error::Database(database)
            if database.is_unique_violation() || database.is_check_violation() =>
        {
            PublicInfoError::InvalidSession
        }
        other => PublicInfoError::Storage(other),
    })?;
    if opened.rows_affected() != 1 {
        return Err(PublicInfoError::ProfileGone);
    }
    if active {
        // Joining the hosted clients that are active changes no device.
        if !another_is_active {
            activation::advance_epoch(transaction, &owner.issuer, &owner.subject).await?;
        }
    } else if new.asks {
        activation::ask_on_sign_in(transaction, token_hash, now).await?;
    }
    Ok(active)
}

/// A request the Telegram chat opened before it stopped asking (owner
/// decision of 2026-11-26) must not hand activity to the chat after the
/// upgrade: opening a store that still has the `requester_keeps_state`
/// column cancels every such open request and then drops the column, in one
/// transaction. A store without the column has nothing to do.
async fn retire_stateless_requests(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let present = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('product_activation_requests') \
         WHERE name = 'requester_keeps_state')",
    )
    .fetch_one(&mut *transaction)
    .await?;
    if present {
        let cancelled = activation::cancel_stateless_requests(&mut transaction, now).await?;
        sqlx::query("ALTER TABLE product_activation_requests DROP COLUMN requester_keeps_state")
            .execute(&mut *transaction)
            .await?;
        if cancelled > 0 {
            tracing::warn!(
                cancelled,
                "cancelled open requests from clients without device state"
            );
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// Brings a store created before requests from or to clients without
/// device state up to the current shape: every earlier client kept its state.
async fn add_request_data_kind(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    for column in ["approver_keeps_state"] {
        let present = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('product_activation_requests') \
             WHERE name = ?)",
        )
        .bind(column)
        .fetch_one(&mut *migration)
        .await?;
        if !present {
            sqlx::query(&format!(
                "ALTER TABLE product_activation_requests ADD COLUMN {column} INTEGER \
                 NOT NULL DEFAULT 1 CHECK ({column} IN (0, 1))"
            ))
            .execute(&mut *migration)
            .await?;
            if column == "approver_keeps_state" {
                sqlx::query(
                    "UPDATE product_activation_requests SET approver_keeps_state = 0
                     WHERE status = 'pending' AND approver_token_hash IN
                         (SELECT token_hash FROM telegram_chat_sessions)",
                )
                .execute(&mut *migration)
                .await?;
            }
        }
    }
    migration.commit().await?;
    Ok(())
}

/// Brings a store created before sign-ins carried a place up to the current
/// shape: every earlier session and request names no place.
async fn add_sign_in_places(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (table, column) in [
        ("product_sessions", "client_place"),
        ("product_activation_requests", "requester_place"),
    ] {
        let present = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
        )
        .bind(table)
        .bind(column)
        .fetch_one(&mut *migration)
        .await?;
        if !present {
            sqlx::query(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"
            ))
            .execute(&mut *migration)
            .await?;
        }
    }
    migration.commit().await
}

/// Brings a store created before a session named its device up to the
/// current shape: every earlier session was a hosted client.
async fn add_session_device(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    let present = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('product_sessions') \
         WHERE name = 'device')",
    )
    .fetch_one(&mut *migration)
    .await?;
    if !present {
        sqlx::query(
            "ALTER TABLE product_sessions ADD COLUMN device TEXT NOT NULL \
             DEFAULT 'hosted' COLLATE BINARY CHECK (device = 'hosted' \
             OR (substr(device, 1, 7) = 'native:' AND length(device) BETWEEN 8 AND 71))",
        )
        .execute(&mut *migration)
        .await?;
    }
    migration.commit().await
}

/// Brings a store created before a Bond named the device that holds its
/// `active` key up to the current shape: every earlier Bond is served by the
/// hosted device.
async fn add_active_device(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    let present = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('public_profiles') \
         WHERE name = 'active_device')",
    )
    .fetch_one(&mut *migration)
    .await?;
    if !present {
        sqlx::query(
            "ALTER TABLE public_profiles ADD COLUMN active_device TEXT NOT NULL \
             DEFAULT 'hosted' COLLATE BINARY CHECK (active_device = 'hosted' \
             OR (substr(active_device, 1, 7) = 'native:' \
                 AND length(active_device) BETWEEN 8 AND 71))",
        )
        .execute(&mut *migration)
        .await?;
    }
    migration.commit().await
}

/// Rebuilds a notification queue created before missed sign-in attempts and
/// places, whose kind check would refuse them. SQLite cannot widen a check
/// in place; the rows move across unchanged, in one transaction.
async fn widen_bot_notifications(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    let narrow = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' \
         AND name = 'bot_notifications' AND sql NOT LIKE '%sign_in_attempt_missed%')",
    )
    .fetch_one(&mut *migration)
    .await?;
    if narrow {
        sqlx::raw_sql(
            "DROP INDEX IF EXISTS bot_notifications_by_owner; \
             DROP INDEX IF EXISTS bot_notifications_by_age; \
             ALTER TABLE bot_notifications RENAME TO bot_notifications_narrow;",
        )
        .execute(&mut *migration)
        .await?;
        sqlx::raw_sql(include_str!("../public_info_notifications.sql"))
            .execute(&mut *migration)
            .await?;
        sqlx::raw_sql(
            "INSERT INTO bot_notifications \
             (id, issuer, subject, kind, rarity, label, request_id, dedupe, created_at) \
             SELECT id, issuer, subject, kind, rarity, label, request_id, dedupe, created_at \
             FROM bot_notifications_narrow; \
             DROP TABLE bot_notifications_narrow;",
        )
        .execute(&mut *migration)
        .await?;
    }
    migration.commit().await
}

/// Brings a store created before sessions were active or inactive up to the
/// current shape. Each owner's most recently opened session becomes the
/// active one and the rest stay signed in as inactive, so nobody loses a
/// session and no owner ends up with two active clients.
async fn add_session_activity(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let has_column = |table: &'static str, column: &'static str| {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
        )
        .bind(table)
        .bind(column)
    };
    if !has_column("public_profiles", "session_epoch")
        .fetch_one(&mut *transaction)
        .await?
    {
        sqlx::query(
            "ALTER TABLE public_profiles ADD COLUMN session_epoch INTEGER NOT NULL DEFAULT 0 \
             CHECK (session_epoch >= 0)",
        )
        .execute(&mut *transaction)
        .await?;
    }
    if !has_column("product_sessions", "active")
        .fetch_one(&mut *transaction)
        .await?
    {
        sqlx::raw_sql(
            "ALTER TABLE product_sessions ADD COLUMN active INTEGER NOT NULL DEFAULT 0 \
               CHECK (active IN (0, 1)); \
             ALTER TABLE product_sessions ADD COLUMN client_label TEXT NOT NULL DEFAULT ''; \
             UPDATE product_sessions SET active = 1 WHERE rowid IN ( \
               SELECT rowid FROM ( \
                 SELECT rowid, ROW_NUMBER() OVER ( \
                   PARTITION BY issuer, subject ORDER BY created_at DESC, rowid DESC) AS position \
                 FROM product_sessions) \
               WHERE position = 1);",
        )
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await
}

fn public_profile(row: sqlx::sqlite::SqliteRow) -> Result<PublicProfile, PublicInfoError> {
    let xp = |column| -> Result<u64, sqlx::Error> {
        u64::try_from(row.try_get::<i64, _>(column)?)
            .map_err(|_| sqlx::Error::Protocol("negative public experience".into()))
    };
    Ok(PublicProfile {
        profile_id: row.try_get("profile_id")?,
        pub_dress: row.try_get("pub_dress")?,
        experience: PublicExperience {
            authority: crate::repository::EXPERIENCE_AUTHORITY,
            bond_xp: xp("bond_xp")?,
            avaia_xp: xp("avaia_xp")?,
        },
    })
}

/// Composes the existing OIDC verifier with 0x1 storage; it never registers
/// another identity or reads credentials from the old identity database.
#[derive(Clone)]
pub struct PublicInfoService {
    flow: SignInFlow,
    repository: PublicInfoRepository,
}

impl PublicInfoService {
    pub fn new(
        flow: SignInFlow,
        repository: PublicInfoRepository,
    ) -> Result<Self, PublicInfoError> {
        if flow.client_id() != "0x1" {
            return Err(PublicInfoError::WrongClient);
        }
        Ok(Self { flow, repository })
    }

    /// The product store, for the host's session and public-read routes.
    pub fn repository(&self) -> &PublicInfoRepository {
        &self.repository
    }

    /// The issuer this service signs in through, for the host's public
    /// configuration answer.
    pub fn issuer(&self) -> &str {
        self.flow.issuer()
    }

    pub fn start(&self, return_path: Option<&str>, now: u64) -> Result<Started, SignInError> {
        self.flow.start(return_path, now)
    }

    /// The body of a delivery to `nilxone_api::security_events::EVENTS_PATH`:
    /// verifies the token against the issuer's keys and applies it once.
    /// The host answers `202` for `Ok`, and the error's
    /// [`SecurityEventError::http_status`] otherwise.
    pub async fn receive_security_event(
        &self,
        token: &str,
        now: u64,
    ) -> Result<(), SecurityEventError> {
        let event = self
            .flow
            .verify_security_event(token.trim(), now)
            .await
            .map_err(|error| match error {
                SignInError::Unavailable => SecurityEventError::Unavailable,
                _ => SecurityEventError::Invalid,
            })?;
        self.repository
            .apply_security_event(&event, now)
            .await
            .map_err(|_| SecurityEventError::Unavailable)?;
        Ok(())
    }

    pub async fn finish(
        &self,
        cookie_header: Option<&str>,
        callback: Callback<'_>,
        now: u64,
    ) -> PublicInfoFinished {
        let verified = self
            .flow
            .verify_callback(cookie_header, callback, now)
            .await;
        let outcome = match verified.outcome {
            Ok(verified) => self
                .repository
                .attach(verified.identity())
                .await
                .map(|owner| PublicInfoSignedIn {
                    owner,
                    return_path: verified.return_path().to_owned(),
                })
                .map_err(|error| match error {
                    PublicInfoError::InvalidPublicAddress => SignInFailure::Invalid,
                    _ => SignInFailure::Unavailable,
                }),
            Err(error) => Err(error),
        };
        PublicInfoFinished {
            outcome,
            clear_cookie: verified.clear_cookie,
        }
    }
}

#[cfg(test)]
mod tests;

/// Projects a stored clock at `now_ms`: Exclusive runs first and pauses
/// Special, exactly as `SubscriptionClock::snapshot` decides.
fn chat_subscription(clock: &SubscriptionClock, now_ms: u64) -> ChatSubscription {
    let Ok(settled) = clock.advance(now_ms) else {
        return ChatSubscription::Unknown;
    };
    let exclusive = settled.exclusive_remaining_ms.get();
    let special = settled.special_remaining_ms.get();
    let (tier, running) = if exclusive > 0 {
        (ChatSubscriptionTier::Exclusive, exclusive)
    } else if special > 0 {
        (ChatSubscriptionTier::Special, special)
    } else {
        return ChatSubscription::None;
    };
    match (
        now_ms.checked_add(running),
        now_ms
            .checked_add(exclusive)
            .and_then(|end| end.checked_add(special)),
    ) {
        (Some(tier_ends_at_ms), Some(ends_at_ms)) => ChatSubscription::Active {
            tier,
            tier_ends_at_ms,
            ends_at_ms,
        },
        _ => ChatSubscription::Unknown,
    }
}
