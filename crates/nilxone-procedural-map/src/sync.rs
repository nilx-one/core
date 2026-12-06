// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Transport-independent interest and update pacing for procedural entities.

use h3o::{CellIndex, Resolution};
use serde::{Deserialize, Deserializer, Serialize, de};

/// Authority and sequence are scoped to one entity in one world.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update<T> {
    #[serde(deserialize_with = "deserialize_id")]
    pub world_id: String,
    #[serde(deserialize_with = "deserialize_id")]
    pub entity_id: String,
    pub epoch: u64,
    pub sequence: u64,
    pub change: Change<T>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-' | b'_'))
}

fn deserialize_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let id = String::deserialize(deserializer)?;
    if !valid_id(&id) {
        return Err(de::Error::custom("invalid procedural identifier"));
    }
    Ok(id)
}

/// Receiver decision after transport authentication. Only a missing base
/// in the committed stream requests recovery; foreign or stale traffic does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveDecision {
    Apply,
    Ignore,
    RequestSnapshot,
}

impl<T> Update<T> {
    /// Classifies an authenticated update against the subscribed entity and
    /// committed epoch. The host advances the cursor only after applying state.
    #[must_use]
    pub fn receive_decision(
        &self,
        world_id: &str,
        entity_id: &str,
        committed_epoch: u64,
        last_applied: Option<(u64, u64)>,
    ) -> ReceiveDecision {
        if self.world_id != world_id
            || self.entity_id != entity_id
            || self.epoch != committed_epoch
            || last_applied.is_some_and(|cursor| (self.epoch, self.sequence) <= cursor)
        {
            return ReceiveDecision::Ignore;
        }

        match &self.change {
            Change::Snapshot { .. } => ReceiveDecision::Apply,
            Change::Delta { base_sequence, .. } if *base_sequence >= self.sequence => {
                ReceiveDecision::Ignore
            }
            Change::Delta { .. } if self.applies_to(last_applied) => ReceiveDecision::Apply,
            Change::Delta { .. } => ReceiveDecision::RequestSnapshot,
        }
    }

    /// Checks the receiver's cursor for this world and entity, after the host
    /// has authenticated the sender and checked the committed epoch.
    #[must_use]
    pub fn applies_to(&self, last_applied: Option<(u64, u64)>) -> bool {
        if last_applied.is_some_and(|cursor| (self.epoch, self.sequence) <= cursor) {
            return false;
        }
        match &self.change {
            Change::Snapshot { .. } => true,
            Change::Delta { base_sequence, .. } => {
                last_applied == Some((self.epoch, *base_sequence))
            }
        }
    }
}

/// A complete state for subscriptions and recovery, or an incremental change
/// against a specific sequence. A recipient missing the base needs a snapshot.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change<T> {
    Snapshot { state: T },
    Delta { base_sequence: u64, state: T },
}

/// Interest queries require resolution-9 world cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidResolution;

/// Checks interest within a host-selected ring. Configure the ring to cover
/// the standby radius when this filter also controls standby delivery.
/// The caller must independently authorize both ends for the same world.
///
/// # Errors
/// Returns an error if either cell is outside the world resolution.
pub fn nearby(
    entity_cell: CellIndex,
    recipient_cell: CellIndex,
    ring: u8,
) -> Result<bool, InvalidResolution> {
    if entity_cell.resolution() != Resolution::Nine
        || recipient_cell.resolution() != Resolution::Nine
    {
        return Err(InvalidResolution);
    }
    Ok(entity_cell
        .grid_disk_safe(u32::from(ring))
        .any(|cell| cell == recipient_cell))
}

/// Paces a single entity's motion stream using the host's monotonic clock.
/// Coalesced motion is emitted as complete state, so it has no delta base.
/// The host assigns a sequence when publishing the returned snapshot.
#[derive(Debug)]
pub struct MotionQueue<T> {
    last_sent_ms: Option<u64>,
    pending: Option<T>,
}

impl<T> Default for MotionQueue<T> {
    fn default() -> Self {
        Self {
            last_sent_ms: None,
            pending: None,
        }
    }
}

impl<T> MotionQueue<T> {
    /// Replaces unsent motion with the latest available state.
    pub fn push(&mut self, motion: T) {
        self.pending = Some(motion);
    }

    /// Records an immediate full-state publication and clears superseded motion.
    pub fn record_snapshot(&mut self, now_ms: u64) {
        self.pending = None;
        self.last_sent_ms = Some(self.last_sent_ms.map_or(now_ms, |last| last.max(now_ms)));
    }

