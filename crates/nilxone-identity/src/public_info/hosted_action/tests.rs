// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use std::cell::Cell;

use super::*;
use crate::aiaiaiai_sign_in::VerifiedSignIn;

const ISSUER: &str = "https://auth.aiaiaiai.org";
const NOW: u64 = 1_800_000_000;
const DAY: u64 = 24 * 60 * 60;
const ACTION: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn token(name: &str) -> String {
    format!("{name:=<64}")
}

/// The test double of the signing service: signs the digest it is given and
/// counts the calls.
struct CountingSigner {
    calls: Cell<u32>,
    down: bool,
}

impl CountingSigner {
    fn new() -> Self {
        Self {
            calls: Cell::new(0),
            down: false,
        }
    }
}

impl HostedSigner for CountingSigner {
    fn sign(&self, _: &str, _: &str, digest: &[u8; 32]) -> Result<Vec<u8>, SignerDown> {
        if self.down {
            return Err(SignerDown);
        }
        self.calls.set(self.calls.get() + 1);
        Ok(digest.to_vec())
    }
}

async fn sign_in(
    repository: &PublicInfoRepository,
    subject: &str,
    name: &str,
    native: bool,
) -> AuthenticatedProfile {
    let owner = repository
        .attach(&VerifiedSignIn {
            issuer: ISSUER.to_owned(),
            subject: subject.to_owned(),
            pub_dress: None,
            auth_time: NOW,
        })
        .await
        .unwrap();
    repository
        .open_session_for_test(&owner, &token(name), native, name, "", None, NOW, NOW + DAY)
        .await
        .unwrap();
    repository
        .restore_session(&token(name), NOW)
        .await
        .unwrap()
        .unwrap()
}

async fn repository() -> PublicInfoRepository {
    PublicInfoRepository::connect("sqlite::memory:")
        .await
        .unwrap()
}

#[tokio::test]
async fn a_duplicate_from_two_hosted_clients_signs_once() {
    let repository = repository().await;
    let chat = sign_in(&repository, "bond", "telegram", false).await;
    let web = sign_in(&repository, "bond", "hosted-web", false).await;
    let request = repository
        .activation_state(&token("hosted-web"), NOW)
        .await
        .unwrap()
        .request
        .unwrap();
    repository
        .approve_activation(&token("telegram"), &request.id, NOW)
        .await
        .unwrap();
    let signer = CountingSigner::new();
    let first = repository
        .submit_hosted_action(&chat, ACTION, b"do it", &signer, NOW)
        .await
        .unwrap();
    let second = repository
        .submit_hosted_action(&web, ACTION, b"do it", &signer, NOW + 1)
        .await
        .unwrap();
    assert!(!first.repeated);
    assert!(second.repeated);
    assert_eq!(first.signature, second.signature);
    assert_eq!(signer.calls.get(), 1);
}

#[tokio::test]
async fn an_action_id_does_not_serve_another_payload() {
    let repository = repository().await;
    let chat = sign_in(&repository, "bond", "telegram", false).await;
    let signer = CountingSigner::new();
    repository
        .submit_hosted_action(&chat, ACTION, b"one", &signer, NOW)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .submit_hosted_action(&chat, ACTION, b"two", &signer, NOW)
            .await,
        Err(PublicInfoError::ActionIdReused)
    ));
    let next = repository
        .submit_hosted_action(&chat, OTHER, b"two", &signer, NOW)
        .await
        .unwrap();
    assert!(!next.repeated);
    assert_eq!(signer.calls.get(), 2);
}

#[tokio::test]
async fn malformed_actions_sign_nothing() {
    let repository = repository().await;
    let chat = sign_in(&repository, "bond", "telegram", false).await;
    let signer = CountingSigner::new();
    for (id, payload) in [
        ("short", &b"x"[..]),
        ("0123456789ABCDEF0123456789ABCDEF", b"x"),
        (ACTION, b""),
    ] {
        assert!(matches!(
            repository
                .submit_hosted_action(&chat, id, payload, &signer, NOW)
                .await,
            Err(PublicInfoError::InvalidAction)
        ));
    }
    let big = vec![1u8; MAX_ACTION_PAYLOAD_BYTES + 1];
    assert!(matches!(
        repository
            .submit_hosted_action(&chat, ACTION, &big, &signer, NOW)
            .await,
        Err(PublicInfoError::InvalidAction)
    ));
    assert_eq!(signer.calls.get(), 0);
}

#[tokio::test]
async fn an_expired_session_signs_nothing() {
    let repository = repository().await;
    let chat = sign_in(&repository, "bond", "telegram", false).await;
    let signer = CountingSigner::new();
    assert!(matches!(
        repository
            .submit_hosted_action(&chat, ACTION, b"x", &signer, NOW + DAY + 1)
            .await,
        Err(PublicInfoError::SessionInactive)
    ));
    assert_eq!(signer.calls.get(), 0);
}

#[tokio::test]
async fn a_down_signer_leaves_no_outcome_and_a_retry_signs() {
    let repository = repository().await;
    let chat = sign_in(&repository, "bond", "telegram", false).await;
    let down = CountingSigner {
        calls: Cell::new(0),
        down: true,
    };
    assert!(matches!(
        repository
            .submit_hosted_action(&chat, ACTION, b"x", &down, NOW)
            .await,
        Err(PublicInfoError::SignerUnavailable)
    ));
    let up = CountingSigner::new();
    let done = repository
        .submit_hosted_action(&chat, ACTION, b"x", &up, NOW + 1)
        .await
        .unwrap();
    assert!(!done.repeated);
    assert_eq!(up.calls.get(), 1);
}

#[tokio::test]
async fn bonds_do_not_share_action_ids() {
    let repository = repository().await;
    let one = sign_in(&repository, "one", "telegram", false).await;
    let two = sign_in(&repository, "two", "telegram-2", false).await;
    let signer = CountingSigner::new();
    for owner in [&one, &two] {
        let outcome = repository
            .submit_hosted_action(owner, ACTION, b"x", &signer, NOW)
            .await
            .unwrap();
        assert!(!outcome.repeated);
    }
    assert_eq!(signer.calls.get(), 2);
}
