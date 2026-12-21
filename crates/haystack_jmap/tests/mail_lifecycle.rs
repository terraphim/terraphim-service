//! Account methods a real JMAP server must authorise, run against the JMAP twin.
mod common;

use common::{
    ACCOUNT, DRAFTS, FIXTURE_DRAFT, IDENTITY, IDENTITY_EMAIL, INBOX, SENT, TOKEN, Twin, calls,
    plain_email,
};
use haystack_jmap::{
    EmailAddress, EmailSubmission, JMAPClient, READ_ONLY_SUBMISSION_ACCOUNT_ERROR, ReplyRequest,
};
use serde_json::{Value, json};

fn address(email: &str) -> EmailAddress {
    EmailAddress {
        name: None,
        email: email.to_owned(),
    }
}

/// A three-message thread, oldest first.
async fn thread(twin: &Twin) -> Vec<String> {
    let mut ids = Vec::new();
    for (n, received) in ["2026-11-01", "2026-11-02", "2026-11-03"]
        .iter()
        .enumerate()
    {
        let mut email = plain_email(INBOX, "Thread", &format!("{received}T00:00:00Z"));
        email["messageId"] = json!([format!("m{n}@example.org")]);
        if n > 0 {
            email["inReplyTo"] = json!([format!("m{}@example.org", n - 1)]);
            email["references"] = json!(
                (0..n)
                    .map(|r| format!("m{r}@example.org"))
                    .collect::<Vec<_>>()
            );
        }
        ids.push(twin.create_email(email).await);
    }
    ids
}

#[tokio::test]
async fn thread_reads_in_chronological_order_and_retains_missing_ids() {
    let twin = Twin::start();
    twin.limits(json!({"maxObjectsInGet": 2})).await;
    let ids = thread(&twin).await;
    let thread_id = twin.email(&ids[0]).await.unwrap()["threadId"]
        .as_str()
        .unwrap()
        .to_owned();
    // A second client deletes the newest message after Thread/get listed it.
    let last = ids[2].clone();
    twin.interleave(
        move |envelope| envelope["methodCalls"][0][1]["ids"] == json!([last]),
        json!([["Email/set", {"accountId": ACCOUNT, "destroy": [ids[2]]}, "race"]]),
    );
    let client = twin.client().await;
    let data = client.get_thread(&thread_id).await.unwrap();
    assert_eq!(
        data.list.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        ids[..2]
    );
    assert_eq!(data.not_found, ids[2..]);
    assert_eq!(twin.calls_to("Thread/get"), 1);
    assert_eq!(twin.calls_to("Email/get"), 2, "chunks of maxObjectsInGet");
}

#[tokio::test]
async fn blob_download_expands_session_template_and_preserves_binary_bytes() {
    let twin = Twin::start();
    let blob = twin
        .upload("application/octet-stream", vec![0_u8, 255, 1])
        .await;
    let client = twin.client().await;
    assert_eq!(client.download_blob(&blob).await.unwrap(), [0, 255, 1]);
    assert!(
        twin.seen().iter().any(
            |s| s.method == "GET" && s.path == format!("/download/{ACCOUNT}/{blob}/attachment")
        )
    );
    assert!(client.download_blob("..").await.is_err());
    assert!(!format!("{client:?}").contains(TOKEN));
}

async fn submissions(twin: &Twin) -> Vec<Value> {
    twin.state().await["submissions"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn resubmitting_a_draft_with_an_existing_receipt_causes_no_second_send() {
    let twin = Twin::start();
    let earlier = twin
        .call(
            "EmailSubmission/set",
            json!({"accountId": ACCOUNT, "create": {"s": {"emailId": FIXTURE_DRAFT, "identityId": IDENTITY}}}),
        )
        .await;
    let receipt = earlier["created"]["s"]["id"].as_str().unwrap().to_owned();
    let client = twin.client().await;
    let err = client
        .submit_draft(FIXTURE_DRAFT, IDENTITY)
        .await
        .unwrap_err();
    assert!(err.to_string().contains(&receipt), "{err:#}");
    assert_eq!(twin.calls_to("EmailSubmission/set"), 0);
    assert_eq!(submissions(&twin).await.len(), 1);
}

#[tokio::test]
async fn submitting_a_new_draft_checks_collection_state_and_acknowledges_sent_filing() {
    let twin = Twin::start();
    let client = twin.client().await;
    let receipt = client.submit_draft(FIXTURE_DRAFT, IDENTITY).await.unwrap();
    let id = &receipt.created["submission"].id;
    let recorded = submissions(&twin).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["id"], id.as_str());
    let sent = twin.email(FIXTURE_DRAFT).await.unwrap();
    assert_eq!(sent["mailboxIds"][SENT], true, "{sent}");
    assert!(sent["mailboxIds"].get(DRAFTS).is_none(), "{sent}");
    assert!(sent["keywords"].get("$draft").is_none(), "{sent}");
}

#[tokio::test]
async fn a_submission_racing_the_preflight_is_refused_by_collection_state() {
    let twin = Twin::start();
    let other = twin
        .create_email(plain_email(INBOX, "Other", "2026-11-20T00:00:00Z"))
        .await;
    // Another sender submits between the receipt check and this send.
    twin.interleave(
        |envelope| calls(envelope, "EmailSubmission/set"),
        json!([["EmailSubmission/set", {"accountId": ACCOUNT, "create": {"s": {"emailId": other, "identityId": IDENTITY}}}, "race"]]),
    );
    let client = twin.client().await;
    let err = client
        .submit_draft(FIXTURE_DRAFT, IDENTITY)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("stateMismatch"), "{err:#}");
    assert_eq!(submissions(&twin).await.len(), 1, "only the other send");
    assert_eq!(
        twin.email(FIXTURE_DRAFT).await.unwrap()["keywords"]["$draft"],
        true
    );
}

