// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Per-entity runtime composition for decorative animal simulation.

use crate::patrol::{Patrol, PatrolPosition};
use crate::simulation::{Assignment, AssignmentOutcome, EntityState, FinalSnapshot};
use crate::sync::{Change, Update};

/// A host-owned animal runtime. All replicas must use the same validated
/// patrol and world/entity identifiers. Coordination and authentication remain
/// external; this type never elects itself or trusts a network sender ID.
#[derive(Debug)]
pub struct AnimalRuntime {
    world_id: String,
    entity_id: String,
    runtime_id: u64,
    patrol: Patrol,
    state: EntityState<u64>,
    last_tick_ms: Option<u64>,
}

impl AnimalRuntime {
    /// Starts from a committed assignment and the latest accepted active time.
    #[must_use]
    pub fn new(
        world_id: String,
        entity_id: String,
        runtime_id: u64,
        patrol: Patrol,
        state: EntityState<u64>,
    ) -> Self {
        Self {
            world_id,
            entity_id,
            runtime_id,
            patrol,
            state,
            last_tick_ms: None,
        }
    }

    /// Reads the same decorative position on owners and replicas.
    #[must_use]
    pub fn position(&self) -> PatrolPosition {
        self.patrol.sample(*self.state.snapshot())
    }

    /// State for checkpoint persistence or a final handoff snapshot.
    #[must_use]
    pub const fn state(&self) -> &EntityState<u64> {
        &self.state
    }

    /// Applies an externally committed assignment. Never counts time from
    /// another runtime's clock. Replayed assignments do not reset the clock.
    pub fn assign(
        &mut self,
        assignment: Assignment,
        final_snapshot: Option<FinalSnapshot<u64>>,
    ) -> AssignmentOutcome {
        let final_snapshot =
            final_snapshot.filter(|snapshot| snapshot.snapshot >= *self.state.snapshot());
        let outcome = self.state.assign(assignment, final_snapshot);
        if matches!(
            outcome,
            AssignmentOutcome::Applied | AssignmentOutcome::AppliedWithoutSnapshot
        ) {
            self.last_tick_ms = None;
        }
        outcome
    }

    /// Advances only the committed local simulator. The first tick anchors the
    /// local monotonic clock; sleeping time and remote time are never counted.
    /// Returns a full snapshot for the host to pace and distribute.
    pub fn tick(&mut self, now_ms: u64) -> Option<Update<u64>> {
        let assignment = self.state.assignment();
        if assignment.simulator != Some(self.runtime_id) {
            return None;
        }
        let Some(previous) = self.last_tick_ms else {
            self.last_tick_ms = Some(now_ms);
            return None;
        };
        let delta = now_ms.checked_sub(previous)?;
        if delta == 0 {
            return None;
        }
        let elapsed = self.state.snapshot().checked_add(delta)?;
        let sequence = match self.state.sequence() {
            Some(previous) => previous.checked_add(1)?,
            None => 0,
        };
        if !self
            .state
            .update(self.runtime_id, assignment.epoch, sequence, elapsed)
        {
            return None;
        }
        self.last_tick_ms = Some(now_ms);
        Some(Update {
            world_id: self.world_id.clone(),
            entity_id: self.entity_id.clone(),
            epoch: assignment.epoch,
            sequence,
            change: Change::Snapshot { state: elapsed },
        })
    }

    /// Accepts a full snapshot from the authenticated remote simulator.
    /// A caller must authenticate the sender and route within the same world.
    pub fn receive(&mut self, sender: u64, update: &Update<u64>) -> bool {
        if sender == self.runtime_id
            || update.world_id != self.world_id
            || update.entity_id != self.entity_id
        {
            return false;
        }
        let Change::Snapshot { state } = &update.change else {
            return false;
        };
        if *state < *self.state.snapshot() {
            return false;
        }
        self.state
            .update(sender, update.epoch, update.sequence, *state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use h3o::CellIndex;

    fn runtime(id: u64, assignment: Assignment) -> AnimalRuntime {
        let a = "8c1e6384a7593ff";
        let origin = a.parse::<CellIndex>().unwrap();
        let b = origin
            .grid_disk_safe(1)
            .find(|cell| *cell != origin)
            .unwrap()
            .to_string();
        AnimalRuntime::new(
            "world".to_owned(),
            "animal:1".to_owned(),
            id,
            Patrol::new(&[a, &b], 1000, 200).unwrap(),
            EntityState::new(assignment, 0),
        )
    }

    #[test]
    fn two_hosts_share_motion_and_handoff_without_counting_sleep() {
        let first = Assignment {
            epoch: 1,
            simulator: Some(10),
        };
        let mut owner = runtime(10, first);
        let mut replica = runtime(20, first);
        assert!(owner.tick(100).is_none());
        assert!(replica.tick(9000).is_none());
        let update = owner.tick(450).unwrap();
        assert!(replica.receive(10, &update));
        assert_eq!(owner.position(), replica.position());
        assert!(owner.tick(449).is_none());

        let sleep = Assignment {
            epoch: 2,
            simulator: None,
        };
        assert_eq!(owner.assign(sleep, None), AssignmentOutcome::Applied);
        assert_eq!(replica.assign(sleep, None), AssignmentOutcome::Applied);
        assert!(owner.tick(5000).is_none());
        assert!(replica.tick(90000).is_none());
        let awake = Assignment {
            epoch: 3,
            simulator: Some(20),
        };
        assert_eq!(owner.assign(awake, None), AssignmentOutcome::Applied);
        assert_eq!(replica.assign(awake, None), AssignmentOutcome::Applied);
        assert_eq!(owner.position(), replica.position());
        assert!(replica.tick(100_000).is_none());
        assert!(owner.tick(6000).is_none());
        let update = replica.tick(100_100).unwrap();
        assert!(owner.receive(20, &update));
        assert_eq!(*owner.state().snapshot(), 450);
        assert_eq!(owner.position(), replica.position());
    }

    #[test]
    fn rejects_foreign_and_old_authority_snapshots() {
        let assignment = Assignment {
            epoch: 2,
            simulator: Some(20),
        };
        let mut replica = runtime(10, assignment);
        let update = |entity: &str, epoch| Update {
            world_id: "world".to_owned(),
            entity_id: entity.to_owned(),
            epoch,
            sequence: 0,
            change: Change::Snapshot { state: 100 },
        };
        assert!(!replica.receive(20, &update("animal:2", 2)));
        assert!(!replica.receive(20, &update("animal:1", 1)));
        assert!(!replica.receive(99, &update("animal:1", 2)));
        assert!(replica.receive(20, &update("animal:1", 2)));
        assert!(!replica.receive(20, &update("animal:1", 2)));
    }
}
