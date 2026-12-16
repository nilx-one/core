// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Infra adapter for explicit operator actions. Never starts a server or worker.
use std::time::{SystemTime, UNIX_EPOCH};

use nilxone_identity::{
    GeoCoordinate, IdentityRepository, PubDress,
    repository::{
        CreateBusinessOrganizationOutcome, OperatorBondKind, OperatorMemberRole,
        OperatorMembershipOutcome,
    },
    walk_routes::{self, ApproveOutcome},
};

enum Command {
    List(OperatorBondKind),
    TelegramAdminRecipients(i64),
    VerifyTelegramRecipient {
        owner: PubDress,
        bot_id: i64,
        actor_id: i64,
    },
    Create {
        business: PubDress,
        owner: PubDress,
    },
    Add {
        business: PubDress,
        member: PubDress,
        role: OperatorMemberRole,
    },
    WalkRoutes,
    ApproveWalkRoute {
        slug: String,
        points: Vec<GeoCoordinate>,
    },
    RetireWalkRoute(String),
}

fn parse(words: &[String]) -> Result<Command, String> {
    let args: Vec<&str> = words.iter().map(String::as_str).collect();
    let address = |value: &str| {
        value
            .parse::<PubDress>()
            .map_err(|_| "invalid pub_dress".to_owned())
    };
    let telegram_id = |value: &str| {
        value
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0 && id.to_string() == value)
            .ok_or_else(|| "invalid Telegram ID".to_owned())
    };
    let route = |value: &str| {
        walk_routes::is_route_slug(value)
            .then(|| value.to_owned())
            .ok_or_else(|| "route slug must be 1-24 of a-z and _".to_owned())
    };
    match args.as_slice() {
        ["list", "walk-routes"] => Ok(Command::WalkRoutes),
        ["add-walk-route", slug, points @ ..] if points.len() >= 2 => Ok(Command::ApproveWalkRoute {
            slug: route(slug)?,
            points: points
                .iter()
                .map(|point| {
                    walk_routes::parse_point(point)
                        .ok_or_else(|| "a point is LATITUDE_E7,LONGITUDE_E7".to_owned())
                })
                .collect::<Result<_, _>>()?,
        }),
        ["retire-walk-route", slug] => Ok(Command::RetireWalkRoute(route(slug)?)),
        ["list", "bonds"] => Ok(Command::List(OperatorBondKind::Human)),
        ["list", "business-bonds"] => Ok(Command::List(OperatorBondKind::Business)),
        ["list", "telegram-admin-recipients", bot_id] => {
            Ok(Command::TelegramAdminRecipients(telegram_id(bot_id)?))
        }
        ["verify-telegram-recipient", owner, bot_id, actor_id] => Ok(Command::VerifyTelegramRecipient {
            owner: address(owner)?, bot_id: telegram_id(bot_id)?, actor_id: telegram_id(actor_id)?,
        }),
        ["create-business", business, owner] => Ok(Command::Create {
            business: address(business)?, owner: address(owner)?,
        }),
        ["add-member", business, member, role] => Ok(Command::Add {
            business: address(business)?, member: address(member)?,
            role: match *role {
                "member" => OperatorMemberRole::Member,
                "owner" => OperatorMemberRole::Owner,
                _ => return Err("role must be member or owner".into()),
            },
        }),
        _ => Err("usage: list bonds|business-bonds; list telegram-admin-recipients BOT_ID; verify-telegram-recipient OWNER BOT_ID ACTOR_ID; create-business BUSINESS OWNER; add-member BUSINESS MEMBER member|owner; list walk-routes; add-walk-route SLUG LAT_E7,LON_E7 LAT_E7,LON_E7...; retire-walk-route SLUG".into()),
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Parse BEFORE opening a database: missing owner, unknown role, or an
    // unsupported lifecycle command must never cause a database side effect.
    let mut words = std::env::args().skip(1).collect::<Vec<_>>();
    let validate = words.first().is_some_and(|word| word == "--validate");
    if validate {
        words.remove(0);
    }
    let command = parse(&words)?;
    if validate {
        println!("{}", serde_json::json!({"schema": 1, "args": words}));
        return Ok(());
    }
    let url = std::env::var("DATABASE_URL")?;
    let read_only = matches!(
        &command,
        Command::List(_)
            | Command::WalkRoutes
            | Command::TelegramAdminRecipients(_)
            | Command::VerifyTelegramRecipient { .. }
    );
    let repo = IdentityRepository::connect_operator(&url, read_only).await?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let result = match command {
        Command::WalkRoutes => {
            serde_json::json!({"routes": repo.operator_walk_routes().await?})
        }
        Command::ApproveWalkRoute { slug, points } => {
            let status = match repo.operator_approve_walk_route(&slug, points, now).await? {
                ApproveOutcome::Approved => "approved",
                ApproveOutcome::AlreadyApproved => "already_approved",
                other => return Err(format!("route approval refused: {other:?}").into()),
            };
            serde_json::json!({"status": status, "route": slug})
        }
        Command::RetireWalkRoute(slug) => {
            let status = if repo.operator_retire_walk_route(&slug, now).await? {
                "retired"
            } else {
                "not_active"
            };
            serde_json::json!({"status": status, "route": slug})
        }
        Command::List(kind) => {
            serde_json::json!({"bonds": repo.operator_bonds(kind).await?})
        }
        Command::TelegramAdminRecipients(bot_id) => {
            let chat_ids = repo
                .operator_telegram_admin_recipients(bot_id, i64::try_from(now)?)
                .await?;
            serde_json::json!({"chat_ids": chat_ids})
        }
        Command::VerifyTelegramRecipient {
            owner,
            bot_id,
            actor_id,
        } => {
            let verified = repo
                .operator_verify_telegram_recipient(&owner, bot_id, actor_id, i64::try_from(now)?)
                .await?;
            serde_json::json!({"verified": verified})
        }
        Command::Create { business, owner } => {
            let status = match repo
                .operator_create_business(&business, &owner, now)
                .await?
            {
                CreateBusinessOrganizationOutcome::Created => "created",
                CreateBusinessOrganizationOutcome::IdempotentReplay => "already_owned",
                other => return Err(format!("business creation refused: {other:?}").into()),
            };
            serde_json::json!({"status": status, "business": business.as_str(),
                "owner": owner.as_str(), "role": "owner"})
        }
        Command::Add {
            business,
            member,
            role,
        } => {
            let status = match repo
                .operator_add_member(&business, &member, role, now)
                .await?
            {
                OperatorMembershipOutcome::Added => "added",
                OperatorMembershipOutcome::Promoted => "promoted",
                other => return Err(format!("membership refused: {other:?}").into()),
            };
            serde_json::json!({"status": status, "business": business.as_str(),
                "member": member.as_str(), "role": role.as_str()})
        }
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("identity operator: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_recipient_accepts_only_canonical_positive_ids() {
        let command =
            |id: &str| parse(&["verify-telegram-recipient", "0x0sky", "123", id].map(String::from));
        assert!(matches!(
            command("42"),
            Ok(Command::VerifyTelegramRecipient { actor_id: 42, .. })
        ));
        for id in ["0", "-42", "042", "+42", "9223372036854775808"] {
            assert!(command(id).is_err());
        }
    }

    #[test]
    fn a_walk_route_is_a_slug_and_at_least_two_canonical_points() {
        let words = |line: &str| {
            line.split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert!(matches!(
            parse(&words("add-walk-route gate 504000000,305000000 504000000,305010000")),
            Ok(Command::ApproveWalkRoute { ref slug, ref points }) if slug == "gate" && points.len() == 2
        ));
        assert!(matches!(
            parse(&words("retire-walk-route gate")),
            Ok(Command::RetireWalkRoute(_))
        ));
        assert!(matches!(
            parse(&words("list walk-routes")),
            Ok(Command::WalkRoutes)
        ));
        for line in [
            "add-walk-route gate 504000000,305000000",
            "add-walk-route Gate 504000000,305000000 504000000,305010000",
            "add-walk-route gate 504000000;305000000 504000000,305010000",
            "add-walk-route gate 504000000,305000000 x",
            "retire-walk-route",
            "retire-walk-route gate extra",
        ] {
            assert!(parse(&words(line)).is_err(), "{line}");
        }
    }

    #[test]
    fn owner_is_required_and_unagreed_lifecycle_operations_are_closed() {
        for line in [
            "create-business 0xdstudio",
            "create-business 0xdstudio shell;injection",
            "add-member 0xdstudio 0x1alice maintainer",
            "hire 0xdstudio 0x1alice",
            "freed 0xdstudio 0x1alice",
            "delete 0xdstudio",
        ] {
            assert!(
                parse(
                    &line
                        .split_whitespace()
                        .map(String::from)
                        .collect::<Vec<_>>()
                )
                .is_err()
            );
        }
    }
}
