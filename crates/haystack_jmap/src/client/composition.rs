//! Upload and reuse JMAP blobs when composing mail.
use super::JMAPClient;
use crate::request::{MethodCall, core_mail_request, email_set_create_call};
use crate::{EmailAddress, EmailCreate, SetResult};
use anyhow::{Context, Result, ensure};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Maximum raw input size for a blob supplied to this in-memory connector.
pub const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

/// A previously uploaded or existing blob to attach to a draft.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftAttachment {
    pub blob_id: String,
    pub name: String,
    pub content_type: String,
}

/// Receipt from the JMAP upload endpoint.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadedBlob {
    pub account_id: String,
    pub blob_id: String,
    #[serde(rename = "type")]
    pub content_type: String,
    pub size: u64,
}

fn attachment_part(attachment: &DraftAttachment) -> Result<Value> {
    ensure!(
        !attachment.blob_id.trim().is_empty(),
        "Attachment requires a blob ID"
    );
    ensure!(
        !attachment.name.trim().is_empty() && !attachment.name.contains(char::is_control),
        "Invalid attachment name"
    );
    attachment
        .content_type
        .parse::<mime::Mime>()
        .context("Invalid attachment MIME type")?;
    Ok(json!({
        "blobId": attachment.blob_id, "type": attachment.content_type,
        "name": attachment.name, "disposition": "attachment"
    }))
}

impl JMAPClient {
    /// Upload bytes to the account's advertised JMAP endpoint.
    pub async fn upload_blob(&self, content_type: &str, bytes: Vec<u8>) -> Result<UploadedBlob> {
        self.session.require_writable()?;
        let size = bytes.len() as u64;
        let server_limit = self
            .session
            .capabilities
            .get(crate::CAPABILITY_CORE)
            .and_then(|cap| cap["maxSizeUpload"].as_u64())
            .unwrap_or(u64::MAX);
        ensure!(
            size <= server_limit.min(MAX_UPLOAD_BYTES as u64),
            "Blob exceeds upload size limit"
        );
        content_type
            .parse::<mime::Mime>()
            .context("Invalid upload MIME type")?;
        let account_id = self.account_id()?;
        ensure!(
            !account_id.is_empty() && !matches!(account_id, "." | ".."),
            "Invalid upload account ID"
        );
        let endpoint = self.session.upload_url.replace(
            "{accountId}",
            &utf8_percent_encode(account_id, NON_ALPHANUMERIC).to_string(),
        );
        crate::validate_endpoint(&endpoint)?;
        let response = self
            .client
            .post(endpoint)
            .bearer_auth(&self.access_token)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(bytes)
            .send()
            .await
            .context("JMAP blob upload failed")?;
        ensure!(
            response.status().is_success(),
            "JMAP upload failed: {}",
            response.status()
        );
        let receipt: UploadedBlob = response
            .json()
            .await
            .context("Invalid JMAP upload receipt")?;
        ensure!(
            receipt.account_id == account_id && !receipt.blob_id.is_empty() && receipt.size == size,
            "JMAP upload receipt does not match the request"
        );
        Ok(receipt)
    }

    /// Create one draft, preserving the original text part and any attached blobs.
    pub async fn create_mail_draft(
        &self,
        draft: &EmailCreate,
        bcc: &[EmailAddress],
        attachments: &[DraftAttachment],
    ) -> Result<SetResult> {
        self.session.require_writable()?;
        let call = draft_create_call(self.account_id()?, draft, bcc, attachments)?;
        let result = self.call(core_mail_request(vec![call]), "draft").await?;
        SetResult::from_value(&result)?.into_result_for("Email/set")
    }
}

pub(super) fn draft_create_call(
    account: &str,
    draft: &EmailCreate,
    bcc: &[EmailAddress],
    attachments: &[DraftAttachment],
) -> Result<MethodCall> {
    let mut call = email_set_create_call(account, std::slice::from_ref(draft), "draft");
    let email = &mut call.1["create"][&draft.creation_id];
    if !bcc.is_empty() {
        email["bcc"] = json!(bcc);
    }
    if !attachments.is_empty() {
        let mut parts = vec![email["bodyStructure"].take()];
        for attachment in attachments {
            parts.push(attachment_part(attachment)?);
        }
        email["bodyStructure"] = json!({"type":"multipart/mixed", "subParts":parts});
    }
    Ok(call)
}
