//! A blob upload can be reused in a multipart draft without sending mail.
mod common;

use common::{DRAFTS, Twin};
use haystack_jmap::{DraftAttachment, EmailAddress, EmailCreate};
use serde_json::json;

fn address(email: &str) -> EmailAddress {
    EmailAddress {
        name: None,
        email: email.into(),
    }
}

#[tokio::test]
async fn upload_then_compose_preserves_blob_plaintext_and_private_recipients() {
    let twin = Twin::start();
    let client = twin.client().await;
    let blob = client
        .upload_blob("application/octet-stream", vec![0, 255])
        .await
        .unwrap();
    assert_eq!(blob.size, 2);
    let stored = twin.state().await;
    let uploaded = stored["blobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == blob.blob_id.as_str())
        .unwrap_or_else(|| panic!("blob {} not stored: {stored}", blob.blob_id));
    assert_eq!(uploaded["size"], 2);

    let draft = EmailCreate::new_text(
        "c",
        address("me@example.org"),
        vec![address("you@example.org")],
        "A file",
        "hello",
    )
    .in_mailbox(DRAFTS)
    .with_keyword("$draft");
    let receipt = client
        .create_mail_draft(
            &draft,
            &[address("copy@example.org")],
            &[DraftAttachment {
                blob_id: blob.blob_id.clone(),
                name: "a.bin".into(),
                content_type: blob.content_type,
            }],
        )
        .await
        .unwrap();
    let id = &receipt.created_record("c").unwrap().id;
    let saved = twin.email(id).await.expect("draft stored");
    assert_eq!(saved["bcc"][0]["email"], "copy@example.org", "{saved}");
    assert_eq!(saved["textBody"], json!(["hello"]), "{saved}");
    assert_eq!(
        saved["attachments"],
        json!([{"blobId": blob.blob_id, "name": "a.bin", "type": "application/octet-stream", "size": 2}]),
        "{saved}"
    );
    assert_eq!(saved["keywords"], json!({"$draft": true}), "{saved}");
    assert_eq!(twin.calls_to("EmailSubmission/set"), 0);
}

#[tokio::test]
async fn upload_obeys_server_size_limit_before_transmission() {
    let twin = Twin::start();
    twin.limits(json!({"maxSizeUpload": 4})).await;
    let client = twin.client().await;
    let error = client
        .upload_blob("image/png", vec![0u8; 5])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit"), "{error}");
    // Only session discovery reached the server; the upload was never sent.
    assert_eq!(twin.seen().len(), 1, "{:?}", twin.seen());
    assert_eq!(twin.session_fetches(), 1);
}
