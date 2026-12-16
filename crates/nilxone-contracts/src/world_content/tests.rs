// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

use serde_json::json;

use super::*;

const DIGEST: &str = "0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8";

fn motherland() -> serde_json::Value {
    json!({
        "id": "kyiv.motherland",
        "kind": "major_monument",
        "locale": "uk-UA",
        "name": "Батьківщина-Мати",
        "description": null,
        "position": {"longitude_e7": "305631000", "latitude_e7": "504265000"},
        "model": {"path": "/models/kyiv/motherland.glb", "sha256": DIGEST, "revision": "1"},
        "sources": ["osm:way/123", "wikidata:Q1060468"],
        "revision": "1"
    })
}

fn parsed(value: serde_json::Value) -> Result<LandmarkSummary, serde_json::Error> {
    serde_json::from_value(value)
}

#[test]
fn a_reviewed_summary_round_trips_and_classifies_as_a_monument() {
    let wire = motherland();
    let summary = parsed(wire.clone()).expect("motherland");
    assert_eq!(serde_json::to_value(&summary).expect("serialize"), wire);
    assert_eq!(summary.description(), None);
    assert_eq!(summary.revision(), 1);
    let monument = MonumentSummary::try_from(summary).expect("monument");
    assert_eq!(monument.monument_kind(), MonumentKind::Major);
    assert_eq!(monument.id().as_str(), "kyiv.motherland");
}

#[test]
fn a_summary_without_model_or_description_is_normal() {
    let mut wire = motherland();
    wire["model"] = json!(null);
    wire["kind"] = json!("park");
    let summary = parsed(wire).expect("park");
    assert!(summary.model().is_none());
    assert_eq!(
        MonumentSummary::try_from(summary),
        Err(WorldContentError::NotAMonument)
    );
}

#[test]
fn unknown_kinds_and_fields_are_refused_not_mapped() {
    for (field, value) in [
        ("kind", json!("legendary_statue")),
        ("kind", json!("Major_Monument")),
        ("id", json!("art:seg:1:2:e3:1:0")),
        ("id", json!("node/123")),
        ("id", json!("motherland")),
        ("id", json!("Kyiv.motherland")),
        ("locale", json!("UK")),
        ("name", json!("")),
        ("name", json!(" padded")),
        ("description", json!("line\nbreak")),
        ("sources", json!(["b", "a"])),
        ("sources", json!(["a", "a"])),
        ("revision", json!(1)),
    ] {
        let mut wire = motherland();
        wire[field] = value.clone();
        assert!(parsed(wire).is_err(), "{field} = {value}");
    }
    let mut extra = motherland();
    extra["narration"] = json!("generated");
    assert!(parsed(extra).is_err());
    assert_eq!(
        MonumentKind::from_code("medium"),
        Err(WorldContentError::UnknownMonumentKind)
    );
}

#[test]
fn coordinates_out_of_range_are_refused() {
    let mut wire = motherland();
    wire["position"] = json!({"longitude_e7": "1800000001", "latitude_e7": "0"});
    assert!(parsed(wire).is_err());
    let mut wire = motherland();
    wire["position"] = json!({"longitude_e7": "0", "latitude_e7": "-900000001"});
    assert!(parsed(wire).is_err());
}

#[test]
fn a_model_is_a_same_origin_glb_with_a_digest() {
    assert!(ModelAsset::new("/models/a.glb", DIGEST, 1).is_ok());
    for path in [
        "https://cdn.example/a.glb",
        "//cdn.example/a.glb",
        "/models/../a.glb",
        "/models/a.gltf",
        "/models/a.glb?x=1",
        "models/a.glb",
        "/models//a.glb",
    ] {
        assert_eq!(
            ModelAsset::new(path, DIGEST, 1),
            Err(WorldContentError::Model),
            "{path}"
        );
    }
    assert!(ModelAsset::new("/a.glb", &DIGEST.to_uppercase(), 1).is_err());
    assert!(ModelAsset::new("/a.glb", &DIGEST[1..], 1).is_err());
}

#[test]
fn landmarks_and_artifacts_have_separate_identities() {
    let artifact = ArtifactRef::new("art:seg:312346:298243:e2908:1:0").expect("artifact");
    assert!(CatalogId::new(artifact.as_str()).is_err());
    assert!(ArtifactRef::new("kyiv.motherland").is_err());

    let content: WorldContent = serde_json::from_value(json!({
        "type": "artifact",
        "artifact": "art:seg:312346:298243:e2908:1:0"
    }))
    .expect("artifact content");
    assert_eq!(content, WorldContent::Artifact { artifact });
    let landmark: WorldContent =
        serde_json::from_value(json!({"type": "landmark", "landmark": motherland()}))
            .expect("landmark content");
    assert!(matches!(landmark, WorldContent::Landmark { .. }));
    assert!(
        serde_json::from_value::<WorldContent>(
            json!({"type": "monument", "landmark": motherland()})
        )
        .is_err()
    );
}

#[test]
fn the_kind_vocabulary_is_the_versioned_web_mapping() {
    assert_eq!(WORLD_CONTENT_VERSION, 1);
    let codes: Vec<&str> = LandmarkKind::ALL.iter().map(|kind| kind.code()).collect();
    assert_eq!(
        codes,
        [
            "park",
            "lake",
            "nature_reserve",
            "viewpoint",
            "beach",
            "peak",
            "castle",
            "fort",
            "archaeological_site",
            "ruins",
            "historic_building",
            "museum",
            "major_monument",
            "artwork",
            "fountain",
            "bridge",
            "tower",
            "church",
            "small_monument",
            "shrine",
            "cross",
            "spring",
            "bench",
            "picnic_site",
            "information",
            "bird_hide",
            "cairn",
            "camp_site",
        ]
    );
    for kind in LandmarkKind::ALL {
        assert_eq!(LandmarkKind::from_code(kind.code()), Ok(*kind));
        if let Some(monument) = kind.monument_kind() {
            assert_eq!(monument.landmark_kind(), *kind);
        }
    }
    let monuments = LandmarkKind::ALL
        .iter()
        .filter(|kind| kind.monument_kind().is_some())
        .count();
    assert_eq!(monuments, MonumentKind::ALL.len());
}
