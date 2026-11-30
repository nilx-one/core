// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Security events from the aiaiaiai Identity Service
//! (`docs/client-activation.md`, "Password change").
//!
//! AIS delivers each event to the client's registered events URI as a
//! Security Event Token (RFC 8417): a compact JWT with `typ: secevent+jwt`,
//! signed `EdDSA` with the same issuer key as its `id_token`s, so the client
//! verifies it against the issuer's JWKS and no shared secret exists. The
//! claims are `iss`, `aud` (the client id), `iat`, `jti`, `sub` (the
//! client's pairwise subject) and `events`, which holds exactly one event
//! type with an empty object. Delivery is at least once; the receiver acts
//! once per `jti`.

/// `POST`, body the compact token (`Content-Type: application/secevent+jwt`):
/// AIS delivers one event. The host answers `202` once it is applied or was
/// applied before, `400` for a token that does not verify, and `503` when
/// the issuer's keys or the store did not answer, so AIS retries.
pub const EVENTS_PATH: &str = "/api/v1/ais/events";
/// The JWT `typ` of a security event.
pub const TOKEN_TYPE: &str = "secevent+jwt";
/// The person changed their password. The client ends every session of that
/// person and forgets their missed sign-in attempts.
pub const PASSWORD_CHANGED: &str = "https://aiaiaiai.org/secevent/password-changed";
/// How old an event may be and still be applied. AIS stops retrying before.
pub const MAX_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;
/// The longest `jti`.
pub const JTI_MAX_BYTES: usize = 128;
/// The largest token a host reads.
pub const TOKEN_MAX_BYTES: usize = 4096;

/// The event types a client acts on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecurityEventKind {
    /// [`PASSWORD_CHANGED`].
    PasswordChanged,
}

impl SecurityEventKind {
    /// The kind named by the event type `uri`.
    #[must_use]
    pub fn parse(uri: &str) -> Option<Self> {
        (uri == PASSWORD_CHANGED).then_some(Self::PasswordChanged)
    }

    /// The event type URI.
    #[must_use]
    pub const fn uri(self) -> &'static str {
        match self {
            Self::PasswordChanged => PASSWORD_CHANGED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        let kind = SecurityEventKind::PasswordChanged;
        assert_eq!(SecurityEventKind::parse(kind.uri()), Some(kind));
        assert_eq!(SecurityEventKind::parse("https://example.test/other"), None);
    }
}
