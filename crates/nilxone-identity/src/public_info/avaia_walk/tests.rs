// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    AvaiaLocation, AvaiaPubDress, DecimalU64, IdentityRepository, ProviderIdentity, PubDress,
    aiaiaiai_sign_in::VerifiedSignIn, public_info::LegacyBondMigrationRepository,
};

const NOW: u64 = 1_800_000_000;
const RUN: &str = "0123456789abcdef0123456789abcdef";
const NEXT: &str = "fedcba9876543210fedcba9876543210";
const CHAT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WEB: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn origin() -> GeoCoordinate {
    GeoCoordinate::new(305_000_000, 504_000_000).unwrap()
}

fn route(from: GeoCoordinate) -> AvaiaWalk {
    AvaiaWalk::from_points(vec![
        from,
        GeoCoordinate::new(305_010_000, 504_000_000).unwrap(),
        GeoCoordinate::new(305_010_000, 504_010_000).unwrap(),
    ])
    .unwrap()
}

async fn session(repository: &PublicInfoRepository, token: &str) -> AuthenticatedProfile {
    let owner = repository
        .attach(&VerifiedSignIn {
            issuer: "https://auth.aiaiaiai.org".to_owned(),
            subject: "subject".to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    repository
        .open_session_for_test(&owner, token, false, "test", "", None, NOW, NOW + 3600)
        .await
        .unwrap();
    repository
        .restore_session(token, NOW)
        .await
        .unwrap()
        .unwrap()
}

async fn setup() -> (
    tempfile::TempDir,
    String,
    IdentityRepository,
    PublicInfoRepository,
    AuthenticatedProfile,
    PubDress,
) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("walk.sqlite").display());
    let legacy = IdentityRepository::connect(&url).await.unwrap();
    let repository = PublicInfoRepository::connect(&url).await.unwrap();
    LegacyBondMigrationRepository::prepare(repository.clone())
        .await
        .unwrap();
    let owner: PubDress = "0x1sky".parse().unwrap();
    legacy
        .register(&owner, &ProviderIdentity::telegram(8813), NOW)
        .await
        .unwrap();
    legacy
        .configure_owned_avaia(&owner, &AvaiaPubDress::derive_default(&owner), NOW)
        .await
        .unwrap();
    legacy
        .write_avaia_location(&owner, AvaiaLocation::new(origin(), DecimalU64::new(NOW)))
        .await
        .unwrap();
    let chat = session(&repository, CHAT).await;
    sqlx::query("INSERT INTO legacy_bond_keys (legacy_pub_dress) VALUES (?)")
        .bind(owner.as_str())
        .execute(&repository.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO legacy_bond_bindings (bond_id, profile_id, linked_at)
         SELECT bond_id, ?, ? FROM legacy_bond_keys WHERE legacy_pub_dress = ?",
    )
    .bind(&chat.profile.profile_id)
    .bind(i64::try_from(NOW).unwrap())
    .bind(owner.as_str())
    .execute(&repository.pool)
    .await
    .unwrap();
    (dir, url, legacy, repository, chat, owner)
}

#[tokio::test]
async fn checkpoint_is_durable_and_retries_do_not_move_twice() {
    let (_dir, url, legacy, repository, chat, owner) = setup().await;
    let walk = route(origin());
    repository
        .start_hosted_avaia_walk(&chat, RUN, None, &walk, NOW)
        .await
        .unwrap();
    let moving = repository
        .advance_hosted_avaia_walk(&chat, RUN, 20_000, NOW + 20)
        .await
        .unwrap();
    assert_ne!(moving.progress.coordinate, origin());
    assert_eq!(
        moving.progress.coordinate,
        legacy
            .read_avaia_location(&owner)
            .await
            .unwrap()
            .unwrap()
            .coordinate
    );
    assert_eq!(
        repository
            .start_hosted_avaia_walk(&chat, RUN, None, &walk, NOW + 21)
            .await
            .unwrap(),
        moving
    );
    drop(repository);
    let reopened = PublicInfoRepository::connect(&url).await.unwrap();
    let chat = reopened
        .restore_session(CHAT, NOW + 900)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reopened
            .read_hosted_avaia_walk(&chat, NOW + 900)
            .await
            .unwrap(),
        Some(moving.clone())
    );
    assert_eq!(
        reopened
            .advance_hosted_avaia_walk(&chat, RUN, 20_000, NOW + 900)
            .await
            .unwrap(),
        moving
    );
    assert!(matches!(
        reopened
            .advance_hosted_avaia_walk(&chat, RUN, 19_999, NOW + 900)
            .await,
        Err(AvaiaCheckpointError::Invalid)
    ));
    assert!(matches!(
        reopened
            .advance_hosted_avaia_walk(&chat, RUN, 90_000, NOW + 900)
            .await,
        Err(AvaiaCheckpointError::Invalid)
    ));
}

