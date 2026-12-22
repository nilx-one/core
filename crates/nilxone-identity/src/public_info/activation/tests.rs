// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use std::{fmt::Debug, str::FromStr};

use nilxone_api::activation::{
    ActivationKind, HandoffStep, SYNC_MAX_BYTES, SYNC_PART_BYTES, StepState, sync_digest,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::{
    super::{AuthorityDown, DeviceTransition, PublicInfoError, TransitionSignatures},
    *,
};
use crate::aiaiaiai_sign_in::VerifiedSignIn;

const ISSUER: &str = "https://auth.aiaiaiai.org";
const NOW: u64 = 1_800_000_000;
const DAY: u64 = 24 * 60 * 60;
const TELEGRAM: &str = "iPhone · Telegram";
const BROWSER: &str = "Mac · Safari";

fn token(name: &str) -> String {
    format!("{name:=<64}")
}

async fn repository() -> PublicInfoRepository {
    PublicInfoRepository::connect("sqlite::memory:")
        .await
        .unwrap()
}

/// Signs `subject` in on a client and returns whether it became the active
/// one.
async fn sign_in(
    repository: &PublicInfoRepository,
    subject: &str,
    name: &str,
    label: &str,
    now: u64,
    ttl: u64,
) -> bool {
    let owner = repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: subject.to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    // The chat is the hosted device; every other client here is a native
    // device of its own.
    repository
        .open_session_for_test(
            &owner,
            &token(name),
            !name.starts_with("telegram"),
            label,
            "",
            None,
            now,
            now + ttl,
        )
        .await
        .unwrap()
}

/// One Bond with a native client active and a browser signed in after it.
async fn pair() -> (PublicInfoRepository, String, String) {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mobile", TELEGRAM, NOW, DAY).await);
    assert!(!sign_in(&repository, "bond", "browser", BROWSER, NOW, DAY).await);
    (repository, token("mobile"), token("browser"))
}

async fn state(repository: &PublicInfoRepository, token: &str, now: u64) -> ActivationState {
    repository.activation_state(token, now).await.unwrap()
}

async fn ask(repository: &PublicInfoRepository, token: &str, now: u64) -> String {
    let asked = repository.request_activation(token, now).await.unwrap();
    assert_eq!(asked.state, ClientState::ActivationPending);
    asked.request.unwrap().id
}

fn refused<T: Debug>(result: Result<T, ActivationError>) -> ActivationRefusal {
    match result {
        Err(ActivationError::Refused(refusal)) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn payload(len: u64) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

async fn upload(
    repository: &PublicInfoRepository,
    token: &str,
    id: &str,
    data: &[u8],
    now: u64,
) -> ActivationState {
    let total_bytes = data.len() as u64;
    let mut offset = 0;
    loop {
        let len = sync_part_len(total_bytes, offset).unwrap();
        let end = offset + len;
        let answer = repository
            .upload_activation_sync_part(
                token,
                id,
                UploadPartQuery {
                    offset,
                    total_bytes,
                },
                &data[offset as usize..end as usize],
                now,
            )
            .await
            .unwrap();
        offset = end;
        if offset == total_bytes {
            return answer;
        }
    }
}

async fn download(
    repository: &PublicInfoRepository,
    token: &str,
    id: &str,
    total_bytes: u64,
    now: u64,
) -> Vec<u8> {
    let mut data = Vec::new();
    loop {
        let part = repository
            .download_activation_sync_part(token, id, data.len() as u64, now)
            .await
            .unwrap();
        data.extend_from_slice(&part);
        if data.len() as u64 == total_bytes {
            return data;
        }
    }
}

/// Brings a request to `syncing` with `data` uploaded, and returns its id.
async fn uploaded(
    repository: &PublicInfoRepository,
    telegram: &str,
    browser: &str,
    data: &[u8],
    now: u64,
) -> String {
    let id = ask(repository, browser, now).await;
    repository
        .approve_activation(telegram, &id, now)
        .await
        .unwrap();
    let answer = upload(repository, telegram, &id, data, now).await;
    assert_eq!(answer.state, ClientState::HandoffSyncing);
    id
}

async fn count(repository: &PublicInfoRepository, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&repository.pool)
        .await
        .unwrap()
}

async fn stored_parts(repository: &PublicInfoRepository) -> i64 {
    count(repository, "SELECT COUNT(*) FROM product_activation_sync").await
}

async fn active_clients(repository: &PublicInfoRepository) -> Vec<String> {
    sqlx::query_scalar("SELECT token_hash FROM product_sessions WHERE active = 1")
        .fetch_all(&repository.pool)
        .await
        .unwrap()
}

async fn epoch(repository: &PublicInfoRepository) -> i64 {
    count(repository, "SELECT session_epoch FROM public_profiles").await
}

async fn status_of(repository: &PublicInfoRepository, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM product_activation_requests WHERE id = ?")
        .bind(id)
        .fetch_one(&repository.pool)
        .await
        .unwrap()
}

/// Whether the client behind `token` is allowed a Bond write.
async fn can_write(repository: &PublicInfoRepository, token: &str, now: u64) -> bool {
    let owner = repository
        .restore_session(token, now)
        .await
        .unwrap()
        .unwrap();
    match repository.publish_experience_carry(&owner, 1, 1, now).await {
        Ok(_) => true,
        Err(PublicInfoError::SessionInactive) => false,
        Err(other) => panic!("{other:?}"),
    }
}

fn steps(state: &ActivationState) -> [StepState; 3] {
    let progress = state.request.as_ref().unwrap().progress.as_ref().unwrap();
    assert_eq!(
        progress.steps.map(|row| row.step),
        [HandoffStep::Confirm, HandoffStep::Sync, HandoffStep::Switch]
    );
    progress.steps.map(|row| row.state)
}

fn percent(state: &ActivationState) -> u8 {
    let progress = state.request.as_ref().unwrap().progress.as_ref().unwrap();
    progress.percent
}

#[tokio::test]
async fn the_first_sign_in_is_active_and_every_later_one_is_not() {
    let (repository, telegram, browser) = pair().await;
    assert!(!sign_in(&repository, "bond", "tablet", "iPad · Discord", NOW, DAY).await);
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);
    assert_eq!(epoch(&repository).await, 1);

    // Each later sign-in asked the active client at once; the newest
    // attempt is the one it is asked about.
    let active = state(&repository, &telegram, NOW).await;
    assert_eq!(active.state, ClientState::ApprovalRequested);
    assert!(active.active && active.may_act);
    assert_eq!(active.client_label, TELEGRAM);
    assert_eq!(active.active_client_label, None);
    let asked = active.request.unwrap();
    assert_eq!(asked.role, ActivationRole::Approver);
    assert_eq!(asked.to_label, "iPad · Discord");

    let inactive = state(&repository, &browser, NOW).await;
    assert_eq!(inactive.state, ClientState::ActivationSuperseded);
    assert!(!inactive.active && !inactive.may_act);
    assert_eq!(inactive.client_label, BROWSER);
    assert_eq!(inactive.active_client_label.as_deref(), Some(TELEGRAM));

    assert!(can_write(&repository, &telegram, NOW).await);
    assert!(!can_write(&repository, &browser, NOW).await);
    // Another Bond's clients are its own.
    assert!(sign_in(&repository, "other", "other", "Pixel · Chrome", NOW, DAY).await);
    assert_eq!(active_clients(&repository).await.len(), 2);
}

#[tokio::test]
async fn a_handoff_switches_only_when_the_asking_client_holds_the_data() {
    use StepState::{Current, Done, Waiting};

    let (repository, telegram, browser) = pair().await;
    let data = payload(2 * SYNC_PART_BYTES + 1_000);
    let total = data.len() as u64;

    let asked = repository.request_activation(&browser, NOW).await.unwrap();
    assert_eq!(asked.state, ClientState::ActivationPending);
    let request = asked.request.clone().unwrap();
    assert_eq!(request.role, ActivationRole::Requester);
    assert_eq!(request.status, ActivationStatus::Pending);
    assert_eq!(
        (request.from_label.as_str(), request.to_label.as_str()),
        (TELEGRAM, BROWSER)
    );
    assert_eq!(request.deadline, Some(NOW + RESPOND_SECONDS));
    assert_eq!(steps(&asked), [Current, Waiting, Waiting]);
    assert_eq!(percent(&asked), 0);
    let id = request.id;

    let shown = state(&repository, &telegram, NOW + 1).await;
    assert_eq!(shown.state, ClientState::ApprovalRequested);
    assert!(shown.may_act);
    let request = shown.request.unwrap();
    assert_eq!(request.id, id);
    assert_eq!(request.role, ActivationRole::Approver);
    assert_eq!(
        (request.from_label.as_str(), request.to_label.as_str()),
        (TELEGRAM, BROWSER)
    );

    let agreed = repository
        .approve_activation(&telegram, &id, NOW + 2)
        .await
        .unwrap();
    assert_eq!(agreed.state, ClientState::UploadRequired);
    assert!(agreed.active && !agreed.may_act);
    assert_eq!(steps(&agreed), [Done, Current, Waiting]);
    assert_eq!(percent(&agreed), 0);
    let waiting = state(&repository, &browser, NOW + 2).await;
    assert_eq!(waiting.state, ClientState::ActivationApproved);
    // Agreeing switches nothing.
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);
    assert_eq!(
        refused(
            repository
                .download_activation_sync_part(&browser, &id, 0, NOW + 2)
                .await
        ),
        ActivationRefusal::StepRefused
    );

    // The upload fills the first half, part by part, and both clients are
    // shown the same progress.
    let mut last_percent = 0;
    let mut offset = 0;
    while let Some(len) = sync_part_len(total, offset) {
        let end = offset + len;
        let answer = repository
            .upload_activation_sync_part(
                &telegram,
                &id,
                UploadPartQuery {
                    offset,
                    total_bytes: total,
                },
                &data[offset as usize..end as usize],
                NOW + 3,
            )
            .await
            .unwrap();
        let progress = answer.request.clone().unwrap().progress.unwrap();
        assert_eq!(progress.total_bytes, Some(total));
        assert_eq!(progress.uploaded_bytes, end);
        assert!(progress.percent > last_percent && progress.percent <= 50);
        last_percent = progress.percent;
        let seen = state(&repository, &browser, NOW + 3).await;
        assert_eq!(seen.request.unwrap().progress.unwrap(), progress);
        if end == total {
            assert_eq!(answer.state, ClientState::HandoffSyncing);
            assert_eq!(seen.state, ClientState::ActivationSyncing);
        } else {
            assert_eq!(answer.state, ClientState::UploadRequired);
            assert_eq!(seen.state, ClientState::ActivationApproved);
        }
        assert_eq!(steps(&answer), [Done, Current, Waiting]);
        offset = end;
    }
    assert_eq!(last_percent, 50);
    assert_eq!(stored_parts(&repository).await, 3);
    let syncing = state(&repository, &browser, NOW + 4).await;
    assert_eq!(
        syncing.request.unwrap().deadline,
        Some(NOW + 3 + SYNC_SECONDS)
    );

    // The delivery fills the second half.
    let mut fetched = Vec::new();
    while (fetched.len() as u64) < total {
        let part = repository
            .download_activation_sync_part(&browser, &id, fetched.len() as u64, NOW + 5)
            .await
            .unwrap();
        fetched.extend_from_slice(&part);
        let seen = state(&repository, &telegram, NOW + 5).await;
        assert_eq!(seen.state, ClientState::HandoffSyncing);
        let progress = seen.request.clone().unwrap().progress.unwrap();
        assert_eq!(progress.delivered_bytes, fetched.len() as u64);
        assert!(progress.percent > last_percent && progress.percent < 100);
        last_percent = progress.percent;
        if fetched.len() as u64 == total {
            assert_eq!(steps(&seen), [Done, Done, Current]);
        } else {
            assert_eq!(steps(&seen), [Done, Current, Waiting]);
        }
    }
    assert_eq!(fetched, data);
    assert_eq!(last_percent, 99);

    // Everything is delivered and still nothing has switched.
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);
    assert_eq!(epoch(&repository).await, 1);
    assert!(!can_write(&repository, &browser, NOW + 6).await);

    let switched = repository
        .complete_activation(&browser, &id, &sync_digest(&fetched), NOW + 6)
        .await
        .unwrap();
    assert_eq!(switched.state, ClientState::AuthenticatedActive);
    assert!(switched.active && switched.may_act);
    assert_eq!(steps(&switched), [Done, Done, Done]);
    assert_eq!(percent(&switched), 100);
    let request = switched.request.unwrap();
    assert_eq!(request.status, ActivationStatus::Completed);
    assert_eq!(request.deadline, None);

    assert_eq!(active_clients(&repository).await, [browser.as_str()]);
    assert_eq!(epoch(&repository).await, 2);
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(status_of(&repository, &id).await, "completed");
    assert!(can_write(&repository, &browser, NOW + 7).await);
    assert!(!can_write(&repository, &telegram, NOW + 7).await);

    // The former active client stays signed in, inactive, and names the new one.
    let left = state(&repository, &telegram, NOW + 7).await;
    assert_eq!(left.state, ClientState::ActiveElsewhere);
    assert_eq!(left.active_client_label.as_deref(), Some(BROWSER));
    assert_eq!(left.request, None);
    let arrived = state(&repository, &browser, NOW + 7).await;
    assert_eq!(arrived.state, ClientState::AuthenticatedActive);
    assert_eq!(arrived.request, None);
}

