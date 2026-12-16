// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! What a text client (Telegram, Discord, a command line) can read and do,
//! capability by capability (core #123).
//!
//! The manifest is the coverage matrix: for every Core product capability it
//! says whether a text client can read it and act on it today, through which
//! route, from which Core projection, and under which authority. A capability
//! is `supported` only when a real route returns Core-owned state; one without
//! a route is `missing`, never a placeholder; one a text client must not have
//! is `denied`, with the reason. A client checks the manifest version and
//! shows an explicit incompatibility for anything it does not know.
//!
//! The manifest grants nothing: every route still authenticates the provider
//! sender, resolves the chat's product session and enforces Single Active
//! Client on its own.

use serde::Serialize;

use crate::bot_login::{
    CHAT_ACTIVATION_ANSWER_PATH, CHAT_ACTIVATION_PATH, CHAT_AVATAR_PATH, CHAT_LOCATION_PATH,
    CHAT_PROFILE_PATH, CHAT_WALK_PATH,
};

/// Version of the manifest's shape and vocabulary. Adding a capability or a
/// support state, or changing one's meaning, raises it.
pub const TEXT_CAPABILITIES_VERSION: u32 = 1;

/// Whether a text client has one direction (read or act) of a capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Support {
    /// A route serves Core-owned state or a Core-authorized action.
    Supported {
        /// The route.
        route: &'static str,
        /// The `section` of the profile route, where it selects one.
        #[serde(skip_serializing_if = "Option::is_none")]
        section: Option<&'static str>,
    },
    /// Core owns this, but no text route exposes it yet.
    Missing,
    /// A text client must not have this.
    Denied {
        /// Why, as a stable code.
        reason: DenialReason,
    },
    /// The capability has no such direction.
    NotApplicable,
}

/// Why a direction is denied to text clients.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    /// Needs the Bond's active signing device (`sk_bond`); a chat message,
    /// button or provider authentication is not a signature.
    SigningDeviceRequired,
    /// Belongs to the operator, not to any product client.
    OperatorOnly,
}

/// Who may use a supported direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    /// The chat's own product session, active or not.
    Session,
    /// The chat's product session while it is the active client.
    ActiveSession,
    /// Public data any client may read.
    Public,
}

/// One row of the coverage matrix.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Capability {
    /// Stable capability id.
    pub id: &'static str,
    /// The Core projection or contract that owns the state.
    pub core: &'static str,
    /// Who may use it.
    pub authority: Authority,
    /// Reading the state.
    pub read: Support,
    /// Changing the state.
    pub act: Support,
}

/// The manifest a text client reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct TextCapabilities {
    /// [`TEXT_CAPABILITIES_VERSION`].
    pub version: u32,
    /// Every capability, in a stable order.
    pub capabilities: &'static [Capability],
}

const fn route(route: &'static str) -> Support {
    Support::Supported {
        route,
        section: None,
    }
}

const fn profile(section: &'static str) -> Support {
    Support::Supported {
        route: CHAT_PROFILE_PATH,
        section: Some(section),
    }
}

