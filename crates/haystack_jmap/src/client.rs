//! The JMAP client: session discovery plus the mail, mailbox and submission
//! calls used by the tinyclaw email channel.
pub(crate) mod composition;
mod draft_edit;
mod mail;

use crate::cursor::StateCursorStore;
use crate::request::{
    ChangesOptions, EmailCreate, EmailGetOptions, EmailPatch, EmailQueryFilter, EmailSubmission,
    JMAPRequest, JMAPResponse, MethodCall, core_mail_request, email_changes_call, email_get_call,
    email_get_referencing_query_call, email_query_call, email_set_create_call,
    email_set_update_call, email_submission_set_call, identity_get_call, mailbox_get_call,
    submission_request,
};
use crate::response::{
    EmailChangesResult, EmailGetResult, EmailQueryResult, IdentityGetResult, MailboxGetResult,
    SetResult,
};
use crate::types::{CAPABILITY_MAIL, CAPABILITY_SUBMISSION, Email, EmailChanges, MailboxList};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Represents a JMAP session as returned by the session resource.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Session {
    /// The primary accounts associated with the session.
    #[serde(rename = "primaryAccounts", default)]
    pub primary_accounts: HashMap<String, String>,

    /// The URL of the JMAP API.
    #[serde(rename = "apiUrl")]
    pub api_url: String,

    /// The capabilities of the JMAP server.
    #[serde(default)]
    pub capabilities: HashMap<String, serde_json::Value>,

    /// The URL for downloading attachments.
    #[serde(rename = "downloadUrl", default)]
    pub download_url: String,

    /// The URL for uploading attachments.
    #[serde(rename = "uploadUrl", default)]
    pub upload_url: String,

    /// The current state of the session.
    #[serde(default)]
    pub state: String,

    /// The username associated with the session.
    #[serde(default)]
    pub username: String,

    /// Per-account metadata, including whether the token may write.
    #[serde(default)]
    pub accounts: HashMap<String, SessionAccount>,
}

/// One entry of the session `accounts` map (RFC 8620 section 2).
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct SessionAccount {
    /// A user-friendly account name, usually the address.
    #[serde(default)]
    pub name: String,

    /// True when this token may not modify the account.
    #[serde(rename = "isReadOnly", default)]
    pub is_read_only: bool,

    /// Capabilities available on this account.
    #[serde(rename = "accountCapabilities", default)]
    pub account_capabilities: HashMap<String, serde_json::Value>,
}

/// Retries for a read request the server throttles (429) or reports
/// unavailable (503).
const MAX_RETRIES: u32 = 3;

/// Upper bound on one wait, whatever the server's Retry-After says.
const MAX_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

fn is_throttled(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
}

/// Methods that never change server state and are safe to repeat.
fn is_read_method(method: &str) -> bool {
    ["/get", "/query", "/changes", "/queryChanges"]
        .iter()
        .any(|suffix| method.ends_with(suffix))
}

/// The server's Retry-After in seconds, else exponential backoff from 1 s,
/// capped at [`MAX_RETRY_DELAY`].
fn retry_delay(headers: &reqwest::header::HeaderMap, attempt: u32) -> std::time::Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_secs)
        .unwrap_or_else(|| std::time::Duration::from_secs(1 << attempt.min(5)))
        .min(MAX_RETRY_DELAY)
}

/// Error text when a write is attempted with a read-only token.
pub const READ_ONLY_ACCOUNT_ERROR: &str = "The JMAP mail account is read-only for this token; writes are not permitted. Use a token with mail write access";

/// Error text when sending is attempted while the selected submission account
/// is read-only, even though the mail account itself is writable.
pub const READ_ONLY_SUBMISSION_ACCOUNT_ERROR: &str = "The JMAP submission account is read-only for this token; sending is not permitted. Use a token with send access to that account";

/// Error text when sending is attempted with a token that cannot submit.
pub const NO_SUBMISSION_SCOPE_ERROR: &str = "This JMAP token lacks submission scope (urn:ietf:params:jmap:submission); identities and sending need a token with send access";

impl Session {
    /// Returns the mail account ID for the `urn:ietf:params:jmap:mail`
    /// capability, or an error naming the missing capability.
    pub fn mail_account_id(&self) -> Result<&str> {
        self.primary_accounts
            .get(CAPABILITY_MAIL)
            .map(String::as_str)
            .context("No mail account found in primaryAccounts")
    }