#[tokio::test]
async fn the_former_active_client_can_ask_to_return() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(10);
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;
    repository
        .complete_activation(&browser, &id, &sync_digest(&data), NOW)
        .await
        .unwrap();

    let back = ask(&repository, &telegram, NOW + 10).await;
    assert_ne!(back, id);
    let shown = state(&repository, &browser, NOW + 10).await;
    assert_eq!(shown.state, ClientState::ApprovalRequested);
    let request = shown.request.unwrap();
    assert_eq!(
        (request.from_label.as_str(), request.to_label.as_str()),
        (BROWSER, TELEGRAM)
    );
    repository
        .approve_activation(&browser, &back, NOW + 11)
        .await
        .unwrap();
    upload(&repository, &browser, &back, b"", NOW + 12).await;
    assert_eq!(
        download(&repository, &telegram, &back, 0, NOW + 13).await,
        b""
    );
    let returned = repository
        .complete_activation(&telegram, &back, &sync_digest(b""), NOW + 14)
        .await
        .unwrap();
    assert_eq!(returned.state, ClientState::AuthenticatedActive);
    assert_eq!(active_clients(&repository).await, [telegram]);
    assert_eq!(epoch(&repository).await, 3);
}

#[tokio::test]
async fn a_reload_restarts_the_fetch_without_a_new_request_or_approval() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(3 * SYNC_PART_BYTES);
    let total = data.len() as u64;
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;
    let fetch = |offset| repository.download_activation_sync_part(&browser, &id, offset, NOW + 1);

    assert_eq!(fetch(0).await.unwrap().len() as u64, SYNC_PART_BYTES);
    assert_eq!(
        fetch(SYNC_PART_BYTES).await.unwrap().len() as u64,
        SYNC_PART_BYTES
    );
    let before = state(&repository, &browser, NOW + 1).await;
    assert_eq!(
        before.request.unwrap().progress.unwrap().delivered_bytes,
        2 * SYNC_PART_BYTES
    );
    // The part just handed out may be fetched again; a skipped part or an
    // offset that is no part's start is not in order.
    assert!(fetch(SYNC_PART_BYTES).await.is_ok());
    let skipped = sync_part_len(total, 0).unwrap() * 3;
    for offset in [1, skipped, total, total + SYNC_PART_BYTES] {
        assert_eq!(
            refused(fetch(offset).await),
            ActivationRefusal::SyncOutOfOrder,
            "{offset}"
        );
    }

    // The page reloads: asking again resumes the same request, and the fetch
    // starts over from the first part. The active client is asked nothing.
    let resumed = repository
        .request_activation(&browser, NOW + 2)
        .await
        .unwrap();
    assert_eq!(resumed.state, ClientState::ActivationSyncing);
    assert_eq!(resumed.request.unwrap().id, id);
    fetch(0).await.unwrap();
    let restarted = state(&repository, &telegram, NOW + 2).await;
    assert_eq!(restarted.state, ClientState::HandoffSyncing);
    let progress = restarted.request.unwrap().progress.unwrap();
    assert_eq!(progress.delivered_bytes, SYNC_PART_BYTES);
    assert_eq!(progress.uploaded_bytes, total);
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_activation_requests"
        )
        .await,
        1
    );

    // Holding other bytes, or only some of them, does not complete.
    for wrong in [sync_digest(&data[1..]), sync_digest(b"")] {
        assert_eq!(
            refused(
                repository
                    .complete_activation(&browser, &id, &wrong, NOW + 3)
                    .await
            ),
            ActivationRefusal::SyncIncomplete
        );
    }
    assert_eq!(
        refused(
            repository
                .complete_activation(&browser, &id, "not a digest", NOW + 3)
                .await
        ),
        ActivationRefusal::InvalidSyncDigest
    );
    assert_eq!(status_of(&repository, &id).await, "syncing");
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);

    let fetched = download(&repository, &browser, &id, total, NOW + 4).await;
    assert_eq!(fetched, data);
    let digest = sync_digest(&fetched);
    let switched = repository
        .complete_activation(&browser, &id, &digest, NOW + 5)
        .await
        .unwrap();
    assert_eq!(switched.state, ClientState::AuthenticatedActive);
    // A second completion is the same answer, not a second switch.
    let again = repository
        .complete_activation(&browser, &id, &digest, NOW + 6)
        .await
        .unwrap();
    assert_eq!(again, switched);
    assert_eq!(epoch(&repository).await, 2);
}

