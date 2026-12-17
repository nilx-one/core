// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Private hosted-device checkpoint for a trusted, foreground route executor.
//! No HTTP/chat endpoint may accept arbitrary geometry or elapsed time.
//! The currently published Avaia coordinate is the only position authority.

use nilxone_api::activation::is_action_id;
use nilxone_contracts::{AvaiaWalk, AvaiaWalkProgress, GeoCoordinate};
use sqlx::{Row, SqliteConnection};

use super::{AuthenticatedProfile, PublicInfoError, PublicInfoRepository, activation};

/// Bound each foreground checkpoint; never reconstruct time from a login.
pub const MAX_WALK_CHECKPOINT_DELTA_MS: u64 = 30_000;

#[derive(Debug, thiserror::Error)]
pub enum AvaiaCheckpointError {
    #[error(transparent)]
    Session(#[from] PublicInfoError),
    #[error("the configured Avaia has no published position")]
    Unavailable,
    #[error("the route or checkpoint is invalid")]
    Invalid,
    #[error("the route, observer or published position has changed")]
    Stale,
    #[error("the persisted route {run_id} has been superseded; replan from the published position")]
    Superseded { run_id: String },
    #[error("Avaia checkpoint storage is unavailable")]
    Storage(#[from] sqlx::Error),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AvaiaCheckpoint {
    pub run_id: String,
    pub active_ms: u64,
    pub progress: AvaiaWalkProgress,
    pub stopped: bool,
    /// The hosted executor of this run is gone (its lease lapsed, as after a
    /// process restart) before arrival or stop. Nothing advances it again:
    /// the owner stops it or starts a new run with it as `previous`.
    pub interrupted: bool,
}

struct Authority {
    bond_id: String,
    address: String,
    session: String,
    epoch: i64,
    position: GeoCoordinate,
    updated_at: i64,
    travel_revision: i64,
}

struct Stored {
    run_id: String,
    walk: AvaiaWalk,
    observer: String,
    epoch: i64,
    updated_at: i64,
    travel_revision: i64,
}

impl Stored {
    fn projection(&self) -> AvaiaCheckpoint {
        AvaiaCheckpoint {
            run_id: self.run_id.clone(),
            active_ms: self.walk.active_ms(),
            progress: self.walk.progress(),
            stopped: self.observer.is_empty(),
            interrupted: false,
        }
    }

    fn matches(&self, authority: &Authority) -> bool {
        self.epoch == authority.epoch
            && self.updated_at == authority.updated_at
            && self.travel_revision == authority.travel_revision
            && self.walk.progress().coordinate == authority.position
    }
}

async fn authority(
    connection: &mut SqliteConnection,
    owner: &AuthenticatedProfile,
    now: i64,
) -> Result<Authority, AvaiaCheckpointError> {
    let session = owner
        .session
        .as_deref()
        .ok_or(PublicInfoError::SessionInactive)?;
    if activation::is_frozen(connection, &owner.issuer, &owner.subject, now).await? {
        return Err(PublicInfoError::ActivationFrozen.into());
    }
    let epoch = sqlx::query_scalar::<_, i64>(
        "SELECT p.session_epoch FROM product_sessions s
         JOIN public_profiles p ON p.issuer = s.issuer AND p.subject = s.subject
           AND p.profile_id = s.profile_id
         WHERE s.token_hash = ? AND s.issuer = ? AND s.subject = ?
           AND s.profile_id = ? AND s.active = 1 AND s.expires_at > ?
           AND s.device = 'hosted' AND p.active_device = 'hosted'",
    )
    .bind(session)
    .bind(&owner.issuer)
    .bind(&owner.subject)
    .bind(&owner.profile.profile_id)
    .bind(now)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(PublicInfoError::SessionInactive)?;
    let row = sqlx::query(
        "SELECT k.bond_id, k.legacy_pub_dress, l.longitude_e7, l.latitude_e7,
                l.updated_at, l.travel_revision
         FROM legacy_bond_bindings b
         JOIN legacy_bond_keys k ON k.bond_id = b.bond_id
         JOIN identities i ON i.pub_dress = k.legacy_pub_dress AND i.identity_kind = 'human'
         JOIN avaia_configuration a ON a.owner_pub_dress = i.pub_dress
           AND a.configuration_state = 'configured'
         JOIN avaia_locations l ON l.owner_pub_dress = i.pub_dress
         WHERE b.profile_id = ?",
    )
    .bind(&owner.profile.profile_id)
    .fetch_optional(connection)
    .await?
    .ok_or(AvaiaCheckpointError::Unavailable)?;
    let position = GeoCoordinate::new(row.try_get("longitude_e7")?, row.try_get("latitude_e7")?)
        .map_err(|_| AvaiaCheckpointError::Invalid)?;
    Ok(Authority {
        bond_id: row.try_get("bond_id")?,
        address: row.try_get("legacy_pub_dress")?,
        session: session.to_owned(),
        epoch,
        position,
        updated_at: row.try_get("updated_at")?,
        travel_revision: row.try_get("travel_revision")?,
    })
}

async fn load(
    connection: &mut SqliteConnection,
    bond_id: &str,
) -> Result<Option<Stored>, AvaiaCheckpointError> {
    let row = sqlx::query(
        "SELECT run_id, route_json, active_ms, observer, session_epoch,
                position_updated_at, travel_revision
         FROM hosted_avaia_walks WHERE bond_id = ?",
    )
    .bind(bond_id)
    .fetch_optional(connection)
    .await?;
    row.map(|row| {
        let geometry: String = row.try_get("route_json")?;
        let points = serde_json::from_str(&geometry).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let mut walk = AvaiaWalk::from_points(points).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let elapsed = u64::try_from(row.try_get::<i64, _>("active_ms")?)
            .map_err(|_| AvaiaCheckpointError::Invalid)?;
        if elapsed > walk.progress().remaining_ms {
            return Err(AvaiaCheckpointError::Invalid);
        }
        walk.advance(elapsed)
            .map_err(|_| AvaiaCheckpointError::Invalid)?;
        Ok(Stored {
            run_id: row.try_get("run_id")?,
            walk,
            observer: row.try_get("observer")?,
            epoch: row.try_get("session_epoch")?,
            updated_at: row.try_get("position_updated_at")?,
            travel_revision: row.try_get("travel_revision")?,
        })
    })
    .transpose()
}

/// How long a hosted executor holds its run without a checkpoint. It writes
/// one at least every five seconds.
pub const HOSTED_WALK_LEASE_SECONDS: i64 = 15;

/// The lease is on the caller's clock, like every other fence here. Only
/// the `hosted_walk_guard` trigger, which has no caller, reads SQLite's.
async fn lease(connection: &mut SqliteConnection, bond: &str, now: i64) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT OR REPLACE INTO hosted_walk_leases (bond_id, expires_at) VALUES (?, ?)")
        .bind(bond)
        .bind(now + HOSTED_WALK_LEASE_SECONDS)
        .execute(connection)
        .await?;
    Ok(())
}

/// Drops the lease; `Some(held)` says whether it was still live at `now`.
async fn release(
    connection: &mut SqliteConnection,
    bond: &str,
    now: i64,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar("DELETE FROM hosted_walk_leases WHERE bond_id = ? RETURNING expires_at > ?")
        .bind(bond)
        .bind(now)
        .fetch_optional(connection)
        .await
}

/// Whether the run's hosted executor has a lease that lapsed by `now`.
async fn lapsed(
    connection: &mut SqliteConnection,
    bond: &str,
    now: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM hosted_walk_leases WHERE bond_id = ? AND expires_at <= ?)",
    )
    .bind(bond)
    .bind(now)
    .fetch_one(connection)
    .await
}