#[tokio::test]
async fn hosted_sessions_share_the_projection_not_the_observer_clock() {
    let (_dir, _url, _legacy, repository, chat, _owner) = setup().await;
    let web = session(&repository, WEB).await;
    let request = repository
        .activation_state(WEB, NOW)
        .await
        .unwrap()
        .request
        .unwrap();
    repository
        .approve_activation(CHAT, &request.id, NOW)
        .await
        .unwrap();
    let started = repository
        .start_hosted_avaia_walk(&chat, RUN, None, &route(origin()), NOW)
        .await
        .unwrap();
    assert_eq!(
        repository.read_hosted_avaia_walk(&web, NOW).await.unwrap(),
        Some(started)
    );
    assert!(matches!(
        repository
            .advance_hosted_avaia_walk(&web, RUN, 1000, NOW + 1)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));
    assert!(
        repository
            .stop_hosted_avaia_walk(&web, RUN, NOW + 1)
            .await
            .unwrap()
            .stopped
    );
    assert!(matches!(
        repository
            .advance_hosted_avaia_walk(&chat, RUN, 1000, NOW + 1)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));
    repository
        .start_hosted_avaia_walk(&web, NEXT, Some(RUN), &route(origin()), NOW + 2)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .start_hosted_avaia_walk(&chat, RUN, None, &route(origin()), NOW + 3)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));
}

#[tokio::test]
async fn external_position_change_and_inactive_session_fence_the_route() {
    let (_dir, _url, legacy, repository, chat, owner) = setup().await;
    repository
        .start_hosted_avaia_walk(&chat, RUN, None, &route(origin()), NOW)
        .await
        .unwrap();
    let other = GeoCoordinate::new(305_000_100, 504_000_000).unwrap();
    legacy
        .write_avaia_location(&owner, AvaiaLocation::new(other, DecimalU64::new(NOW + 1)))
        .await
        .unwrap();
    assert!(matches!(
        repository.read_hosted_avaia_walk(&chat, NOW + 2).await,
        Err(AvaiaCheckpointError::Superseded { run_id }) if run_id == RUN
    ));
    assert!(matches!(
        repository
            .advance_hosted_avaia_walk(&chat, RUN, 1000, NOW + 2)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));
    assert_eq!(
        legacy
            .read_avaia_location(&owner)
            .await
            .unwrap()
            .unwrap()
            .coordinate,
        other
    );
    repository
        .start_hosted_avaia_walk(&chat, NEXT, Some(RUN), &route(other), NOW + 2)
        .await
        .unwrap();
    sqlx::query("UPDATE product_sessions SET active = 0 WHERE token_hash = ?")
        .bind(CHAT)
        .execute(&repository.pool)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .advance_hosted_avaia_walk(&chat, NEXT, 1000, NOW + 3)
            .await,
        Err(AvaiaCheckpointError::Session(
            PublicInfoError::SessionInactive
        ))
    ));
}

#[tokio::test]
async fn only_one_delivery_claims_the_hosted_clock() {
    let (_dir, _url, _legacy, repository, chat, _owner) = setup().await;
    let walk = route(origin());
    for expected in [true, false] {
        let (_, launch) = repository
            .claim_hosted_avaia_walk(&chat, RUN, None, &walk, NOW)
            .await
            .unwrap();
        assert_eq!(launch, expected);
    }
}

