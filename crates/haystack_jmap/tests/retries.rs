//! Throttled reads are retried within a bound; writes are never repeated.
//! Throttling comes from the JMAP twin's `/_faults` seam.
mod common;

use common::{INBOX, Twin};
use haystack_jmap::EmailPatch;
use serde_json::json;

#[tokio::test]
async fn a_throttled_read_is_retried_after_the_servers_delay() {
    let twin = Twin::start();
    let client = twin.client().await;
    twin.fault(json!({"target": "api", "fault": {"kind": "rate_limit", "retry_after_secs": 0}, "remaining": 2}))
        .await;
    let mailboxes = client.get_mailboxes().await.unwrap();
    assert!(mailboxes.list.iter().any(|m| m.id == INBOX));
    // Two throttled answers, then the one that succeeded.
    assert_eq!(twin.calls_to("Mailbox/get"), 3);
    assert_eq!(twin.fault_hits_left("api").await, 0);
}

#[tokio::test]
async fn retries_are_bounded() {
    let twin = Twin::start();
    let client = twin.client().await;
    twin.fault(json!({"target": "api", "fault": {"kind": "rate_limit", "retry_after_secs": 0}, "remaining": 10}))
        .await;
    let error = client.get_mailboxes().await.unwrap_err().to_string();
    assert!(error.contains("429"), "{error}");
    assert!(error.contains("retries exhausted"), "{error}");
    // The first attempt and three retries.
    assert_eq!(twin.calls_to("Mailbox/get"), 4);
    assert_eq!(twin.fault_hits_left("api").await, 6);
}

#[tokio::test]
async fn a_throttled_write_is_reported_and_not_repeated() {
    let twin = Twin::start();
    let client = twin.client().await;
    let state = twin.email_state().await;
    twin.fault(json!({"target": "api", "fault": {"kind": "rate_limit", "retry_after_secs": 7}, "remaining": 5}))
        .await;
    let error = client
        .update_emails(&[EmailPatch::new(common::FIXTURE_DRAFT).mark_seen()])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("retry after 7s"), "{error}");
    assert!(error.contains("not retried"), "{error}");
    assert_eq!(twin.calls_to("Email/set"), 1);
    assert_eq!(twin.fault_hits_left("api").await, 4);
    twin.clear_faults().await;
    assert_eq!(twin.email_state().await, state, "the write never applied");
}

#[tokio::test]
async fn an_unavailable_server_is_treated_as_throttling_for_reads() {
    let twin = Twin::start();
    let client = twin.client().await;
    // The twin's 503 carries no Retry-After, so the client backs off for 1 s.
    twin.fault(
        json!({"target": "api", "fault": {"kind": "server_error", "status": 503}, "remaining": 1}),
    )
    .await;
    let mailboxes = client.get_mailboxes().await.unwrap();
    assert!(mailboxes.list.iter().any(|m| m.id == INBOX));
    assert_eq!(twin.calls_to("Mailbox/get"), 2);
}
