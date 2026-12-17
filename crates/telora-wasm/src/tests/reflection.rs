use super::*;

#[test]
fn late_array_field_evidence_survives_an_empty_match_arm() {
    let bytes = compile(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/telora-wasm/tests/fixtures/late-array-field.telora"
        ))
        .expect("read test source"),
    )
    .unwrap();
    let mut session = crate::session::Session::load(&bytes, 1_000_000).unwrap();
    session.initialize().unwrap();
    assert_eq!(
        session
            .call(&[serde_json::json!({"p":{"a":["value"]}}), true.into()])
            .unwrap(),
        serde_json::json!(["value"])
    );
    assert_eq!(
        session
            .call(&[serde_json::json!({"p":{"a":["value"]}}), false.into()])
            .unwrap(),
        serde_json::json!([])
    );
}

#[test]
fn display_properties_initialize_and_render_nested_values_inside_wasm() {
    let bytes = compile_export(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/language/src/test/runtime-reflection/display-by.telora"
        ))
        .expect("read test source"),
        "inspect",
    )
    .unwrap();
    let mut session = crate::session::Session::load(&bytes, 20_000_000).unwrap();
    session.initialize().unwrap();
    assert_eq!(
        session.call(&[]).unwrap(),
        serde_json::json!([
            "localhost:8080",
            "localhost:8080",
            "api@localhost:8080 {ready} -0 api",
            "endpoint=explicit(localhost:8080)",
            "absent"
        ])
    );
    assert!(session.diagnostics().unwrap().is_empty());
}
