// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Deterministic decorative animal patrols, independent of rendering and clocks.

use h3o::{CellIndex, Resolution};
use serde::Serialize;

/// Maximum authored sites per patrol, bounding validation and memory.
pub const MAX_PATROL_SITES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatrolError {
    InvalidLength,
    InvalidCell,
    NonAdjacent,
    InvalidDuration,
}

/// A validated walk along adjacent resolution-12 sites. At the end the animal
/// reverses direction, avoiding a teleport back to its starting point.
#[derive(Debug)]
pub struct Patrol {
    sites: Vec<CellIndex>,
    travel_ms: u32,
    rest_ms: u32,
}

/// A projection of one decorative animal at a supplied active elapsed time.
/// The caller may interpolate the centers for rendering; no gameplay action
/// or discovery is implied by this projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PatrolPosition {
    Resting {
        cell: String,
    },
    Walking {
        from_cell: String,
        to_cell: String,
        elapsed_ms: u32,
        duration_ms: u32,
    },
}

impl Patrol {
    /// Validates a bounded route and its timing before simulation.
    ///
    /// # Errors
    /// Rejects fewer than two or more than 256 sites, noncanonical or
    /// wrong-resolution cells, nonadjacent consecutive sites, or zero travel.
    pub fn new(sites: &[&str], travel_ms: u32, rest_ms: u32) -> Result<Self, PatrolError> {
        if !(2..=MAX_PATROL_SITES).contains(&sites.len()) {
            return Err(PatrolError::InvalidLength);
        }
        if travel_ms == 0 {
            return Err(PatrolError::InvalidDuration);
        }
        let sites: Vec<CellIndex> = sites
            .iter()
            .map(|site| {
                site.parse::<CellIndex>()
                    .ok()
                    .filter(|index| {
                        index.resolution() == Resolution::Twelve && index.to_string() == *site
                    })
                    .ok_or(PatrolError::InvalidCell)
            })
            .collect::<Result<_, _>>()?;
        if sites.windows(2).any(|pair| {
            pair[0] == pair[1] || !pair[0].grid_disk_safe(1).any(|cell| cell == pair[1])
        }) {
            return Err(PatrolError::NonAdjacent);
        }
        Ok(Self {
            sites,
            travel_ms,
            rest_ms,
        })
    }

    /// Computes a position in constant time, even after a long gap.
    /// The host supplies elapsed active simulation time, not wall-clock time;
    /// sleeping entities do not advance. Persist that elapsed time with the
    /// entity payload and use the same route/timing on every runtime.
    #[must_use]
    pub fn sample(&self, active_elapsed_ms: u64) -> PatrolPosition {
        let last = self.sites.len() - 1;
        let legs = 2 * last;
        let leg_ms = u64::from(self.travel_ms) + u64::from(self.rest_ms);
        let step = bounded_index(active_elapsed_ms / leg_ms, legs);
        let site_at = |index: usize| {
            let index = index % legs;
            self.sites[if index <= last { index } else { legs - index }]
        };
        let from = site_at(step).to_string();
        let offset = active_elapsed_ms % leg_ms;
        if offset < u64::from(self.rest_ms) {
            PatrolPosition::Resting { cell: from }
        } else {
            PatrolPosition::Walking {
                from_cell: from,
                to_cell: site_at(step + 1).to_string(),
                elapsed_ms: walking_offset(offset - u64::from(self.rest_ms)),
                duration_ms: self.travel_ms,
            }
        }
    }
}

fn walking_offset(offset: u64) -> u32 {
    u32::try_from(offset).expect("walking offset is below travel duration")
}

fn bounded_index(step: u64, legs: usize) -> usize {
    // Validated routes have at most 510 legs on every supported target.
    usize::try_from(step % u64::try_from(legs).expect("bounded route"))
        .expect("bounded leg index")
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "8c1e6384a7593ff";

    fn neighbor() -> String {
        let origin = A.parse::<CellIndex>().unwrap();
        origin
            .grid_disk_safe(1)
            .find(|cell| *cell != origin)
            .unwrap()
            .to_string()
    }

    #[test]
    fn rejects_invalid_routes() {
        assert_eq!(
            Patrol::new(&[A], 1, 0).unwrap_err(),
            PatrolError::InvalidLength
        );
        assert_eq!(
            Patrol::new(&[A, A], 1, 0).unwrap_err(),
            PatrolError::NonAdjacent
        );
        assert_eq!(
            Patrol::new(&[A, "8928308280fffff"], 1, 0).unwrap_err(),
            PatrolError::InvalidCell
        );
        assert_eq!(
            Patrol::new(&[A, &neighbor()], 0, 0).unwrap_err(),
            PatrolError::InvalidDuration
        );
    }

    #[test]
    fn projects_rest_walk_arrival_and_reverse_without_teleport() {
        let b = neighbor();
        let patrol = Patrol::new(&[A, &b], 1000, 200).unwrap();
        assert_eq!(
            patrol.sample(199),
            PatrolPosition::Resting { cell: A.to_owned() }
        );
        assert_eq!(
            patrol.sample(200),
            PatrolPosition::Walking {
                from_cell: A.to_owned(),
                to_cell: b.clone(),
                elapsed_ms: 0,
                duration_ms: 1000,
            }
        );
        assert_eq!(
            patrol.sample(1200),
            PatrolPosition::Resting { cell: b.clone() }
        );
        assert_eq!(
            patrol.sample(1400),
            PatrolPosition::Walking {
                from_cell: b,
                to_cell: A.to_owned(),
                elapsed_ms: 0,
                duration_ms: 1000,
            }
        );
        assert_eq!(patrol.sample(2400), patrol.sample(0));
        assert_eq!(patrol.sample(u64::MAX), patrol.sample(u64::MAX % 2400));
    }
}
