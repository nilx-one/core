// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn fresh(provider: ProviderType) -> AwardSnapshot {
    AwardSnapshot {
        link: LinkDecision::Insert,
        provider,
        registration_provider: None,
        provider_type_seen_before: false,
        claimed: false,
    }
}

#[test]
fn the_first_extra_provider_after_native_registration_claims() {
    assert_eq!(
        decide_first_provider_award(fresh(ProviderType::Telegram)),
        AwardDecision::Claim
    );
}

#[test]
fn the_first_extra_provider_after_provider_registration_claims() {
    let snapshot = AwardSnapshot {
        registration_provider: Some(ProviderType::Telegram),
        ..fresh(ProviderType::Discord)
    };
    assert_eq!(decide_first_provider_award(snapshot), AwardDecision::Claim);
}

#[test]
fn the_registration_provider_is_not_additional() {
    let snapshot = AwardSnapshot {
        registration_provider: Some(ProviderType::Discord),
        ..fresh(ProviderType::Discord)
    };
    assert_eq!(
        decide_first_provider_award(snapshot),
        AwardDecision::RegistrationProvider
    );
}

#[test]
fn a_second_extra_provider_never_claims_again() {
    let snapshot = AwardSnapshot {
        claimed: true,
        ..fresh(ProviderType::Github)
    };
    assert_eq!(
        decide_first_provider_award(snapshot),
        AwardDecision::AlreadyClaimed
    );
}

#[test]
fn unlink_and_relink_is_a_reconnect() {
    // Unlinked before claiming, e.g. the claim transaction was lost: a
    // relink of the same type still does not count as additional.
    let snapshot = AwardSnapshot {
        provider_type_seen_before: true,
        ..fresh(ProviderType::Telegram)
    };
    assert_eq!(
        decide_first_provider_award(snapshot),
        AwardDecision::Reconnect
    );
    // After a claim, removal and relink stay claimed.
    let claimed = AwardSnapshot {
        provider_type_seen_before: true,
        claimed: true,
        ..fresh(ProviderType::Telegram)
    };
    assert_eq!(
        decide_first_provider_award(claimed),
        AwardDecision::AlreadyClaimed
    );
}

#[test]
fn logins_repeats_and_refused_links_bind_nothing() {
    for link in [
        LinkDecision::AlreadyLinked,
        LinkDecision::ProviderAlreadyLinked,
        LinkDecision::ProviderTypeAlreadyLinked,
        LinkDecision::IdentityMissing,
    ] {
        let snapshot = AwardSnapshot {
            link,
            ..fresh(ProviderType::Telegram)
        };
        assert_eq!(
            decide_first_provider_award(snapshot),
            AwardDecision::NoNewBinding,
            "{link:?}"
        );
    }
}

#[test]
fn of_two_racing_links_only_the_one_that_sees_no_claim_claims() {
    // The host serializes both in transactions; the second reads the first's
    // committed claim.
    let first = fresh(ProviderType::Discord);
    let second = AwardSnapshot {
        claimed: true,
        ..fresh(ProviderType::Github)
    };
    assert_eq!(decide_first_provider_award(first), AwardDecision::Claim);
    assert_eq!(
        decide_first_provider_award(second),
        AwardDecision::AlreadyClaimed
    );
}

#[test]
fn codes_are_stable() {
    let codes = [
        AwardDecision::Claim,
        AwardDecision::AlreadyClaimed,
        AwardDecision::NoNewBinding,
        AwardDecision::RegistrationProvider,
        AwardDecision::Reconnect,
    ]
    .map(AwardDecision::code);
    assert_eq!(
        codes,
        [
            "claim",
            "already_claimed",
            "no_new_binding",
            "registration_provider",
            "reconnect"
        ]
    );
}
