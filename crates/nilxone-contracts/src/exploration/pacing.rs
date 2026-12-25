// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Separate exploration allowance in milliseconds of earned rest.
//! Persist state with compare-and-swap on revision per owned Avaia.
//! Only the host may attest starts, active work and eligible rest.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{REVEAL_DISTANCE_METERS, avaia_proximity};

const FULL: u32 = 36_000_000;
const COST: u32 = FULL / 8;
const CAP: u64 = 3_600_000;
const FAR: u32 = 1_000_000;

fn duration(distance_m: u32, artifacts: u32) -> Option<u64> {
    let anchor = REVEAL_DISTANCE_METERS;
    if distance_m < anchor {
        return avaia_proximity(distance_m, artifacts, false).duration_ms;
    }
    let base = avaia_proximity(anchor, artifacts, false).duration_ms?;
    let delta = u64::from(distance_m.min(FAR) - anchor);
    Some(base + (CAP - base) * delta / u64::from(FAR - anchor))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    cell: String,
    remaining_ms: u64,
    paused: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    revision: u32,
    at_ms: u64,
    credit_ms: u32,
    job: Option<Job>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Start {
        cell: String,
        distance_m: u32,
        artifacts: u32,
    },
    Work,
    Pause,
    Resume,
    Cancel,
    Rest,
    Idle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    state: State,
    expected_revision: u32,
    now_ms: u64,
    action: Action,
}

pub(super) fn step(input: Input) -> Option<Value> {
    let mut state = input.state;
    if state.revision != input.expected_revision {
        return Some(json!({"error":"stale"}));
    }
    let elapsed = input.now_ms.checked_sub(state.at_ms)?;
    if state.credit_ms > FULL || input.now_ms > (1_u64 << 53) - 1 {
        return None;
    }
    if let Some(job) = &state.job
        && (job.cell.trim().is_empty() || !(1..=CAP).contains(&job.remaining_ms))
    {
        return None;
    }
    let mut completed = None;
    match input.action {
        Action::Start {
            cell,
            distance_m,
            artifacts,
        } if state.job.is_none() && !cell.trim().is_empty() => {
            if state.credit_ms < COST {
                let wait = COST - state.credit_ms;
                return Some(json!({
                    "error":"exhausted", "rest_needed_ms":wait, "credit_ms":state.credit_ms
                }));
            }
            state.credit_ms -= COST;
            state.job = Some(Job {
                cell,
                remaining_ms: duration(distance_m, artifacts)?,
                paused: false,
            });
        }
        Action::Work => {
            let job = state.job.as_mut().filter(|job| !job.paused)?;
            job.remaining_ms = job.remaining_ms.saturating_sub(elapsed);
            if job.remaining_ms == 0 {
                completed = Some(state.job.take()?.cell);
            }
        }
        Action::Pause => state.job.as_mut().filter(|job| !job.paused)?.paused = true,
        Action::Resume => state.job.as_mut().filter(|job| job.paused)?.paused = false,
        Action::Cancel => {
            state.job.take()?;
        }
        Action::Rest if state.job.as_ref().is_none_or(|job| job.paused) => {
            let earned = u32::try_from(elapsed.min(u64::from(FULL))).ok()?;
            state.credit_ms = (state.credit_ms + earned).min(FULL);
        }
        Action::Idle => {}
        _ => return None,
    }
    state.at_ms = input.now_ms;
    state.revision = state.revision.checked_add(1)?;
    Some(json!({"state":state,"completed":completed}))
}

#[test]
fn monotone_across_old_thresholds() {
    for count in [0, 1, 5, u32::MAX] {
        let times = [15, 4499, 4500, 4501, 4999, 5000, 5001, FAR, u32::MAX]
            .map(|m| duration(m, count).unwrap());
        assert!(times.is_sorted());
        assert_eq!(times[0], 60_000);
        assert_eq!(times[7], CAP);
        assert_eq!(times[8], CAP);
    }
    assert_eq!(duration(4500, 5), duration(4500, 6));
}
