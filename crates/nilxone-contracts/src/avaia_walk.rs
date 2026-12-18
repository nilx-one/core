// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Renderer-independent progression along an already planned pedestrian route.
//! The active world host supplies accumulated, actually executed runtime time,
//! never time since a previous login. This is a simulated position, not a
//! physical location observation, visit, authorization or durable write.

mod network;
pub use network::reachable_walks;

use crate::GeoCoordinate;
use crate::walk_graph::{WalkRoute, distance_m};

/// Walking speed, shared with the existing Web walking gait (1.4 m/s).
pub const AVAIA_WALK_SPEED_MM_PER_SECOND: u32 = 1_400;
/// Bound route length and work per projection. Longer trips need segmentation.
pub const MAX_WALK_ROUTE_MM: u32 = 10_000_000;
pub const MAX_WALK_ROUTE_POINTS: usize = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AvaiaWalkError {
    InvalidRoute,
    RouteTooLong,
    RuntimeReversed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AvaiaWalkProgress {
    pub coordinate: GeoCoordinate,
    pub remaining_mm: u32,
    pub remaining_ms: u64,
    /// Reached the route endpoint (which may be a snapped approach point).
    pub arrived: bool,
}

/// A local simulation, with a private immutable route and monotonic active
/// elapsed time. A host must authorize, persist and transfer checkpoints;
/// constructing this value does not establish any of those authorities.
#[derive(Clone, Debug)]
pub struct AvaiaWalk {
    points: Vec<GeoCoordinate>,
    along_mm: Vec<u32>,
    active_ms: u64,
}

impl AvaiaWalk {
    /// Convert the actual graph route, not its weighted routing cost, into a
    /// trajectory. The caller must check access and any off-graph approach.
    ///
    /// # Errors
    /// Rejects invalid coordinates, discontinuous longitude, empty or
    /// excessive routes. No straight-line fallback is generated.
    pub fn from_route(route: &WalkRoute) -> Result<Self, AvaiaWalkError> {
        if route.points.len() < 2 || route.points.len() > MAX_WALK_ROUTE_POINTS {
            return Err(AvaiaWalkError::InvalidRoute);
        }
        let points = route
            .points
            .iter()
            .map(|p| {
                GeoCoordinate::from_degrees(p[0], p[1]).map_err(|_| AvaiaWalkError::InvalidRoute)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_points(points)
    }

    /// Restore the exact quantized geometry of a previously validated route.
    /// This is not a route planner or an access check.
    ///
    /// # Errors
    /// Rejects invalid lengths and discontinuous longitude.
    pub fn from_points(points: Vec<GeoCoordinate>) -> Result<Self, AvaiaWalkError> {
        if points.len() < 2 || points.len() > MAX_WALK_ROUTE_POINTS {
            return Err(AvaiaWalkError::InvalidRoute);
        }
        let mut along_mm = vec![0u32];
        for pair in points.windows(2) {
            let a = degrees(pair[0]);
            let b = degrees(pair[1]);
            // Linear interpolation must never take the long way around Earth.
            if (a[0] - b[0]).abs() > 180.0 {
                return Err(AvaiaWalkError::InvalidRoute);
            }
            let mm = (distance_m(a, b) * 1_000.0).round();
            if !mm.is_finite() || mm < 0.0 || mm > f64::from(MAX_WALK_ROUTE_MM) {
                return Err(AvaiaWalkError::RouteTooLong);
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let next = along_mm.last().copied().unwrap_or(0) + mm as u32;
            if next > MAX_WALK_ROUTE_MM {
                return Err(AvaiaWalkError::RouteTooLong);
            }
            along_mm.push(next);
        }
        Ok(Self {
            points,
            along_mm,
            active_ms: 0,
        })
    }

    /// The immutable, quantized geometry to keep in a private checkpoint.
    #[must_use]
    pub fn points(&self) -> &[GeoCoordinate] {
        &self.points
    }

    /// Advance to an absolute accumulated active-runtime checkpoint. Replays
    /// of the same checkpoint are idempotent; old checkpoints cannot roll
    /// back movement. A suspended host must not add suspended time.
    ///
    /// # Errors
    /// Returns `RuntimeReversed` for an earlier active-time checkpoint.
    pub fn advance(&mut self, active_ms: u64) -> Result<AvaiaWalkProgress, AvaiaWalkError> {
        if active_ms < self.active_ms {
            return Err(AvaiaWalkError::RuntimeReversed);
        }
        self.active_ms = active_ms;
        Ok(self.progress())
    }

    #[must_use]
    pub const fn active_ms(&self) -> u64 {
        self.active_ms
    }

    /// Read progress without advancing any simulation.
    #[must_use]
    pub fn progress(&self) -> AvaiaWalkProgress {
        let total = self.along_mm[self.along_mm.len() - 1];
        let reached = self
            .active_ms
            .saturating_mul(u64::from(AVAIA_WALK_SPEED_MM_PER_SECOND))
            / 1_000;
        let reached = u32::try_from(reached.min(u64::from(total))).unwrap_or(total);
        let remaining_mm = total - reached;
        let coordinate = if remaining_mm == 0 {
            self.points[self.points.len() - 1]
        } else if reached == 0 {
            self.points[0]
        } else {
            let end = self.along_mm.partition_point(|&mm| mm <= reached);
            let start = end - 1;
            interpolate(
                self.points[start],
                self.points[end],
                reached - self.along_mm[start],
                self.along_mm[end] - self.along_mm[start],
            )
        };
        // Account for the fractional millimetre already earned by this
        // checkpoint, not just the rounded remaining distance.
        let arrival_ms =
            (u64::from(total) * 1_000).div_ceil(u64::from(AVAIA_WALK_SPEED_MM_PER_SECOND));
        AvaiaWalkProgress {
            coordinate,
            remaining_mm,
            remaining_ms: arrival_ms.saturating_sub(self.active_ms),
            arrived: remaining_mm == 0,
        }
    }
}

// With the route length bound, the largest product fits i64. Each
// interpolated component is between its two already validated endpoints.
fn interpolate(a: GeoCoordinate, b: GeoCoordinate, offset: u32, length: u32) -> GeoCoordinate {
    let component = |first: i32, last: i32| {
        let first = i64::from(first);
        let value = first + (i64::from(last) - first) * i64::from(offset) / i64::from(length);
        i32::try_from(value).expect("interpolation stays inside the endpoint range")
    };
    GeoCoordinate::new(
        component(a.longitude_e7(), b.longitude_e7()),
        component(a.latitude_e7(), b.latitude_e7()),
    )
    .expect("interpolation stays inside WGS84")
}

fn degrees(point: GeoCoordinate) -> [f64; 2] {
    [point.longitude_degrees(), point.latitude_degrees()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walk_graph::{RoadFeature, build_walk_graph, route_on_graph, snap_to_graph};

    fn point(lon: f64, lat: f64) -> GeoCoordinate {
        GeoCoordinate::from_degrees(lon, lat).unwrap()
    }

    fn route() -> WalkRoute {
        let graph = build_walk_graph(&[RoadFeature {
            kind: "path".into(),
            kind_detail: Some("footway".into()),
            is_bridge: false,
            lines: vec![vec![[30.0, 50.0], [30.001, 50.0], [30.001, 50.001]]],
        }]);
        let from = snap_to_graph(&graph, [30.0, 50.0], 1.0, None).unwrap();
        let to = snap_to_graph(&graph, [30.001, 50.001], 1.0, None).unwrap();
        route_on_graph(&graph, &from, &to, None).unwrap()
    }

    #[test]
    fn follows_turns_without_rendering_or_wall_clock() {
        let mut walk = AvaiaWalk::from_route(&route()).unwrap();
        let initial = walk.progress();
        assert_eq!(initial.coordinate, point(30.0, 50.0));
        assert!(!initial.arrived);
        let first_leg = walk.advance(20_000).unwrap();
        assert_eq!(first_leg.coordinate.latitude_e7(), 500_000_000);
        assert!(first_leg.coordinate.longitude_e7() > 300_000_000);
        let second_leg = walk.advance(80_000).unwrap();
        assert_eq!(second_leg.coordinate.longitude_e7(), 300_010_000);
        assert!(second_leg.coordinate.latitude_e7() > 500_000_000);
        assert_eq!(walk.progress(), second_leg);
        assert_eq!(walk.advance(80_000), Ok(second_leg));
        assert_eq!(walk.advance(79_999), Err(AvaiaWalkError::RuntimeReversed));
        assert_eq!(walk.progress(), second_leg);
        let arrived = walk.advance(initial.remaining_ms).unwrap();
        assert_eq!(arrived.coordinate, point(30.001, 50.001));
        assert!(arrived.arrived);
        assert_eq!(arrived.remaining_ms, 0);
        assert_eq!(walk.advance(u64::MAX), Ok(arrived));
    }

    #[test]
    fn handoff_replays_only_the_executed_checkpoint() {
        let plan = route();
        let mut first = AvaiaWalk::from_route(&plan).unwrap();
        let checkpoint = first.advance(20_000).unwrap();
        let mut next = AvaiaWalk::from_route(&plan).unwrap();
        assert_eq!(next.advance(first.active_ms()), Ok(checkpoint));
        assert_eq!(first.advance(40_000), next.advance(40_000));
    }

    #[test]
    fn rejects_bad_geometry_and_handles_duplicate_waypoints() {
        let mut plan = route();
        plan.points = vec![[179.999, 50.0], [-179.999, 50.0]];
        assert!(AvaiaWalk::from_route(&plan).is_err());
        plan.points = vec![[30.0, 50.0], [f64::NAN, 50.0]];
        assert!(AvaiaWalk::from_route(&plan).is_err());
        plan.points = vec![[30.0, 50.0], [31.0, 50.0]];
        assert!(AvaiaWalk::from_route(&plan).is_err());
        plan.points = vec![[30.0, 50.0], [30.0, 50.0], [30.001, 50.0]];
        let mut walk = AvaiaWalk::from_route(&plan).unwrap();
        assert!(!walk.advance(1_000).unwrap().arrived);
        plan.points = vec![[30.0, 50.0], [30.0, 50.0]];
        assert!(AvaiaWalk::from_route(&plan).unwrap().progress().arrived);
    }
}