    /// Takes the latest pending motion once the current interval has elapsed.
    /// The host can change the interval as distance or link conditions change.
    pub fn take_due(&mut self, now_ms: u64, interval_ms: u64) -> Option<Change<T>> {
        if self
            .last_sent_ms
            .is_some_and(|last| now_ms < last.saturating_add(interval_ms))
        {
            return None;
        }
        let motion = self.pending.take()?;
        self.last_sent_ms = Some(now_ms);
        Some(Change::Snapshot { state: motion })
    }
}

/// Maximum UTF-8 payload size for the unreliable procedural snapshot channel.
pub const MAX_PEER_SNAPSHOT_BYTES: usize = 16 * 1024;

/// Shared transport label; adapters must not define a second wire protocol.
pub const PEER_SNAPSHOT_CHANNEL: &str = "nilx-one.procedural.snapshot.v1";

/// A rejection leaves the entity and its cursor unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerSnapshotError {
    InvalidWire,
    TooLarge,
    WrongEntity,
    NotInterested,
    NotSimulator,
    WrongEpoch,
    StaleSequence,
    DeltaUnsupported,
}

/// Applies a full snapshot from an authenticated peer. The host supplies
/// the peer runtime ID, committed entity state, and authorized world/cells;
/// these values must never be inferred from the incoming payload.
///
/// # Errors
/// Rejects malformed, oversized, misrouted, out-of-interest or unauthorized
/// snapshots, and stale epochs/sequences. Deltas require a reliable channel.
pub fn receive_peer_snapshot<T: serde::de::DeserializeOwned>(
    wire: &str,
    sender: u64,
    scope: &PeerScope<'_>,
    entity: &mut crate::simulation::EntityState<T>,
) -> Result<(), PeerSnapshotError> {
    if wire.len() > MAX_PEER_SNAPSHOT_BYTES {
        return Err(PeerSnapshotError::TooLarge);
    }
    let update: Update<T> =
        serde_json::from_str(wire).map_err(|_| PeerSnapshotError::InvalidWire)?;
    if update.world_id != scope.world_id || update.entity_id != scope.entity_id {
        return Err(PeerSnapshotError::WrongEntity);
    }
    if nearby(scope.entity_cell, scope.recipient_cell, scope.ring) != Ok(true) {
        return Err(PeerSnapshotError::NotInterested);
    }
    let assignment = entity.assignment();
    if assignment.simulator != Some(sender) {
        return Err(PeerSnapshotError::NotSimulator);
    }
    if assignment.epoch != update.epoch {
        return Err(PeerSnapshotError::WrongEpoch);
    }
    let Change::Snapshot { state } = update.change else {
        return Err(PeerSnapshotError::DeltaUnsupported);
    };
    if !entity.update(sender, update.epoch, update.sequence, state) {
        return Err(PeerSnapshotError::StaleSequence);
    }
    Ok(())
}

/// Host-authorized routing scope for one entity and one receiving runtime.
/// The host must establish world membership and authenticate each peer.
pub struct PeerScope<'a> {
    pub world_id: &'a str,
    pub entity_id: &'a str,
    pub entity_cell: CellIndex,
    pub recipient_cell: CellIndex,
    pub ring: u8,
}

