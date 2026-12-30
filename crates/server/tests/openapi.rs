//! The committed OpenAPI document matches what the server generates. Compared as JSON values,
//! because Oxfmt formats the committed file.

#[test]
fn committed_document_is_current() {
    let committed: serde_json::Value =
        serde_json::from_str(include_str!("../../../web/packages/api/openapi.json"))
            .expect("valid JSON");
    let generated = serde_json::to_value(scry_server::openapi()).expect("the document serializes");
    assert!(
        committed == generated,
        "web/packages/api/openapi.json is stale: run `just openapi`"
    );
}
