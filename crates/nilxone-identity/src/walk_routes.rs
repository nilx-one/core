// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! The operator-approved catalogue of hosted Avaia walk routes
//! (`docs/walk-graph.md`). A route is data in the product store, not
//! deployment configuration: an operator approves or retires it, and the chat
//! gateway reads the active ones on every request.
//!
//! An approved route is immutable while active. To change one, retire it and
//! approve it again. Nobody computes a route here, and no route is ever taken
//! from a player or a chat.

use std::collections::BTreeMap;

use nilxone_contracts::{AvaiaWalk, GeoCoordinate};
use serde::Serialize;
use sqlx::SqlitePool;

/// Created by whoever writes first: the chat gateway's schema preparation or
/// the operator's first approval. Same database, same statement.
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS hosted_walk_routes (
    slug TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        CHECK (length(slug) BETWEEN 1 AND 24 AND slug NOT GLOB '*[^a-z_]*'),
    points_json TEXT NOT NULL,
    approved_at INTEGER NOT NULL CHECK (approved_at >= 0),
    retired_at INTEGER CHECK (retired_at IS NULL OR retired_at >= approved_at)
) STRICT";

/// The most routes active at once.
pub const MAX_ACTIVE_ROUTES: i64 = 12;

/// Whether `slug` names a route: 1 to 24 of `a`–`z` and `_`.
#[must_use]
pub fn is_route_slug(slug: &str) -> bool {
    (1..=24).contains(&slug.len()) && slug.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// One point as the operator writes it: `LATITUDE_E7,LONGITUDE_E7`, canonical
/// integers. `None` for anything else.
#[must_use]
pub fn parse_point(value: &str) -> Option<GeoCoordinate> {
    let (latitude, longitude) = value.split_once(',')?;
    let canonical = |part: &str| {
        let number = part.parse::<i32>().ok()?;
        (number.to_string() == part).then_some(number)
    };
    GeoCoordinate::new(canonical(longitude)?, canonical(latitude)?).ok()
}

/// A route as an operator lists it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WalkRouteListing {
    pub slug: String,
    pub points: usize,
    pub length_mm: u64,
    pub approved_at: i64,
}

/// What an approval came to. Only `Approved` changed anything.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApproveOutcome {
    Approved,
    /// The same slug is active with the same points.
    AlreadyApproved,
    /// The slug is active with other points: retire it first.
    Conflict,
    /// `MAX_ACTIVE_ROUTES` are active.
    Full,
    /// Not a slug, or not a walkable polyline.
    Invalid,
}

async fn present(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master \
         WHERE type = 'table' AND name = 'hosted_walk_routes')",
    )
    .fetch_one(pool)
    .await
}

/// The active routes by slug. Empty when the table does not exist yet. A row
/// that no longer parses is left out, never guessed at.
///
/// # Errors
/// Storage errors.
pub async fn active(pool: &SqlitePool) -> Result<BTreeMap<String, AvaiaWalk>, sqlx::Error> {
    if !present(pool).await? {
        return Ok(BTreeMap::new());
    }
    let mut connection = pool.acquire().await?;
    active_in(&mut connection).await
}

pub(crate) async fn active_in(
    connection: &mut sqlx::SqliteConnection,
) -> Result<BTreeMap<String, AvaiaWalk>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT slug, points_json FROM hosted_walk_routes \
         WHERE retired_at IS NULL ORDER BY slug COLLATE BINARY",
    )
    .fetch_all(connection)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(slug, json)| {
            let points: Vec<GeoCoordinate> = serde_json::from_str(&json).ok()?;
            Some((slug, AvaiaWalk::from_points(points).ok()?))
        })
        .collect())
}

/// The active routes as an operator lists them.
///
/// # Errors
/// Storage errors.
pub async fn listing(pool: &SqlitePool) -> Result<Vec<WalkRouteListing>, sqlx::Error> {
    if !present(pool).await? {
        return Ok(Vec::new());
    }
    let approved: BTreeMap<String, i64> =
        sqlx::query_as("SELECT slug, approved_at FROM hosted_walk_routes WHERE retired_at IS NULL")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    Ok(active(pool)
        .await?
        .into_iter()
        .map(|(slug, walk)| WalkRouteListing {
            points: walk.points().len(),
            length_mm: u64::from(walk.progress().remaining_mm),
            approved_at: approved.get(&slug).copied().unwrap_or_default(),
            slug,
        })
        .collect())
}

