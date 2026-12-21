//! Mail operations exercised through the same dispatcher as the CLI, MCP and ACP.
//! The JMAP twin is the server; no account or service credentials are used.
mod common;

use common::{IDENTITY, IDENTITY_EMAIL, INBOX, Twin, plain_email};
use haystack_jmap::operations::execute;
use serde_json::json;

/// A plain mailbox from the twin's fixtures.
const OTHER_MAILBOX: &str = "MB674cc24095db49ce";

#[tokio::test]
async fn a_consumer_can_replay_an_unacknowledged_page_then_follow_its_cursor() {
    let twin = Twin::start();
    let removed = twin
        .create_email(plain_email(INBOX, "Old news", "2026-11-01T00:00:00Z"))
        .await;
    let client = twin.client().await;
    let baseline = execute(&client, "email_changes", json!({})).await.unwrap();
    assert_eq!(baseline["newState"], twin.email_state().await.as_str());

    // Mail arrives, then other mail is deleted: two state changes.
    let arrived = twin
        .create_email(plain_email(INBOX, "Build failed", "2026-11-02T00:00:00Z"))
        .await;
    twin.destroy_email(&removed).await;

    let first_request = json!({"since_state": baseline["newState"], "limit": 1});
    let first = execute(&client, "email_changes", first_request.clone())
        .await
        .unwrap();
    assert_eq!(first["created"], json!([arrived]));
    assert_eq!(first["hasMoreChanges"], true);
    // Simulate a consumer crash between receiving a page and recording its state.
    let replay = execute(&client, "email_changes", first_request)
        .await
        .unwrap();
    assert_eq!(first, replay);
    let evidence = execute(&client, "get_emails", json!({"ids": replay["created"]}))
        .await
        .unwrap();
    let stored = twin.email(&arrived).await.unwrap();
    assert_eq!(evidence["list"][0]["threadId"], stored["threadId"]);
    assert_eq!(evidence["list"][0]["mailboxIds"][INBOX], true);
    let next = execute(
        &client,
        "email_changes",
        json!({"since_state": replay["newState"], "limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(next["destroyed"], json!([removed]));
    assert_eq!(next["hasMoreChanges"], false);
    assert_eq!(next["newState"], twin.email_state().await.as_str());
    assert_eq!(client.load_cursor().unwrap(), None);
}

#[tokio::test]
async fn expired_state_leaves_rescan_scope_and_acknowledgement_to_the_consumer() {
    let twin = Twin::start();
    let expired = twin.email_state().await;
    twin.create_email(plain_email(INBOX, "Later", "2026-11-01T00:00:00Z"))
        .await;
    twin.expire_changes().await;
    let client = twin.client().await;
    let error = execute(&client, "email_changes", json!({"since_state": expired}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("cannotCalculateChanges"));
    assert_eq!(client.load_cursor().unwrap(), None);
    assert_eq!(twin.seen().len(), 2, "session discovery and one call");

    let after = "2026-11-23T00:00:00Z";
    let before = "2026-11-24T00:00:00Z";
    let recovered = twin
        .create_email(plain_email(INBOX, "Recovered", "2026-11-23T12:00:00Z"))
        .await;
    // Outside the rescan scope: too late, or another mailbox.
    twin.create_email(plain_email(INBOX, "Too late", "2026-11-24T12:00:00Z"))
        .await;
    twin.create_email(plain_email(
        OTHER_MAILBOX,
        "Elsewhere",
        "2026-11-23T12:00:00Z",
    ))
    .await;
    let result = execute(
        &client,
        "search_emails",
        json!({
            "mailbox_id": INBOX, "after": after, "before": before, "limit": 20, "position": 0
        }),
    )
    .await
    .unwrap();
    assert_eq!(result["ids"], json!([recovered]));
    assert!(
        result["queryState"].as_str().is_some_and(|s| !s.is_empty()),
        "{result}"
    );
    assert_eq!(client.load_cursor().unwrap(), None);
}

#[tokio::test]
async fn a_partial_keyword_update_surfaces_the_rejected_id_and_never_retries() {
    let twin = Twin::start();
    let arrived = twin
        .create_email(plain_email(INBOX, "Arrived", "2026-11-01T00:00:00Z"))
        .await;
    let removed = twin
        .create_email(plain_email(INBOX, "Removed", "2026-11-01T00:00:00Z"))
        .await;
    twin.destroy_email(&removed).await;
    let client = twin.client().await;
    let error = execute(
        &client,
        "set_keyword",
        json!({
            "ids": [arrived, removed], "keyword": "$seen", "enabled": true
        }),
    )
    .await
    .unwrap_err();
    let details = format!("{error:#}");
    assert!(
        details.contains(&arrived) && details.contains(&removed) && details.contains("notFound"),
        "{details}"
    );
    assert_eq!(twin.calls_to("Email/set"), 1);
    assert_eq!(
        twin.email(&arrived).await.unwrap()["keywords"]["$seen"],
        true
    );
}

#[tokio::test]
async fn review_a_draft_then_submit_once_and_confirm_sent_filing() {
    let twin = Twin::start();
    let client = twin.client().await;
    let draft = execute(&client, "create_draft", json!({
        "from": IDENTITY_EMAIL, "to": ["reviewer@example.org"], "subject": "Status", "body": "Reviewed"
    })).await.unwrap();
    let draft_id = draft["created"]["draft"]["id"].as_str().unwrap().to_owned();
    let saved = twin.email(&draft_id).await.unwrap();
    assert_eq!(saved["mailboxIds"], json!({common::DRAFTS: true}));
    assert_eq!(saved["keywords"]["$draft"], true);
    assert_eq!(saved["subject"], "Status");
    assert_eq!(saved["to"][0]["email"], "reviewer@example.org");
    assert_eq!(
        twin.seen().len(),
        3,
        "session, Mailbox/get and Email/set: {:?}",
        twin.seen()
    );
    assert_eq!(twin.calls_to("EmailSubmission/set"), 0);
    assert_eq!(draft["envelope"]["to"], json!(["reviewer@example.org"]));

    let sent = execute(
        &client,
        "submit_draft",
        json!({"email_id": draft_id, "identity_id": IDENTITY}),
    )
    .await
    .unwrap();
    let receipt = sent["created"]["submission"]["id"].as_str().unwrap();
    let recorded = twin.state().await["submissions"].clone();
    assert_eq!(recorded.as_array().unwrap().len(), 1);
    assert_eq!(recorded[0]["id"], receipt);
    assert_eq!(recorded[0]["emailId"], draft_id.as_str());
    assert_eq!(twin.calls_to("EmailSubmission/set"), 1);
    assert_eq!(sent["envelope"]["to"], json!(["reviewer@example.org"]));
    assert_eq!(sent["envelope"]["subject"], "Status");
    assert_eq!(sent["envelope"]["identityId"], IDENTITY);
    assert_eq!(sent["envelope"]["sendsImmediately"], true);
    let filed = twin.email(&draft_id).await.unwrap();
    assert_eq!(filed["mailboxIds"], json!({common::SENT: true}), "{filed}");
    assert!(filed["keywords"].get("$draft").is_none(), "{filed}");
}
