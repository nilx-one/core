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
        "find":{"kind":"seeds","source":"cell"},"refusal":null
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
        "observer":"manual_bond","at":at(0,0),"signals":[signal("a",0,0)]
    }});
    let origin = GeoCoordinate::new(0, 0).unwrap();
    for y in [1347, 1348, 1349, 1437, 1438, 2697, 2698, 2784, 2785, 2800] {
        input["radar"]["signals"][0]["at"] = at(0, y);
        let distance = distance_meters(origin, GeoCoordinate::new(0, y).unwrap());
        let result = run(&input);
        assert_eq!(result["sectors"]["n"].is_object(), distance <= 30);
        assert_eq!(
            result["sectors"]["n"]["inspect"].is_object(),
            distance <= 15
        );
        if distance <= 15 {
            assert_eq!(result["sectors"]["n"]["inspect"]["amount"], 30);
        }
    }
    assert_eq!(
        distance_meters(origin, GeoCoordinate::new(0, 1349).unwrap()),
        15
    );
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
        "state":done["state"],"now_ms":959_899,"expected_revision":4,"action":"work"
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
        "observer":"manual_bond","at":at(1_799_999_500,0),
        "signals":[signal("a",-1_799_999_500,0)]
    }});
    assert_eq!(run(&input)["sectors"]["e"]["id"], "a");
}

#[test]
fn requires_explicit_verdict_and_rejects_extra_orb_fields() {
    let mut input = json!({"radar":{
        "observer":"manual_bond","at":at(0,0),"signals":[signal("a",0,0)]
    }});
    input["radar"]["signals"][0]["find"] = json!({"kind":"orb","junk":1});
    assert_eq!(run(&input)["error"], "invalid");
    input["radar"]["signals"][0]["find"] = json!({"kind":"orb"});
    assert_eq!(run(&input)["sectors"]["here"]["inspect"]["kind"], "orb");
    input["radar"]["signals"][0]
        .as_object_mut()
        .unwrap()
        .remove("refusal");
    assert_eq!(run(&input)["error"], "invalid");
}

#[test]
fn paused_rest_recovers_credit_without_work_or_a_second_charge() {
    let state = json!({"revision":0,"at_ms":0,"credit_ms":4_500_000,"job":null});
    let start = json!({"start":{"cell":"x","distance_m":0,"artifacts":0}});
    let started = transition(&state, 0, &start);
    assert_eq!(
        transition(&started["state"], 1, &json!("rest"))["error"],
        "invalid"
    );
    let paused = transition(&started["state"], 0, &json!("pause"));
    let rest = transition(&paused["state"], 4_500_000, &json!("rest"));
    assert_eq!(rest["state"]["credit_ms"], 4_500_000);
    assert_eq!(rest["state"]["job"], paused["state"]["job"]);
    assert_eq!(rest["completed"], Value::Null);
    let resumed = transition(&rest["state"], 4_500_000, &json!("resume"));
    assert_eq!(resumed["state"]["credit_ms"], 4_500_000);
    assert_eq!(resumed["state"]["job"]["remaining_ms"], 60_000);
}

#[test]
fn cell_radar_updates_sectors_and_retains_selected_cell() {
    let mut input = json!({"cell_radar":{
        "at":at(0,0),"selected":"c",
        "cells":[
            {"id":"a","at":at(-1200,1400)},
            {"id":"b","at":at(0,1500)},
            {"id":"c","at":at(1300,1300)}
        ]
    }});
    let result = run(&input);
    assert_eq!(result["sectors"]["nw"]["id"], "a");
    assert_eq!(result["sectors"]["n"]["id"], "b");
    assert_eq!(result["sectors"]["ne"]["id"], "c");
    assert_eq!(result["selected"]["distance_m"], 20);
    assert_eq!(result["selected"]["direction"], "ne");
    assert_eq!(result["selected"]["at_reveal_distance"], false);
    input["cell_radar"]["at"] = at(1000, 1000);
    let result = run(&input);
    assert_eq!(result["sectors"]["nw"]["id"], "b");
    assert_eq!(result["selected"]["id"], "c");
    assert_eq!(result["selected"]["distance_m"], 4);
    assert_eq!(result["selected"]["at_reveal_distance"], true);
    assert_eq!(result["selected"]["direction"], "here");
    input["cell_radar"]["at"] = at(1300, 850);
    assert_eq!(run(&input)["selected"]["distance_m"], 5);
    assert_eq!(run(&input)["selected"]["at_reveal_distance"], false);
    assert_eq!(run(&input)["selected"]["direction"], "n");
}