/// Legacy Web upserts cannot bypass a live hosted executor. Explicit travel
/// changes the revision and supersedes the run as before. Installed by
/// `LegacyBondMigrationRepository::prepare` in a store that also holds the
/// identity tables; it has no caller, so it reads SQLite's own clock.
pub(super) const HOSTED_WALK_GUARD: &str = "CREATE TRIGGER IF NOT EXISTS hosted_walk_guard
 BEFORE UPDATE OF longitude_e7, latitude_e7 ON avaia_locations
 WHEN NEW.travel_revision = OLD.travel_revision AND EXISTS (
     SELECT 1 FROM legacy_bond_keys k
     JOIN hosted_walk_leases l ON l.bond_id = k.bond_id
     JOIN hosted_avaia_walks w ON w.bond_id = k.bond_id
     WHERE k.legacy_pub_dress = OLD.owner_pub_dress
       AND w.travel_revision = OLD.travel_revision
       AND l.expires_at > unixepoch()
 ) BEGIN SELECT RAISE(ABORT, 'hosted_walk_active'); END";

#[derive(Clone, Copy)]
enum Source<'a> {
    Planned(&'a AvaiaWalk),
    Destination(&'a str),
}

impl PublicInfoRepository {
    /// The operator-approved routes a hosted walk may start on, by slug.
    ///
    /// # Errors
    /// Storage errors.
    pub async fn hosted_walk_routes(
        &self,
    ) -> Result<std::collections::BTreeMap<String, AvaiaWalk>, AvaiaCheckpointError> {
        Ok(crate::walk_routes::active(&self.pool).await?)
    }

    /// Start a host-planned route at the *published* current position.
    /// The caller must authenticate an explicit eligible destination selection
    /// and a live SPECTATE observer before calling. An expected previous run
    /// fences replacements, including replacement of a stopped/stale route.
    /// No arrival, visit, Bond location or BondChain mutation is implied.
    ///
    /// # Errors
    /// Refuses inactive/frozen sessions, missing Avaia and stale or invalid
    /// routes. Requires the combined legacy/product store.
    pub async fn start_hosted_avaia_walk(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        previous_run: Option<&str>,
        walk: &AvaiaWalk,
        now: u64,
    ) -> Result<AvaiaCheckpoint, AvaiaCheckpointError> {
        self.begin_walk(
            owner,
            run_id,
            previous_run,
            Source::Planned(walk),
            now,
            false,
        )
        .await
        .map(|(state, _)| state)
    }

    /// Only the transaction creating this run may launch its executor.
    ///
    /// # Errors
    /// Same authorization and position checks as `start_hosted_avaia_walk`.
    pub async fn claim_hosted_avaia_walk(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        previous_run: Option<&str>,
        walk: &AvaiaWalk,
        now: u64,
    ) -> Result<(AvaiaCheckpoint, bool), AvaiaCheckpointError> {
        self.begin_walk(
            owner,
            run_id,
            previous_run,
            Source::Planned(walk),
            now,
            true,
        )
        .await
    }

    /// Resolve an approved destination against the position and catalogue
    /// in the same transaction that claims the executor.
    ///
    /// # Errors
    /// Rejects unreachable destinations, stale replacements and inactive owners.
    pub async fn claim_walk_destination(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        previous_run: Option<&str>,
        slug: &str,
        now: u64,
    ) -> Result<(AvaiaCheckpoint, bool), AvaiaCheckpointError> {
        self.begin_walk(
            owner,
            run_id,
            previous_run,
            Source::Destination(slug),
            now,
            true,
        )
        .await
    }

    async fn begin_walk(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        previous_run: Option<&str>,
        source: Source<'_>,
        now: u64,
        exclusive: bool,
    ) -> Result<(AvaiaCheckpoint, bool), AvaiaCheckpointError> {
        if !is_action_id(run_id) {
            return Err(AvaiaCheckpointError::Invalid);
        }
        let now = i64::try_from(now).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authority(&mut tx, owner, now).await?;
        let current = load(&mut tx, &actor.bond_id).await?;
        let planned;
        let walk = match source {
            Source::Planned(walk) => walk,
            Source::Destination(slug) => {
                let origin = current
                    .as_ref()
                    .filter(|stored| stored.run_id == run_id)
                    .map_or(actor.position, |stored| stored.walk.points()[0]);
                let routes = crate::walk_routes::active_in(&mut tx).await?;
                planned = nilxone_contracts::reachable_walks(&routes, origin)
                    .remove(slug)
                    .ok_or(AvaiaCheckpointError::Stale)?;
                &planned
            }
        };
        if walk.active_ms() != 0 || walk.progress().arrived {
            return Err(AvaiaCheckpointError::Invalid);
        }
        let geometry =
            serde_json::to_string(walk.points()).map_err(|_| AvaiaCheckpointError::Invalid)?;
        if let Some(stored) = &current
            && stored.run_id == run_id
        {
            if stored.matches(&actor)
                && stored.walk.points() == walk.points()
                && stored.observer == actor.session
            {
                return Ok((stored.projection(), false));
            }
            return Err(AvaiaCheckpointError::Stale);
        }
        if current.as_ref().map(|stored| stored.run_id.as_str()) != previous_run
            || actor.position != walk.progress().coordinate
        {
            return Err(AvaiaCheckpointError::Stale);
        }
        sqlx::query(
            "INSERT INTO hosted_avaia_walks
             (bond_id, run_id, route_json, active_ms, observer, session_epoch,
              position_updated_at, travel_revision)
             VALUES (?, ?, ?, 0, ?, ?, ?, ?)
             ON CONFLICT(bond_id) DO UPDATE SET run_id = excluded.run_id,
               route_json = excluded.route_json, active_ms = 0,
               observer = excluded.observer, session_epoch = excluded.session_epoch,
               position_updated_at = excluded.position_updated_at,
               travel_revision = excluded.travel_revision",
        )
        .bind(&actor.bond_id)
        .bind(run_id)
        .bind(geometry)
        .bind(&actor.session)
        .bind(actor.epoch)
        .bind(actor.updated_at)
        .bind(actor.travel_revision)
        .execute(&mut *tx)
        .await?;
        release(&mut tx, &actor.bond_id, now).await?;
        if exclusive {
            lease(&mut tx, &actor.bond_id, now).await?;
        }
        tx.commit().await?;
        let state = AvaiaCheckpoint {
            run_id: run_id.to_owned(),
            active_ms: 0,
            progress: walk.progress(),
            stopped: false,
            interrupted: false,
        };
        Ok((state, true))
    }

    /// Recover the last actually stored checkpoint without advancing time.
    /// Any active hosted session can read it; only the starting observer can
    /// advance that run. A stale route is never resumed at an invented point.
    ///
    /// # Errors
    /// Refuses inactive/frozen sessions or a missing or superseded position.
    pub async fn read_hosted_avaia_walk(
        &self,
        owner: &AuthenticatedProfile,
        now: u64,
    ) -> Result<Option<AvaiaCheckpoint>, AvaiaCheckpointError> {
        let now = i64::try_from(now).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authority(&mut tx, owner, now).await?;
        let current = load(&mut tx, &actor.bond_id).await?;
        if let Some(stored) = &current
            && !stored.matches(&actor)
        {
            return Err(AvaiaCheckpointError::Superseded {
                run_id: stored.run_id.clone(),
            });
        }
        let interrupted = match &current {
            Some(stored) if !stored.observer.is_empty() && !stored.walk.progress().arrived => {
                lapsed(&mut tx, &actor.bond_id, now).await?
            }
            _ => false,
        };
        tx.commit().await?;
        Ok(current.map(|stored| AvaiaCheckpoint {
            interrupted,
            ..stored.projection()
        }))
    }

    /// Persist one actual foreground tick and its derived Avaia coordinate in
    /// the same transaction. Elapsed time is an absolute active-runtime
    /// checkpoint, not a wall-clock time or a client-supplied coordinate.
    ///
    /// # Errors
    /// Refuses stale runs, competing observers, backwards/overlarge ticks
    /// and inactive/frozen sessions. Identical retries write nothing.
    pub async fn advance_hosted_avaia_walk(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        active_ms: u64,
        now: u64,
    ) -> Result<AvaiaCheckpoint, AvaiaCheckpointError> {
        let now = i64::try_from(now).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authority(&mut tx, owner, now).await?;
        let mut stored = load(&mut tx, &actor.bond_id)
            .await?
            .ok_or(AvaiaCheckpointError::Stale)?;
        if stored.run_id != run_id || stored.observer != actor.session || !stored.matches(&actor) {
            return Err(AvaiaCheckpointError::Stale);
        }
        let old = stored.walk.active_ms();
        if active_ms == old {
            return Ok(stored.projection());
        }
        if active_ms < old
            || active_ms - old > MAX_WALK_CHECKPOINT_DELTA_MS
            || active_ms - old > stored.walk.progress().remaining_ms
            || now < actor.updated_at
        {
            return Err(AvaiaCheckpointError::Invalid);
        }
        let progress = stored
            .walk
            .advance(active_ms)
            .map_err(|_| AvaiaCheckpointError::Invalid)?;
        // The immediate transaction excludes other writers during renewal.
        let held = release(&mut tx, &actor.bond_id, now).await?;
        if held == Some(false) {
            return Err(AvaiaCheckpointError::Stale);
        }
        sqlx::query(
            "UPDATE avaia_locations SET longitude_e7 = ?, latitude_e7 = ?, updated_at = ?
             WHERE owner_pub_dress = ?",
        )
        .bind(progress.coordinate.longitude_e7())
        .bind(progress.coordinate.latitude_e7())
        .bind(now)
        .bind(&actor.address)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE hosted_avaia_walks SET active_ms = ?, position_updated_at = ?
             WHERE bond_id = ?",
        )
        .bind(i64::try_from(active_ms).map_err(|_| AvaiaCheckpointError::Invalid)?)
        .bind(now)
        .bind(&actor.bond_id)
        .execute(&mut *tx)
        .await?;
        if held == Some(true) && !progress.arrived {
            lease(&mut tx, &actor.bond_id, now).await?;
        }
        tx.commit().await?;
        Ok(stored.projection())
    }

    /// Stop a route explicitly, preserving its last persisted position. Any
    /// active hosted session of this Bond may stop it. Later ticks cannot move
    /// it; a new explicit start must use a new run id and plan from here.
    ///
    /// # Errors
    /// Refuses inactive/frozen sessions and stale or missing routes.
    pub async fn stop_hosted_avaia_walk(
        &self,
        owner: &AuthenticatedProfile,
        run_id: &str,
        now: u64,
    ) -> Result<AvaiaCheckpoint, AvaiaCheckpointError> {
        let now = i64::try_from(now).map_err(|_| AvaiaCheckpointError::Invalid)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authority(&mut tx, owner, now).await?;
        let mut stored = load(&mut tx, &actor.bond_id)
            .await?
            .ok_or(AvaiaCheckpointError::Stale)?;
        if stored.run_id != run_id || !stored.matches(&actor) {
            return Err(AvaiaCheckpointError::Stale);
        }
        sqlx::query("UPDATE hosted_avaia_walks SET observer = '' WHERE bond_id = ?")
            .bind(&actor.bond_id)
            .execute(&mut *tx)
            .await?;
        release(&mut tx, &actor.bond_id, now).await?;
        tx.commit().await?;
        stored.observer.clear();
        Ok(stored.projection())
    }
}

#[cfg(test)]
mod tests;