    /// Returns the account to submit mail from, or [`NO_SUBMISSION_SCOPE_ERROR`].
    ///
    /// The top-level `capabilities` only say what the server implements (RFC
    /// 8620 section 2), so they never decide this. The account is the
    /// `primaryAccounts` submission account unless the session lists it
    /// without submission in its `accountCapabilities`; failing that, the mail
    /// account when its own `accountCapabilities` include submission.
    pub fn submission_account_id(&self) -> Result<&str> {
        // A primaryAccounts entry already names an account for submission,
        // so only an explicit "listed without it" rules it out. The mail
        // account has no such claim and must list submission itself.
        let primary = self
            .primary_accounts
            .get(CAPABILITY_SUBMISSION)
            .map(String::as_str)
            .filter(|id| self.account_offers_submission(id) != Some(false));
        let mail = || {
            self.mail_account_id()
                .ok()
                .filter(|id| self.account_offers_submission(id) == Some(true))
        };
        primary
            .or_else(mail)
            .ok_or_else(|| anyhow!(NO_SUBMISSION_SCOPE_ERROR))
    }

    /// Whether the session's `accounts` entry for `id` lists submission in
    /// its `accountCapabilities`; `None` when the session omits the account.
    fn account_offers_submission(&self, id: &str) -> Option<bool> {
        self.accounts.get(id).map(|account| {
            account
                .account_capabilities
                .contains_key(CAPABILITY_SUBMISSION)
        })
    }

    /// Returns true when an account this client would submit from offers
    /// submission; see [`Session::submission_account_id`].
    pub fn supports_submission(&self) -> bool {
        self.submission_account_id().is_ok()
    }

    /// Returns true when the session marks the mail account read-only.
    ///
    /// Sessions that omit the `accounts` map are treated as writable; the
    /// server still enforces its own permissions.
    pub fn is_mail_account_read_only(&self) -> bool {
        self.mail_account_id()
            .ok()
            .and_then(|id| self.accounts.get(id))
            .is_some_and(|account| account.is_read_only)
    }

    /// Fails with [`NO_SUBMISSION_SCOPE_ERROR`] unless the token can submit.
    pub fn require_submission(&self) -> Result<()> {
        self.submission_account_id().map(|_| ())
    }

    /// Fails with [`READ_ONLY_ACCOUNT_ERROR`] when the mail account is read-only.
    pub fn require_writable(&self) -> Result<()> {
        anyhow::ensure!(!self.is_mail_account_read_only(), READ_ONLY_ACCOUNT_ERROR);
        Ok(())
    }

    /// Returns true when the session marks the selected submission account
    /// read-only. The submission account may differ from the mail account
    /// (see [`Session::submission_account_id`]); a session without one, or
    /// one that omits it from `accounts`, is not read-only here.
    pub fn is_submission_account_read_only(&self) -> bool {
        self.submission_account_id()
            .ok()
            .and_then(|id| self.accounts.get(id))
            .is_some_and(|account| account.is_read_only)
    }

    /// Fails unless the token can send: both the mail account, which the
    /// send creates in or files through `onSuccessUpdateEmail`, and the
    /// selected submission account must be writable, and submission must be
    /// offered. Errors are [`READ_ONLY_ACCOUNT_ERROR`],
    /// [`NO_SUBMISSION_SCOPE_ERROR`] or [`READ_ONLY_SUBMISSION_ACCOUNT_ERROR`].
    pub fn require_sendable(&self) -> Result<()> {
        self.require_writable()?;
        self.require_submission()?;
        anyhow::ensure!(
            !self.is_submission_account_read_only(),
            READ_ONLY_SUBMISSION_ACCOUNT_ERROR
        );
        Ok(())
    }
}

/// A client for interacting with a JMAP server.
///
/// The existing [`JMAPClient::new`] and [`JMAPClient::search_emails`] entry
/// points keep working; the additional methods cover cursors, mailbox moves,
/// keyword changes and submission.
#[derive(Clone)]
pub struct JMAPClient {
    /// The JMAP session associated with the client.
    session: Session,

    /// The HTTP client used for making requests.
    client: reqwest::Client,

    /// The access token used for authentication.
    access_token: String,

    /// The durable store for the `Email/changes` state cursor.
    cursor_store: Arc<dyn StateCursorStore>,
}

impl std::fmt::Debug for JMAPClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JMAPClient").finish_non_exhaustive()
    }
}