#[test]
fn a_cell_radar_reaches_the_neighbours_of_a_real_cell() {
    // The middle of the resolution 9 cell 891e6384a2fffff in Kyiv, and a point
    // just inside it at each edge it shares with a neighbour.
    let neighbours = [
        ("891e6384a23ffff", 305_212_316, 504_505_964, "nw", 160),
        ("891e6384a27ffff", 305_235_820, 504_503_909, "ne", 156),
        ("891e6384b5bffff", 305_245_616, 504_490_854, "e", 168),
        ("891e63ba497ffff", 305_231_782, 504_479_835, "se", 160),
        ("891e63ba493ffff", 305_208_279, 504_481_890, "sw", 156),
        ("891e6384a2bffff", 305_198_482, 504_494_945, "w", 168),
    ];
    let cells: Vec<_> = neighbours
        .iter()
        .map(|&(id, x, y, ..)| json!({"id":id,"at":at(x,y)}))
        .collect();
    for (id, .., direction, distance) in neighbours {
        let result = run(&json!({"cell_radar":{
            "at":at(305_222_049,504_492_900),"selected":id,"cells":cells
        }}));
        assert_eq!(result["sectors"].as_object().unwrap().len(), 6);
        let expected = json!({"id":id,"distance_m":distance,"at_reveal_distance":false});
        assert_eq!(result["sectors"][direction], expected);
        assert_eq!(result["selected"]["id"], id);
        assert_eq!(result["selected"]["direction"], direction);
    }
}

#[test]
fn central_square_shows_only_the_nearest_find() {
    // About 2 m north, 3 m west and 4 m east: one square, one answer.
    let mut input = json!({"radar":{
        "observer":"manual_bond","at":at(0,0),
        "signals":[signal("c",360,0),signal("b",-270,0),signal("a",0,180)]
    }});
    let result = run(&input);
    assert_eq!(result["sectors"].as_object().unwrap().len(), 1);
    assert_eq!(result["sectors"]["here"]["id"], "a");
    input["radar"]["signals"] = json!([signal("b", 0, 180), signal("a", 180, 0)]);
    assert_eq!(run(&input)["sectors"]["here"]["id"], "a");
    // The next find out keeps its own sector.
    input["radar"]["signals"] = json!([signal("a", 0, 180), signal("b", 0, 460)]);
    let result = run(&input);
    assert_eq!(result["sectors"]["here"]["id"], "a");
    assert_eq!(result["sectors"]["n"]["id"], "b");
}

#[test]
fn central_square_edge_is_inclusive_at_five_metres() {
    // At 60 degrees north one E7 step east is about half a centimetre.
    let latitude = 600_000_000;
    let origin = GeoCoordinate::new(0, latitude).unwrap();
    for (x, east_cm, direction) in [
        (900, 500, "here"),
        (901, 501, "e"),
        (-900, -500, "here"),
        (-901, -501, "w"),
    ] {
        let target = GeoCoordinate::new(x, latitude).unwrap();
        assert_eq!(local_offset_cm(origin, target), (east_cm, 0));
        let result = run(&json!({"radar":{
            "observer":"manual_bond","at":at(0,latitude),"selected":"a",
            "signals":[signal("a",x,latitude)]
        }}));
        assert_eq!(result["sectors"][direction]["id"], "a");
        assert_eq!(result["selected"]["direction"], direction);
    }
    // It is a square: the corner is about 7 m away and still here.
    for (x, y, direction) in [(450, 450, "here"), (451, 451, "ne")] {
        let result = run(&json!({"radar":{
            "observer":"manual_bond","at":at(0,0),"signals":[signal("a",x,y)]
        }}));
        assert_eq!(result["sectors"][direction]["id"], "a");
    }
}

#[test]
fn a_cell_keeps_its_compass_direction_until_it_can_be_revealed() {
    let project = |cells: &[(&str, i32, i32)]| {
        let cells: Vec<_> = cells
            .iter()
            .map(|&(id, x, y)| json!({"id":id,"at":at(x,y)}))
            .collect();
        run(&json!({"cell_radar":{"at":at(0,0),"selected":"c","cells":cells}}))
    };
    for x in (-600..=600).step_by(50) {
        for y in (-600..=600).step_by(50) {
            let selected = &project(&[("c", x, y)])["selected"];
            assert_eq!(
                selected["direction"] == "here",
                selected["at_reveal_distance"] == true,
                "{x} {y}"
            );
        }
    }
    // Inside the find square, but not revealable yet: both cells stay visible.
    let result = project(&[("b", -440, 440), ("c", 440, 440)]);
    assert_eq!(result["sectors"]["nw"]["id"], "b");
    assert_eq!(result["sectors"]["ne"]["id"], "c");
    // Both revealable: the nearest is here, the selection is not lost.
    let result = project(&[("b", -100, 0), ("c", 300, 0)]);
    assert_eq!(result["sectors"].as_object().unwrap().len(), 1);
    assert_eq!(result["sectors"]["here"]["id"], "b");
    assert_eq!(result["selected"]["id"], "c");
    assert_eq!(result["selected"]["direction"], "here");
}
