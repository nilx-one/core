// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! The one-time experience incentive for the first *additional* external
//! provider a human Bond connects after registration (`nilx-one/0x1`
//! `documents/04-identity.md`, "First additional provider award").
//!
//! Core decides eligibility; the host reads and writes storage. The host
//! loads an [`AwardSnapshot`] in the transaction that stored the new binding,
//! asks [`decide_first_provider_award`], and on [`AwardDecision::Claim`]
//! records the claim in that same transaction, under a uniqueness constraint
//! on the real account, so a concurrent second link cannot claim twice.
//!
//! The amount is not decided yet: this module has no amount and grants
//! nothing. A host must not credit experience until an approved amount and
//! the Identity receipt contract exist. The reward never touches `BondChain`,
//! `level`, `bnd` or Prism.

use crate::provider_binding::{LinkDecision, ProviderType};

/// What storage holds for one verified binding transition, keyed by the real
/// account rather than its rotating `pub_dress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwardSnapshot {
    /// The decision Core gave for the link that was just carried out.
    pub link: LinkDecision,
    /// The provider type that was just connected.
    pub provider: ProviderType,
    /// The external provider that supplied the registration proof, or `None`
    /// when the account registered natively (`pub_dress` + password).
    pub registration_provider: Option<ProviderType>,
    /// Whether this account ever held this provider type before, including
    /// bindings since removed.
    pub provider_type_seen_before: bool,
    /// Whether the account has already claimed the award, with any provider.
    pub claimed: bool,
}

/// Core's answer to "does this binding earn the first-provider award".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwardDecision {
    /// Record the claim for this account and provider type.
    Claim,
    /// The account claimed the award before.
    AlreadyClaimed,
    /// Nothing new was bound: a login, a repeat authorization or a refused link.
    NoNewBinding,
    /// The provider supplied the registration proof; it is not additional.
    RegistrationProvider,
    /// The account held this provider type before: a relink or reconnect.
    Reconnect,
}

impl AwardDecision {
    /// Returns the binding-safe outcome code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Claim => "claim",
            Self::AlreadyClaimed => "already_claimed",
            Self::NoNewBinding => "no_new_binding",
            Self::RegistrationProvider => "registration_provider",
            Self::Reconnect => "reconnect",
        }
    }
}

/// Decides whether a just-carried-out binding earns the one-time award.
///
/// Only a fresh insert ([`LinkDecision::Insert`]) is a binding transition.
/// Passwords, email and passkeys are not provider types, so they can never
/// reach this function as a link.
#[must_use]
pub fn decide_first_provider_award(snapshot: AwardSnapshot) -> AwardDecision {
    if !matches!(snapshot.link, LinkDecision::Insert) {
        return AwardDecision::NoNewBinding;
    }
    if snapshot.claimed {
        return AwardDecision::AlreadyClaimed;
    }
    if let Some(registration) = snapshot.registration_provider
        && registration == snapshot.provider
    {
        return AwardDecision::RegistrationProvider;
    }
    if snapshot.provider_type_seen_before {
        return AwardDecision::Reconnect;
    }
    AwardDecision::Claim
}

#[cfg(test)]
mod tests;
