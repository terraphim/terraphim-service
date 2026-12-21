//! Mail operations shared by interactive clients and event consumers.
use super::JMAPClient;
use crate::request::{
    ChangesOptions, EmailGetOptions, EmailPatch, EmailSubmission, JMAPResponse, MethodCall,
    core_mail_request, email_changes_call, email_get_call, email_submission_set_call, method_call,
    submission_request,
};
use crate::response::{EmailChangesResult, EmailGetResult, SetResult};
use crate::types::{KEYWORD_DRAFT, ROLE_DRAFTS, ROLE_SENT};
use anyhow::{Context, Result, ensure};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Maximum binary attachment length returned by the in-memory download API.
pub const MAX_DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;

impl JMAPClient {
    /// Obtain a baseline for account-wide changes without fetching any messages.
    pub async fn current_email_state(&self) -> Result<String> {
        let call = email_get_call(
            self.account_id()?,
            &[],
            &EmailGetOptions::with_properties(["id"]),
            "state",
        );
        let args = self.call(core_mail_request(vec![call]), "state").await?;
        args["state"]
            .as_str()
            .filter(|state| !state.is_empty())
            .map(str::to_owned)
            .context("Email/get did not return a state")
    }

    /// Read one page without acknowledging it. Consumers persist newState only
    /// after processing this page and follow hasMoreChanges to drain a backlog.
    pub async fn changes_since(
        &self,
        since_state: &str,
        max_changes: Option<u32>,
    ) -> Result<EmailChangesResult> {
        ensure!(!since_state.is_empty(), "since_state must not be empty");
        ensure!(max_changes != Some(0), "max_changes must be positive");
        let account = self.account_id()?;
        let options = ChangesOptions {
            max_changes,
            ..Default::default()
        };
        let method = email_changes_call(account, since_state, &options, "ch1");
        let args = self.call(core_mail_request(vec![method]), "ch1").await?;
        let changes = EmailChangesResult::from_value(&args)?;
        ensure!(
            changes.account_id == account
                && changes.old_state == since_state
                && !changes.new_state.is_empty(),
            "Email/changes returned a mismatched account or state"
        );
        ensure!(
            !changes.has_more_changes || changes.old_state != changes.new_state,
            "Email/changes has more changes but did not advance the cursor"
        );
        Ok(changes)
    }