#[tokio::test]
async fn a_decline_ends_the_request_before_or_after_agreeing() {
    let (repository, telegram, browser) = pair().await;

    let id = ask(&repository, &browser, NOW).await;
    let declined = repository
        .decline_activation(&telegram, &id, NOW + 1)
        .await
        .unwrap();
    assert_eq!(declined.state, ClientState::AuthenticatedActive);
    assert!(declined.may_act);
    let request = declined.request.clone().unwrap();
    assert_eq!(request.status, ActivationStatus::Declined);
    assert_eq!((request.deadline, request.progress), (None, None));
    // A second tap is the same answer.
    assert_eq!(
        repository
            .decline_activation(&telegram, &id, NOW + 2)
            .await
            .unwrap(),
        declined
    );
    assert_eq!(
        refused(repository.approve_activation(&telegram, &id, NOW + 2).await),
        ActivationRefusal::StepRefused
    );
    let told = state(&repository, &browser, NOW + 2).await;
    assert_eq!(told.state, ClientState::ActivationRejected);
    assert_eq!(told.request.unwrap().status, ActivationStatus::Declined);
    assert_eq!(state(&repository, &telegram, NOW + 2).await.request, None);

    // After it agreed and uploaded, taking it back still ends the request,
    // and the uploaded data goes with it.
    let data = payload(SYNC_PART_BYTES + 1);
    let second = uploaded(&repository, &telegram, &browser, &data, NOW + 10).await;
    assert_ne!(second, id);
    assert_eq!(stored_parts(&repository).await, 2);
    let objected = repository
        .decline_activation(&telegram, &second, NOW + 11)
        .await
        .unwrap();
    assert_eq!(objected.state, ClientState::AuthenticatedActive);
    assert_eq!(objected.request.unwrap().status, ActivationStatus::Objected);
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(
        state(&repository, &browser, NOW + 11).await.state,
        ClientState::ActivationObjected
    );
    assert_eq!(
        refused(
            repository
                .download_activation_sync_part(&browser, &second, 0, NOW + 12)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(
        refused(
            repository
                .complete_activation(&browser, &second, &sync_digest(&data), NOW + 12)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);
    assert_eq!(epoch(&repository).await, 1);

    // What was uploaded does not carry over: a fresh request starts again
    // with the active client's answer.
    let third = ask(&repository, &browser, NOW + 20).await;
    assert_ne!(third, second);
    assert_eq!(
        state(&repository, &telegram, NOW + 20).await.state,
        ClientState::ApprovalRequested
    );
}

#[tokio::test]
async fn the_asking_client_cancels_at_any_open_step() {
    let (repository, telegram, browser) = pair().await;

    let id = ask(&repository, &browser, NOW).await;
    let cancelled = repository
        .cancel_activation(&browser, &id, NOW + 1)
        .await
        .unwrap();
    assert_eq!(cancelled.state, ClientState::ActivationCancelled);
    assert_eq!(
        cancelled.request.clone().unwrap().status,
        ActivationStatus::Cancelled
    );
    assert_eq!(
        repository
            .cancel_activation(&browser, &id, NOW + 2)
            .await
            .unwrap(),
        cancelled
    );
    assert_eq!(
        refused(repository.approve_activation(&telegram, &id, NOW + 2).await),
        ActivationRefusal::StepRefused
    );
    assert_eq!(
        state(&repository, &telegram, NOW + 2).await.state,
        ClientState::AuthenticatedActive
    );

    // While the active client uploads.
    let id = ask(&repository, &browser, NOW + 10).await;
    repository
        .approve_activation(&telegram, &id, NOW + 10)
        .await
        .unwrap();
    let data = payload(2 * SYNC_PART_BYTES);
    let part = UploadPartQuery {
        offset: 0,
        total_bytes: data.len() as u64,
    };
    repository
        .upload_activation_sync_part(
            &telegram,
            &id,
            part,
            &data[..SYNC_PART_BYTES as usize],
            NOW + 11,
        )
        .await
        .unwrap();
    repository
        .cancel_activation(&browser, &id, NOW + 12)
        .await
        .unwrap();
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(
        refused(
            repository
                .upload_activation_sync_part(
                    &telegram,
                    &id,
                    UploadPartQuery {
                        offset: SYNC_PART_BYTES,
                        ..part
                    },
                    &data[SYNC_PART_BYTES as usize..],
                    NOW + 13,
                )
                .await
        ),
        ActivationRefusal::StepRefused
    );
    let released = state(&repository, &telegram, NOW + 13).await;
    assert_eq!(released.state, ClientState::AuthenticatedActive);
    assert!(released.may_act);

    // After the upload, and by signing out instead of cancelling.
    let id = uploaded(&repository, &telegram, &browser, &data, NOW + 20).await;
    repository.close_session(&browser, NOW + 21).await.unwrap();
    assert_eq!(status_of(&repository, &id).await, "cancelled");
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(active_clients(&repository).await, [telegram.as_str()]);
    assert_eq!(epoch(&repository).await, 1);
    assert_eq!(
        refused(repository.activation_state(&browser, NOW + 22).await),
        ActivationRefusal::AuthenticationRequired
    );
}

#[tokio::test]
async fn a_newer_request_by_another_client_supersedes_a_pending_one() {
    let (repository, telegram, browser) = pair().await;
    assert!(!sign_in(&repository, "bond", "tablet", "iPad · Discord", NOW, DAY).await);
    let tablet = token("tablet");
    let data = payload(100);

    // Only a request nobody agreed to yet can be replaced: once the active
    // client agrees the transfer is frozen (`a_transfer_in_flight_*`).
    let first = ask(&repository, &browser, NOW).await;
    let second = ask(&repository, &tablet, NOW + 1).await;
    assert_ne!(first, second);
    assert_eq!(status_of(&repository, &first).await, "superseded");
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_activation_requests \
             WHERE status IN ('pending', 'approved', 'syncing')"
        )
        .await,
        1
    );

    let replaced = state(&repository, &browser, NOW + 2).await;
    assert_eq!(replaced.state, ClientState::ActivationSuperseded);
    assert_eq!(replaced.request.unwrap().id, first);
    for step in [
        refused(
            repository
                .cancel_activation(&browser, &first, NOW + 2)
                .await,
        ),
        refused(
            repository
                .complete_activation(&browser, &first, &sync_digest(&data), NOW + 2)
                .await,
        ),
    ] {
        assert_eq!(step, ActivationRefusal::StepRefused);
    }

    // The active client is asked about the newer request only.
    let shown = state(&repository, &telegram, NOW + 2).await;
    assert_eq!(shown.state, ClientState::ApprovalRequested);
    let request = shown.request.unwrap();
    assert_eq!(request.id, second);
    assert_eq!(request.to_label, "iPad · Discord");
    assert_eq!(active_clients(&repository).await, [telegram]);
}

#[tokio::test]
async fn every_open_step_runs_out_and_never_into_a_switch() {
    let (repository, telegram, browser) = pair().await;

    // Nobody answers.
    let id = ask(&repository, &browser, NOW).await;
    assert_eq!(
        state(&repository, &browser, NOW + RESPOND_SECONDS - 1)
            .await
            .state,
        ClientState::ActivationPending
    );
    let late = state(&repository, &browser, NOW + RESPOND_SECONDS).await;
    assert_eq!(late.state, ClientState::ActivationExpired);
    assert_eq!(late.request.unwrap().status, ActivationStatus::Expired);
    assert_eq!(
        refused(
            repository
                .approve_activation(&telegram, &id, NOW + RESPOND_SECONDS)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(
        state(&repository, &telegram, NOW + RESPOND_SECONDS)
            .await
            .state,
        ClientState::AuthenticatedActive
    );

    // The active client agrees and never uploads: its side broke off.
    let start = NOW + 1_000;
    let id = ask(&repository, &browser, start).await;
    let agreed = repository
        .approve_activation(&telegram, &id, start + 10)
        .await
        .unwrap();
    assert_eq!(
        agreed.request.unwrap().deadline,
        Some(start + 10 + UPLOAD_SECONDS)
    );
    let broken = state(&repository, &browser, start + 10 + UPLOAD_SECONDS).await;
    assert_eq!(broken.state, ClientState::ActivationInterrupted);
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    let released = state(&repository, &telegram, start + 10 + UPLOAD_SECONDS).await;
    assert_eq!(released.state, ClientState::AuthenticatedActive);
    assert!(released.may_act);

    // Every part gives the upload its time again; a stalled one breaks off
    // and takes the parts with it.
    let start = NOW + 2_000;
    let id = ask(&repository, &browser, start).await;
    repository
        .approve_activation(&telegram, &id, start)
        .await
        .unwrap();
    let data = payload(3 * SYNC_PART_BYTES);
    let part = |index: u64| {
        let from = (index * SYNC_PART_BYTES) as usize;
        (
            UploadPartQuery {
                offset: index * SYNC_PART_BYTES,
                total_bytes: data.len() as u64,
            },
            &data[from..from + SYNC_PART_BYTES as usize],
        )
    };
    let (query, bytes) = part(0);
    repository
        .upload_activation_sync_part(&telegram, &id, query, bytes, start + 100)
        .await
        .unwrap();
    let (query, bytes) = part(1);
    let second = repository
        .upload_activation_sync_part(&telegram, &id, query, bytes, start + 100 + 110)
        .await
        .unwrap();
    assert_eq!(
        second.request.unwrap().deadline,
        Some(start + 210 + UPLOAD_SECONDS)
    );
    let (query, bytes) = part(2);
    assert_eq!(
        refused(
            repository
                .upload_activation_sync_part(
                    &telegram,
                    &id,
                    query,
                    bytes,
                    start + 210 + UPLOAD_SECONDS
                )
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    assert_eq!(stored_parts(&repository).await, 0);

    // The asking client does not finish fetching in time.
    let start = NOW + 3_000;
    let data = payload(SYNC_PART_BYTES + 5);
    let id = uploaded(&repository, &telegram, &browser, &data, start).await;
    repository
        .download_activation_sync_part(&browser, &id, 0, start + SYNC_SECONDS - 1)
        .await
        .unwrap();
    assert_eq!(
        refused(
            repository
                .complete_activation(&browser, &id, &sync_digest(&data), start + SYNC_SECONDS)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(status_of(&repository, &id).await, "expired");
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(
        state(&repository, &browser, start + SYNC_SECONDS)
            .await
            .state,
        ClientState::ActivationExpired
    );

    assert_eq!(active_clients(&repository).await, [telegram]);
    assert_eq!(epoch(&repository).await, 1);
}

#[tokio::test]
async fn the_active_client_leaving_interrupts_and_leaves_nobody_active() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(50);
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;

    repository.close_session(&telegram, NOW + 1).await.unwrap();
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    assert_eq!(stored_parts(&repository).await, 0);
    assert!(active_clients(&repository).await.is_empty());
    assert_eq!(epoch(&repository).await, 2);

    // The uploaded data does not make the asking client active, and with
    // nobody active there is nobody to ask: it has to sign in again.
    assert_eq!(
        refused(
            repository
                .complete_activation(&browser, &id, &sync_digest(&data), NOW + 2)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    let alone = state(&repository, &browser, NOW + 2).await;
    assert_eq!(alone.state, ClientState::SignInRequired);
    assert_eq!(alone.active_client_label, None);
    assert!(!alone.active && !alone.may_act);
    assert_eq!(
        refused(repository.request_activation(&browser, NOW + 2).await),
        ActivationRefusal::NoActiveClient
    );
    assert!(!can_write(&repository, &browser, NOW + 2).await);

    // The next sign-in is the active client, without a request.
    assert!(sign_in(&repository, "bond", "phone", "Pixel · Chrome", NOW + 3, DAY).await);
    assert_eq!(active_clients(&repository).await, [token("phone")]);
    assert_eq!(epoch(&repository).await, 3);
    let told = state(&repository, &browser, NOW + 3).await;
    assert_eq!(told.state, ClientState::ActivationInterrupted);
    assert_eq!(told.active_client_label.as_deref(), Some("Pixel · Chrome"));
    // And it is the one a fresh request goes to.
    let fresh = ask(&repository, &browser, NOW + 4).await;
    assert_ne!(fresh, id);
    assert_eq!(
        state(&repository, &token("phone"), NOW + 4).await.state,
        ClientState::ApprovalRequested
    );
}

#[tokio::test]
async fn a_session_running_out_ends_its_part_in_a_request() {
    // The active client's session runs out while it is asked.
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mobile", TELEGRAM, NOW, 1_000).await);
    assert!(!sign_in(&repository, "bond", "browser", BROWSER, NOW, DAY).await);
    let (telegram, browser) = (token("mobile"), token("browser"));
    let id = ask(&repository, &browser, NOW + 950).await;
    repository
        .approve_activation(&telegram, &id, NOW + 960)
        .await
        .unwrap();
    let alone = state(&repository, &browser, NOW + 1_000).await;
    assert_eq!(alone.state, ClientState::SignInRequired);
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    assert_eq!(
        refused(repository.activation_state(&telegram, NOW + 1_000).await),
        ActivationRefusal::AuthenticationRequired
    );
    // An expired session is not an active client: the next sign-in on the
    // device that holds the key is.
    let owner = repository
        .restore_session(&browser, NOW + 1_001)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repository
            .open_session_on_device(
                &owner,
                &token("mobile-2"),
                "native:mobile",
                "Pixel · Chrome",
                "",
                None,
                NOW + 1_001,
                NOW + 1_001 + DAY,
            )
            .await
            .unwrap()
    );
    assert_eq!(active_clients(&repository).await, [token("mobile-2")]);

    // The asking client's session runs out while its data waits.
    let repository = self::repository().await;
    assert!(sign_in(&repository, "bond", "mobile", TELEGRAM, NOW, DAY).await);
    assert!(!sign_in(&repository, "bond", "browser", BROWSER, NOW, 1_000).await);
    let id = uploaded(&repository, &telegram, &browser, &payload(9), NOW + 950).await;
    let released = state(&repository, &telegram, NOW + 1_000).await;
    assert_eq!(released.state, ClientState::AuthenticatedActive);
    assert_eq!(released.request, None);
    assert_eq!(status_of(&repository, &id).await, "expired");
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(active_clients(&repository).await, [telegram]);
}

#[tokio::test]
async fn a_request_exists_only_for_its_two_clients() {
    let (repository, telegram, browser) = pair().await;
    assert!(!sign_in(&repository, "bond", "tablet", "iPad · Discord", NOW, DAY).await);
    assert!(sign_in(&repository, "other", "stranger", "Pixel · Chrome", NOW, DAY).await);
    let (tablet, stranger) = (token("tablet"), token("stranger"));
    let data = payload(20);
    let digest = sync_digest(&data);
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;
    let part = UploadPartQuery {
        offset: 0,
        total_bytes: data.len() as u64,
    };
    let now = NOW + 1;

    // A client that is neither side, of this Bond or another, finds nothing.
    for outsider in [&tablet, &stranger] {
        let attempts = [
            refused(repository.cancel_activation(outsider, &id, now).await),
            refused(repository.approve_activation(outsider, &id, now).await),
            refused(repository.decline_activation(outsider, &id, now).await),
            refused(
                repository
                    .upload_activation_sync_part(outsider, &id, part, &data, now)
                    .await,
            ),
            refused(
                repository
                    .download_activation_sync_part(outsider, &id, 0, now)
                    .await,
            ),
            refused(
                repository
                    .complete_activation(outsider, &id, &digest, now)
                    .await,
            ),
        ];
        for attempt in attempts {
            assert_eq!(attempt, ActivationRefusal::RequestNotFound);
        }
    }
    // Each side has its own steps and none of the other's.
    let crossed = [
        refused(repository.approve_activation(&browser, &id, now).await),
        refused(repository.decline_activation(&browser, &id, now).await),
        refused(
            repository
                .upload_activation_sync_part(&browser, &id, part, &data, now)
                .await,
        ),
        refused(repository.cancel_activation(&telegram, &id, now).await),
        refused(
            repository
                .download_activation_sync_part(&telegram, &id, 0, now)
                .await,
        ),
        refused(
            repository
                .complete_activation(&telegram, &id, &digest, now)
                .await,
        ),
    ];
    for attempt in crossed {
        assert_eq!(attempt, ActivationRefusal::RequestNotFound);
    }
    // A guessed or malformed id is no request.
    for guess in [
        "ffffffffffffffffffffffffffffffff",
        "",
        "../sync",
        &id.to_uppercase(),
    ] {
        assert_eq!(
            refused(repository.cancel_activation(&browser, guess, now).await),
            ActivationRefusal::RequestNotFound,
            "{guess}"
        );
    }
    // No session, no step.
    assert_eq!(
        refused(repository.activation_state(&token("nobody"), now).await),
        ActivationRefusal::AuthenticationRequired
    );
    assert_eq!(
        refused(
            repository
                .complete_activation(&token("nobody"), &id, &digest, now)
                .await
        ),
        ActivationRefusal::AuthenticationRequired
    );
    // The active client has nothing to ask for.
    assert_eq!(
        refused(repository.request_activation(&telegram, now).await),
        ActivationRefusal::AlreadyActive
    );

    // None of it moved the request.
    assert_eq!(status_of(&repository, &id).await, "syncing");
    assert_eq!(stored_parts(&repository).await, 1);
    assert_eq!(active_clients(&repository).await.len(), 2);
    // The tablet's own attempt at sign-in was superseded by the browser's.
    let other = state(&repository, &tablet, now).await;
    assert_eq!(other.state, ClientState::ActivationSuperseded);
    assert_ne!(other.request.map(|request| request.id), Some(id));
}

#[tokio::test]
async fn parts_arrive_in_order_and_a_retry_changes_nothing() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(2 * SYNC_PART_BYTES + 3);
    let total_bytes = data.len() as u64;
    let part_bytes = SYNC_PART_BYTES as usize;
    let id = ask(&repository, &browser, NOW).await;
    let send = |offset: u64, total_bytes: u64, bytes: &[u8]| {
        let bytes = bytes.to_vec();
        let (repository, telegram, id) = (&repository, &telegram, &id);
        async move {
            repository
                .upload_activation_sync_part(
                    telegram,
                    id,
                    UploadPartQuery {
                        offset,
                        total_bytes,
                    },
                    &bytes,
                    NOW + 1,
                )
                .await
        }
    };

    // Nothing is uploaded before the active client agreed.
    assert_eq!(
        refused(send(0, total_bytes, &data[..part_bytes]).await),
        ActivationRefusal::StepRefused
    );
    let agreed = repository
        .approve_activation(&telegram, &id, NOW + 1)
        .await
        .unwrap();
    // Agreeing twice is the same answer.
    assert_eq!(
        repository
            .approve_activation(&telegram, &id, NOW + 1)
            .await
            .unwrap(),
        agreed
    );

    assert_eq!(
        refused(send(0, SYNC_MAX_BYTES + 1, &data[..part_bytes]).await),
        ActivationRefusal::SyncTooLarge
    );
    let misplaced = [
        // Not the first part, a part of the wrong size, one past the end.
        send(
            SYNC_PART_BYTES,
            total_bytes,
            &data[part_bytes..2 * part_bytes],
        )
        .await,
        send(0, total_bytes, &data[..part_bytes - 1]).await,
        send(0, total_bytes, &data[..=part_bytes]).await,
        send(7, total_bytes, &data[7..10]).await,
        send(total_bytes, total_bytes, b"").await,
    ];
    for attempt in misplaced {
        assert_eq!(refused(attempt), ActivationRefusal::SyncOutOfOrder);
    }
    assert_eq!(stored_parts(&repository).await, 0);

    let first = send(0, total_bytes, &data[..part_bytes]).await.unwrap();
    // The same part again is a retry; other bytes in its place are not.
    assert_eq!(
        send(0, total_bytes, &data[..part_bytes]).await.unwrap(),
        first
    );
    assert_eq!(
        refused(send(0, total_bytes, &vec![0xff; part_bytes]).await),
        ActivationRefusal::SyncOutOfOrder
    );
    // The size is fixed by the first part.
    assert_eq!(
        refused(
            send(
                SYNC_PART_BYTES,
                total_bytes + 1,
                &data[part_bytes..2 * part_bytes]
            )
            .await
        ),
        ActivationRefusal::SyncOutOfOrder
    );
    // A gap is not the next part.
    assert_eq!(
        refused(send(2 * SYNC_PART_BYTES, total_bytes, &data[2 * part_bytes..]).await),
        ActivationRefusal::SyncOutOfOrder
    );
    send(
        SYNC_PART_BYTES,
        total_bytes,
        &data[part_bytes..2 * part_bytes],
    )
    .await
    .unwrap();
    let whole = send(2 * SYNC_PART_BYTES, total_bytes, &data[2 * part_bytes..])
        .await
        .unwrap();
    assert_eq!(whole.state, ClientState::HandoffSyncing);
    // A retry of the last part after the upload is whole is still a retry.
    assert_eq!(
        send(2 * SYNC_PART_BYTES, total_bytes, &data[2 * part_bytes..])
            .await
            .unwrap(),
        whole
    );
    assert_eq!(
        refused(send(2 * SYNC_PART_BYTES, total_bytes, b"abc").await),
        ActivationRefusal::SyncOutOfOrder
    );
    assert_eq!(stored_parts(&repository).await, 3);

    let fetched = download(&repository, &browser, &id, total_bytes, NOW + 2).await;
    assert_eq!(fetched, data);
    repository
        .complete_activation(&browser, &id, &sync_digest(&fetched), NOW + 3)
        .await
        .unwrap();
    assert_eq!(active_clients(&repository).await, [browser]);
}

#[tokio::test]
async fn a_bond_opens_a_bounded_number_of_requests_an_hour() {
    let (repository, _telegram, browser) = pair().await;
    for attempt in 0..u64::from(REQUESTS_PER_HOUR) {
        let id = ask(&repository, &browser, NOW + attempt).await;
        // Asking again while it is open is the same request, not another.
        assert_eq!(ask(&repository, &browser, NOW + attempt).await, id);
        repository
            .cancel_activation(&browser, &id, NOW + attempt)
            .await
            .unwrap();
    }
    assert_eq!(
        refused(repository.request_activation(&browser, NOW + 100).await),
        ActivationRefusal::RequestLimit
    );
    // The refusal leaves the last outcome in place.
    assert_eq!(
        state(&repository, &browser, NOW + 100).await.state,
        ClientState::ActivationCancelled
    );
    ask(&repository, &browser, NOW + 60 * 60).await;
}

#[tokio::test]
async fn a_request_made_under_an_earlier_epoch_cannot_commit() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(64);
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;
    download(&repository, &browser, &id, 64, NOW).await;

    // The active client changed by some other way since the request was made.
    sqlx::query("UPDATE public_profiles SET session_epoch = session_epoch + 1")
        .execute(&repository.pool)
        .await
        .unwrap();
    assert_eq!(
        refused(
            repository
                .complete_activation(&browser, &id, &sync_digest(&data), NOW + 1)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    assert_eq!(stored_parts(&repository).await, 0);
    assert_eq!(active_clients(&repository).await, [telegram]);
    assert_eq!(
        state(&repository, &browser, NOW + 1).await.state,
        ClientState::ActivationInterrupted
    );
}

#[tokio::test]
async fn only_a_restored_active_session_writes() {
    let (repository, telegram, browser) = pair().await;
    // A verified callback names the owner but is no session.
    let callback = repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: "bond".to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    assert!(matches!(
        repository
            .publish_experience_carry(&callback, 5, 5, NOW)
            .await,
        Err(PublicInfoError::SessionInactive)
    ));
    assert!(can_write(&repository, &telegram, NOW).await);
    assert!(!can_write(&repository, &browser, NOW).await);

    // An authorization restored before the switch does not outlive it.
    let before = repository
        .restore_session(&telegram, NOW)
        .await
        .unwrap()
        .unwrap();
    let id = uploaded(&repository, &telegram, &browser, b"", NOW).await;
    repository
        .complete_activation(&browser, &id, &sync_digest(b""), NOW)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .publish_experience_carry(&before, 9, 9, NOW)
            .await,
        Err(PublicInfoError::SessionInactive)
    ));
    assert!(can_write(&repository, &browser, NOW).await);
    let profile = repository
        .restore_session(&browser, NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(profile.profile.experience.bond_xp, 1);
}

#[tokio::test]
async fn signing_in_again_on_the_same_client_keeps_its_place() {
    let (repository, telegram, browser) = pair().await;
    let owner = repository
        .restore_session(&telegram, NOW)
        .await
        .unwrap()
        .unwrap();
    let open = |name: &'static str, label: &'static str, previous: Option<String>| {
        let (repository, owner) = (&repository, &owner);
        async move {
            repository
                .open_session_on_device(
                    owner,
                    &token(name),
                    if name.starts_with("browser") {
                        "native:browser"
                    } else {
                        "native:mobile"
                    },
                    label,
                    "",
                    previous.as_deref(),
                    NOW + 1,
                    NOW + DAY,
                )
                .await
                .unwrap()
        }
    };

    // The active client signs in again: its old session is closed first, so
    // it is still the active one.
    assert!(open("mobile-2", TELEGRAM, Some(telegram.clone())).await);
    assert_eq!(active_clients(&repository).await, [token("mobile-2")]);
    assert_eq!(
        refused(repository.activation_state(&telegram, NOW + 1).await),
        ActivationRefusal::AuthenticationRequired
    );
    // An inactive client signing in again stays inactive.
    assert!(!open("browser-2", BROWSER, Some(browser.clone())).await);
    assert_eq!(active_clients(&repository).await, [token("mobile-2")]);
    assert_eq!(
        count(&repository, "SELECT COUNT(*) FROM product_sessions").await,
        2
    );

    // Presenting another Bond's session closes nothing of theirs.
    assert!(sign_in(&repository, "other", "stranger", "Pixel · Chrome", NOW, DAY).await);
    assert!(!open("browser-3", BROWSER, Some(token("stranger"))).await);
    assert_eq!(
        state(&repository, &token("stranger"), NOW + 1).await.state,
        ClientState::AuthenticatedActive
    );

    // A label a person cannot read as one line is not a label.
    assert!(matches!(
        repository
            .open_session(
                &owner,
                &token("bad"),
                "iPhone\nSafari",
                "",
                None,
                NOW,
                NOW + DAY
            )
            .await,
        Err(PublicInfoError::InvalidSession)
    ));
}

const STORE_BEFORE_ACTIVATION: &str = "
CREATE TABLE public_profiles (
    issuer TEXT NOT NULL COLLATE BINARY CHECK (length(issuer) > 0),
    subject TEXT NOT NULL COLLATE BINARY CHECK (length(subject) BETWEEN 1 AND 255),
    profile_id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    pub_dress TEXT COLLATE BINARY,
    last_auth_time INTEGER NOT NULL CHECK (last_auth_time >= 0),
    bond_xp INTEGER NOT NULL DEFAULT 0 CHECK (bond_xp BETWEEN 0 AND 1000000000),
    avaia_xp INTEGER NOT NULL DEFAULT 0 CHECK (avaia_xp BETWEEN 0 AND 1000000000),
    PRIMARY KEY (issuer, subject)
) STRICT;
CREATE TABLE product_sessions (
    token_hash TEXT PRIMARY KEY NOT NULL COLLATE BINARY CHECK (length(token_hash) BETWEEN 32 AND 128),
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    profile_id TEXT NOT NULL COLLATE BINARY,
    created_at INTEGER NOT NULL CHECK (created_at >= 0),
    expires_at INTEGER NOT NULL CHECK (expires_at > created_at),
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;
CREATE INDEX product_sessions_by_owner ON product_sessions (issuer, subject);
";

#[tokio::test]
async fn a_store_from_before_activation_keeps_every_session_and_one_active() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("product.sqlite").display()
    );
    let old = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true),
        )
        .await
        .unwrap();
    sqlx::raw_sql(STORE_BEFORE_ACTIVATION)
        .execute(&old)
        .await
        .unwrap();
    for (subject, profile) in [("bond", "profile-1"), ("other", "profile-2")] {
        sqlx::query(
            "INSERT INTO public_profiles (issuer, subject, profile_id, last_auth_time) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(ISSUER)
        .bind(subject)
        .bind(profile)
        .bind(NOW as i64)
        .execute(&old)
        .await
        .unwrap();
    }
    for (name, subject, profile, created_at) in [
        ("older", "bond", "profile-1", NOW),
        ("newer", "bond", "profile-1", NOW + 50),
        ("only", "other", "profile-2", NOW + 10),
    ] {
        sqlx::query(
            "INSERT INTO product_sessions \
             (token_hash, issuer, subject, profile_id, created_at, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(token(name))
        .bind(ISSUER)
        .bind(subject)
        .bind(profile)
        .bind(created_at as i64)
        .bind((created_at + DAY) as i64)
        .execute(&old)
        .await
        .unwrap();
    }
    old.close().await;

    let repository = PublicInfoRepository::connect(&url).await.unwrap();
    let mut active = active_clients(&repository).await;
    active.sort();
    assert_eq!(active, [token("newer"), token("only")]);
    assert_eq!(
        count(&repository, "SELECT COUNT(*) FROM product_sessions").await,
        3
    );
    assert_eq!(
        state(&repository, &token("older"), NOW + 60).await.state,
        ClientState::ActiveElsewhere
    );
    // The upgraded store runs a handoff like a new one.
    let (newer, older) = (token("newer"), token("older"));
    // Hosted approval keeps the original session active across reopen.
    let id = ask(&repository, &older, NOW + 60).await;
    repository
        .approve_activation(&newer, &id, NOW + 61)
        .await
        .unwrap();
    assert!(can_write(&repository, &older, NOW + 61).await);
    repository.pool.close().await;

    // Opening it again changes nothing.
    let reopened = PublicInfoRepository::connect(&url).await.unwrap();
    let mut active = active_clients(&reopened).await;
    active.sort();
    assert_eq!(active, [token("newer"), token("older"), token("only")]);
    // Every Bond of the earlier store is served by the hosted device.
    assert_eq!(
        count(
            &reopened,
            "SELECT COUNT(*) FROM public_profiles WHERE active_device = 'hosted'"
        )
        .await,
        2
    );
}

/// Signs `name` in as the owner's Telegram chat: a client that keeps no
/// device state.
/// Signs a Telegram chat in as the login host does: it never asks the
/// active client by itself.
async fn sign_in_chat(
    repository: &PublicInfoRepository,
    subject: &str,
    name: &str,
    now: u64,
) -> bool {
    let owner = repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: subject.to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    let mut transaction = repository.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let active = super::super::open_session_in(
        &mut transaction,
        &owner,
        &super::super::NewSession {
            token_hash: &token(name),
            device: nilxone_api::activation::HOSTED_DEVICE,
            client_label: "Telegram · Chat",
            client_place: "",
            asks: false,
        },
        None,
        now as i64,
        (now + DAY) as i64,
    )
    .await
    .unwrap();
    transaction.commit().await.unwrap();
    active
}

async fn chat(repository: &PublicInfoRepository, name: &str, now: u64) -> bool {
    let active = sign_in_chat(repository, "bond", name, now).await;
    sqlx::query(
        "INSERT INTO telegram_chat_sessions (workload_subject, actor_id, token_hash) \
         VALUES ('bot', 42, ?)",
    )
    .bind(token(name))
    .execute(&repository.pool)
    .await
    .unwrap();
    active
}

async fn park(
    repository: &PublicInfoRepository,
    token: &str,
    data: &[u8],
    now: u64,
) -> ActivationState {
    let total_bytes = data.len() as u64;
    let mut offset = 0;
    loop {
        let len = sync_part_len(total_bytes, offset).unwrap();
        let end = offset + len;
        let answer = repository
            .park_part(
                token,
                UploadPartQuery {
                    offset,
                    total_bytes,
                },
                &data[offset as usize..end as usize],
                now,
            )
            .await
            .unwrap();
        offset = end;
        if offset == total_bytes {
            return answer;
        }
    }
}

async fn fetch_parked(
    repository: &PublicInfoRepository,
    token: &str,
    total: u64,
    now: u64,
) -> Vec<u8> {
    let mut data = Vec::new();
    let mut offset = 0;
    while let Some(len) = sync_part_len(total, offset) {
        data.extend(
            repository
                .download_parked_part(token, offset, now)
                .await
                .unwrap(),
        );
        offset += len;
        if offset >= total {
            break;
        }
    }
    data
}

async fn parked_rows(repository: &PublicInfoRepository) -> (i64, i64) {
    (
        count(repository, "SELECT count(*) FROM product_parked_payloads").await,
        count(
            repository,
            "SELECT count(*) FROM product_parked_payload_parts",
        )
        .await,
    )
}

#[tokio::test]
async fn the_active_client_parks_before_it_signs_out_and_the_next_one_applies_it() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(SYNC_PART_BYTES + 1_000);
    // Only the active client that keeps its state parks.
    assert_eq!(
        refused(
            repository
                .park_part(
                    &browser,
                    UploadPartQuery {
                        offset: 0,
                        total_bytes: 1
                    },
                    &[1],
                    NOW
                )
                .await
        ),
        ActivationRefusal::StepRefused
    );
    let parked = park(&repository, &telegram, &data, NOW + 1).await;
    let view = parked.parked.unwrap();
    assert_eq!(view.total_bytes, data.len() as u64);
    assert_eq!(view.digest, sync_digest(&data));
    assert_eq!(parked_rows(&repository).await, (1, 2));
    assert_eq!(
        count(&repository, "SELECT count(*) FROM product_parking_parts").await,
        0,
        "the staging copy is gone once it is whole"
    );
    let last = UploadPartQuery {
        offset: SYNC_PART_BYTES,
        total_bytes: data.len() as u64,
    };
    let tail = &data[SYNC_PART_BYTES as usize..];
    let replay = repository
        .park_part(&telegram, last, tail, NOW + 2)
        .await
        .unwrap();
    assert_eq!(replay.parked, Some(view.clone()));
    let mut changed = tail.to_vec();
    changed[0] ^= 1;
    assert_eq!(
        refused(
            repository
                .park_part(&telegram, last, &changed, NOW + 2)
                .await
        ),
        ActivationRefusal::SyncOutOfOrder
    );
    // It signs out; the browser is not active and cannot fetch.
    repository.close_session(&telegram, NOW + 2).await.unwrap();
    assert_eq!(
        refused(repository.download_parked_part(&browser, 0, NOW + 2).await),
        ActivationRefusal::StepRefused
    );
    assert!(state(&repository, &browser, NOW + 2).await.parked.is_none());
    // The next sign-in is active and finds the parked data to apply.
    assert!(sign_in(&repository, "bond", "phone", BROWSER, NOW + 3, DAY).await);
    let phone = token("phone");
    let view = state(&repository, &phone, NOW + 3).await.parked.unwrap();
    assert_eq!(
        fetch_parked(&repository, &phone, view.total_bytes, NOW + 4).await,
        data
    );
    assert_eq!(
        refused(
            repository
                .acknowledge_parked(&phone, &"0".repeat(64), NOW + 5)
                .await
        ),
        ActivationRefusal::SyncIncomplete
    );
    assert_eq!(
        parked_rows(&repository).await,
        (1, 2),
        "a wrong digest deletes nothing"
    );
    let applied = repository
        .acknowledge_parked(&phone, &view.digest, NOW + 5)
        .await
        .unwrap();
    assert!(applied.parked.is_none());
    assert_eq!(parked_rows(&repository).await, (0, 0));
    // Again only answers the state.
    assert!(
        repository
            .acknowledge_parked(&phone, &view.digest, NOW + 6)
            .await
            .unwrap()
            .parked
            .is_none()
    );
    assert_eq!(
        refused(repository.download_parked_part(&phone, 0, NOW + 6).await),
        ActivationRefusal::ParkedNotFound
    );
}

/// Parks `data` for the owner of "bond" as the chat's data once was.
async fn seed_parked(repository: &PublicInfoRepository, data: &[u8]) {
    seed_parked_for(repository, "bond", data).await;
}

async fn seed_parked_for(repository: &PublicInfoRepository, subject: &str, data: &[u8]) {
    sqlx::query(
        "INSERT INTO product_parked_payloads (issuer, subject, total, digest, parked_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(ISSUER)
    .bind(subject)
    .bind(data.len() as i64)
    .bind(sync_digest(data))
    .bind(NOW as i64)
    .execute(&repository.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO product_parked_payload_parts (issuer, subject, part_offset, data) \
         VALUES (?, ?, 0, ?)",
    )
    .bind(ISSUER)
    .bind(subject)
    .bind(data)
    .execute(&repository.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_device_takes_activity_back_from_the_chat_and_applies_what_was_parked() {
    let repository = repository().await;
    // The chat is the active client and its data is parked; the web client
    // signs in after it.
    assert!(chat(&repository, "chat", NOW).await);
    assert!(!sign_in(&repository, "bond", "web", BROWSER, NOW, DAY).await);
    let (web, chat) = (token("web"), token("chat"));
    let data = payload(2_000);
    seed_parked(&repository, &data).await;
    assert_eq!(
        active_clients(&repository).await,
        std::slice::from_ref(&chat)
    );
    // The chat itself never sees parked data: it has nowhere to apply it.
    assert!(state(&repository, &chat, NOW + 2).await.parked.is_none());
    assert_eq!(
        refused(repository.download_parked_part(&chat, 0, NOW + 2).await),
        ActivationRefusal::StepRefused
    );
    // The web client asks back. The chat's agreement is the switch: its
    // data is parked already, so nothing is uploaded or fetched.
    let back = ask(&repository, &web, NOW + 3).await;
    let shown = repository
        .telegram_chat_activation_state("bot", 42, NOW + 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.state, ClientState::ApprovalRequested);
    assert_eq!(shown.request.unwrap().id, back);
    assert!(
        repository
            .telegram_chat_activation_state("bot", 43, NOW + 3)
            .await
            .unwrap()
            .is_none(),
        "another sender has no chat session here"
    );
    let answered = repository
        .answer_telegram_chat_activation("bot", 42, &back, true, NOW + 4)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answered.state, ClientState::ActiveElsewhere);
    assert_eq!(status_of(&repository, &back).await, "completed");
    assert_eq!(
        active_clients(&repository).await,
        std::slice::from_ref(&web)
    );
    // Active again, the web client fetches the parked data, applies it over
    // its own and acknowledges; only then is it deleted.
    let view = state(&repository, &web, NOW + 5).await.parked.unwrap();
    assert_eq!(view.digest, sync_digest(&data));
    assert_eq!(
        fetch_parked(&repository, &web, view.total_bytes, NOW + 5).await,
        data
    );
    assert_eq!(parked_rows(&repository).await, (1, 1));
    repository
        .acknowledge_parked(&web, &view.digest, NOW + 6)
        .await
        .unwrap();
    assert_eq!(parked_rows(&repository).await, (0, 0));
}

#[tokio::test]
async fn an_upgrade_cancels_open_requests_from_the_chat_and_drops_the_column() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("upgrade.sqlite").display()
    );
    let before = PublicInfoRepository::connect(&url).await.unwrap();
    // The old runtime's shape: the column that retired.
    sqlx::query(
        "ALTER TABLE product_activation_requests \
         ADD COLUMN requester_keeps_state INTEGER NOT NULL DEFAULT 1",
    )
    .execute(&before.pool)
    .await
    .unwrap();
    // A: a request the chat made, nobody answered yet.
    assert!(sign_in(&before, "a", "a-web", BROWSER, NOW, DAY).await);
    assert!(!sign_in(&before, "a", "a-chat", TELEGRAM, NOW, DAY).await);
    let pending = ask(&before, &token("a-chat"), NOW).await;
    // B: the same, the browser agreed and uploaded one part of two.
    assert!(sign_in(&before, "b", "b-web", BROWSER, NOW, DAY).await);
    assert!(!sign_in(&before, "b", "b-chat", TELEGRAM, NOW, DAY).await);
    let approved = ask(&before, &token("b-chat"), NOW).await;
    before
        .approve_activation(&token("b-web"), &approved, NOW + 1)
        .await
        .unwrap();
    let data = payload(SYNC_PART_BYTES + 10);
    let first = UploadPartQuery {
        offset: 0,
        total_bytes: data.len() as u64,
    };
    before
        .upload_activation_sync_part(
            &token("b-web"),
            &approved,
            first,
            &data[..SYNC_PART_BYTES as usize],
            NOW + 2,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE product_activation_requests SET requester_keeps_state = 0")
        .execute(&before.pool)
        .await
        .unwrap();
    // C: a browser asks an active client that keeps its own state; it is not
    // from the chat and stays.
    assert!(sign_in(&before, "c", "c-web", BROWSER, NOW, DAY).await);
    assert!(!sign_in(&before, "c", "c-phone", BROWSER, NOW, DAY).await);
    let kept = ask(&before, &token("c-phone"), NOW + 1).await;
    // D: parked data stays.
    assert!(sign_in(&before, "d", "d-web", BROWSER, NOW, DAY).await);
    seed_parked_for(&before, "d", &payload(100)).await;
    drop(before);

    let after = PublicInfoRepository::connect(&url).await.unwrap();
    assert_eq!(status_of(&after, &pending).await, "cancelled");
    assert_eq!(status_of(&after, &approved).await, "cancelled");
    assert_eq!(status_of(&after, &kept).await, "pending");
    assert_eq!(
        count(&after, "SELECT count(*) FROM product_activation_sync").await,
        0,
        "the half upload is deleted"
    );
    assert_eq!(
        count(&after, "SELECT count(*) FROM product_parked_payloads").await,
        1,
        "parked data stays"
    );
    assert_eq!(
        count(
            &after,
            "SELECT count(*) FROM pragma_table_info('product_activation_requests') \
             WHERE name = 'requester_keeps_state'",
        )
        .await,
        0,
        "the column is gone"
    );
    // Nothing the old runtime started can hand activity to a chat now.
    assert_eq!(
        refused(
            after
                .approve_activation(&token("a-web"), &pending, NOW + 3)
                .await
        ),
        ActivationRefusal::StepRefused
    );
    // Opening again finds nothing left to do.
    drop(after);
    PublicInfoRepository::connect(&url).await.unwrap();
}

async fn sign_in_from(
    repository: &PublicInfoRepository,
    name: &str,
    label: &str,
    place: &str,
    now: u64,
) -> bool {
    let owner = repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: "bond".to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    repository
        .open_session_for_test(
            &owner,
            &token(name),
            !name.starts_with("telegram"),
            label,
            place,
            None,
            now,
            now + DAY,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn an_unanswered_sign_in_is_shown_to_the_active_client_until_dismissed() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mac", BROWSER, NOW, DAY).await);
    let mac = token("mac");
    // Signing in elsewhere asks the active client at once, with the place.
    assert!(!sign_in_from(&repository, "phone", "Android · Chrome", "Lviv, UA", NOW).await);
    let phone = token("phone");
    let asking = state(&repository, &phone, NOW).await;
    assert_eq!(asking.state, ClientState::ActivationPending);
    let shown = state(&repository, &mac, NOW + 1).await;
    assert_eq!(shown.state, ClientState::ApprovalRequested);
    let request = shown.request.unwrap();
    assert_eq!(request.to_label, "Android · Chrome");
    assert_eq!(request.to_place.as_deref(), Some("Lviv, UA"));
    assert_eq!(request.deadline, Some(NOW + RESPOND_SECONDS));
    assert_eq!(RESPOND_SECONDS, 15 * 60);
    assert_eq!(shown.missed_attempt, None);

    // Fifteen minutes and nobody answered: the next look shows the attempt.
    let later = NOW + RESPOND_SECONDS;
    let shown = state(&repository, &mac, later).await;
    assert_eq!(shown.state, ClientState::AuthenticatedActive);
    let missed = shown.missed_attempt.unwrap();
    assert_eq!(missed.id, request.id);
    assert_eq!(missed.label, "Android · Chrome");
    assert_eq!(missed.place.as_deref(), Some("Lviv, UA"));
    assert_eq!(missed.attempted_at, NOW);
    assert_eq!(
        state(&repository, &phone, later).await.state,
        ClientState::ActivationExpired
    );
    // Only the active client is told.
    assert_eq!(state(&repository, &phone, later).await.missed_attempt, None);
    // It stays, also after the active client signs in again.
    assert!(
        state(&repository, &mac, later + 60)
            .await
            .missed_attempt
            .is_some()
    );

    // "It was me": gone, and again only answers the state.
    let dismissed = repository
        .dismiss_missed_attempt(&mac, &missed.id, later + 61)
        .await
        .unwrap();
    assert_eq!(dismissed.missed_attempt, None);
    assert!(
        repository
            .dismiss_missed_attempt(&mac, &missed.id, later + 62)
            .await
            .unwrap()
            .missed_attempt
            .is_none()
    );
    assert_eq!(
        refused(
            repository
                .dismiss_missed_attempt(&mac, "not-an-id", later + 62)
                .await
        ),
        ActivationRefusal::RequestNotFound
    );
}

#[tokio::test]
async fn an_answered_or_withdrawn_sign_in_is_not_a_missed_attempt() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mac", BROWSER, NOW, DAY).await);
    let mac = token("mac");
    assert!(!sign_in_from(&repository, "phone", "Android · Chrome", "", NOW).await);
    let id = state(&repository, &mac, NOW).await.request.unwrap().id;
    let declined = repository
        .decline_activation(&mac, &id, NOW + 1)
        .await
        .unwrap();
    assert_eq!(declined.missed_attempt, None);
    // The asking client signs out before anyone answered.
    assert!(!sign_in_from(&repository, "tablet", "iPad · Safari", "", NOW + 2).await);
    repository
        .close_session(&token("tablet"), NOW + 3)
        .await
        .unwrap();
    let later = state(&repository, &mac, NOW + 2 * RESPOND_SECONDS).await;
    assert_eq!(later.missed_attempt, None);
    assert_eq!(later.request, None);
}

#[tokio::test]
async fn a_chat_that_is_active_hears_the_attempt_and_that_nobody_answered() {
    use nilxone_api::bot_notifications::NotificationKind;
    let repository = repository().await;
    assert!(chat(&repository, "chat", NOW).await);
    assert!(!sign_in_from(&repository, "mac", BROWSER, "Kyiv, UA", NOW + 1).await);
    let pulled = repository
        .pull_bot_notifications("bot", 10, NOW + 2)
        .await
        .unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].kind, NotificationKind::ActivationRequested);
    assert_eq!(pulled[0].label.as_deref(), Some(BROWSER));
    assert_eq!(pulled[0].place.as_deref(), Some("Kyiv, UA"));
    let id = pulled[0].request_id.clone().unwrap();
    repository
        .acknowledge_bot_notifications("bot", &[pulled[0].id])
        .await
        .unwrap();
    // The bot's pull is the read that finds the request ran out.
    let pulled = repository
        .pull_bot_notifications("bot", 10, NOW + 1 + RESPOND_SECONDS)
        .await
        .unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].kind, NotificationKind::SignInAttemptMissed);
    assert_eq!(pulled[0].label.as_deref(), Some(BROWSER));
    assert_eq!(pulled[0].place.as_deref(), Some("Kyiv, UA"));
    assert_eq!(pulled[0].request_id.as_deref(), Some(id.as_str()));
    // A chat keeps no missed-attempt row: the bot told it.
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM product_missed_sign_ins")
        .fetch_one(&repository.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_password_change_ends_every_session_once() {
    use crate::aiaiaiai_sign_in::SecurityEvent;
    use nilxone_api::security_events::SecurityEventKind;
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mac", BROWSER, NOW, DAY).await);
    assert!(!sign_in_from(&repository, "phone", "Android · Chrome", "", NOW).await);
    assert!(sign_in(&repository, "other", "stranger", "Pixel · Chrome", NOW, DAY).await);
    let later = NOW + RESPOND_SECONDS;
    assert!(
        state(&repository, &token("mac"), later)
            .await
            .missed_attempt
            .is_some()
    );
    let event = SecurityEvent {
        issuer: ISSUER.into(),
        subject: "bond".into(),
        jti: "evt-1".into(),
        kind: SecurityEventKind::PasswordChanged,
        issued_at: later,
    };
    assert!(
        repository
            .apply_security_event(&event, later + 1)
            .await
            .unwrap()
    );
    for name in ["mac", "phone"] {
        assert_eq!(
            refused(repository.activation_state(&token(name), later + 1).await),
            ActivationRefusal::AuthenticationRequired
        );
    }
    // Another person's session stays.
    assert!(
        state(&repository, &token("stranger"), later + 1)
            .await
            .active
    );
    // A redelivery acts once: a session opened since stays.
    assert!(sign_in(&repository, "bond", "mac", BROWSER, later + 2, DAY).await);
    assert!(
        !repository
            .apply_security_event(&event, later + 3)
            .await
            .unwrap()
    );
    let fresh = state(&repository, &token("mac"), later + 3).await;
    assert!(fresh.active);
    assert_eq!(fresh.missed_attempt, None);
}

/// What a Bond write by the client behind `token` answers.
async fn write_outcome(
    repository: &PublicInfoRepository,
    token: &str,
    now: u64,
) -> Result<(), PublicInfoError> {
    let owner = repository
        .restore_session(token, now)
        .await
        .unwrap()
        .unwrap();
    repository
        .publish_experience_carry(&owner, 1, 1, now)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn a_transfer_in_flight_freezes_every_write() {
    let (repository, telegram, browser) = pair().await;
    assert!(write_outcome(&repository, &telegram, NOW).await.is_ok());

    // A request nobody answered yet freezes nothing.
    let id = ask(&repository, &browser, NOW).await;
    assert!(write_outcome(&repository, &telegram, NOW).await.is_ok());

    // From the approval on, the active client is frozen out; an inactive
    // one stays inactive.
    repository
        .approve_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    assert!(matches!(
        write_outcome(&repository, &telegram, NOW).await,
        Err(PublicInfoError::ActivationFrozen)
    ));
    assert!(matches!(
        write_outcome(&repository, &browser, NOW).await,
        Err(PublicInfoError::SessionInactive)
    ));
    upload(&repository, &telegram, &id, b"data", NOW).await;
    assert!(matches!(
        write_outcome(&repository, &telegram, NOW).await,
        Err(PublicInfoError::ActivationFrozen)
    ));

    // Taking the agreement back ends the request and the freeze.
    repository
        .decline_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    assert_eq!(status_of(&repository, &id).await, "objected");
    assert!(write_outcome(&repository, &telegram, NOW).await.is_ok());
}

#[tokio::test]
async fn the_asking_client_leaving_ends_the_freeze() {
    let (repository, telegram, browser) = pair().await;
    let id = uploaded(&repository, &telegram, &browser, b"data", NOW).await;
    assert!(matches!(
        write_outcome(&repository, &telegram, NOW).await,
        Err(PublicInfoError::ActivationFrozen)
    ));
    repository
        .cancel_activation(&browser, &id, NOW)
        .await
        .unwrap();
    assert!(write_outcome(&repository, &telegram, NOW).await.is_ok());
}

#[tokio::test]
async fn a_lapsed_step_no_longer_freezes_before_any_read_settles_it() {
    let (repository, telegram, browser) = pair().await;
    let id = ask(&repository, &browser, NOW).await;
    repository
        .approve_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    // The active client never uploads: no read ran, so the request is still
    // `approved`, yet its step ran out.
    let late = NOW + UPLOAD_SECONDS + 1;
    assert_eq!(status_of(&repository, &id).await, "approved");
    assert!(write_outcome(&repository, &telegram, late).await.is_ok());

    // One second before the deadline it still freezes.
    let (repository, telegram, browser) = pair().await;
    let id = ask(&repository, &browser, NOW).await;
    repository
        .approve_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    assert!(matches!(
        write_outcome(&repository, &telegram, NOW + UPLOAD_SECONDS - 1).await,
        Err(PublicInfoError::ActivationFrozen)
    ));
    // At the exact deadline the freeze has ended, without a prior read.
    assert!(
        write_outcome(&repository, &telegram, NOW + UPLOAD_SECONDS)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn signing_in_during_a_freeze_neither_asks_nor_takes_over() {
    let (repository, telegram, browser) = pair().await;
    let data = payload(10);
    let id = uploaded(&repository, &telegram, &browser, &data, NOW).await;
    let before = epoch(&repository).await;

    // Another client signs in while the transfer is in flight: it stays
    // inactive and does not supersede the request.
    assert!(!sign_in(&repository, "bond", "tablet", "iPad · Safari", NOW + 1, DAY).await);
    let tablet = token("tablet");
    assert_eq!(status_of(&repository, &id).await, "syncing");
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_activation_requests"
        )
        .await,
        1
    );
    assert_eq!(
        active_clients(&repository).await,
        std::slice::from_ref(&telegram)
    );
    assert_eq!(epoch(&repository).await, before);

    // Asking by hand is refused the same way, and the transfer is untouched.
    assert_eq!(
        refused(repository.request_activation(&tablet, NOW + 1).await),
        ActivationRefusal::ActivationFrozen
    );
    assert_eq!(status_of(&repository, &id).await, "syncing");
    assert_eq!(state(&repository, &tablet, NOW + 1).await.request, None);

    // The transfer completes as if nothing had signed in.
    let fetched = download(&repository, &browser, &id, 10, NOW + 2).await;
    repository
        .complete_activation(&browser, &id, &sync_digest(&fetched), NOW + 2)
        .await
        .unwrap();
    assert_eq!(
        active_clients(&repository).await,
        std::slice::from_ref(&browser)
    );

    // Once it ended, the tablet may ask.
    let asked = repository
        .request_activation(&tablet, NOW + 3)
        .await
        .unwrap();
    assert_eq!(asked.state, ClientState::ActivationPending);
}

/// Attaches `subject` and returns it, so a test can name the device that
/// holds the key before any client signs in.
async fn attach(
    repository: &PublicInfoRepository,
    subject: &str,
) -> super::super::AuthenticatedProfile {
    repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: subject.to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap()
}

async fn hold_key(repository: &PublicInfoRepository, device: &str) {
    sqlx::query("UPDATE public_profiles SET active_device = ?")
        .bind(device)
        .execute(&repository.pool)
        .await
        .unwrap();
}

async fn sign_in_on(
    repository: &PublicInfoRepository,
    owner: &super::super::AuthenticatedProfile,
    name: &str,
    device: &str,
    now: u64,
) -> bool {
    repository
        .open_session_on_device(owner, &token(name), device, name, "", None, now, now + DAY)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_bond_is_served_by_the_hosted_device_unless_it_says_otherwise() {
    let repository = repository().await;
    let owner = attach(&repository, "bond").await;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT active_device FROM public_profiles")
            .fetch_one(&repository.pool)
            .await
            .unwrap(),
        "hosted"
    );
    // With the hosted device holding the key, a hosted sign-in is the active
    // client, as before.
    assert!(sign_in_on(&repository, &owner, "chat", "hosted", NOW).await);
}

#[tokio::test]
async fn no_active_session_does_not_hand_activity_to_a_device_without_the_key() {
    let repository = repository().await;
    let owner = attach(&repository, "bond").await;
    hold_key(&repository, "native:phone").await;

    // Nobody is active and the key is on the phone: a hosted sign-in, even
    // with a valid password, is inactive.
    assert!(!sign_in_on(&repository, &owner, "browser", "hosted", NOW).await);
    let browser = token("browser");
    assert!(active_clients(&repository).await.is_empty());
    assert_eq!(epoch(&repository).await, 0);
    assert_eq!(
        state(&repository, &browser, NOW).await.state,
        ClientState::SignInRequired
    );
    assert_eq!(
        refused(repository.request_activation(&browser, NOW).await),
        ActivationRefusal::NoActiveClient
    );
    assert!(!can_write(&repository, &browser, NOW).await);

    // Another native device is no better than the hosted one.
    assert!(!sign_in_on(&repository, &owner, "tablet", "native:tablet", NOW).await);
    assert!(active_clients(&repository).await.is_empty());

    // The device that holds the key signs in: it is the active client.
    assert!(sign_in_on(&repository, &owner, "phone", "native:phone", NOW + 1).await);
    assert_eq!(active_clients(&repository).await, [token("phone")]);
    assert_eq!(epoch(&repository).await, 1);
    assert!(can_write(&repository, &token("phone"), NOW + 1).await);
}

#[tokio::test]
async fn signing_out_of_the_key_device_leaves_the_key_where_it_is() {
    let repository = repository().await;
    let owner = attach(&repository, "bond").await;
    hold_key(&repository, "native:phone").await;
    assert!(sign_in_on(&repository, &owner, "phone", "native:phone", NOW).await);
    repository
        .close_session(&token("phone"), NOW + 1)
        .await
        .unwrap();
    assert!(active_clients(&repository).await.is_empty());

    // A password sign-in on the hosted device cannot take what the phone holds.
    assert!(!sign_in_on(&repository, &owner, "browser", "hosted", NOW + 2).await);
    assert!(active_clients(&repository).await.is_empty());
    assert_eq!(
        state(&repository, &token("browser"), NOW + 2).await.state,
        ClientState::SignInRequired
    );

    // The phone signing in again is the active client, and the browser can
    // then ask it as usual.
    assert!(sign_in_on(&repository, &owner, "phone-again", "native:phone", NOW + 3).await);
    let asked = repository
        .request_activation(&token("browser"), NOW + 3)
        .await
        .unwrap();
    assert_eq!(asked.state, ClientState::ActivationPending);
}

#[tokio::test]
async fn requester_expiry_settles_freeze_on_write() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "mobile", TELEGRAM, NOW, DAY).await);
    assert!(!sign_in(&repository, "bond", "browser", BROWSER, NOW, 10).await);
    let telegram = token("mobile");
    let browser = token("browser");
    let id = ask(&repository, &browser, NOW).await;
    repository
        .approve_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    assert!(
        write_outcome(&repository, &telegram, NOW + 10)
            .await
            .is_ok()
    );
    assert_eq!(status_of(&repository, &id).await, "expired");
}

#[tokio::test]
async fn independent_parking_mutations_are_frozen() {
    let (repository, telegram, browser) = pair().await;
    park(&repository, &telegram, b"original", NOW).await;
    let id = ask(&repository, &browser, NOW).await;
    repository
        .approve_activation(&telegram, &id, NOW)
        .await
        .unwrap();
    assert_eq!(
        refused(
            repository
                .park_part(
                    &telegram,
                    UploadPartQuery {
                        offset: 0,
                        total_bytes: 3,
                    },
                    b"new",
                    NOW,
                )
                .await
        ),
        ActivationRefusal::ActivationFrozen
    );
    assert_eq!(
        refused(
            repository
                .acknowledge_parked(&telegram, &sync_digest(b"original"), NOW)
                .await
        ),
        ActivationRefusal::ActivationFrozen
    );
    assert_eq!(
        fetch_parked(&repository, &telegram, 8, NOW).await,
        b"original"
    );
}

#[tokio::test]
async fn only_a_well_formed_device_opens_a_session() {
    let repository = repository().await;
    let owner = attach(&repository, "bond").await;
    for device in [
        "",
        "native:",
        "native:Phone",
        "native:ph one",
        "Hosted",
        "laptop",
        &format!("native:{}", "a".repeat(65)),
    ] {
        let result = repository
            .open_session_on_device(&owner, &token("x"), device, "", "", None, NOW, NOW + DAY)
            .await;
        assert!(
            matches!(result, Err(PublicInfoError::InvalidSession)),
            "{device:?}"
        );
    }
    assert!(sign_in_on(&repository, &owner, "ok", "hosted", NOW).await);
    assert_eq!(
        count(&repository, "SELECT COUNT(*) FROM product_sessions").await,
        1
    );
}

#[tokio::test]
async fn hosted_clients_need_one_approval_and_keep_the_epoch() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "telegram", TELEGRAM, NOW, DAY).await);
    let after_first = epoch(&repository).await;
    assert!(
        !sign_in(
            &repository,
            "bond",
            "telegram-app",
            "Telegram · Mini App",
            NOW,
            DAY
        )
        .await
    );
    let applicant = token("telegram-app");
    assert!(!can_write(&repository, &applicant, NOW).await);
    let id = ask(&repository, &applicant, NOW).await;
    assert!(
        repository
            .approve_activation(&applicant, &id, NOW)
            .await
            .is_err()
    );
    repository
        .approve_activation(&token("telegram"), &id, NOW)
        .await
        .unwrap();
    assert!(can_write(&repository, &applicant, NOW).await);
    admit_browser(&repository).await;
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_sessions WHERE active = 1"
        )
        .await,
        3
    );
    // Admission does not move signing authority.
    assert_eq!(epoch(&repository).await, after_first);
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_activation_requests"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &repository,
            "SELECT COUNT(*) FROM product_login_requests WHERE status = 'admitted'"
        )
        .await,
        2
    );
    for name in ["telegram", "telegram-app", "telegram-web"] {
        assert_eq!(
            state(&repository, &token(name), NOW).await.state,
            ClientState::AuthenticatedActive
        );
    }
    // One leaving while others stay active moves no device either.
    let owner = repository
        .restore_session(&token("telegram"), NOW)
        .await
        .unwrap()
        .unwrap();
    repository
        .close_session(&token("telegram-web"), NOW + 1)
        .await
        .unwrap();
    assert_eq!(epoch(&repository).await, after_first);
    assert!(
        repository
            .publish_experience_carry(&owner, 1, 1, NOW + 1)
            .await
            .is_ok()
    );
    // The last one leaving does.
    repository
        .close_session(&token("telegram-app"), NOW + 2)
        .await
        .unwrap();
    repository
        .close_session(&token("telegram"), NOW + 3)
        .await
        .unwrap();
    assert_eq!(epoch(&repository).await, after_first + 1);
}

