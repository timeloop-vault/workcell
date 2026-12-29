//! The `OpenAPI` schemas of a run's endpoints.

use serde_json::json;

use super::openapi;

#[test]
fn the_endpoint_schemas_list_the_three_trust_classes() {
    let doc = serde_json::to_value(openapi()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["EndpointTrust"]["enum"],
        json!(["disposable", "dedicated", "none"])
    );
    assert_eq!(
        schemas["EndpointBody"]["required"],
        json!(["name", "trust"])
    );
    assert_eq!(
        schemas["EndpointBody"]["properties"]["trust"]["items"]["$ref"],
        "#/components/schemas/EndpointTrust"
    );
}
