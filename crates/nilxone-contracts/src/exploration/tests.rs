// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn run(input: &Value) -> Value {
    serde_json::from_str(&exploration_v1(&input.to_string())).unwrap()
}

fn at(x: i32, y: i32) -> Value {
    json!({"latitude_e7":y.to_string(),"longitude_e7":x.to_string()})
}

fn signal(id: &str, x: i32, y: i32) -> Value {
    json!({
        "id":id, "at":at(x,y), "rarity":"uncommon",
        "find":{"kind":"seeds","source":"cell"}
    })
}

#[test]
fn movement_preserves_the_selected_world_target_without_leaking_details() {
    let mut input = json!({"radar":{
        "observer":"spectate_avaia", "selected":"b",
        "signals":[signal("b",-1200,1200),signal("a",-1200,1200)]
    }});
    for (y, direction) in [(0, "nw"), (1200, "w"), (2400, "sw")] {
        input["radar"]["at"] = at(0, y);
        let result = run(&input);
        assert_eq!(result["sectors"][direction]["id"], "a");
        assert_eq!(result["selected"]["id"], "b");
        assert_eq!(result["selected"]["direction"], direction);
        assert_eq!(result["selected"]["inspect"].is_object(), y == 1200);
    }
    input["radar"]["at"] = at(0, 4000);
    let result = run(&input);
    assert_eq!(result["sectors"], json!({}));
    assert_eq!(result["selected"], Value::Null);
}

#[test]
fn inspect_is_distinct_from_claim_and_range_is_bounded() {
    let mut input = json!({"radar":{
        "observer":"manual_bond","at":at(0,0),
        "signals":[signal("a",2697,0),signal("b",1348,0)]
    }});
    let result = run(&input);
    assert_eq!(result["sectors"]["e"]["inspect"]["amount"], 30);
    input["radar"]["signals"][1]["at"] = at(1349, 0);
    assert_eq!(run(&input)["sectors"]["e"]["inspect"], Value::Null);
    input["radar"]["signals"] = json!([signal("a", 2698, 0)]);
    assert_eq!(run(&input)["sectors"], json!({}));
    input["radar"]["signals"] = json!([signal("a", 0, 0), signal("a", 1, 1)]);
    assert_eq!(run(&input)["error"], "invalid");
    assert_eq!(RarityV3::ALL.map(seeds), [10, 30, 50, 100, 150]);
}

fn transition(state: &Value, now: u64, action: &Value) -> Value {
    run(&json!({"pacing":{
        "state":state,"now_ms":now,"expected_revision":state["revision"],"action":action
    }}))
}

#[test]
fn accepted_starts_charge_once_and_rest_is_explicit() {
    let mut state = json!({"revision":0,"at_ms":0,"credit_ms":36_000_000,"job":null});
    let start = json!({"start":{"cell":"c","distance_m":0,"artifacts":5}});
    for _ in 0..3 {
        state = transition(&state, 0, &start)["state"].take();
        assert_eq!(transition(&state, 0, &start)["error"], "invalid");
        state = transition(&state, 0, &json!("cancel"))["state"].take();
    }
    assert_eq!(state["credit_ms"], 22_500_000);
    let idle = transition(&state, 13_500_000, &json!("idle"));
    assert_eq!(idle["state"]["credit_ms"], 22_500_000);
    let rest = transition(&state, 13_500_000, &json!("rest"));
    assert_eq!(rest["state"]["credit_ms"], 36_000_000);
    assert_eq!(transition(&rest["state"], 1, &start)["error"], "invalid");
    state["credit_ms"] = json!(0);
    assert_eq!(transition(&state, 1, &start)["rest_needed_ms"], 4_500_000);
}

#[test]
fn pause_restart_and_stale_requests_cannot_complete_work_twice() {
    let start = json!({"start":{"cell":"x","distance_m":0,"artifacts":0}});
    let state = json!({"revision":0,"at_ms":0,"credit_ms":4_500_000,"job":null});
    let mut state = transition(&state, 0, &start)["state"].take();
    for (now, action) in [(100, "work"), (100, "pause"), (900_000, "resume")] {
        state = transition(&state, now, &json!(action))["state"].take();
    }
    assert_eq!(state["job"]["remaining_ms"], 59_900);
    let done = transition(&state, 959_900, &json!("work"));
    assert_eq!(done["completed"], "x");
    let retry = run(&json!({"pacing":{
        "state":done["state"],"now_ms":959_900,"expected_revision":4,"action":"work"
    }}));
    assert_eq!(retry["error"], "stale");
}

#[test]
fn all_directions_and_wrapped_longitude() {
    assert_eq!(sector(0, 0), "here");
    assert_eq!(sector(0, 1), "n");
    assert_eq!(sector(1, 1), "ne");
    assert_eq!(sector(1, 0), "e");
    assert_eq!(sector(1, -1), "se");
    assert_eq!(sector(0, -1), "s");
    assert_eq!(sector(-1, -1), "sw");
    assert_eq!(sector(-1, 0), "w");
    assert_eq!(sector(-1, 1), "nw");
    let input = json!({"radar":{
        "observer":"manual_bond","at":at(1_799_999_999,0),
        "signals":[signal("a",-1_799_999_999,0)]
    }});
    assert_eq!(run(&input)["sectors"]["e"]["id"], "a");
}
