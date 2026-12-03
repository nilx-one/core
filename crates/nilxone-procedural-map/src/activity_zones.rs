// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Authored gameplay areas on the world H3 grid.

use h3o::{LatLng, Resolution};
use serde::Serialize;

/// Fine-grained gameplay areas use the same resolution as procedural sites.
pub const CELL_RESOLUTION: Resolution = Resolution::Twelve;

/// A named set of gameplay cells with features attached to individual cells.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ActivityZone {
    pub id: &'static str,
    pub name_uk: &'static str,
    pub name_en: &'static str,
    pub cells: &'static [&'static str],
    pub features: &'static [ZoneFeature],
}

/// A gameplay feature or a reference to an existing record.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ZoneFeature {
    Landmark {
        cell: &'static str,
    },
    PlayerTrade {
        cell: &'static str,
    },
    FutureMetroEntrance {
        cell: &'static str,
    },
    BusinessPoint {
        cell: &'static str,
        owner_pub_dress: &'static str,
        number: u8,
    },
}

static ACTIVITY_ZONES: &[ActivityZone] = &[ActivityZone {
    id: "kyiv:zoloti-vorota",
    name_uk: "Золоті ворота",
    name_en: "Golden Gate",
    cells: &[
        "8c1e6384a6663ff",
        "8c1e6384a6669ff",
        "8c1e6384a666bff",
        "8c1e6384a7591ff",
        "8c1e6384a7593ff",
        "8c1e6384a7595ff",
        "8c1e6384a7597ff",
        "8c1e6384a7599ff",
        "8c1e6384a759bff",
        "8c1e6384a759dff",
    ],
    features: &[
        ZoneFeature::Landmark {
            cell: "8c1e6384a7593ff",
        },
        ZoneFeature::PlayerTrade {
            cell: "8c1e6384a7599ff",
        },
        ZoneFeature::PlayerTrade {
            cell: "8c1e6384a759bff",
        },
        ZoneFeature::PlayerTrade {
            cell: "8c1e6384a759dff",
        },
        ZoneFeature::FutureMetroEntrance {
            cell: "8c1e6384a6663ff",
        },
        ZoneFeature::BusinessPoint {
            cell: "8c1e6384a7595ff",
            owner_pub_dress: "0xda-market",
            number: 0,
        },
    ],
}];

/// Returns the authored activity-zone catalog, independent of actor state.
#[must_use]
pub fn catalog() -> &'static [ActivityZone] {
    ACTIVITY_ZONES
}

/// A lookup of an in-game position against the activity-zone catalog.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ZoneLocation {
    pub cell: String,
    pub zone_id: Option<&'static str>,
}

/// The coordinate is non-finite or outside the WGS84 latitude/longitude ranges.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidWorldPosition;

/// Resolves an in-game position to its fine-grained cell and optional zone ID.
///
/// # Errors
/// Returns [`InvalidWorldPosition`] for a coordinate outside the valid ranges.
pub fn locate(longitude: f64, latitude: f64) -> Result<ZoneLocation, InvalidWorldPosition> {
    if !(-180.0..=180.0).contains(&longitude) || !(-90.0..=90.0).contains(&latitude) {
        return Err(InvalidWorldPosition);
    }

    let cell = LatLng::new(latitude, longitude)
        .map_err(|_| InvalidWorldPosition)?
        .to_cell(CELL_RESOLUTION)
        .to_string();
    let zone_id = catalog()
        .iter()
        .find(|zone| zone.cells.contains(&cell.as_str()))
        .map(|zone| zone.id);
    Ok(ZoneLocation { cell, zone_id })
}

/// Returns the catalog as JSON for platform bindings. Failure returns `null`.
#[must_use]
pub fn catalog_json() -> String {
    serde_json::to_string(catalog()).unwrap_or_else(|_| "null".to_owned())
}

/// Returns a JSON location or `{"error":"invalid_world_position"}`.
#[must_use]
pub fn locate_json(longitude: f64, latitude: f64) -> String {
    locate(longitude, latitude)
        .ok()
        .and_then(|location| serde_json::to_string(&location).ok())
        .unwrap_or_else(|| r#"{"error":"invalid_world_position"}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use h3o::CellIndex;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_contains_connected_disjoint_zones_with_local_features() {
        let mut occupied = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for zone in catalog() {
            assert!(ids.insert(zone.id));
            assert!(zone.cells.len() > 1);
            let cells: BTreeSet<CellIndex> = zone
                .cells
                .iter()
                .map(|id| {
                    let index: CellIndex = id.parse().unwrap();
                    assert_eq!(index.resolution(), CELL_RESOLUTION);
                    assert_eq!(index.to_string(), *id);
                    assert!(occupied.insert(index));
                    index
                })
                .collect();
            let mut visited = BTreeSet::new();
            let mut frontier = vec![*cells.first().unwrap()];
            while let Some(cell) = frontier.pop() {
                if visited.insert(cell) {
                    frontier.extend(
                        cell.grid_disk_safe(1)
                            .filter(|adjacent| cells.contains(adjacent)),
                    );
                }
            }
            assert_eq!(visited, cells);

            for feature in zone.features {
                let cell = match feature {
                    ZoneFeature::Landmark { cell }
                    | ZoneFeature::PlayerTrade { cell }
                    | ZoneFeature::FutureMetroEntrance { cell }
                    | ZoneFeature::BusinessPoint { cell, .. } => cell,
                };
                assert!(zone.cells.contains(cell));
            }
        }
    }

    #[test]
    fn crossing_cells_inside_golden_gate_keeps_the_same_zone() {
        let market = locate(30.51310, 50.44890).unwrap();
        let landmark = locate(30.51340, 50.44890).unwrap();
        let metro = locate(30.51371, 50.44852).unwrap();
        let outside = locate(30.51401, 50.44844).unwrap();

        assert_eq!(market.cell, "8c1e6384a7595ff");
        assert_eq!(market.zone_id, Some("kyiv:zoloti-vorota"));
        assert_ne!(market.cell, landmark.cell);
        assert_ne!(landmark.cell, metro.cell);
        assert_eq!(market.zone_id, landmark.zone_id);
        assert_eq!(market.zone_id, metro.zone_id);
        assert_eq!(outside.zone_id, None);
        assert_eq!(
            catalog()[0].features.last(),
            Some(&ZoneFeature::BusinessPoint {
                cell: "8c1e6384a7595ff",
                owner_pub_dress: "0xda-market",
                number: 0,
            }),
        );
    }

    #[test]
    fn distinguishes_invalid_coordinates_from_a_position_outside_a_zone() {
        assert_eq!(
            locate_json(30.51401, 50.44844),
            r#"{"cell":"8c1e6384a6605ff","zone_id":null}"#,
        );
        for (longitude, latitude) in [(f64::NAN, 0.0), (0.0, 90.1), (180.1, 0.0)] {
            assert_eq!(
                locate_json(longitude, latitude),
                r#"{"error":"invalid_world_position"}"#,
            );
        }
    }
}