async fn login_status(repository: &PublicInfoRepository, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM product_login_requests WHERE id = ?")
        .bind(id)
        .fetch_one(&repository.pool)
        .await
        .unwrap()
}

/// The chat active, and a browser waiting for its login approval.
async fn waiting_browser() -> (PublicInfoRepository, String, String, String) {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "telegram", TELEGRAM, NOW, DAY).await);
    assert!(
        !sign_in(
            &repository,
            "bond",
            "telegram-web",
            "Mac · Safari",
            NOW,
            DAY
        )
        .await
    );
    let (chat, web) = (token("telegram"), token("telegram-web"));
    let id = ask(&repository, &web, NOW).await;
    (repository, chat, web, id)
}

#[tokio::test]
async fn a_login_is_not_a_transfer_and_takes_no_activation_slot() {
    let (repository, chat, web, id) = waiting_browser().await;
    // Asking again is the same request.
    assert_eq!(ask(&repository, &web, NOW + 1).await, id);
    let asked = state(&repository, &chat, NOW).await.request.unwrap();
    assert_eq!(asked.kind, ActivationKind::Login);
    assert_eq!(asked.progress, None);

    // A device may ask beside it: neither supersedes the other.
    assert!(!sign_in(&repository, "bond", "phone", "Pixel · App", NOW, DAY).await);
    let phone = ask(&repository, &token("phone"), NOW).await;
    assert_eq!(login_status(&repository, &id).await, "pending");
    let shown = state(&repository, &chat, NOW).await.request.unwrap();
    assert_eq!(
        (shown.kind, shown.id),
        (ActivationKind::Device, phone.clone())
    );

    let answer = repository
        .approve_activation(&chat, &id, NOW)
        .await
        .unwrap();
    assert_eq!(answer.state, ClientState::AuthenticatedActive);
    assert_eq!(answer.request, None);
    // A second tap is not an error.
    repository
        .approve_activation(&chat, &id, NOW)
        .await
        .unwrap();
    // Admitted, it is one of the hosted clients that answer for the phone.
    let admitted = state(&repository, &web, NOW).await;
    assert_eq!(admitted.state, ClientState::ApprovalRequested);
    assert_eq!(
        admitted.request.map(|request| request.id),
        Some(phone.clone())
    );
    assert_eq!(status_of(&repository, &phone).await, "pending");
}

