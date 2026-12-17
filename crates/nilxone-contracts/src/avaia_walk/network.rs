// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use super::{AvaiaWalk, GeoCoordinate, MAX_WALK_ROUTE_MM, MAX_WALK_ROUTE_POINTS, interpolate};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

type Key = (i32, i32);

fn key(p: GeoCoordinate) -> Key {
    (p.longitude_e7(), p.latitude_e7())
}

// Invert the same integer interpolation used by active checkpoints.
// A perpendicular snap, even to a road a metre away, is not an approach.
fn inside(a: GeoCoordinate, b: GeoCoordinate, p: GeoCoordinate, length: u32) -> bool {
    if length == 0 || a == p || b == p {
        return false;
    }
    let mut low = 0;
    let mut high = length;
    let increasing = key(a) < key(b);
    while low < high {
        let mid = low + (high - low) / 2;
        let sample = interpolate(a, b, mid, length);
        if sample == p {
            return true;
        }
        if (key(sample) < key(p)) == increasing {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    false
}

/// Shortest directed walks to approved endpoints. Only shared E7 vertices
/// connect roads. An unambiguous interior checkpoint can join its own edge.
#[must_use]
pub fn reachable_walks(
    routes: &BTreeMap<String, AvaiaWalk>,
    origin: GeoCoordinate,
) -> BTreeMap<String, AvaiaWalk> {
    let start = key(origin);
    let mut edges: BTreeMap<Key, Vec<(Key, u32)>> = BTreeMap::new();
    let mut interior = BTreeMap::new();
    for route in routes.values() {
        for (pair, mm) in route.points.windows(2).zip(route.along_mm.windows(2)) {
            let (a, b) = (pair[0], pair[1]);
            let length = mm[1] - mm[0];
            edges.entry(key(a)).or_default().push((key(b), length));
            edges.entry(key(b)).or_default();
            if inside(a, b, origin, length) {
                interior.insert((key(a), key(b)), b);
            }
        }
    }
    if !edges.contains_key(&start) && interior.len() == 1 {
        for b in interior.values() {
            if let Ok(leg) = AvaiaWalk::from_points(vec![origin, *b]) {
                edges.insert(start, vec![(key(*b), leg.progress().remaining_mm)]);
            }
        }
    }
    let mut best = BTreeMap::from([(start, (0_u32, start))]);
    let mut queue = BinaryHeap::from([Reverse((0_u32, start))]);
    while let Some(Reverse((cost, node))) = queue.pop() {
        if best[&node].0 != cost {
            continue;
        }
        for &(next, length) in edges.get(&node).into_iter().flatten() {
            let total = cost + length;
            if total <= MAX_WALK_ROUTE_MM && best.get(&next).is_none_or(|old| total < old.0) {
                best.insert(next, (total, node));
                queue.push(Reverse((total, next)));
            }
        }
    }
    let mut result = BTreeMap::new();
    for (name, approved) in routes {
        // Keep an explicitly approved start-to-end itinerary intact, including loops.
        if approved.points[0] == origin {
            result.insert(name.clone(), approved.clone());
            continue;
        }
        let mut node = key(*approved.points.last().expect("validated walk"));
        let mut path = Vec::new();
        while node != start && path.len() < MAX_WALK_ROUTE_POINTS {
            let Some(&(_, parent)) = best.get(&node) else {
                break;
            };
            path.push(GeoCoordinate::new(node.0, node.1).expect("validated vertex"));
            node = parent;
        }
        if node == start && !path.is_empty() {
            path.push(origin);
            path.reverse();
            if let Ok(walk) = AvaiaWalk::from_points(path) {
                result.insert(name.clone(), walk);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: i32, y: i32) -> GeoCoordinate {
        GeoCoordinate::new(305_000_000 + x, 504_000_000 + y).unwrap()
    }

    #[test]
    fn resumes_from_a_quantized_step_and_turns_only_at_shared_vertices() {
        let a = point(3000, 1200);
        let b = point(0, 0);
        let c = point(0, 3000);
        let first = AvaiaWalk::from_points(vec![a, b]).unwrap();
        let mut moving = first.clone();
        let p = moving.advance(1234).unwrap().coordinate;
        let routes = BTreeMap::from([
            ("junction".into(), first),
            ("gate".into(), AvaiaWalk::from_points(vec![b, c]).unwrap()),
        ]);
        assert_eq!(reachable_walks(&routes, p)["gate"].points(), &[p, b, c]);
        assert_eq!(reachable_walks(&routes, a)["gate"].points(), &[a, b, c]);
        assert!(reachable_walks(&routes, c).is_empty());
        assert!(reachable_walks(&routes, point(-1, 1)).is_empty());
    }

    #[test]
    fn geometric_crossings_are_not_junctions() {
        let a = point(-100, 0);
        let b = point(100, 0);
        let c = point(0, -100);
        let d = point(0, 100);
        let routes = BTreeMap::from([
            ("east".into(), AvaiaWalk::from_points(vec![a, b]).unwrap()),
            ("north".into(), AvaiaWalk::from_points(vec![c, d]).unwrap()),
        ]);
        assert!(!reachable_walks(&routes, a).contains_key("north"));
        assert!(reachable_walks(&routes, point(0, 0)).is_empty());
    }
}
