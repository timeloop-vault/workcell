//! The `OpenAPI` document: the endpoint schemas, the rerun operation and what it added.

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

#[test]
fn the_rerun_operation_takes_no_body_and_lists_its_answers() {
    let doc = serde_json::to_value(openapi()).unwrap();
    let operation = &doc["paths"]["/v1/runs/{run_id}/rerun"]["post"];
    assert!(operation.get("requestBody").is_none());
    assert_eq!(operation["security"], json!([{"bearerAuth": []}]));
    let parameters = operation["parameters"].as_array().unwrap();
    assert_eq!(parameters.len(), 1);
    assert_eq!(parameters[0]["name"], "run_id");
    assert_eq!(parameters[0]["in"], "path");
    assert_eq!(parameters[0]["required"], true);

    let responses = operation["responses"].as_object().unwrap();
    let mut codes: Vec<_> = responses.keys().map(String::as_str).collect();
    codes.sort_unstable();
    assert_eq!(codes, ["202", "400", "401", "404", "409", "422", "500"]);
    for code in codes {
        let schema = &responses[code]["content"]["application/json"]["schema"];
        let body = if code == "202" {
            "RunBody"
        } else {
            "ErrorBody"
        };
        assert_eq!(schema["$ref"], format!("#/components/schemas/{body}"));
    }
    assert!(responses["202"]["headers"]["Location"].is_object());
}

#[test]
fn a_run_requires_reruns_and_a_step_does_not_require_its_outcome() {
    let doc = serde_json::to_value(openapi()).unwrap();
    let schemas = &doc["components"]["schemas"];
    let required = |schema: &str| schemas[schema]["required"].as_array().unwrap();
    assert!(required("RunBody").contains(&json!("reruns")));
    assert!(schemas["StepBody"]["properties"]["outcome"].is_object());
    assert!(!required("StepBody").contains(&json!("outcome")));
    assert_eq!(schemas["StepOutcome"]["enum"], json!(["unknown"]));
}