    /// Read the email bodies in Thread/get order. Honour the server's per-get
    /// limit, and retain IDs of emails removed between Thread/get and Email/get.
    pub async fn get_thread(&self, thread_id: &str) -> Result<EmailGetResult> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Thread {
            id: String,
            email_ids: Vec<String>,
        }
        let account_id = self.account_id()?;
        let method = method_call(
            "Thread/get",
            json!({"accountId":account_id,"ids":[thread_id]}),
            "t1",
        );
        let args = self.call(core_mail_request(vec![method]), "t1").await?;
        let threads: Vec<Thread> =
            serde_json::from_value(args["list"].clone()).context("Invalid Thread/get result")?;
        let ids = threads
            .into_iter()
            .find(|t| t.id == thread_id)
            .with_context(|| format!("Thread '{thread_id}' not found"))?
            .email_ids;
        let mut result = EmailGetResult {
            account_id: account_id.to_owned(),
            state: String::new(),
            list: vec![],
            not_found: vec![],
        };
        let limit = self.max_objects_in_get();
        for chunk in ids.chunks(limit) {
            let page = self
                .get_emails_with_options(chunk, &EmailGetOptions::full())
                .await?;
            result.state = page.state;
            let mut by_id: HashMap<_, _> = page
                .list
                .into_iter()
                .map(|email| (email.id.clone(), email))
                .collect();
            for id in chunk {
                if let Some(email) = by_id.remove(id) {
                    result.list.push(email);
                } else {
                    result.not_found.push(id.clone());
                }
            }
        }
        Ok(result)
    }

    /// Download a discovered JMAP blob. The server supplies the URI template.
    pub async fn download_blob(&self, blob_id: &str) -> Result<Vec<u8>> {
        let account = self.account_id()?;
        ensure!(
            !account.is_empty() && !matches!(account, "." | ".."),
            "Invalid download account ID"
        );
        ensure!(
            !blob_id.is_empty() && !matches!(blob_id, "." | ".."),
            "Invalid blob ID"
        );
        let template = &self.session.download_url;
        ensure!(
            template.contains("{blobId}"),
            "Missing blobId in JMAP download URL"
        );
        let endpoint = template
            .replace(
                "{accountId}",
                &utf8_percent_encode(account, URI_COMPONENT).to_string(),
            )
            .replace(
                "{blobId}",
                &utf8_percent_encode(blob_id, URI_COMPONENT).to_string(),
            )
            .replace("{name}", "attachment")
            .replace("{type}", "application%2Foctet-stream");
        crate::validate_endpoint(&endpoint)?;
        let mut response = self
            .client
            .get(endpoint)
            .bearer_auth(&self.access_token)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status().is_success(),
            "JMAP blob request failed: {}",
            response.status()
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= MAX_DOWNLOAD_BYTES as u64),
            "Attachment exceeds {MAX_DOWNLOAD_BYTES} bytes"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_DOWNLOAD_BYTES - bytes.len(),
                "Attachment exceeds {MAX_DOWNLOAD_BYTES} bytes"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Submit an existing draft by ID. A successful submission removes the
    /// draft keyword and files the same message in Sent, retaining other labels.
    pub async fn submit_draft(&self, email_id: &str, identity_id: &str) -> Result<SetResult> {
        self.session.require_sendable()?;
        let mailboxes = self.get_mailboxes().await?;
        let drafts = &mailboxes
            .by_role(ROLE_DRAFTS)
            .context("No drafts mailbox on this account")?
            .id;
        let sent = &mailboxes
            .by_role(ROLE_SENT)
            .context("No sent mailbox on this account")?
            .id;
        let draft = self
            .get_emails_with_options(
                &[email_id.to_owned()],
                &EmailGetOptions::with_properties(["id", "keywords", "mailboxIds"]),
            )
            .await?
            .list
            .into_iter()
            .find(|email| email.id == email_id)
            .context("Draft not found")?;
        ensure!(
            draft.keywords.get(KEYWORD_DRAFT) == Some(&true)
                && draft.mailbox_ids.get(drafts) == Some(&true),
            "Message is not a draft in the Drafts mailbox"
        );
        // Read the submission collection state before checking for a previous
        // receipt. ifInState then prevents simultaneous callers from both
        // sending a draft, including when a previous Sent filing failed.
        let account = self.session.submission_account_id()?;
        let preflight = self
            .send(&submission_request(vec![
                method_call(
                    "EmailSubmission/get",
                    json!({"accountId": account, "ids": [], "properties":["id"]}),
                    "submissionState",
                ),
                method_call(
                    "EmailSubmission/query",
                    json!({"accountId":account, "filter":{"emailIds":[email_id]}, "limit":1}),
                    "receipts",
                ),
            ]))
            .await?;
        let state = preflight.result("submissionState")?["state"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing submission collection state")?;
        let receipts = preflight.result("receipts")?["ids"]
            .as_array()
            .context("Missing submission search result")?;
        if let Some(previous) = receipts.first() {
            anyhow::bail!(
                "Draft {email_id} already has submission {previous}; check sent mail before retrying"
            );
        }
        let mut call = self.filing_submission(email_id, identity_id, drafts, sent)?;
        call.1["ifInState"] = json!(state);
        let response = self
            .send(&submission_request(vec![call]))
            .await
            .context("Submission outcome unknown; check the draft and sent mail before retrying")?;
        let result = SetResult::from_value(response.result("submit")?)?
            .into_result_for("EmailSubmission/set")?;
        require_filed(&response, email_id, &result)?;
        Ok(result)
    }

    pub(super) fn filing_submission(
        &self,
        email_id: &str,
        identity_id: &str,
        drafts: &str,
        sent: &str,
    ) -> Result<MethodCall> {
        let submission = EmailSubmission::new("submission", email_id, identity_id);
        let mut call = email_submission_set_call(
            self.session.submission_account_id()?,
            &[submission],
            "submit",
        );
        let patch = EmailPatch::new(email_id)
            .move_to(drafts, sent)
            .remove_keyword(KEYWORD_DRAFT)
            .to_patch_object();
        call.1["onSuccessUpdateEmail"] = json!({"#submission":patch});
        Ok(call)
    }
}

/// RFC 8621 §7.5 returns an implicit Email/set using the submission's call ID.
/// After submission is accepted, a filing error must identify the receipt so
/// the caller can repair filing without sending another message.
pub(super) fn require_filed(
    response: &JMAPResponse,
    email_id: &str,
    result: &SetResult,
) -> Result<()> {
    let receipt = &result
        .created_record("submission")
        .context("Missing submission receipt; check sent mail before retrying")?
        .id;
    let check = || -> Result<()> {
        let filing = response
            .method_responses
            .iter()
            .find(|r| r.0 == "Email/set" && r.2 == "submit")
            .context("Missing implicit Email/set response")?;
        let filed = SetResult::from_value(&filing.1)?.into_result_for("Email/set")?;
        ensure!(
            filed.updated.contains_key(email_id),
            "Missing filing acknowledgement"
        );
        Ok(())
    };
    check().with_context(|| format!("Submission {receipt} for email {email_id} accepted; sent filing unconfirmed. Do not resubmit"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_submission_with_filing_failure_preserves_receipt() {
        let response: JMAPResponse = serde_json::from_value(json!({"methodResponses":[
            ["EmailSubmission/set", {"created":{"submission":{"id":"S1"}}}, "submit"],
            ["Email/set", {"notUpdated":{"E1":{"type":"forbidden"}}}, "submit"]
        ]}))
        .unwrap();
        let result = SetResult::from_value(response.result("submit").unwrap()).unwrap();
        let err = require_filed(&response, "E1", &result).unwrap_err();
        assert!(format!("{err:#}").contains("Submission S1 for email E1 accepted"));
    }
}
