// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Opt-in private exploration projections. Hosts supply an authorized snapshot.
//! Neither this module nor its wire output authorizes movement or a claim.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{GeoCoordinate, RarityV3, distance_meters, spoken_line::local_offset_cm};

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
    Orb {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    id: String,
    at: GeoCoordinate,
    rarity: String,
    find: Find,
    /// Current verdict from the owning reach, subscription and capacity rules.
    #[serde(deserialize_with = "Option::deserialize")]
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cell {
    id: String,
    at: GeoCoordinate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellRadar {
    at: GeoCoordinate,
    cells: Vec<Cell>,
    selected: Option<String>,
}

/// A cell can be revealed strictly below this many whole metres.
const CELL_REVEAL_METERS: u32 = 5;
/// Half side of the central find square, about 10 by 10 m around the observer.
const HERE_HALF_SIDE_CM: i128 = 500;

fn cell_view(cell: &Cell, distance: u32) -> Value {
    json!({
        "id":cell.id,"distance_m":distance,
        "at_reveal_distance":distance < CELL_REVEAL_METERS
    })
}

fn project_cells(input: &CellRadar) -> Option<Value> {
    let mut ids = BTreeSet::new();
    let mut nearest = BTreeMap::new();
    let mut selected = Value::Null;
    for cell in &input.cells {
        if cell.id.trim().is_empty() || !ids.insert(&cell.id) {
            return None;
        }
        // No detection range: the host names the eligible neighbours, and the
        // way to one is usually far longer than the reach of the find radar.
        let distance = distance_meters(input.at, cell.at);
        let (x, y) = local_offset_cm(input.at, cell.at);
        // The approach needs a compass direction until the cell can be revealed.
        let direction = if distance < CELL_REVEAL_METERS {
            "here"
        } else {
            sector(x, y)
        };
        if input.selected.as_ref() == Some(&cell.id) {
            selected = cell_view(cell, distance);
            selected["direction"] = json!(direction);
        }
        let key = (x * x + y * y, &cell.id);
        let entry = nearest.entry(direction).or_insert((key, cell, distance));
        if key < entry.0 {
            *entry = (key, cell, distance);
        }
    }
    let mut sectors = json!({});
    for (direction, (_, cell, distance)) in nearest {
        sectors[direction] = cell_view(cell, distance);
    }
    Some(json!({"observer":"spectate_avaia","sectors":sectors,"selected":selected}))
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

fn sector(x: i128, y: i128) -> &'static str {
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

fn view(signal: &Signal, rarity: RarityV3, distance: u32) -> Value {
    let mut result = json!({"id": signal.id, "rarity": rarity.code()});
    if distance <= 15 {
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
            Find::Orb {} => json!({"kind":"orb"}),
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
        let distance = distance_meters(input.at, signal.at);
        if distance > 30 {
            continue;
        }
        let (x, y) = local_offset_cm(input.at, signal.at);
        let direction = if x.abs().max(y.abs()) <= HERE_HALF_SIDE_CM {
            "here"
        } else {
            sector(x, y)
        };
        if input.selected.as_ref() == Some(&signal.id) {
            selected = view(signal, rarity, distance);
            selected["direction"] = json!(direction);
        }
        let key = (x * x + y * y, &signal.id);
        let entry = nearest.entry(direction).or_insert((key, signal, rarity));
        if key < entry.0 {
            *entry = (key, signal, rarity);
        }
    }
    let mut sectors = json!({});
    for (direction, (_, signal, rarity)) in nearest {
        sectors[direction] = view(signal, rarity, distance_meters(input.at, signal.at));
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
        CellRadar(CellRadar),
        Pacing(pacing::Input),
    }

    let result = match serde_json::from_str(request) {
        Ok(Request::Radar(input)) => project(&input),
        Ok(Request::CellRadar(input)) => project_cells(&input),
        Ok(Request::Pacing(input)) => pacing::step(input),
        Err(_) => None,
    };
    result
        .unwrap_or_else(|| json!({"error":"invalid"}))
        .to_string()
}

#[cfg(test)]
mod tests;