impl JMAPClient {
    /// Creates a new `JMAPClient` with the given access token and session URL.
    ///
    /// The client starts with an in-memory cursor store; call
    /// [`JMAPClient::with_cursor_store`] to persist the state string.
    pub async fn new(access_token: String, session_url: &str) -> Result<Self> {
        crate::validate_endpoint(session_url)?;
        let client = terraphim_types::http_client::client_builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10
                    || crate::validate_endpoint(attempt.url().as_str()).is_err()
                    || (attempt.url().scheme() == "http"
                        && attempt.previous().iter().any(|u| u.scheme() == "https"))
                {
                    return attempt.stop();
                }
                attempt.follow()
            }))
            .build()?;

        log::info!("Connecting to JMAP session");

        let session_response = client
            .get(session_url)
            .header("Authorization", format!("Bearer {}", access_token))
            .send()
            .await
            .context("Failed to connect to JMAP server")?;

        let status = session_response.status();
        log::debug!("JMAP session status: {}", status);

        anyhow::ensure!(
            status.is_success(),
            "JMAP session discovery failed: {status}"
        );
        let response_text = session_response.text().await?;
        log::debug!("JMAP session body length: {} bytes", response_text.len());

        let session: Session =
            serde_json::from_str(&response_text).context("Failed to parse session response")?;

        crate::validate_endpoint(&session.api_url)?;

        Ok(Self {
            session,
            client,
            access_token,
            cursor_store: Arc::new(crate::cursor::MemoryCursorStore::new()),
        })
    }

    /// Replaces the cursor store, consuming and returning the client.
    pub fn with_cursor_store(mut self, cursor_store: Arc<dyn StateCursorStore>) -> Self {
        self.cursor_store = cursor_store;
        self
    }

    /// Returns the session backing this client.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Returns the cursor store backing this client.
    pub fn cursor_store(&self) -> &Arc<dyn StateCursorStore> {
        &self.cursor_store
    }

    /// Returns the mail account ID.
    pub fn account_id(&self) -> Result<&str> {
        self.session.mail_account_id()
    }

    /// Sends one request envelope and parses the response.
    async fn send(&self, request: &JMAPRequest) -> Result<JMAPResponse> {
        // Method names and call IDs only: request arguments carry message
        // bodies, addresses, subjects, search terms and threading headers, and
        // debug logs travel to staging and centralised log stores.
        let calls: Vec<(&str, &str)> = request
            .method_calls
            .iter()
            .map(|call| (call.0.as_str(), call.2.as_str()))
            .collect();
        log::debug!("JMAP request calls: {:?}", calls);
        // Only requests made entirely of reads are retried: a write may have
        // been applied even when the server answers 503.
        let retryable = calls.iter().all(|(method, _)| is_read_method(method));

        let mut attempt = 0;
        let response = loop {
            let response = self
                .client
                .post(&self.session.api_url)
                .header("Authorization", format!("Bearer {}", self.access_token))
                .header("Content-Type", "application/json")
                .json(request)
                .send()
                .await
                .context("Failed to send JMAP request")?;
            let status = response.status();
            log::debug!("JMAP response status: {}", status);
            if !is_throttled(status) {
                break response;
            }
            let delay = retry_delay(response.headers(), attempt);
            if retryable && attempt < MAX_RETRIES {
                log::warn!("JMAP server returned {status}; retrying in {delay:?}");
                tokio::time::sleep(delay).await;
                attempt += 1;
                continue;
            }
            anyhow::bail!(
                "JMAP request failed: {status} (server asked to retry after {}s; {})",
                delay.as_secs(),
                if retryable {
                    "retries exhausted"
                } else {
                    "writes are not retried automatically"
                }
            );
        };

        let status = response.status();
        anyhow::ensure!(status.is_success(), "JMAP request failed: {status}");
        let response_text = response.text().await?;
        serde_json::from_str(&response_text).context("Failed to parse JMAP response")
    }

    /// Sends a single method call and returns its arguments object.
    async fn call(&self, request: JMAPRequest, call_id: &str) -> Result<serde_json::Value> {
        let response = self.send(&request).await?;
        response.result(call_id).cloned()
    }

    /// Sends a request envelope and returns the arguments of one call.
    ///
    /// Exposed for callers whose method has no typed helper, for example
    /// `Email/set` with `destroy`.
    pub async fn call_raw(&self, request: JMAPRequest, call_id: &str) -> Result<serde_json::Value> {
        self.call(request, call_id).await
    }

    /// Searches for emails matching the given query with configurable result limit.
    ///
    /// This is the original entry point; it keeps its signature and behaviour.
    pub async fn search_emails(&self, query: &str, limit: u32) -> Result<Vec<Email>> {
        let account_id = self.account_id()?.to_string();
        let filter = EmailQueryFilter::Text(query.to_string());
        let query_call = email_query_call(&account_id, Some(&filter), Some(limit), None, "s1");
        let query_args = self.call(core_mail_request(vec![query_call]), "s1").await?;
        let query_result = EmailQueryResult::from_value(&query_args)?;
        self.get_emails(&query_result.ids).await
    }

    /// Runs an `Email/query` scoped to a mailbox and returns the matching IDs.
    ///
    /// The `filter` is optional; `limit` and `position` support paging.
    pub async fn query_email_ids(
        &self,
        filter: Option<&EmailQueryFilter>,
        limit: Option<u32>,
        position: Option<u32>,
    ) -> Result<EmailQueryResult> {
        let account_id = self.account_id()?.to_string();
        let call = email_query_call(&account_id, filter, limit, position, "q1");
        let args = self.call(core_mail_request(vec![call]), "q1").await?;
        EmailQueryResult::from_value(&args)
    }

    /// Runs `Email/query` scoped to one mailbox and fetches the matching
    /// messages in a single request using an `#ids` back-reference.
    ///
    /// This is the read path the design names for inbound mail: one round trip
    /// per poll, filtered by mailbox.
    pub async fn query_emails_in_mailbox(
        &self,
        mailbox_id: &str,
        filter: Option<&EmailQueryFilter>,
        limit: Option<u32>,
        position: Option<u32>,
        options: &EmailGetOptions,
    ) -> Result<EmailGetResult> {
        let account_id = self.account_id()?.to_string();
        let combined = match filter {
            Some(extra) => EmailQueryFilter::and(vec![
                EmailQueryFilter::in_mailbox(mailbox_id.to_string()),
                extra.clone(),
            ]),
            None => EmailQueryFilter::in_mailbox(mailbox_id.to_string()),
        };
        let query_call = email_query_call(&account_id, Some(&combined), limit, position, "q1");
        let get_call = email_get_referencing_query_call(&account_id, "q1", options, "g1");
        let request = core_mail_request(vec![query_call, get_call]);
        let response = self.send(&request).await?;
        let args = response.result("g1")?;
        EmailGetResult::from_value(args)
    }

    /// Fetches the full email data for the given email IDs.
    pub async fn get_emails(&self, email_ids: &[String]) -> Result<Vec<Email>> {
        Ok(self
            .get_emails_with_options(email_ids, &EmailGetOptions::full())
            .await?
            .list)
    }

    /// Fetches emails with explicit property selection.
    pub async fn get_emails_with_options(
        &self,
        email_ids: &[String],
        options: &EmailGetOptions,
    ) -> Result<EmailGetResult> {
        if email_ids.is_empty() {
            return Ok(EmailGetResult {
                account_id: self.account_id()?.to_string(),
                state: String::new(),
                list: Vec::new(),
                not_found: Vec::new(),
            });
        }

        // Stay within the server's maxObjectsInGet, one Email/get per chunk.
        let account_id = self.account_id()?.to_string();
        let mut result: Option<EmailGetResult> = None;
        for chunk in email_ids.chunks(self.max_objects_in_get()) {
            let call = email_get_call(&account_id, chunk, options, "g1");
            let args = self.call(core_mail_request(vec![call]), "g1").await?;
            let page = EmailGetResult::from_value(&args)?;
            match result.as_mut() {
                None => result = Some(page),
                Some(merged) => {
                    merged.state = page.state;
                    merged.list.extend(page.list);
                    merged.not_found.extend(page.not_found);
                }
            }
        }
        result.context("no email IDs requested")
    }

    /// The server's `maxObjectsInGet`, or 256 when it does not say.
    pub fn max_objects_in_get(&self) -> usize {
        self.session
            .capabilities
            .get(crate::types::CAPABILITY_CORE)
            .and_then(|v| v["maxObjectsInGet"].as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(256)
    }

    /// Fetches every mailbox on the account.
    pub async fn get_mailboxes(&self) -> Result<MailboxList> {
        let account_id = self.account_id()?.to_string();
        let call = mailbox_get_call(&account_id, "m1");
        let args = self.call(core_mail_request(vec![call]), "m1").await?;
        Ok(MailboxGetResult::from_value(&args)?.into_list())
    }

    /// Resolves a mailbox by role (`inbox`, `archive`, `junk`, ...).
    pub async fn mailbox_by_role(&self, role: &str) -> Result<Option<crate::types::Mailbox>> {
        Ok(self.get_mailboxes().await?.by_role(role).cloned())
    }

    /// Resolves a mailbox by user-visible name, such as `Processed` or
    /// `Quarantine`. The name comparison ignores case.
    pub async fn mailbox_by_name(&self, name: &str) -> Result<Option<crate::types::Mailbox>> {
        Ok(self.get_mailboxes().await?.by_name(name).cloned())
    }

    /// Resolves a mailbox by role first and by name second, returning an error
    /// that names both lookups when neither matches.
    pub async fn resolve_mailbox(&self, name_or_role: &str) -> Result<crate::types::Mailbox> {
        let mailboxes = self.get_mailboxes().await?;
        if let Some(mailbox) = mailboxes
            .by_role(name_or_role)
            .or_else(|| mailboxes.by_name(name_or_role))
        {
            return Ok(mailbox.clone());
        }
        let available: Vec<String> = mailboxes
            .list
            .iter()
            .map(|m| match &m.role {
                Some(role) => format!("{} (role {role})", m.name),
                None => m.name.clone(),
            })
            .collect();
        Err(anyhow!(
            "No mailbox found with name or role '{name_or_role}'. Available: {}",
            available.join(", ")
        ))
    }

    /// Fetches the identities configured on the account.
    pub async fn get_identities(&self) -> Result<IdentityGetResult> {
        self.session.require_submission()?;
        let account_id = self.session.submission_account_id()?;
        let call = identity_get_call(account_id, "i1");
        let args = self.call(submission_request(vec![call]), "i1").await?;
        IdentityGetResult::from_value(&args)
    }

    /// Picks an identity ID for sending.
    ///
    /// When `from_address` is given, the identity with that address is used.
    /// Otherwise the first identity the server returns (the default) is used.
    pub async fn resolve_identity_id(&self, from_address: Option<&str>) -> Result<String> {
        let identities = self.get_identities().await?;
        let identity = match from_address {
            Some(address) => identities.by_email(address).ok_or_else(|| {
                let available: Vec<&str> =
                    identities.list.iter().map(|i| i.email_or_empty()).collect();
                anyhow!(
                    "No identity for '{address}'. Available: {}",
                    available.join(", ")
                )
            })?,
            None => identities
                .default_identity()
                .context("The account reports no sending identities")?,
        };
        Ok(identity.id.clone())
    }

    /// Applies `Email/set` patches, for example marking `$seen` or moving a
    /// message between mailboxes.
    pub async fn update_emails(&self, patches: &[EmailPatch]) -> Result<SetResult> {
        self.session.require_writable()?;
        let account_id = self.account_id()?.to_string();
        let call = email_set_update_call(&account_id, patches, "u1");
        let args = self.call(core_mail_request(vec![call]), "u1").await?;
        SetResult::from_value(&args)
    }

    /// Marks one or more messages as read.
    pub async fn mark_seen(&self, email_ids: &[String]) -> Result<SetResult> {
        let patches: Vec<EmailPatch> = email_ids
            .iter()
            .map(|id| EmailPatch::new(id.clone()).mark_seen())
            .collect();
        self.update_emails(&patches).await
    }

    /// Marks one or more messages as unread.
    pub async fn mark_unseen(&self, email_ids: &[String]) -> Result<SetResult> {
        let patches: Vec<EmailPatch> = email_ids
            .iter()
            .map(|id| EmailPatch::new(id.clone()).mark_unseen())
            .collect();
        self.update_emails(&patches).await
    }

    /// Moves messages from one mailbox to another.
    ///
    /// The patch adds and removes membership in one call, so no message is left
    /// outside every mailbox.
    pub async fn move_emails(
        &self,
        email_ids: &[String],
        from_mailbox_id: &str,
        to_mailbox_id: &str,
    ) -> Result<SetResult> {
        let patches: Vec<EmailPatch> = email_ids
            .iter()
            .map(|id| {
                EmailPatch::new(id.clone())
                    .move_to(from_mailbox_id.to_string(), to_mailbox_id.to_string())
            })
            .collect();
        self.update_emails(&patches).await
    }

    /// Creates drafts through `Email/set` and returns the result.
    pub async fn create_drafts(&self, creates: &[EmailCreate]) -> Result<SetResult> {
        self.session.require_writable()?;
        let account_id = self.account_id()?.to_string();
        let call = email_set_create_call(&account_id, creates, "c1");
        let args = self.call(core_mail_request(vec![call]), "c1").await?;
        SetResult::from_value(&args)
    }

    /// Sends submissions through `EmailSubmission/set`.
    pub async fn submit_emails(&self, submissions: &[EmailSubmission]) -> Result<SetResult> {
        self.session.require_sendable()?;
        let account_id = self.session.submission_account_id()?.to_string();
        let call = email_submission_set_call(&account_id, submissions, "s1");
        let args = self.call(submission_request(vec![call]), "s1").await?;
        SetResult::from_value(&args)
    }

    /// Send a threaded reply and return its accepted submission receipt.
    /// Filing or marking the original may fail after delivery was accepted.
    /// Those failures are logged while the receipt remains available to the
    /// caller's sent ledger. Interactive consumers can display the warnings
    /// returned by [`Self::send_reply_with_report`].
    pub async fn send_reply(&self, reply: &ReplyRequest) -> Result<ReplyOutcome> {
        let (outcome, warnings) = self.send_reply_with_report(reply).await?;
        for warning in warnings {
            log::warn!("{warning}");
        }
        Ok(outcome)
    }

    /// Return the submission receipt separately from ancillary filing or flag
    /// errors. Only attempt to mark the original after the server acknowledges
    /// the new submission.
    pub async fn send_reply_with_report(
        &self,
        reply: &ReplyRequest,
    ) -> Result<(ReplyOutcome, Vec<String>)> {
        self.session.require_sendable()?;
        let mail_account_id = self.session.mail_account_id()?.to_string();
        let identity_id = self.resolve_identity_id(Some(&reply.from.email)).await?;

        let create = reply.as_draft("reply");
        let sent = self
            .mailbox_by_role(crate::types::ROLE_SENT)
            .await?
            .context("No sent mailbox on this account")?;
        let calls = vec![
            email_set_create_call(&mail_account_id, std::slice::from_ref(&create), "create"),
            self.filing_submission("#reply", &identity_id, &reply.drafts_mailbox_id, &sent.id)?,
        ];
        let response = self.send(&submission_request(calls)).await.context(
            "Reply submission outcome unknown; check draft and sent mail before retrying",
        )?;
        let outcome = reply_outcome_from_response(&response)?;
        let email_id = outcome
            .sent_email_id
            .as_deref()
            .context("Missing created reply ID; check sent mail before retrying")?;
        let receipt = outcome
            .submission_id
            .as_deref()
            .context("Missing submission receipt; inspect sent mail before retrying")?;
        let mut warnings = Vec::new();
        if let Err(error) = mail::require_filed(&response, email_id, &outcome.submitted) {
            warnings.push(format!("{error:#}"));
        }

        // Calls in one JMAP request continue after a failed */set. Updating
        // the original in a second request makes it conditional on submission.
        if let Some(original) = &reply.in_reply_to_email_id {
            let patch = EmailPatch::new(original).mark_seen().mark_answered();
            let flag = async {
                let result = self
                    .update_emails(&[patch])
                    .await?
                    .into_result_for("Email/set")?;
                anyhow::ensure!(
                    result.updated.contains_key(original),
                    "Missing flag acknowledgement"
                );
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = flag {
                warnings.push(format!("Submission {receipt} for email {email_id} accepted; marking the original answered failed: {error:#}"));
            }
        }
        Ok((outcome, warnings))
    }

    /// Runs `Email/changes` from the persisted cursor and returns the changes
    /// plus the cursor to store.
    ///
    /// When the account holds no cursor yet the caller gets
    /// `cannot_calculate_changes` and must run a full query. When the server
    /// reports `cannotCalculateChanges` the same signal is returned and the
    /// stale cursor is cleared.
    pub async fn email_changes(&self, options: &ChangesOptions) -> Result<EmailChanges> {
        let account_id = self.account_id()?.to_string();
        let since_state = match self.cursor_store.load(&account_id)? {
            Some(state) => state,
            None => {
                return Ok(EmailChanges {
                    account_id,
                    new_state: String::new(),
                    old_state: String::new(),
                    cannot_calculate_changes: true,
                    created: Vec::new(),
                    updated: Vec::new(),
                    destroyed: Vec::new(),
                    total: None,
                });
            }
        };

        let call = email_changes_call(&account_id, &since_state, options, "ch1");
        let response = self.send(&core_mail_request(vec![call])).await?;

        // A cannotCalculateChanges error means the cursor is too old to use; the
        // caller must re-query the mailbox from scratch.
        if response
            .error()
            .is_some_and(|error| error.is_cannot_calculate_changes())
        {
            self.cursor_store.clear(&account_id)?;
            return Ok(EmailChanges {
                account_id,
                new_state: String::new(),
                old_state: since_state,
                cannot_calculate_changes: true,
                created: Vec::new(),
                updated: Vec::new(),
                destroyed: Vec::new(),
                total: None,
            });
        }

        let args = match response.result("ch1") {
            Ok(args) => args.clone(),
            Err(error) => {
                // Some servers report the error against the call id rather than
                // as a leading error response; check the text as a fallback.
                if error.to_string().contains("cannotCalculateChanges") {
                    self.cursor_store.clear(&account_id)?;
                    return Ok(EmailChanges {
                        account_id,
                        new_state: String::new(),
                        old_state: since_state,
                        cannot_calculate_changes: true,
                        created: Vec::new(),
                        updated: Vec::new(),
                        destroyed: Vec::new(),
                        total: None,
                    });
                }
                return Err(error);
            }
        };

        let parsed = EmailChangesResult::from_value(&args)?;
        let (changes, next_state) = parsed.into_changes(&since_state);
        if let Some(state) = next_state {
            self.cursor_store.store(&account_id, &state)?;
        } else {
            self.cursor_store.clear(&account_id)?;
        }
        Ok(changes)
    }

    /// Stores a cursor state directly, for example after a full re-query that
    /// returned a fresh state string from `Email/get`.
    pub fn store_cursor(&self, state: &str) -> Result<()> {
        self.cursor_store.store(self.account_id()?, state)
    }

    /// Loads the persisted cursor, if any.
    pub fn load_cursor(&self) -> Result<Option<String>> {
        self.cursor_store.load(self.account_id()?)
    }

    /// Fetches the full data for the emails named by a change set, excluding
    /// destroyed messages.
    ///
    /// `Email/changes` reports changes for the whole account, so this helper is
    /// account-wide. For the tinyclaw inbound channel, whose durable queue is
    /// one mailbox, use [`JMAPClient::fetch_changed_emails_in_mailbox`].
    pub async fn fetch_changed_emails(&self, changes: &EmailChanges) -> Result<Vec<Email>> {
        let ids = changes.fetchable_ids();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.get_emails(&ids).await
    }

    /// Fetches the changed messages that belong to the given mailbox.
    ///
    /// `Email/changes` is account-wide: it reports every created or updated
    /// message, including mail in Sent, Drafts, Processed or Quarantine. The
    /// design makes one configured mailbox the inbound queue, so this helper
    /// drops messages the account changed outside that mailbox.
    ///
    /// Reading a message's mailbox membership needs the `mailboxIds` property,
    /// which full `Email/get` options request. A response that omits
    /// `mailboxIds` cannot prove membership, so it is filtered out rather than
    /// admitted as inbound work.
    ///
    /// Seed the cursor from an `Email/get` state taken after a full mailbox
    /// query, as [`JMAPClient::store_cursor`] expects.
    pub async fn fetch_changed_emails_in_mailbox(
        &self,
        changes: &EmailChanges,
        mailbox_id: &str,
    ) -> Result<Vec<Email>> {
        Ok(self
            .fetch_changed_emails(changes)
            .await?
            .into_iter()
            .filter(|email| email.mailbox_ids.get(mailbox_id).copied().unwrap_or(false))
            .collect())
    }

    /// Builds the request envelope an `Email/query` by mailbox produces.
    ///
    /// Exposed so callers can inspect or log the exact wire form without a live
    /// server.
    pub fn build_mailbox_query_request(
        &self,
        mailbox_id: &str,
        filter: Option<&EmailQueryFilter>,
        limit: Option<u32>,
    ) -> Result<JMAPRequest> {
        let account_id = self.account_id()?;
        let combined = match filter {
            Some(extra) => EmailQueryFilter::and(vec![
                EmailQueryFilter::in_mailbox(mailbox_id.to_string()),
                extra.clone(),
            ]),
            None => EmailQueryFilter::in_mailbox(mailbox_id.to_string()),
        };
        Ok(core_mail_request(vec![email_query_call(
            account_id,
            Some(&combined),
            limit,
            None,
            "q1",
        )]))
    }
}

/// Reads a send-reply response into a [`ReplyOutcome`].
///
/// This is the decision [`JMAPClient::send_reply`] makes once the transport has
/// answered: each `*/set` result is validated, so a server that accepted the
/// request but rejected a record in `notCreated` or `notUpdated` becomes an
/// error naming the failed call. A response that omits one of the mandatory
/// methods fails too. Keeping the decision here lets a test drive it from a
/// published RFC response without a server.
pub fn reply_outcome_from_response(response: &JMAPResponse) -> Result<ReplyOutcome> {
    let create_result =
        SetResult::from_value(response.result("create")?)?.into_result_for("Email/set")?;
    let submit_result = response
        .result("submit")
        .and_then(SetResult::from_value)
        .and_then(|set| set.into_result_for("EmailSubmission/set"))
        .map_err(|error| match create_result.created_record("reply") {
            Some(draft) => anyhow!("Reply draft {} exists; {error}", draft.id),
            None => error,
        })?;
    if response.response_for("flag").is_some() {
        SetResult::from_value(response.result("flag")?)?.into_result_for("Email/set")?;
    }

    let sent_email_id = create_result
        .created_record("reply")
        .map(|record| record.id.clone());
    let submission_id = submit_result
        .created_record("submission")
        .map(|record| record.id.clone());

    Ok(ReplyOutcome {
        sent_email_id,
        submission_id,
        created: create_result,
        submitted: submit_result,
    })
}

/// A threaded reply to send through [`JMAPClient::send_reply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyRequest {
    /// The address to send from. Used to select the identity.
    pub from: crate::types::EmailAddress,

    /// The primary recipients of the reply.
    pub to: Vec<crate::types::EmailAddress>,

    /// Additional recipients, typically the original Cc list.
    pub cc: Vec<crate::types::EmailAddress>,

    /// The subject line, conventionally `Re: <original subject>`.
    pub subject: String,

    /// The plain-text body of the reply.
    pub text_body: String,

    /// The mailbox the draft is created in before submission.
    pub drafts_mailbox_id: String,

    /// The original message ID, flagged `$seen` and `$answered` after sending.
    pub in_reply_to_email_id: Option<String>,

    /// The `Message-ID` of the original message, used for `In-Reply-To`.
    pub message_id: Option<String>,

    /// The `In-Reply-To` header values.
    pub in_reply_to: Option<Vec<String>>,

    /// The `References` header values.
    pub references: Option<Vec<String>>,

    /// The sent-at timestamp, in RFC 3339 form.
    pub sent_at: Option<String>,
}

