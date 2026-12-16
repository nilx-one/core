// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use super::*;
use nilxone_contracts::{AvaiaWalk, GeoCoordinate};
use nilxone_identity::public_info::{
    AuthenticatedProfile, AvaiaCheckpoint, AvaiaCheckpointError, PublicInfoError,
};
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) const PATH: &str = "/api/v1/telegram/walk";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    chat: ChatActivationQuery,
    command: Command,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Read {},
    Start {
        route: String,
        run_id: String,
        previous: Option<String>,
    },
    Stop {
        run_id: String,
    },
}

pub(super) async fn control(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<Request>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &request.chat, "walk") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    let repo = &host.repository;
    let owner = match repo
        .restore_telegram_chat_session(&subject, request.chat.provider_actor_id, now)
        .await
    {
        Ok(Some(owner)) => owner,
        Ok(None) => {
            return no_store_error(
                StatusCode::UNAUTHORIZED,
                "sign_in",
                "Sign in from this chat.",
            );
        }
        Err(_) => return unavailable(),
    };
    let mut launch = false;
    let mut superseded = None;
    let result = match request.command {
        Command::Read {} => match repo.read_hosted_avaia_walk(&owner, now).await {
            Err(AvaiaCheckpointError::Superseded { run_id }) => {
                superseded = Some(run_id);
                Ok(None)
            }
            other => other,
        },
        Command::Start {
            route,
            run_id,
            previous,
        } => {
            let Some(walk) = host.routes.get(&route) else {
                return no_store_error(StatusCode::CONFLICT, "no_route", "Route unavailable.");
            };
            if previous.as_deref() == Some(&run_id) {
                return no_store_error(StatusCode::CONFLICT, "stale_run", "Reload the route.");
            }
            repo.claim_hosted_avaia_walk(&owner, &run_id, previous.as_deref(), walk, now)
                .await
                .map(|(state, created)| {
                    launch = created;
                    Some(state)
                })
        }
        Command::Stop { run_id } => {
            if !nilxone_api::activation::is_action_id(&run_id) {
                return no_store_error(StatusCode::BAD_REQUEST, "invalid_run", "Invalid route.");
            }
            repo.stop_hosted_avaia_walk(&owner, &run_id, now)
                .await
                .map(Some)
        }
    };
    match result {
        Ok(checkpoint) => {
            let position = match &checkpoint {
                Some(state) => Some(state.progress.coordinate),
                None => match repo.read_chat_bond_state(&owner, now).await {
                    Ok(state) => state
                        .and_then(|s| s.avaia)
                        .and_then(|a| a.location_e7)
                        .and_then(|(lat, lon)| GeoCoordinate::new(lon, lat).ok()),
                    Err(_) => return unavailable(),
                },
            };
            let routes: Vec<_> = host
                .routes
                .iter()
                .filter(|(_, walk)| Some(walk.progress().coordinate) == position)
                .map(|(name, _)| name)
                .collect();
            let body = serde_json::json!({
                "routes": routes,
                "superseded": superseded,
                "checkpoint": checkpoint.as_ref().map(|state| serde_json::json!({
                    "run_id": state.run_id,
                    "remaining_mm": state.progress.remaining_mm,
                    "remaining_ms": state.progress.remaining_ms,
                    "arrived": state.progress.arrived,
                    "stopped": state.stopped,
                })),
            });
            if let (true, Some(state)) = (launch, checkpoint) {
                tokio::spawn(execute(repo.clone(), owner, state));
            }
            no_store_json(StatusCode::OK, body)
        }
        Err(AvaiaCheckpointError::Session(PublicInfoError::ActivationFrozen)) => no_store_error(
            StatusCode::CONFLICT,
            "activation_frozen",
            "Handoff in progress.",
        ),
        Err(AvaiaCheckpointError::Session(PublicInfoError::SessionInactive)) => {
            no_store_error(StatusCode::CONFLICT, "inactive", "Inactive session.")
        }
        Err(AvaiaCheckpointError::Stale | AvaiaCheckpointError::Superseded { .. }) => {
            no_store_error(StatusCode::CONFLICT, "stale_run", "Reload the route.")
        }
        Err(AvaiaCheckpointError::Unavailable) => no_store_error(
            StatusCode::CONFLICT,
            "no_position",
            "No configured position.",
        ),
        Err(_) => unavailable(),
    }
}

// Operator-approved, immutable pedestrian polylines. Never take coordinates
// or a clock from Telegram. Missing catalog disables starts, never stops.
pub(super) type Catalog = BTreeMap<String, AvaiaWalk>;

pub(super) fn catalog() -> Catalog {
    let raw = std::env::var("TELEGRAM_WALK_ROUTES").unwrap_or_default();
    parse_catalog(&raw).unwrap_or_default()
}

pub(super) fn parse_catalog(raw: &str) -> Option<Catalog> {
    if raw.len() > 65_536 {
        return None;
    }
    let routes: BTreeMap<String, Vec<GeoCoordinate>> = serde_json::from_str(raw).ok()?;
    if routes.len() > 12 {
        return None;
    }
    routes
        .into_iter()
        .map(|(name, points)| {
            if name.is_empty()
                || name.len() > 24
                || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            {
                return None;
            }
            Some((name, AvaiaWalk::from_points(points).ok()?))
        })
        .collect()
}

async fn execute(repo: PublicInfoRepository, owner: AuthenticatedProfile, state: AvaiaCheckpoint) {
    // Only a freshly committed run starts a clock. Never count downtime.
    let mut elapsed = 0;
    let end = state.active_ms + state.progress.remaining_ms;
    while elapsed < end && !state.stopped {
        let step = (end - elapsed).min(5_000);
        tokio::time::sleep(Duration::from_millis(step)).await;
        elapsed += step;
        let Some(now) = now_unix_seconds() else {
            break;
        };
        match repo
            .advance_hosted_avaia_walk(&owner, &state.run_id, elapsed, now)
            .await
        {
            Ok(checkpoint) if !checkpoint.progress.arrived => continue,
            Ok(_) | Err(AvaiaCheckpointError::Stale) => return,
            Err(_) => {
                tracing::warn!("hosted walk interrupted");
                return;
            }
        }
    }
}

fn unavailable() -> Response {
    no_store_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "walk_unavailable",
        "Cannot verify route state.",
    )
}

#[cfg(test)]
mod tests {
    use super::{Command, GeoCoordinate, parse_catalog};

    #[test]
    fn only_valid_catalog_routes_are_eligible() {
        let a = GeoCoordinate::new(305_000_000, 504_000_000).unwrap();
        let b = GeoCoordinate::new(305_010_000, 504_000_000).unwrap();
        let raw = serde_json::json!({"gate": [a, b]}).to_string();
        assert_eq!(parse_catalog(&raw).unwrap()["gate"].points(), &[a, b]);
        assert!(parse_catalog(&raw.replace("gate", "/stop")).is_none());
        assert!(parse_catalog(r#"{"gate":[]}"#).is_none());
    }

    #[test]
    fn never_accept_geometry_or_elapsed_time_from_chat() {
        for value in [
            r#"{"kind":"advance","active_ms":20000}"#,
            r#"{"kind":"start","points":[]}"#,
            r#"{"kind":"stop"}"#,
            r#"{"kind":"stop","run_id":"x","active_ms":100}"#,
        ] {
            assert!(serde_json::from_str::<Command>(value).is_err());
        }
        assert!(serde_json::from_str::<Command>(r#"{"kind":"read"}"#).is_ok());
    }
}