const CAPABILITIES: &[Capability] = &[
    Capability {
        id: "bond.profile",
        core: "public_profile",
        authority: Authority::Session,
        read: profile("bond"),
        act: Support::Missing,
    },
    Capability {
        id: "bond.progression",
        core: "experience",
        authority: Authority::Session,
        read: profile("bond"),
        act: Support::NotApplicable,
    },
    Capability {
        id: "bond.search",
        core: "pub_dress",
        authority: Authority::Public,
        read: Support::Missing,
        act: Support::NotApplicable,
    },
    Capability {
        id: "bond.location",
        core: "bond_location",
        authority: Authority::ActiveSession,
        read: Support::Missing,
        act: route(CHAT_LOCATION_PATH),
    },
    Capability {
        id: "session.activation",
        core: "client_activation",
        authority: Authority::Session,
        read: route(CHAT_ACTIVATION_PATH),
        act: route(CHAT_ACTIVATION_ANSWER_PATH),
    },
    Capability {
        id: "avaia.profile",
        core: "avaia_state",
        authority: Authority::Session,
        read: profile("avaia"),
        act: Support::NotApplicable,
    },
    Capability {
        id: "avaia.model",
        core: "avatar_model",
        authority: Authority::ActiveSession,
        read: profile("avaia"),
        act: route(CHAT_AVATAR_PATH),
    },
    Capability {
        id: "avaia.needs",
        core: "avaia_life",
        authority: Authority::Session,
        read: Support::Missing,
        act: Support::Missing,
    },
    Capability {
        id: "avaia.walk",
        core: "hosted_avaia_walk",
        authority: Authority::ActiveSession,
        read: route(CHAT_WALK_PATH),
        act: route(CHAT_WALK_PATH),
    },
    Capability {
        id: "wallet.seeds",
        core: "seeds_ledger",
        authority: Authority::Session,
        read: profile("wallet"),
        act: Support::Missing,
    },
    Capability {
        id: "inventory.containers",
        core: "inventory_wire",
        authority: Authority::Session,
        read: Support::Missing,
        act: Support::Missing,
    },
    Capability {
        id: "subscription.status",
        core: "subscription_clock",
        authority: Authority::Session,
        read: profile("subscription"),
        act: Support::Missing,
    },
    Capability {
        id: "business.membership",
        core: "business_membership",
        authority: Authority::Session,
        read: profile("memberships"),
        act: Support::Missing,
    },
    Capability {
        id: "xping.job",
        core: "xping_engine",
        authority: Authority::ActiveSession,
        read: Support::Missing,
        act: Support::Missing,
    },
    Capability {
        id: "bond_chain.commitment",
        core: "bond_chain",
        authority: Authority::ActiveSession,
        read: Support::Missing,
        act: Support::Denied {
            reason: DenialReason::SigningDeviceRequired,
        },
    },
    Capability {
        id: "walk.routes",
        core: "walk_routes",
        authority: Authority::Session,
        read: Support::Missing,
        act: Support::Denied {
            reason: DenialReason::OperatorOnly,
        },
    },
];

/// The current manifest.
pub const TEXT_CAPABILITIES: TextCapabilities = TextCapabilities {
    version: TEXT_CAPABILITIES_VERSION,
    capabilities: CAPABILITIES,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn the_manifest_matches_its_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/text-capabilities/v1.json"))
                .expect("fixture");
        assert_eq!(
            serde_json::to_value(TEXT_CAPABILITIES).expect("serialize"),
            fixture
        );
    }

    #[test]
    fn ids_are_unique_and_dotted() {
        let mut seen = BTreeSet::new();
        for capability in TEXT_CAPABILITIES.capabilities {
            assert!(seen.insert(capability.id), "{}", capability.id);
            assert!(capability.id.contains('.'), "{}", capability.id);
            assert!(
                capability
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || matches!(b, b'.' | b'_')),
                "{}",
                capability.id
            );
        }
    }

    #[test]
    fn every_supported_route_is_a_telegram_route() {
        for capability in TEXT_CAPABILITIES.capabilities {
            for support in [capability.read, capability.act] {
                if let Support::Supported { route, section } = support {
                    assert!(route.starts_with("/api/v1/telegram/"), "{route}");
                    if let Some(section) = section {
                        assert_eq!(route, CHAT_PROFILE_PATH);
                        let parsed: crate::bot_login::ChatProfileSection =
                            serde_json::from_value(serde_json::json!(section))
                                .expect("known profile section");
                        let _ = parsed;
                    }
                }
            }
        }
    }

    #[test]
    fn a_chat_never_signs_a_bond_commitment() {
        let chain = TEXT_CAPABILITIES
            .capabilities
            .iter()
            .find(|capability| capability.id == "bond_chain.commitment")
            .expect("row");
        assert_eq!(
            chain.act,
            Support::Denied {
                reason: DenialReason::SigningDeviceRequired
            }
        );
    }

    #[test]
    fn mutations_need_the_active_session() {
        for capability in TEXT_CAPABILITIES.capabilities {
            if matches!(capability.act, Support::Supported { .. })
                && capability.id != "session.activation"
            {
                assert_eq!(
                    capability.authority,
                    Authority::ActiveSession,
                    "{}",
                    capability.id
                );
            }
        }
    }
}