impl ReplyRequest {
    /// Use the same recipients, message headers and draft flags for review and immediate send.
    pub(crate) fn as_draft(&self, creation_id: &str) -> EmailCreate {
        let mut draft = EmailCreate::new_text(
            creation_id,
            self.from.clone(),
            self.to.clone(),
            self.subject.clone(),
            self.text_body.clone(),
        )
        .in_mailbox(&self.drafts_mailbox_id)
        .with_keyword(crate::types::KEYWORD_DRAFT);
        draft.cc.clone_from(&self.cc);
        draft.message_id.clone_from(&self.message_id);
        draft.in_reply_to.clone_from(&self.in_reply_to);
        draft.references.clone_from(&self.references);
        draft.sent_at.clone_from(&self.sent_at);
        draft
    }

    /// Builds a reply carrying the threading headers taken from an original
    /// message.
    ///
    /// `In-Reply-To` becomes the original `Message-ID` and `References` becomes
    /// the original references plus that `Message-ID`, which is the threading
    /// rule in RFC 5322 section 3.6.4.
    pub fn threaded(
        from: crate::types::EmailAddress,
        to: Vec<crate::types::EmailAddress>,
        subject: String,
        text_body: String,
        drafts_mailbox_id: String,
        original: &Email,
    ) -> Self {
        let message_id = original
            .message_id
            .as_ref()
            .and_then(|ids| ids.first())
            .cloned();
        let mut references = original.references.clone().unwrap_or_default();
        if let Some(id) = &message_id
            && !references.contains(id)
        {
            references.push(id.clone());
        }
        Self {
            from,
            to,
            cc: original.cc.clone().unwrap_or_default(),
            subject,
            text_body,
            drafts_mailbox_id,
            in_reply_to_email_id: Some(original.id.clone()),
            message_id: None,
            in_reply_to: message_id.map(|id| vec![id]),
            references: if references.is_empty() {
                None
            } else {
                Some(references)
            },
            sent_at: None,
        }
    }

    /// Sets the `Message-ID` this reply advertises.
    pub fn with_message_id(mut self, message_id: impl Into<String>) -> Self {
        self.message_id = Some(message_id.into());
        self
    }

    /// Sets the sent-at timestamp.
    pub fn sent_at(mut self, sent_at: impl Into<String>) -> Self {
        self.sent_at = Some(sent_at.into());
        self
    }
}

/// The outcome of [`JMAPClient::send_reply`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReplyOutcome {
    /// The server-assigned ID of the sent message, when the server reported it.
    pub sent_email_id: Option<String>,

    /// The server-assigned ID of the submission.
    pub submission_id: Option<String>,

    /// The full `Email/set` result for the created draft.
    pub created: SetResult,

    /// The full `EmailSubmission/set` result.
    pub submitted: SetResult,
}

impl ReplyOutcome {
    /// Returns true when the server reported both the sent message and the
    /// submission.
    pub fn is_complete(&self) -> bool {
        self.sent_email_id.is_some() && self.submission_id.is_some()
    }
}

/// Re-export of the raw call type for callers that build their own requests.
pub type RawMethodCall = MethodCall;
