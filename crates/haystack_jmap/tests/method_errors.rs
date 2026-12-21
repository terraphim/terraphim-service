//! Method-level errors stay typed so callers can re-plan on stateMismatch.
use haystack_jmap::{JMAPResponse, is_state_mismatch, method_error};
use serde_json::json;

fn response(error_type: &str) -> JMAPResponse {
    serde_json::from_value(json!({
        "methodResponses": [["error", {"type": error_type, "description": "guard"}, "u1"]],
        "sessionState": "s"
    }))
    .unwrap()
}

#[test]
fn state_mismatch_is_typed_and_survives_added_context() {
    let error = response("stateMismatch").result("u1").unwrap_err();
    assert_eq!(
        error.to_string(),
        "JMAP method error for 'u1': stateMismatch: guard"
    );
    let typed = method_error(&error).expect("typed method error");
    assert_eq!(typed.call_id, "u1");
    assert!(typed.is_state_mismatch());
    let wrapped = error.context("moving to Processed");
    assert!(is_state_mismatch(&wrapped));
}

#[test]
fn other_method_errors_are_not_state_mismatches() {
    let error = response("accountReadOnly").result("u1").unwrap_err();
    assert!(!is_state_mismatch(&error));
    assert_eq!(method_error(&error).unwrap().error.type_, "accountReadOnly");
    assert!(!is_state_mismatch(&anyhow::anyhow!("transport failure")));
}