#[tokio::test]
async fn a_waiting_login_cannot_admit_itself_and_every_ending_grants_nothing() {
    let (repository, chat, web, id) = waiting_browser().await;
    assert_eq!(
        refused(repository.approve_activation(&web, &id, NOW).await),
        ActivationRefusal::RequestNotFound
    );
    let answer = repository
        .decline_activation(&chat, &id, NOW)
        .await
        .unwrap();
    assert_eq!(answer.state, ClientState::AuthenticatedActive);
    assert_eq!(
        state(&repository, &web, NOW).await.state,
        ClientState::ActivationRejected
    );
    assert_eq!(
        refused(repository.approve_activation(&chat, &id, NOW).await),
        ActivationRefusal::StepRefused
    );

    let id = ask(&repository, &web, NOW + 1).await;
    repository
        .cancel_activation(&web, &id, NOW + 1)
        .await
        .unwrap();
    assert_eq!(login_status(&repository, &id).await, "cancelled");

    let id = ask(&repository, &web, NOW + 2).await;
    let late = NOW + 2 + RESPOND_SECONDS;
    assert_eq!(
        state(&repository, &web, late).await.state,
        ClientState::ActivationExpired
    );
    assert_eq!(
        refused(repository.approve_activation(&chat, &id, late).await),
        ActivationRefusal::StepRefused
    );

    // The last approver leaving voids it.
    let id = ask(&repository, &web, late).await;
    repository.close_session(&chat, late).await.unwrap();
    assert_eq!(
        state(&repository, &web, late).await.state,
        ClientState::SignInRequired
    );
    assert_eq!(login_status(&repository, &id).await, "interrupted");
    assert_eq!(active_clients(&repository).await, Vec::<String>::new());
}