async fn reply_fixture(twin: &Twin) -> (JMAPClient, ReplyRequest, String) {
    let mut original = plain_email(INBOX, "subject", "2026-11-20T00:00:00Z");
    original["messageId"] = json!(["original@example.org"]);
    let original = twin.create_email(original).await;
    let client = twin.client().await;
    let email = client
        .get_emails(std::slice::from_ref(&original))
        .await
        .unwrap()
        .remove(0);
    let reply = ReplyRequest::threaded(
        address(IDENTITY_EMAIL),
        vec![address("other@example.org")],
        "Re: subject".to_owned(),
        "reply".to_owned(),
        DRAFTS.to_owned(),
        &email,
    );
    (client, reply, original)
}

/// While the reply is in flight a second client removes the Sent mailbox and
/// deletes the original, so both follow-up actions fail after delivery.
fn break_housekeeping(twin: &Twin, original: &str) {
    twin.interleave(
        |envelope| calls(envelope, "EmailSubmission/set"),
        json!([
            ["Mailbox/set", {"accountId": ACCOUNT, "update": {SENT: {"role": null}},
                "destroy": [SENT], "onDestroyRemoveEmails": true}, "race"],
            ["Email/set", {"accountId": ACCOUNT, "destroy": [original]}, "race2"]
        ]),
    );
}

#[tokio::test]
async fn rejected_reply_submission_leaves_the_original_untouched() {
    let twin = Twin::start();
    let (client, reply, original) = reply_fixture(&twin).await;
    twin.fault(json!({"target": "EmailSubmission/set",
        "fault": {"kind": "method_error", "type": "forbiddenToSend"}, "remaining": 1}))
        .await;
    let err = client.send_reply(&reply).await.unwrap_err();
    let details = format!("{err:#}");
    let draft = twin.state().await["emails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["subject"] == "Re: subject")
        .expect("reply draft stored")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(details.contains("forbiddenToSend"), "{details}");
    assert!(details.contains(&draft), "{details}");
    let original = twin.email(&original).await.unwrap();
    assert!(
        original["keywords"].get("$answered").is_none(),
        "{original}"
    );
    assert_eq!(twin.calls_to("Email/set"), 1, "no follow-up write");
}

#[tokio::test]
async fn accepted_reply_returns_receipt_to_legacy_ledger_even_if_housekeeping_fails() {
    let twin = Twin::start();
    let (client, reply, original) = reply_fixture(&twin).await;
    break_housekeeping(&twin, &original);
    let outcome = client.send_reply(&reply).await.unwrap();
    assert!(outcome.is_complete());
    let receipt = outcome.submission_id.unwrap();
    assert_eq!(submissions(&twin).await[0]["id"], receipt.as_str());
}

#[tokio::test]
async fn accepted_reply_reports_which_follow_up_actions_failed() {
    let twin = Twin::start();
    let (client, reply, original) = reply_fixture(&twin).await;
    break_housekeeping(&twin, &original);
    let (outcome, warnings) = client.send_reply_with_report(&reply).await.unwrap();
    assert!(outcome.is_complete());
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("sent filing unconfirmed"),
        "{warnings:?}"
    );
    assert!(
        warnings[1].contains("marking the original answered failed"),
        "{warnings:?}"
    );
}

/// Issue #70: the mail account is writable but the selected submission
/// account is distinct and read-only. Every send refuses before dispatch, so
/// nothing after the reads that set the test up reaches the server.
#[tokio::test]
async fn a_read_only_submission_account_refuses_every_send_before_dispatch() {
    let twin = Twin::start();
    let mut original = plain_email(INBOX, "subject", "2026-11-20T00:00:00Z");
    original["messageId"] = json!(["original@example.org"]);
    let original = twin.create_email(original).await;
    twin.read_only_submission_account().await;
    let client = twin.client().await;
    let session = client.session();
    assert!(!session.is_mail_account_read_only());
    assert!(session.is_submission_account_read_only());
    assert!(session.require_writable().is_ok());
    let email = client
        .get_emails(std::slice::from_ref(&original))
        .await
        .unwrap()
        .remove(0);
    let reply = ReplyRequest::threaded(
        address(IDENTITY_EMAIL),
        vec![address("other@example.org")],
        "Re: subject".to_owned(),
        "reply".to_owned(),
        DRAFTS.to_owned(),
        &email,
    );
    let before = twin.seen().len();

    let submission = EmailSubmission::new("s", FIXTURE_DRAFT, IDENTITY);
    let refusals = [
        client.submit_draft(FIXTURE_DRAFT, IDENTITY).await.err(),
        client.send_reply(&reply).await.err(),
        client.submit_emails(&[submission]).await.err(),
    ];
    for refusal in refusals {
        let error = refusal.expect("the send is refused").to_string();
        assert_eq!(error, READ_ONLY_SUBMISSION_ACCOUNT_ERROR);
    }
    assert_eq!(twin.seen().len(), before, "{:?}", twin.seen());
    assert_eq!(
        twin.email(FIXTURE_DRAFT).await.unwrap()["keywords"]["$draft"],
        true
    );
}
