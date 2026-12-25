// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Opt-in private exploration projections. Hosts supply an authorized snapshot.
//! Neither this module nor its wire output authorizes movement or a claim.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{GeoCoordinate, RarityV3};

mod pacing;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Observer {
    ManualBond,
    SpectateAvaia,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Walk,
    Flight,
    Cell,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Find {
    Seeds { source: Source },
    Item { catalog_id: String },
    Orb,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    id: String,
    at: GeoCoordinate,
    rarity: String,
    find: Find,
    /// Current verdict from the owning reach, subscription and capacity rules.
    refusal: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Radar {
    observer: Observer,
    at: GeoCoordinate,
    signals: Vec<Signal>,
    selected: Option<String>,
}

fn seeds(rarity: RarityV3) -> u16 {
    match rarity {
        RarityV3::Common => 10,
        RarityV3::Uncommon => 30,
        RarityV3::Rare => 50,
        RarityV3::Special => 100,
        RarityV3::Exclusive => 150,
    }
}

// Local tangent plane in micrometres. Wrap longitude at the antimeridian.
// Even a half-world delta fits exactly in f64 before scaling.
fn offset(origin: GeoCoordinate, target: GeoCoordinate) -> Option<(i64, i64)> {
    let dx = i64::from(target.longitude_e7()) - i64::from(origin.longitude_e7());
    let dx = (dx + 1_800_000_000).rem_euclid(3_600_000_000) - 1_800_000_000;
    let dy = target.latitude_e7() - origin.latitude_e7();
    let mid = f64::from(target.latitude_e7() + origin.latitude_e7()) / 20_000_000.0;
    let scale = libm::cos(mid.to_radians());
    let east = i32::try_from(dx).ok()?;
    #[allow(clippy::cast_possible_truncation)]
    let x = libm::round(f64::from(east) * 11_119.5 * scale) as i64;
    #[allow(clippy::cast_possible_truncation)]
    let y = libm::round(f64::from(dy) * 11_119.5) as i64;
    Some((x, y))
}

fn sector(x: i64, y: i64) -> &'static str {
    let (a, b) = (x.abs(), y.abs());
    if a + b == 0 {
        return "here";
    }
    // Compare with tan(22.5 degrees) without trigonometric boundary drift.
    if (a + b).pow(2) < 2 * b * b {
        return if y > 0 { "n" } else { "s" };
    }
    if (a + b).pow(2) < 2 * a * a {
        return if x > 0 { "e" } else { "w" };
    }
    match (x > 0, y > 0) {
        (true, true) => "ne",
        (true, false) => "se",
        (false, true) => "nw",
        (false, false) => "sw",
    }
}

fn view(signal: &Signal, rarity: RarityV3, squared: i64) -> Value {
    let mut result = json!({"id": signal.id, "rarity": rarity.code()});
    if squared <= 15_000_000_i64.pow(2) {
        result["inspect"] = match &signal.find {
            Find::Seeds { source } => {
                let source = match source {
                    Source::Walk => "walk",
                    Source::Flight => "flight",
                    Source::Cell => "cell",
                };
                json!({"kind":"seeds","source":source,"amount":seeds(rarity)})
            }
            Find::Item { catalog_id } => json!({"kind":"item","catalog_id":catalog_id}),
            Find::Orb => json!({"kind":"orb"}),
        };
        result["refusal"] = json!(signal.refusal);
    }
    result
}

fn project(input: &Radar) -> Option<Value> {
    let mut ids = BTreeSet::new();
    let mut nearest = BTreeMap::new();
    let mut selected = Value::Null;
    for signal in &input.signals {
        if signal.id.trim().is_empty() || !ids.insert(&signal.id) {
            return None;
        }
        let rarity = RarityV3::from_code(&signal.rarity)?;
        let (x, y) = offset(input.at, signal.at)?;
        if x.abs().max(y.abs()) > 30_000_000 {
            continue;
        }
        let squared = x * x + y * y;
        if squared > 30_000_000_i64.pow(2) {
            continue;
        }
        let direction = sector(x, y);
        if input.selected.as_ref() == Some(&signal.id) {
            selected = view(signal, rarity, squared);
            selected["direction"] = json!(direction);
        }
        let key = (squared, &signal.id);
        let entry = nearest.entry(direction).or_insert((key, signal, rarity));
        if key < entry.0 {
            *entry = (key, signal, rarity);
        }
    }
    let mut sectors = json!({});
    for (direction, ((distance, _), signal, rarity)) in nearest {
        sectors[direction] = view(signal, rarity, distance);
    }
    let observer = match input.observer {
        Observer::ManualBond => "manual_bond",
        Observer::SpectateAvaia => "spectate_avaia",
    };
    Some(json!({"observer":observer,"sectors":sectors,"selected":selected}))
}

/// Project authorized signals or evaluate one host-owned pacing transition.
/// Invalid or missing observations never imply an empty world.
#[must_use]
pub fn exploration_v1(request: &str) -> String {
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Request {
        Radar(Radar),
        Pacing(pacing::Input),
    }

    let result = match serde_json::from_str(request) {
        Ok(Request::Radar(input)) => project(&input),
        Ok(Request::Pacing(input)) => pacing::step(input),
        Err(_) => None,
    };
    result
        .unwrap_or_else(|| json!({"error":"invalid"}))
        .to_string()
}

#[cfg(test)]
mod tests;