/// Encodes a complete state for an unreliable peer transport.
///
/// # Errors
/// Rejects invalid identifiers, deltas, serialization errors or oversized
/// snapshots.
pub fn encode_peer_snapshot<T: Serialize>(update: &Update<T>) -> Result<String, PeerSnapshotError> {
    if !valid_id(&update.world_id) || !valid_id(&update.entity_id) {
        return Err(PeerSnapshotError::InvalidWire);
    }
    if !matches!(&update.change, Change::Snapshot { .. }) {
        return Err(PeerSnapshotError::DeltaUnsupported);
    }
    let wire = serde_json::to_string(update).map_err(|_| PeerSnapshotError::InvalidWire)?;
    if wire.len() > MAX_PEER_SNAPSHOT_BYTES {
        return Err(PeerSnapshotError::TooLarge);
    }
    Ok(wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_snapshots_fence_replays_and_handoffs() {
        use crate::simulation::{Assignment, EntityState};

        let cell = "8928308280fffff".parse().unwrap();
        let scope = PeerScope {
            world_id: "world",
            entity_id: "map-v1:2",
            entity_cell: cell,
            recipient_cell: cell,
            ring: 0,
        };
        let mut entity = EntityState::new(
            Assignment {
                epoch: 2,
                simulator: Some(10),
            },
            0_u8,
        );
        let mut update = Update {
            world_id: "world".into(),
            entity_id: "map-v1:2".into(),
            epoch: 2,
            sequence: 9_007_199_254_740_993,
            change: Change::Snapshot { state: 7_u8 },
        };
        let wire = encode_peer_snapshot(&update).unwrap();
        assert_eq!(
            receive_peer_snapshot(&wire, 99, &scope, &mut entity),
            Err(PeerSnapshotError::NotSimulator)
        );
        assert_eq!(
            receive_peer_snapshot(&wire, 10, &scope, &mut entity),
            Ok(())
        );
        assert_eq!(entity.sequence(), Some(update.sequence));
        assert_eq!(
            receive_peer_snapshot(&wire, 10, &scope, &mut entity),
            Err(PeerSnapshotError::StaleSequence)
        );
        entity.assign(
            Assignment {
                epoch: 3,
                simulator: Some(20),
            },
            None,
        );
        assert_eq!(
            receive_peer_snapshot(&wire, 20, &scope, &mut entity),
            Err(PeerSnapshotError::WrongEpoch)
        );
        update.epoch = 3;
        update.sequence = 0;
        update.change = Change::Snapshot { state: 8 };
        let wire = encode_peer_snapshot(&update).unwrap();
        assert_eq!(
            receive_peer_snapshot(&wire, 10, &scope, &mut entity),
            Err(PeerSnapshotError::NotSimulator)
        );
        let distant = PeerScope {
            recipient_cell: "89194ad14c3ffff".parse().unwrap(),
            ..scope
        };
        assert_eq!(
            receive_peer_snapshot(&wire, 20, &distant, &mut entity),
            Err(PeerSnapshotError::NotInterested)
        );
        assert_eq!(
            receive_peer_snapshot(
                &wire.replace("map-v1:2", "map-v1:3"),
                20,
                &scope,
                &mut entity
            ),
            Err(PeerSnapshotError::WrongEntity)
        );
        assert_eq!(
            receive_peer_snapshot(&wire, 20, &scope, &mut entity),
            Ok(())
        );
        assert_eq!(entity.snapshot(), &8);
        assert_eq!(entity.snapshot(), &8);
    }

    #[test]
    fn peer_snapshots_refuse_oversized_and_delta_payloads() {
        use crate::simulation::{Assignment, EntityState};

        let cell = "8928308280fffff".parse().unwrap();
        let scope = PeerScope {
            world_id: "world",
            entity_id: "map-v1:2",
            entity_cell: cell,
            recipient_cell: cell,
            ring: 0,
        };
        let mut entity = EntityState::new(
            Assignment {
                epoch: 3,
                simulator: Some(20),
            },
            8_u8,
        );
        let mut update = Update {
            world_id: "world".into(),
            entity_id: "map-v1:2".into(),
            epoch: 3,
            sequence: 0,
            change: Change::Snapshot { state: 8_u8 },
        };
        assert_eq!(
            receive_peer_snapshot(
                &" ".repeat(MAX_PEER_SNAPSHOT_BYTES + 1),
                20,
                &scope,
                &mut entity
            ),
            Err(PeerSnapshotError::TooLarge)
        );
        update.change = Change::Delta {
            base_sequence: 0,
            state: 9,
        };
        assert_eq!(
            encode_peer_snapshot(&update),
            Err(PeerSnapshotError::DeltaUnsupported)
        );
        let delta = serde_json::to_string(&update).unwrap();
        assert_eq!(
            receive_peer_snapshot(&delta, 20, &scope, &mut entity),
            Err(PeerSnapshotError::DeltaUnsupported)
        );
        assert_eq!(entity.snapshot(), &8);
    }

    #[test]
    fn validates_wire_and_requires_the_exact_delta_base() {
        let wire = r#"{"world_id":"world","entity_id":"map-v1:2","epoch":2,"sequence":5,"change":{"kind":"delta","base_sequence":3,"state":9}}"#;
        let update: Update<u8> = serde_json::from_str(wire).unwrap();
        assert_eq!(serde_json::to_string(&update).unwrap(), wire);
        assert!(update.applies_to(Some((2, 3))));
        assert!(!update.applies_to(Some((1, 3))));
        assert!(!update.applies_to(Some((2, 4))));
        assert!(!update.applies_to(None));
        let snapshot = Update {
            change: Change::Snapshot { state: 9 },
            ..update
        };
        assert_eq!(
            serde_json::to_string(&snapshot).unwrap(),
            r#"{"world_id":"world","entity_id":"map-v1:2","epoch":2,"sequence":5,"change":{"kind":"snapshot","state":9}}"#
        );
        assert!(snapshot.applies_to(None));
        assert!(!snapshot.applies_to(Some((2, 5))));
        for invalid in [
            wire.replace("map-v1:2", &"a".repeat(129)),
            wire.replace("map-v1:2", "bad id"),
            wire.replace("\"world_id\":", "\"extra\":0,\"world_id\":"),
            wire.replace("\"kind\":", "\"extra\":0,\"kind\":"),
        ] {
            assert!(serde_json::from_str::<Update<u8>>(&invalid).is_err());
        }
    }

    #[test]
    fn reconnect_requests_snapshot_only_for_a_missing_committed_base() {
        let mut update = Update {
            world_id: "world".to_owned(),
            entity_id: "animal:1".to_owned(),
            epoch: 2,
            sequence: 5,
            change: Change::Delta {
                base_sequence: 4,
                state: 9,
            },
        };
        let decide =
            |update: &Update<u8>, cursor| update.receive_decision("world", "animal:1", 2, cursor);
        assert_eq!(decide(&update, None), ReceiveDecision::RequestSnapshot);
        assert_eq!(
            decide(&update, Some((2, 3))),
            ReceiveDecision::RequestSnapshot
        );
        assert_eq!(decide(&update, Some((2, 4))), ReceiveDecision::Apply);
        assert_eq!(decide(&update, Some((2, 5))), ReceiveDecision::Ignore);

        update.epoch = 1;
        assert_eq!(decide(&update, None), ReceiveDecision::Ignore);
        update.epoch = 3;
        assert_eq!(decide(&update, None), ReceiveDecision::Ignore);
        update.epoch = 2;
        update.entity_id = "animal:2".to_owned();
        assert_eq!(decide(&update, None), ReceiveDecision::Ignore);
        update.entity_id = "animal:1".to_owned();
        update.world_id = "other".to_owned();
        assert_eq!(decide(&update, None), ReceiveDecision::Ignore);
        update.world_id = "world".to_owned();
        update.change = Change::Delta {
            base_sequence: 5,
            state: 9,
        };
        assert_eq!(decide(&update, None), ReceiveDecision::Ignore);

        update.change = Change::Snapshot { state: 9 };
        assert_eq!(decide(&update, None), ReceiveDecision::Apply);
        assert_eq!(decide(&update, Some((1, 99))), ReceiveDecision::Apply);
        assert_eq!(decide(&update, Some((2, 5))), ReceiveDecision::Ignore);
    }

    #[test]
    fn limits_fanout_to_the_local_cell_and_its_neighbors() {
        let cell: CellIndex = "8928308280fffff".parse().unwrap();
        let neighbor = cell
            .grid_disk::<Vec<_>>(1)
            .into_iter()
            .find(|candidate| *candidate != cell)
            .unwrap();
        let distant: CellIndex = "89194ad14c3ffff".parse().unwrap();
        assert_eq!(nearby(cell, cell, 0), Ok(true));
        assert_eq!(nearby(cell, neighbor, 1), Ok(true));
        assert_eq!(nearby(cell, distant, 1), Ok(false));
        let farther = cell
            .grid_disk_safe(4)
            .find(|candidate| nearby(cell, *candidate, 1) == Ok(false))
            .unwrap();
        assert_eq!(nearby(cell, farther, 4), Ok(true));
        assert_eq!(
            nearby(cell, cell.parent(Resolution::Eight).unwrap(), 1),
            Err(InvalidResolution)
        );
    }

    #[test]
    fn coalesces_motion_and_clears_it_after_a_full_snapshot() {
        let mut queue = MotionQueue::default();
        queue.push(1);
        assert_eq!(queue.take_due(100, 20), Some(Change::Snapshot { state: 1 }));
        queue.push(2);
        assert_eq!(queue.take_due(110, 20), None);
        queue.push(3);
        assert_eq!(queue.take_due(99, 0), None);
        assert_eq!(queue.take_due(110, 0), Some(Change::Snapshot { state: 3 }));
        queue.push(4);
        queue.record_snapshot(112);
        assert_eq!(queue.take_due(200, 20), None);
    }
}
