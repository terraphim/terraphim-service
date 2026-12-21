//! JMAP email content is immutable. Replace an editable draft without ever
//! removing the original before the server confirms the replacement exists.
use super::JMAPClient;
use super::composition::draft_create_call;
use crate::request::{core_mail_request, method_call};
use crate::{
    DraftAttachment, EmailAddress, EmailCreate, EmailGetOptions, KEYWORD_DRAFT, ROLE_DRAFTS,
    SetResult,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;

impl JMAPClient {
    /// Replace a draft's recipients, content and attachments. The returned set
    /// receipt contains the new ID in `created` and the original in `destroyed`.
    /// Labels, flags and threading headers carry forward. Each write is guarded
    /// by the email collection state. Inspect both drafts after a partial error.
    pub async fn replace_draft(
        &self,
        original_id: &str,
        draft: &EmailCreate,
        bcc: &[EmailAddress],
        attachments: &[DraftAttachment],
    ) -> Result<SetResult> {
        self.session.require_writable()?;
        let account = self.account_id()?;
        let drafts = self
            .mailbox_by_role(ROLE_DRAFTS)
            .await?
            .context("No Drafts mailbox on account")?;
        let original = self
            .get_emails_with_options(
                &[original_id.to_owned()],
                &EmailGetOptions::with_properties([
                    "id",
                    "mailboxIds",
                    "keywords",
                    "messageId",
                    "inReplyTo",
                    "references",
                ]),
            )
            .await?;
        ensure!(
            original.account_id == account && !original.state.is_empty(),
            "Missing account or state for original draft {original_id}"
        );
        let email = original
            .list
            .into_iter()
            .find(|e| e.id == original_id)
            .context("Original draft not found")?;
        ensure!(
            email.mailbox_ids.get(&drafts.id) == Some(&true)
                && email.keywords.get(KEYWORD_DRAFT) == Some(&true),
            "Email {original_id} is not an editable draft in Drafts"
        );

        let mut replacement = draft.clone();
        replacement.mailbox_ids = email.mailbox_ids;
        replacement.keywords = email.keywords;
        replacement.in_reply_to = replacement.in_reply_to.or(email.in_reply_to);
        replacement.references = replacement.references.or(email.references);
        replacement.message_id = replacement
            .message_id
            .or_else(|| email.message_id?.into_iter().next());

        let mut create = draft_create_call(account, &replacement, bcc, attachments)?;
        create.1["ifInState"] = json!(original.state);
        let create_id = create.2.clone();
        let response = self.send(&core_mail_request(vec![create])).await.with_context(|| {
            format!("Replacement creation outcome unknown for {original_id}; inspect Drafts before repeating the edit")
        })?;
        let result = response.result(&create_id)?;
        let mut created = SetResult::from_value(result).with_context(|| {
            format!("Unusable replacement receipt for {original_id}; inspect Drafts before repeating the edit")
        })?.into_result_for("Email/set")?;
        let replacement_id = &created.created_record(&draft.creation_id)
            .filter(|c| !c.id.is_empty() && c.id != original_id)
            .with_context(|| format!("No distinct replacement ID confirmed for {original_id}; inspect Drafts before repeating the edit"))?.id;
        let cleanup_context = || {
            format!(
                "Replacement {replacement_id} created; removal of original {original_id} unconfirmed. Inspect both IDs and finish cleanup without creating another draft"
            )
        };
        ensure!(
            created.account_id == account
                && created.old_state == original.state
                && !created.new_state.is_empty()
                && created.new_state != created.old_state,
            "{}",
            cleanup_context()
        );

        let remove = method_call(
            "Email/set",
            json!({
                "accountId":account, "ifInState":created.new_state, "destroy":[original_id]
            }),
            "removeOriginal",
        );
        let args = self
            .call(core_mail_request(vec![remove]), "removeOriginal")
            .await
            .with_context(cleanup_context)?;
        let removed = SetResult::from_value(&args)
            .and_then(|r| r.into_result_for("Email/set"))
            .with_context(cleanup_context)?;
        ensure!(
            removed.account_id == account
                && removed.old_state == created.new_state
                && !removed.new_state.is_empty()
                && removed.destroyed.iter().any(|id| id == original_id),
            "{}",
            cleanup_context()
        );
        created.new_state = removed.new_state;
        created.destroyed = removed.destroyed;
        Ok(created)
    }
}
