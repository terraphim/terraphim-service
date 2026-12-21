//! Guard immutable-draft replacement against stale state and ambiguous responses.
//!
//! The JMAP twin enforces `ifInState`; a race is a second client changing mail
//! between the connector's reads and writes, and an unconfirmed write is a 502
//! from the twin's `/_faults` seam.
mod common;

use common::{ACCOUNT, DRAFTS, INBOX, Twin, plain_email};
use haystack_jmap::{EmailAddress, EmailCreate};
use serde_json::{Value, json};

/// A plain mailbox from the twin's fixtures, standing in for a user label.
const PROJECT: &str = "2ea1ca41b38e";

fn edited() -> EmailCreate {
    let recipient = EmailAddress {
        name: None,
        email: "recipient@example.org".into(),
    };
    EmailCreate::new_text(
        "edited",
        recipient.clone(),
        vec![recipient],
        "Edited",
        "Updated text",
    )
}

/// The draft to replace, filed in Drafts and a label, plus a bystander email
/// a concurrent client can change.
async fn fixture(twin: &Twin, keywords: Value) -> (String, String) {
    let mut original = plain_email(DRAFTS, "Original", "2026-11-20T00:00:00Z");
    original["mailboxIds"] = json!({DRAFTS: true, PROJECT: true});
    original["keywords"] = keywords;
    original["messageId"] = json!(["abc@example.org"]);
    original["references"] = json!(["parent@example.org"]);
    let original = twin.create_email(original).await;
    let bystander = twin
        .create_email(plain_email(INBOX, "Bystander", "2026-11-20T00:00:00Z"))
        .await;
    (original, bystander)
}

fn editable() -> Value {
    json!({"$draft": true, "$flagged": true})
}

/// A change to unrelated mail, which still moves the Email state on.
fn touch(id: &str) -> Value {
    json!([["Email/set", {"accountId": ACCOUNT, "update": {id: {"keywords/$seen": true}}}, "race"]])
}

fn creates_replacement(envelope: &Value) -> bool {
    envelope["methodCalls"][0][0] == "Email/set"
        && envelope["methodCalls"][0][1]["create"].is_object()
}

fn destroys(envelope: &Value) -> bool {
    envelope["methodCalls"][0][0] == "Email/set"
        && envelope["methodCalls"][0][1]["destroy"].is_array()
}

async fn subjects(twin: &Twin) -> Vec<String> {
    twin.state().await["emails"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["subject"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn returns_new_id_and_retired_original_after_two_conditional_writes() {
    let twin = Twin::start();
    let (original, _) = fixture(&twin, editable()).await;
    let before = twin.email_state().await;
    let client = twin.client().await;
    let result = client
        .replace_draft(&original, &edited(), &[], &[])
        .await
        .unwrap();
    let replacement = &result.created["edited"].id;
    assert_eq!(result.destroyed, std::slice::from_ref(&original));
    assert_eq!(result.old_state, before);
    assert_eq!(result.new_state, twin.email_state().await);
    assert_eq!(twin.calls_to("Email/set"), 2);

    assert!(twin.email(&original).await.is_none(), "original retired");
    let saved = twin.email(replacement).await.expect("replacement stored");
    assert_eq!(saved["mailboxIds"], json!({DRAFTS: true, PROJECT: true}));
    assert_eq!(saved["keywords"], editable());
    assert_eq!(saved["subject"], "Edited");
    let read = twin
        .call(
            "Email/get",
            json!({"accountId": ACCOUNT, "ids": [replacement], "properties": ["messageId", "references"]}),
        )
        .await;
    assert_eq!(read["list"][0]["messageId"], json!(["abc@example.org"]));
    assert_eq!(read["list"][0]["references"], json!(["parent@example.org"]));
}

#[tokio::test]
async fn uneditable_mail_is_never_replaced() {
    let twin = Twin::start();
    let (sent, _) = fixture(&twin, json!({"$seen": true})).await;
    let client = twin.client().await;
    let error = client
        .replace_draft(&sent, &edited(), &[], &[])
        .await
        .unwrap_err();
    let details = format!("{error:#}");
    assert!(details.contains("editable draft"), "{details}");
    assert_eq!(twin.calls_to("Email/set"), 0);
    assert!(twin.email(&sent).await.is_some());
}

#[tokio::test]
async fn a_stale_precondition_never_triggers_removal() {
    let twin = Twin::start();
    let (original, bystander) = fixture(&twin, editable()).await;
    let client = twin.client().await;
    twin.interleave(creates_replacement, touch(&bystander));
    let error = client
        .replace_draft(&original, &edited(), &[], &[])
        .await
        .unwrap_err();
    let details = format!("{error:#}");
    assert!(details.contains("stateMismatch"), "{details}");
    assert_eq!(twin.calls_to("Email/set"), 1, "no removal attempted");
    assert!(twin.email(&original).await.is_some());
    assert!(!subjects(&twin).await.contains(&"Edited".to_owned()));
}

#[tokio::test]
async fn an_unconfirmed_replacement_never_triggers_removal() {
    let twin = Twin::start();
    let (original, _) = fixture(&twin, editable()).await;
    let client = twin.client().await;
    twin.fault(json!({"target": "Email/set", "fault": {"kind": "server_error", "status": 502}, "remaining": 1}))
        .await;
    let error = client
        .replace_draft(&original, &edited(), &[], &[])
        .await
        .unwrap_err();
    let details = format!("{error:#}");
    assert!(details.contains("outcome unknown"), "{details}");
    assert_eq!(twin.calls_to("Email/set"), 1, "no removal attempted");
    assert!(twin.email(&original).await.is_some());
}

#[tokio::test]
async fn cleanup_race_reports_both_ids_and_preserves_concurrent_changes() {
    let twin = Twin::start();
    let (original, bystander) = fixture(&twin, editable()).await;
    let client = twin.client().await;
    twin.interleave(destroys, touch(&bystander));
    let error = client
        .replace_draft(&original, &edited(), &[], &[])
        .await
        .unwrap_err();
    let details = format!("{error:#}");
    let replacement = twin
        .state()
        .await
        .get("emails")
        .and_then(Value::as_array)
        .and_then(|emails| emails.iter().find(|e| e["subject"] == "Edited").cloned())
        .expect("replacement stored");
    let replacement = replacement["id"].as_str().unwrap();
    for expected in [
        format!("Replacement {replacement} created"),
        format!("original {original}"),
        "stateMismatch".to_owned(),
        "Inspect both IDs".to_owned(),
    ] {
        assert!(details.contains(&expected), "{expected}: {details}");
    }
    assert!(twin.email(&original).await.is_some(), "original kept");
    assert_eq!(
        twin.email(&bystander).await.unwrap()["keywords"]["$seen"],
        true,
        "the concurrent change stands"
    );
}
