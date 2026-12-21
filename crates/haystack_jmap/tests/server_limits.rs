//! Reads stay within the server's object limit and a default body cap.
mod common;

use common::{INBOX, Twin, plain_email};
use haystack_jmap::{DEFAULT_MAX_BODY_VALUE_BYTES, EmailGetOptions};
use serde_json::json;

#[tokio::test]
async fn email_get_is_chunked_by_max_objects_in_get_and_bodies_are_capped() {
    let twin = Twin::start();
    // The twin answers requestTooLarge to an Email/get over this limit.
    twin.limits(json!({"maxObjectsInGet": 2})).await;
    let long_body = "a".repeat(DEFAULT_MAX_BODY_VALUE_BYTES as usize + 4096);
    let mut long = plain_email(INBOX, "Long", "2026-11-01T00:00:00Z");
    long["bodyValues"]["t"]["value"] = json!(long_body);
    let mut ids = vec![twin.create_email(long).await];
    for subject in ["Short one", "Short two"] {
        ids.push(
            twin.create_email(plain_email(INBOX, subject, "2026-11-02T00:00:00Z"))
                .await,
        );
    }
    let client = twin.client().await;
    let result = client
        .get_emails_with_options(&ids, &EmailGetOptions::full())
        .await
        .unwrap();
    let got: Vec<_> = result.list.iter().map(|e| e.id.clone()).collect();
    assert_eq!(got, ids);
    assert_eq!(twin.calls_to("Email/get"), 2, "three ids in chunks of two");
    let capped = result.list[0].body_values.values().next().unwrap();
    assert_eq!(capped.is_truncated, Some(true));
    assert!(capped.value.len() <= DEFAULT_MAX_BODY_VALUE_BYTES as usize);
}