#[tokio::test]
async fn an_agreed_transfer_voids_waiting_logins_and_takes_no_new_one() {
    let (repository, chat, web, login) = waiting_browser().await;
    assert!(!sign_in(&repository, "bond", "phone", "Pixel · App", NOW, DAY).await);
    let phone = ask(&repository, &token("phone"), NOW).await;
    repository
        .approve_activation(&chat, &phone, NOW)
        .await
        .unwrap();
    // The chat keeps no device state: its agreement switched at once, or the
    // request is in flight. Either way the login grants nothing.
    assert!(
        repository
            .approve_activation(&chat, &login, NOW)
            .await
            .is_err()
    );
    assert!(!can_write(&repository, &web, NOW).await);
}

#[tokio::test]
async fn signing_in_again_on_an_active_browser_keeps_it_active() {
    let (repository, chat, web, id) = waiting_browser().await;
    repository
        .approve_activation(&chat, &id, NOW)
        .await
        .unwrap();
    let before = epoch(&repository).await;
    let owner = repository
        .restore_session(&web, NOW)
        .await
        .unwrap()
        .unwrap();
    let again = token("telegram-web-again");
    assert!(
        repository
            .open_session_for_test(
                &owner,
                &again,
                false,
                "Mac · Safari",
                "",
                Some(&web),
                NOW + 1,
                NOW + DAY,
            )
            .await
            .unwrap()
    );
    assert_eq!(epoch(&repository).await, before);
    assert_eq!(
        state(&repository, &again, NOW + 1).await.state,
        ClientState::AuthenticatedActive
    );
    assert!(can_write(&repository, &chat, NOW + 1).await);
}

