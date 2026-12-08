//! Classify the native surface, and optionally compare a real CLI's schema.
//! This records names and top-level fields, not a copy of protocol types.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

fn fields(schema: &Value, definitions: &Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(reference) = schema["$ref"].as_str() {
        let name = reference
            .strip_prefix("#/definitions/")
            .expect("local schema reference");
        names.extend(fields(&definitions[name], definitions));
    }
    if let Some(properties) = schema["properties"].as_object() {
        names.extend(properties.keys().cloned());
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        for variant in schema[key].as_array().into_iter().flatten() {
            names.extend(fields(variant, definitions));
        }
    }
    names
}

fn methods(path: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let schema: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| {
            let name = variant["properties"]["method"]["enum"][0].as_str().unwrap();
            (
                name.to_string(),
                fields(&variant["properties"]["params"], &schema["definitions"]),
            )
        })
        .collect()
}

fn inventory(path: &Path) -> Value {
    let schema: Value = serde_json::from_slice(
        &std::fs::read(path.join("v2/ThreadItemsListResponse.json")).unwrap(),
    )
    .unwrap();
    let definitions = &schema["definitions"];
    let items: BTreeMap<_, _> = definitions["ThreadItem"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let name = item["properties"]["type"]["enum"][0].as_str().unwrap();
            (name.to_string(), fields(item, definitions))
        })
        .collect();
    json!({ "requests": methods(&path.join("ServerRequest.json")), "notifications": methods(&path.join("ServerNotification.json")), "items": items })
}

#[test]
fn native_protocol_inventory_has_an_explicit_disposition_for_every_message() {
    let saved: Value =
        serde_json::from_str(include_str!("fixtures/codex/protocol-inventory.json")).unwrap();
    for section in ["requests", "notifications", "items"] {
        let names = saved["surface"][section].as_object().unwrap();
        let disposition = saved["dispositions"][section].as_object().unwrap();
        assert_eq!(
            names.keys().collect::<BTreeSet<_>>(),
            disposition.keys().collect()
        );
        for (name, reason) in disposition {
            assert!(!reason.as_str().unwrap().is_empty(), "{section}: {name}");
        }
    }
    for (name, disposition) in saved["dispositions"]["requests"].as_object().unwrap() {
        assert_eq!(
            acp_adapter::codex::asks::answers(name),
            disposition.as_str().unwrap().starts_with("translated:"),
            "{name}"
        );
    }
    for (name, disposition) in saved["dispositions"]["items"].as_object().unwrap() {
        assert_eq!(
            acp_adapter::codex::items::is_tool(&json!({ "type": name })),
            disposition.as_str().unwrap().starts_with("tool:"),
            "{name}"
        );
    }
}

#[test]
#[ignore = "requires a generated native schema; run just codex-schema-check"]
fn generated_codex_schema_matches_the_reviewed_surface() {
    let path = std::env::var_os("CODEX_SCHEMA_DIR").expect("run just codex-schema-check");
    let saved: Value =
        serde_json::from_str(include_str!("fixtures/codex/protocol-inventory.json")).unwrap();
    pretty_assertions::assert_eq!(
        saved["surface"],
        inventory(Path::new(&path)),
        "Native protocol drift: review every added, removed or changed message before replacing the inventory"
    );
}