/// Approve `points` as the active route `slug`.
///
/// # Errors
/// Storage errors.
pub async fn approve(
    pool: &SqlitePool,
    slug: &str,
    points: Vec<GeoCoordinate>,
    now: i64,
) -> Result<ApproveOutcome, sqlx::Error> {
    if !is_route_slug(slug) {
        return Ok(ApproveOutcome::Invalid);
    }
    let Ok(walk) = AvaiaWalk::from_points(points) else {
        return Ok(ApproveOutcome::Invalid);
    };
    let Ok(json) = serde_json::to_string(walk.points()) else {
        return Ok(ApproveOutcome::Invalid);
    };
    sqlx::raw_sql(SCHEMA).execute(pool).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current: Option<(String, Option<i64>)> =
        sqlx::query_as("SELECT points_json, retired_at FROM hosted_walk_routes WHERE slug = ?")
            .bind(slug)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((stored, None)) = &current {
        return Ok(if *stored == json {
            ApproveOutcome::AlreadyApproved
        } else {
            ApproveOutcome::Conflict
        });
    }
    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM hosted_walk_routes WHERE retired_at IS NULL")
            .fetch_one(&mut *tx)
            .await?;
    if active >= MAX_ACTIVE_ROUTES {
        return Ok(ApproveOutcome::Full);
    }
    sqlx::query(
        "INSERT INTO hosted_walk_routes (slug, points_json, approved_at, retired_at)
         VALUES (?, ?, ?, NULL)
         ON CONFLICT(slug) DO UPDATE SET points_json = excluded.points_json,
           approved_at = excluded.approved_at, retired_at = NULL",
    )
    .bind(slug)
    .bind(&json)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ApproveOutcome::Approved)
}

/// Retire the active route `slug`; whether one was active. A run already
/// walking it finishes on its own stored geometry.
///
/// # Errors
/// Storage errors.
pub async fn retire(pool: &SqlitePool, slug: &str, now: i64) -> Result<bool, sqlx::Error> {
    if !is_route_slug(slug) || !present(pool).await? {
        return Ok(false);
    }
    let retired = sqlx::query(
        "UPDATE hosted_walk_routes SET retired_at = MAX(?, approved_at)
         WHERE slug = ? AND retired_at IS NULL",
    )
    .bind(now)
    .bind(slug)
    .execute(pool)
    .await?;
    Ok(retired.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a() -> GeoCoordinate {
        GeoCoordinate::new(305_000_000, 504_000_000).unwrap()
    }

    fn b() -> GeoCoordinate {
        GeoCoordinate::new(305_010_000, 504_000_000).unwrap()
    }

    async fn pool() -> SqlitePool {
        SqlitePool::connect("sqlite::memory:").await.unwrap()
    }

    #[test]
    fn points_and_slugs_are_canonical() {
        assert_eq!(parse_point("504000000,305000000"), Some(a()));
        for bad in [
            "504000000",
            "504000000,+305000000",
            "0504000000,305000000",
            "x,1",
            "",
        ] {
            assert_eq!(parse_point(bad), None, "{bad}");
        }
        assert!(is_route_slug("city_gate"));
        for bad in ["", "Gate", "gate-1", "/stop", &"a".repeat(25)] {
            assert!(!is_route_slug(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn an_approved_route_is_data_until_retired() {
        let pool = pool().await;
        assert!(active(&pool).await.unwrap().is_empty());
        assert!(!retire(&pool, "gate", 1).await.unwrap());

        assert_eq!(
            approve(&pool, "gate", vec![a(), b()], 10).await.unwrap(),
            ApproveOutcome::Approved
        );
        assert_eq!(
            approve(&pool, "gate", vec![a(), b()], 11).await.unwrap(),
            ApproveOutcome::AlreadyApproved
        );
        assert_eq!(
            approve(&pool, "gate", vec![b(), a()], 12).await.unwrap(),
            ApproveOutcome::Conflict
        );
        assert_eq!(
            approve(&pool, "Gate", vec![a(), b()], 12).await.unwrap(),
            ApproveOutcome::Invalid
        );
        assert_eq!(
            approve(&pool, "dot", vec![a()], 12).await.unwrap(),
            ApproveOutcome::Invalid
        );
        assert_eq!(active(&pool).await.unwrap()["gate"].points(), &[a(), b()]);
        let listed = listing(&pool).await.unwrap();
        assert_eq!(
            (
                listed[0].slug.as_str(),
                listed[0].points,
                listed[0].approved_at
            ),
            ("gate", 2, 10)
        );

        assert!(retire(&pool, "gate", 20).await.unwrap());
        assert!(active(&pool).await.unwrap().is_empty());
        // Retired, it may come back with other points.
        assert_eq!(
            approve(&pool, "gate", vec![b(), a()], 30).await.unwrap(),
            ApproveOutcome::Approved
        );
        assert_eq!(active(&pool).await.unwrap()["gate"].points(), &[b(), a()]);
    }

    #[tokio::test]
    async fn at_most_twelve_routes_are_active() {
        let pool = pool().await;
        let slugs: Vec<String> = (0..MAX_ACTIVE_ROUTES)
            .map(|n| format!("route_{}", char::from(b'a' + u8::try_from(n).unwrap())))
            .collect();
        for slug in &slugs {
            assert_eq!(
                approve(&pool, slug, vec![a(), b()], 1).await.unwrap(),
                ApproveOutcome::Approved
            );
        }
        assert_eq!(
            approve(&pool, "one_more", vec![a(), b()], 1).await.unwrap(),
            ApproveOutcome::Full
        );
        assert!(retire(&pool, &slugs[0], 2).await.unwrap());
        assert_eq!(
            approve(&pool, "one_more", vec![a(), b()], 3).await.unwrap(),
            ApproveOutcome::Approved
        );
    }
}