#[tokio::test]
async fn legacy_publication_waits_for_the_hosted_writer() {
    let (_dir, _url, legacy, repository, chat, owner) = setup().await;
    repository
        .claim_hosted_avaia_walk(&chat, RUN, None, &route(origin()), NOW)
        .await
        .unwrap();
    let location = AvaiaLocation::new(origin(), DecimalU64::new(NOW + 2));
    assert!(legacy.write_avaia_location(&owner, location).await.is_err());
    repository
        .advance_hosted_avaia_walk(&chat, RUN, 1000, NOW + 1)
        .await
        .unwrap();
    assert!(legacy.write_avaia_location(&owner, location).await.is_err());
    repository
        .stop_hosted_avaia_walk(&chat, RUN, NOW + 2)
        .await
        .unwrap();
    legacy.write_avaia_location(&owner, location).await.unwrap();
}

#[tokio::test]
async fn a_lapsed_executor_reads_as_interrupted_and_never_advances_again() {
    let (_dir, _url, _legacy, repository, chat, _owner) = setup().await;
    let walk = route(origin());
    repository
        .claim_hosted_avaia_walk(&chat, RUN, None, &walk, NOW)
        .await
        .unwrap();
    let live = repository
        .read_hosted_avaia_walk(&chat, NOW + 5)
        .await
        .unwrap();
    assert!(!live.unwrap().interrupted);

    // The process that held the run is gone: no checkpoint renewed the lease.
    let late = NOW + HOSTED_WALK_LEASE_SECONDS as u64;
    let gone = repository
        .read_hosted_avaia_walk(&chat, late)
        .await
        .unwrap();
    let gone = gone.unwrap();
    assert!(gone.interrupted && !gone.stopped && !gone.progress.arrived);
    assert!(matches!(
        repository
            .advance_hosted_avaia_walk(&chat, RUN, 1000, late)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));

    // The owner can still stop it, or replace it with the run as `previous`.
    let stopped = repository
        .stop_hosted_avaia_walk(&chat, RUN, late)
        .await
        .unwrap();
    assert!(stopped.stopped && !stopped.interrupted);
    let (_, launch) = repository
        .claim_hosted_avaia_walk(&chat, NEXT, Some(RUN), &walk, late)
        .await
        .unwrap();
    assert!(launch);
    let next = repository
        .read_hosted_avaia_walk(&chat, late)
        .await
        .unwrap();
    assert!(!next.unwrap().interrupted);
}

#[tokio::test]
async fn the_guard_is_schema_not_a_side_effect_of_the_first_walk() {
    let (_dir, _url, _legacy, repository, _chat, _owner) = setup().await;
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master \
         WHERE type = 'trigger' AND name = 'hosted_walk_guard')",
    )
    .fetch_one(&repository.pool)
    .await
    .unwrap();
    assert!(installed);
}

#[tokio::test]
async fn destination_rechecks_the_network_and_replays_from_the_initial_origin() {
    let (_dir, _url, legacy, repository, chat, _owner) = setup().await;
    let b = GeoCoordinate::new(305_010_000, 504_000_000).unwrap();
    let c = GeoCoordinate::new(305_010_000, 504_010_000).unwrap();
    legacy
        .operator_approve_walk_route("junction", vec![origin(), b], NOW)
        .await
        .unwrap();
    legacy
        .operator_approve_walk_route("gate", vec![b, c], NOW)
        .await
        .unwrap();
    let (_, created) = repository
        .claim_walk_destination(&chat, RUN, None, "gate", NOW)
        .await
        .unwrap();
    assert!(created);
    let moving = repository
        .advance_hosted_avaia_walk(&chat, RUN, 1000, NOW + 1)
        .await
        .unwrap();
    let replay = repository
        .claim_walk_destination(&chat, RUN, None, "gate", NOW + 1)
        .await
        .unwrap();
    assert_eq!(replay, (moving, false));
    legacy
        .operator_retire_walk_route("junction", NOW + 2)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .claim_walk_destination(&chat, NEXT, Some(RUN), "gate", NOW + 2)
            .await,
        Err(AvaiaCheckpointError::Stale)
    ));
}