#[tokio::test]
async fn a_native_device_asks_and_a_hosted_sign_in_does_not_join_it() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "telegram", TELEGRAM, NOW, DAY).await);
    admit_browser(&repository).await;
    // A native device does not hold the key: it is inactive and may ask.
    assert!(!sign_in(&repository, "bond", "phone", "Pixel · App", NOW, DAY).await);
    let id = ask(&repository, &token("phone"), NOW).await;
    assert_eq!(
        state(&repository, &token("telegram"), NOW)
            .await
            .request
            .map(|r| r.id),
        Some(id.clone())
    );
    // Its device holds the key from now on: hosted sign-ins no longer join.
    sqlx::query("UPDATE public_profiles SET active_device = 'native:phone'")
        .execute(&repository.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE product_sessions SET active = 0 WHERE device = 'hosted'")
        .execute(&repository.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE product_sessions SET active = 1 WHERE token_hash = ?")
        .bind(token("phone"))
        .execute(&repository.pool)
        .await
        .unwrap();
    assert!(
        !sign_in(
            &repository,
            "bond",
            "telegram-again",
            TELEGRAM,
            NOW + 1,
            DAY
        )
        .await
    );
    assert_eq!(active_clients(&repository).await, [token("phone")]);
}

async fn admit_browser(repository: &PublicInfoRepository) {
    assert!(!sign_in(repository, "bond", "telegram-web", "Mac · Safari", NOW, DAY).await);
    let applicant = token("telegram-web");
    assert!(!can_write(repository, &applicant, NOW).await);
    let id = ask(repository, &applicant, NOW).await;
    assert!(
        repository
            .approve_activation(&applicant, &id, NOW)
            .await
            .is_err()
    );
    repository
        .approve_activation(&token("telegram"), &id, NOW)
        .await
        .unwrap();
    assert!(can_write(repository, &applicant, NOW).await);
}

async fn bond_with_two_hosted_clients_and_a_phone() -> PublicInfoRepository {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "telegram", TELEGRAM, NOW, DAY).await);
    admit_browser(&repository).await;
    assert!(!sign_in(&repository, "bond", "phone", "Pixel · App", NOW, DAY).await);
    repository
}

async fn active_device(repository: &PublicInfoRepository) -> String {
    sqlx::query_scalar("SELECT active_device FROM public_profiles")
        .fetch_one(&repository.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn any_hosted_session_answers_and_the_key_moves_with_the_switch() {
    let repository = bond_with_two_hosted_clients_and_a_phone().await;
    let (chat, web, phone) = (token("telegram"), token("telegram-web"), token("phone"));
    let id = ask(&repository, &phone, NOW).await;
    // Both hosted sessions are the same client: each is asked, either answers.
    for session in [&chat, &web] {
        assert_eq!(
            state(&repository, session, NOW).await.request.map(|r| r.id),
            Some(id.clone())
        );
    }
    // A hosted session keeps no state of its own: its agreement is the switch.
    repository.approve_activation(&web, &id, NOW).await.unwrap();
    assert_eq!(status_of(&repository, &id).await, "completed");
    // The device moved with the switch: the phone holds the key, no hosted
    // session is active.
    assert_eq!(
        active_clients(&repository).await,
        std::slice::from_ref(&phone)
    );
    assert_eq!(
        active_device(&repository).await,
        format!("native:{}", "phone")
    );

    // With the phone gone, a hosted sign-in has no key to ride on.
    repository.close_session(&phone, NOW + 2).await.unwrap();
    assert!(
        !sign_in(
            &repository,
            "bond",
            "telegram-again",
            TELEGRAM,
            NOW + 3,
            DAY
        )
        .await
    );
    assert!(active_clients(&repository).await.is_empty());
    assert_eq!(
        state(&repository, &token("telegram-again"), NOW + 3)
            .await
            .state,
        ClientState::SignInRequired
    );
}

#[tokio::test]
async fn a_hosted_session_leaving_hands_the_request_to_the_one_that_stays() {
    let repository = bond_with_two_hosted_clients_and_a_phone().await;
    let (chat, web, phone) = (token("telegram"), token("telegram-web"), token("phone"));
    let id = ask(&repository, &phone, NOW).await;
    repository.close_session(&chat, NOW + 1).await.unwrap();
    // The request survives and the other hosted session carries it on.
    assert_eq!(status_of(&repository, &id).await, "pending");
    assert_eq!(
        state(&repository, &web, NOW + 1)
            .await
            .request
            .map(|request| request.id),
        Some(id.clone())
    );
    // The last hosted session leaving ends it.
    repository.close_session(&web, NOW + 2).await.unwrap();
    assert_eq!(status_of(&repository, &id).await, "interrupted");
    assert_eq!(active_device(&repository).await, "hosted");
}

#[tokio::test]
async fn an_approver_that_ran_out_is_replaced_by_a_live_hosted_session() {
    let repository = repository().await;
    assert!(sign_in(&repository, "bond", "telegram", TELEGRAM, NOW, 100).await);
    admit_browser(&repository).await;
    assert!(!sign_in(&repository, "bond", "phone", "Pixel · App", NOW, DAY).await);
    let id = ask(&repository, &token("phone"), NOW).await;
    // The chat session ran out; the web session still answers.
    let seen = state(&repository, &token("telegram-web"), NOW + 101).await;
    assert_eq!(seen.request.map(|r| r.id), Some(id.clone()));
    assert_eq!(status_of(&repository, &id).await, "pending");
    repository
        .approve_activation(&token("telegram-web"), &id, NOW + 101)
        .await
        .unwrap();
}

/// The test double of the signing authority: both devices sign the record's
/// digest bytes, and every call is kept.
struct RecordingAuthority {
    seen: std::sync::Mutex<Vec<DeviceTransition>>,
    down: bool,
}

impl TransitionSigner for RecordingAuthority {
    fn sign(
        &self,
        transition: &DeviceTransition,
    ) -> Result<Option<TransitionSignatures>, AuthorityDown> {
        if self.down {
            return Err(AuthorityDown);
        }
        self.seen.lock().unwrap().push(transition.clone());
        Ok(Some(TransitionSignatures {
            sig_prev: vec![1; 4],
            sig_next: vec![2; 4],
        }))
    }
}

async fn run_handoff_to_phone(repository: &PublicInfoRepository, now: u64) -> Result<(), String> {
    let (web, phone) = (token("telegram-web"), token("phone"));
    let id = ask(repository, &phone, now).await;
    repository
        .approve_activation(&web, &id, now)
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

async fn transition_rows(
    repository: &PublicInfoRepository,
) -> Vec<(i64, String, String, Option<Vec<u8>>, Option<Vec<u8>>)> {
    sqlx::query_as(
        "SELECT seq, prev_device, next_device, sig_prev, sig_next \
         FROM product_device_transitions ORDER BY seq",
    )
    .fetch_all(&repository.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_completing_switch_commits_a_signed_transition() {
    let authority = std::sync::Arc::new(RecordingAuthority {
        seen: std::sync::Mutex::new(Vec::new()),
        down: false,
    });
    let repository = bond_with_two_hosted_clients_and_a_phone()
        .await
        .with_transition_signer(authority.clone());
    run_handoff_to_phone(&repository, NOW).await.unwrap();
    let rows = transition_rows(&repository).await;
    assert_eq!(rows.len(), 1);
    let (seq, prev, next, sig_prev, sig_next) = &rows[0];
    assert_eq!((*seq, prev.as_str()), (1, "hosted"));
    assert!(next.starts_with("native:"));
    assert_eq!(sig_prev.as_deref(), Some(&[1u8; 4][..]));
    assert_eq!(sig_next.as_deref(), Some(&[2u8; 4][..]));
    let seen = authority.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].seq, 1);
    assert_eq!(seen[0].activation_digest.len(), 64);
}

#[tokio::test]
async fn without_a_signing_authority_the_transition_is_recorded_unsigned() {
    let repository = bond_with_two_hosted_clients_and_a_phone().await;
    run_handoff_to_phone(&repository, NOW).await.unwrap();
    let rows = transition_rows(&repository).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].3.as_ref(), rows[0].4.as_ref()), (None, None));
}

#[tokio::test]
async fn a_down_authority_rolls_the_switch_back() {
    let repository = bond_with_two_hosted_clients_and_a_phone()
        .await
        .with_transition_signer(std::sync::Arc::new(RecordingAuthority {
            seen: std::sync::Mutex::new(Vec::new()),
            down: true,
        }));
    assert!(run_handoff_to_phone(&repository, NOW).await.is_err());
    assert!(transition_rows(&repository).await.is_empty());
    // Nothing moved: the key is still on the hosted device.
    assert_eq!(active_device(&repository).await, "hosted");
}
