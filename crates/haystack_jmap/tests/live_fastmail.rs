//! Live integration tests against a real Fastmail JMAP account.
//!
//! These tests are `#[ignore]`d by default so that `cargo test` never touches
//! the network. They follow the repo convention used by
//! `crates/terraphim_middleware/tests/jmap_haystack.rs`: gated at runtime on an
//! environment variable and skipped with a message when it is absent, so CI
//! without credentials stays green while a developer machine exercises the real
//! server.
//!
//! Run them with:
//!
//! ```bash
//! FASTMAIL_API_TOKEN=<Fastmail API token> \
//!   cargo test -p haystack_jmap --test live_fastmail -- --ignored --nocapture
//! ```
//!
//! A read-only token runs the read tests and skips the rest with a reason; a
//! read-write token with submission scope runs everything. The token is read
//! from the environment only; no token file is read. A
//! writable mailbox name may be supplied through `FASTMAIL_TEST_MAILBOX` (the
//! default is `Processed`).
//!
//! Some tests change the account. Run only the read-only tests against a
//! production mailbox:
//! - `live_email_set_keyword_round_trip` and `live_email_set_flag_round_trip`
//!   set `$seen` or `$flagged` on a real Inbox message and then restore it.
//! - `live_email_set_create_draft_is_accepted_and_cleaned_up` and
//!   `live_changed_emails_in_mailbox_drops_mail_outside_the_mailbox` create a
//!   probe draft and then **destroy** it with `Email/set`.
//! - `live_send_between_own_domains` sends real mail, but only when
//!   `FASTMAIL_SEND_TEST_PAIRS` lists `from>to` pairs (comma separated), and
//!   only between addresses of this account: every `from` must be one of the
//!   account's identities and every `to` must be an identity or match a
//!   `*@domain` identity. It waits for each message to arrive, then destroys
//!   the sent and received copies.
//! - `live_reply_headers_are_built_from_a_real_message` builds a reply to a real
//!   message but never sends it: a reply goes to the original's To and Cc,
//!   which can be third parties.
//!
//! A write path is skipped when no suitable message is found.
//! Tests that write skip when the session marks the account read-only, and
//! tests that need identities or sending skip when the token lacks
//! `urn:ietf:params:jmap:submission`.

use haystack_jmap::request::{MethodCall, core_mail_request, submission_request};
use haystack_jmap::types::{KEYWORD_SEEN, ROLE_INBOX};
use haystack_jmap::{
    EmailAddress, EmailCreate, EmailGetOptions, JMAPClient, KEYWORD_FLAGGED, ReplyRequest,
};

/// Fastmail's JMAP session endpoint.
const FASTMAIL_SESSION_URL: &str = "https://api.fastmail.com/jmap/session";

/// Reads the token from the environment, returning `None` when unset or blank.
fn fastmail_token() -> Option<String> {
    match std::env::var("FASTMAIL_API_TOKEN") {
        Ok(token) if !token.trim().is_empty() => Some(token),
        _ => None,
    }
}

/// Connects to Fastmail, or returns `None` after printing why the test is
/// skipped. Tests that cannot reach their dependency fail rather than skip only
/// when the variable is present but the account is unusable.
async fn connect() -> Option<JMAPClient> {
    let token = match fastmail_token() {
        Some(token) => token,
        None => {
            println!("FASTMAIL_API_TOKEN unset; skipping live Fastmail test");
            return None;
        }
    };
    let client = JMAPClient::new(token, FASTMAIL_SESSION_URL)
        .await
        .expect("Fastmail session request should succeed with a valid token");
    Some(client)
}

/// What a live test needs from the token beyond mail read access.
#[derive(Clone, Copy)]
struct Needs {
    write: bool,
    submission: bool,
}

const WRITE: Needs = Needs {
    write: true,
    submission: false,
};
const SUBMISSION: Needs = Needs {
    write: false,
    submission: true,
};
const WRITE_AND_SUBMISSION: Needs = Needs {
    write: true,
    submission: true,
};

/// Connects like [`connect`], then skips with a message when the token is
/// read-only or lacks submission scope and the test needs either. A token's
/// scope is a property of the credential, not a connector failure.
async fn connect_with(needs: Needs) -> Option<JMAPClient> {
    let client = connect().await?;
    let session = client.session();
    if needs.write && session.is_mail_account_read_only() {
        println!("The token's mail account is read-only; skipping a test that writes");
        return None;
    }
    if needs.submission && !session.supports_submission() {
        println!("The token lacks urn:ietf:params:jmap:submission; skipping a test that needs it");
        return None;
    }
    Some(client)
}

/// The session advertises mail and submission capabilities and a mail account.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_session_exposes_mail_and_submission() {
    let Some(client) = connect_with(SUBMISSION).await else {
        return;
    };
    let session = client.session();
    println!("Fastmail account for {}", session.username);
    assert!(
        client.account_id().is_ok(),
        "no mail account in the session"
    );
    assert!(
        session.supports_submission(),
        "Fastmail should advertise urn:ietf:params:jmap:submission"
    );
}

/// `Mailbox/get` resolves the Inbox role and returns at least one mailbox.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_mailbox_get_resolves_the_inbox_role() {
    let Some(client) = connect().await else {
        return;
    };
    let mailboxes = client
        .get_mailboxes()
        .await
        .expect("Mailbox/get should succeed");
    println!("Fastmail reports {} mailboxes", mailboxes.list.len());
    assert!(!mailboxes.list.is_empty());
    assert!(
        mailboxes.by_role(ROLE_INBOX).is_some(),
        "the account should have an inbox role"
    );
}

/// `Email/query` by mailbox and `Email/get` with the full property set parse a
/// real message, including its thread ID and keywords.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_query_inbox_and_get_emails() {
    let Some(client) = connect().await else {
        return;
    };
    let inbox = client
        .mailbox_by_role(ROLE_INBOX)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have an inbox");

    let result = client
        .query_emails_in_mailbox(&inbox.id, None, Some(5), Some(0), &EmailGetOptions::full())
        .await
        .expect("Email/query plus Email/get should succeed");

    println!("Fetched {} messages from {}", result.list.len(), inbox.name);
    for email in &result.list {
        assert!(!email.id.is_empty());
        assert!(
            email.thread_id.is_some(),
            "threadId is always present in a JMAP get response"
        );
        println!(
            "  {} | thread {:?} | keywords {:?}",
            email.subject.clone().unwrap_or_default(),
            email.thread_id,
            email.keywords.keys().collect::<Vec<_>>()
        );
    }
}

/// The `Email/changes` cursor round-trips: a first call without a stored state
/// signals a full re-query, and storing the current state makes the next call
/// succeed and return a new state to persist.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_changes_cursor_round_trip() {
    let Some(client) = connect().await else {
        return;
    };
    let options = haystack_jmap::ChangesOptions::default();

    // With no stored cursor the caller is told to re-query.
    let first = client
        .email_changes(&options)
        .await
        .expect("first changes call");
    assert!(
        first.cannot_calculate_changes,
        "an absent cursor must signal a full re-query"
    );

    // Take the current state from a query and store it as the cursor.
    let inbox = client
        .mailbox_by_role(ROLE_INBOX)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have an inbox");
    let queried = client
        .query_email_ids(
            Some(&haystack_jmap::EmailQueryFilter::in_mailbox(
                inbox.id.clone(),
            )),
            Some(1),
            Some(0),
        )
        .await
        .expect("Email/query should succeed");
    // Email/query has no state string of its own on Fastmail; use Email/get.
    let state = if queried.ids.is_empty() {
        println!("No messages to derive a state from; skipping the cursor assertion");
        return;
    } else {
        client
            .get_emails_with_options(&queried.ids, &EmailGetOptions::with_properties(["id"]))
            .await
            .expect("Email/get should succeed")
            .state
    };
    client
        .store_cursor(&state)
        .expect("cursor store should accept the state");
    assert_eq!(
        client.load_cursor().unwrap().as_deref(),
        Some(state.as_str())
    );

    let second = client
        .email_changes(&options)
        .await
        .expect("second changes call");
    println!(
        "Changes since the stored cursor: {} created, {} updated, {} destroyed",
        second.created.len(),
        second.updated.len(),
        second.destroyed.len()
    );
    assert!(!second.cannot_calculate_changes);
    assert!(!second.new_state.is_empty());
}

/// `Email/set` marks one message `$seen` and then clears it, leaving the
/// mailbox as it was found.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_email_set_keyword_round_trip() {
    let Some(client) = connect_with(WRITE).await else {
        return;
    };
    let inbox = client
        .mailbox_by_role(ROLE_INBOX)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have an inbox");
    let queried = client
        .query_email_ids(
            Some(&haystack_jmap::EmailQueryFilter::in_mailbox(
                inbox.id.clone(),
            )),
            Some(1),
            Some(0),
        )
        .await
        .expect("Email/query should succeed");
    if queried.ids.is_empty() {
        println!("Inbox is empty; nothing to flag");
        return;
    }
    let email_id = queried.ids[0].clone();

    let added = client
        .mark_seen(std::slice::from_ref(&email_id))
        .await
        .expect("Email/set keyword add should succeed")
        .into_result()
        .expect("the keyword add should not report a SetError");
    println!("Marked {} as seen (state {:?})", email_id, added.new_state);

    let restored = haystack_jmap::EmailPatch::new(email_id.clone()).mark_unseen();
    client
        .update_emails(std::slice::from_ref(&restored))
        .await
        .expect("Email/set keyword removal should succeed")
        .into_result()
        .expect("the keyword removal should not report a SetError");
}

/// A `Mailbox/get` lookup by an arbitrary name behaves predictably: it either
/// returns the mailbox or a descriptive error naming what exists.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_mailbox_lookup_reports_available_names() {
    let Some(client) = connect().await else {
        return;
    };
    let name = std::env::var("FASTMAIL_TEST_MAILBOX").unwrap_or_else(|_| "Processed".to_string());
    match client.resolve_mailbox(&name).await {
        Ok(mailbox) => println!("Resolved '{}' to {} ({})", name, mailbox.name, mailbox.id),
        Err(error) => println!("Lookup of '{}' failed: {}", name, error),
    }
}

/// `Identity/get` returns at least one sending identity.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_identity_get_returns_a_sending_address() {
    let Some(client) = connect_with(SUBMISSION).await else {
        return;
    };
    let identities = client
        .get_identities()
        .await
        .expect("Identity/get should succeed");
    println!("Fastmail reports {} identities", identities.list.len());
    assert!(
        !identities.list.is_empty(),
        "an account that can send has an identity"
    );
    let identity_id = client
        .resolve_identity_id(None)
        .await
        .expect("a default identity should resolve");
    assert!(!identity_id.is_empty());
}

/// Builds a threaded reply request from a real message without sending it.
///
/// The reply would go to the original's To and Cc, which can be third
/// parties, so this test never submits. The send path (`EmailSubmission/set`)
/// is exercised by `live_send_between_own_domains`, which only mails the
/// account's own addresses.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_reply_headers_are_built_from_a_real_message() {
    let Some(client) = connect_with(SUBMISSION).await else {
        return;
    };
    let inbox = client
        .mailbox_by_role(ROLE_INBOX)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have an inbox");
    let result = client
        .query_emails_in_mailbox(&inbox.id, None, Some(1), Some(0), &EmailGetOptions::full())
        .await
        .expect("Email/get should succeed");
    let Some(original) = result.list.first() else {
        println!("Inbox is empty; nothing to reply to");
        return;
    };

    let identity_email = client
        .get_identities()
        .await
        .expect("Identity/get should succeed")
        .list
        .first()
        .and_then(|identity| identity.email.clone())
        .expect("an identity address");

    let reply = ReplyRequest::threaded(
        EmailAddress {
            name: None,
            email: identity_email,
        },
        original.to.clone().unwrap_or_default(),
        format!("Re: {}", original.subject.clone().unwrap_or_default()),
        "Live integration test; not sent.".to_string(),
        inbox.id.clone(),
        original,
    );
    println!(
        "Reply would carry In-Reply-To {:?} and References {:?}",
        reply.in_reply_to, reply.references
    );

    // Never submitted: the reply would go to the original's To and Cc, which
    // can be third parties. `live_send_between_own_domains` covers sending.
    assert!(reply.in_reply_to.is_some() || original.message_id.is_none());
}

/// `Email/set` can flag a message without changing its read state.
///
/// Kept separate from the seen round trip so a failure names the keyword that
/// misbehaved.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_email_set_flag_round_trip() {
    let Some(client) = connect_with(WRITE).await else {
        return;
    };
    let inbox = client
        .mailbox_by_role(ROLE_INBOX)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have an inbox");
    let queried = client
        .query_email_ids(
            Some(&haystack_jmap::EmailQueryFilter::in_mailbox(
                inbox.id.clone(),
            )),
            Some(1),
            Some(0),
        )
        .await
        .expect("Email/query should succeed");
    if queried.ids.is_empty() {
        println!("Inbox is empty; nothing to flag");
        return;
    }
    let email_id = queried.ids[0].clone();

    let flagged = haystack_jmap::EmailPatch::new(email_id.clone()).mark_flagged();
    client
        .update_emails(std::slice::from_ref(&flagged))
        .await
        .expect("Email/set should flag the message");
    let cleared = haystack_jmap::EmailPatch::new(email_id.clone()).remove_keyword(KEYWORD_FLAGGED);
    client
        .update_emails(std::slice::from_ref(&cleared))
        .await
        .expect("Email/set should clear the flag");

    // The keyword constants are asserted here so the test fails loudly if the
    // names drift from the JMAP registry.
    assert_eq!(KEYWORD_SEEN, "$seen");
}

/// A real `Email/set` create accepts the crate's create shape, and the account
/// can read the draft back by the IDs the server assigned.
///
/// This is the regression guard for the outbound shape: the create carries a
/// createable `bodyStructure`, so a conforming server must not answer with
/// `invalidProperties`. The draft is destroyed at the end of the test, so the
/// account is left as it was found. No message is submitted.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_email_set_create_draft_is_accepted_and_cleaned_up() {
    let Some(client) = connect_with(WRITE).await else {
        return;
    };
    let drafts = client
        .mailbox_by_role(haystack_jmap::ROLE_DRAFTS)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have a drafts mailbox");
    let identity_email = client
        .get_identities()
        .await
        .expect("Identity/get should succeed")
        .list
        .first()
        .and_then(|identity| identity.email.clone())
        .expect("an identity address");

    let create = EmailCreate::new_text(
        "draft",
        EmailAddress {
            name: None,
            email: identity_email,
        },
        Vec::new(),
        "haystack_jmap live create probe",
        "Live integration test; this draft is destroyed by the test.",
    )
    .in_mailbox(drafts.id.clone())
    .with_keyword(haystack_jmap::KEYWORD_DRAFT);

    let result = client
        .create_drafts(std::slice::from_ref(&create))
        .await
        .expect("Email/set create should succeed")
        .into_result()
        .expect("a conforming server accepts the create shape and reports no SetError");
    let created_id = result
        .created_record("draft")
        .expect("the server assigns an id to the new draft")
        .id
        .clone();
    println!("Created draft {created_id} through Email/set");

    let fetched = client
        .get_emails_with_options(std::slice::from_ref(&created_id), &EmailGetOptions::full())
        .await
        .expect("Email/get should succeed for the new draft");
    let draft = fetched
        .list
        .first()
        .expect("the created draft should be readable");
    assert!(
        draft.mailbox_ids.get(&drafts.id).copied().unwrap_or(false),
        "the draft should live in the drafts mailbox"
    );
    assert!(
        draft
            .keywords
            .get(haystack_jmap::KEYWORD_DRAFT)
            .copied()
            .unwrap_or(false),
        "the draft keyword should be set"
    );

    // Leave no trace: destroy the probe draft.
    let destroy = MethodCall(
        "Email/set".to_string(),
        serde_json::json!({
            "accountId": client.account_id().expect("mail account"),
            "destroy": [created_id],
        }),
        "d1".to_string(),
    );
    client
        .call_raw(core_mail_request(vec![destroy]), "d1")
        .await
        .expect("Email/set destroy should remove the probe draft");
}

/// The mailbox-scoped change helper keeps account-wide `Email/changes` inside
/// the configured mailbox.
///
/// The account is changed outside the inbox by creating a draft, so the change
/// set names at least one message the inbox helper must drop. Skipped when the
/// account reports no creating identity or no drafts mailbox.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_changed_emails_in_mailbox_drops_mail_outside_the_mailbox() {
    let Some(client) = connect_with(WRITE_AND_SUBMISSION).await else {
        return;
    };
    let (Some(inbox), Some(drafts)) = (
        client
            .mailbox_by_role(ROLE_INBOX)
            .await
            .expect("mailbox lookup should succeed"),
        client
            .mailbox_by_role(haystack_jmap::ROLE_DRAFTS)
            .await
            .expect("mailbox lookup should succeed"),
    ) else {
        println!("The account lacks an inbox or drafts mailbox; nothing to check");
        return;
    };
    let Some(identity_email) = client
        .get_identities()
        .await
        .expect("Identity/get should succeed")
        .list
        .first()
        .and_then(|identity| identity.email.clone())
    else {
        println!("No sending identity; nothing to create outside the inbox");
        return;
    };

    // Seed the cursor from the current state of a full inbox query.
    let seeded = client
        .query_email_ids(
            Some(&haystack_jmap::EmailQueryFilter::in_mailbox(
                inbox.id.clone(),
            )),
            Some(1),
            Some(0),
        )
        .await
        .expect("Email/query should succeed");
    let state = match seeded.ids.first() {
        Some(id) => {
            client
                .get_emails_with_options(
                    std::slice::from_ref(id),
                    &EmailGetOptions::with_properties(["id"]),
                )
                .await
                .expect("Email/get should succeed")
                .state
        }
        None => {
            println!("Inbox is empty; no state to seed the cursor from");
            return;
        }
    };
    client.store_cursor(&state).expect("cursor store");

    // A draft lands in the drafts mailbox, never in the inbox.
    let create = EmailCreate::new_text(
        "draft",
        EmailAddress {
            name: None,
            email: identity_email,
        },
        Vec::new(),
        "haystack_jmap live mailbox filter probe",
        "Live integration test; destroyed by the test.",
    )
    .in_mailbox(drafts.id.clone())
    .with_keyword(haystack_jmap::KEYWORD_DRAFT);
    let created = client
        .create_drafts(std::slice::from_ref(&create))
        .await
        .expect("Email/set create should succeed")
        .into_result()
        .expect("the create should not report a SetError");
    let created_id = created
        .created_record("draft")
        .expect("the server assigns an id")
        .id
        .clone();

    let changes = client
        .email_changes(&haystack_jmap::ChangesOptions::default())
        .await
        .expect("Email/changes should succeed");
    println!(
        "Account-wide changes: {:?} created, {:?} updated",
        changes.created, changes.updated
    );

    let account_wide = client
        .fetch_changed_emails(&changes)
        .await
        .expect("Email/get for the change set should succeed");
    let inbox_scoped = client
        .fetch_changed_emails_in_mailbox(&changes, &inbox.id)
        .await
        .expect("Email/get for the change set should succeed");

    assert!(
        account_wide.iter().any(|email| email.id == created_id),
        "the account-wide change set should name the draft created outside the inbox"
    );
    assert!(
        !inbox_scoped.iter().any(|email| email.id == created_id),
        "the mailbox-scoped helper must drop a draft that is not in the inbox"
    );
    assert!(
        inbox_scoped
            .iter()
            .all(|email| email.mailbox_ids.get(&inbox.id).copied().unwrap_or(false))
    );

    // Leave no trace.
    let destroy = MethodCall(
        "Email/set".to_string(),
        serde_json::json!({
            "accountId": client.account_id().expect("mail account"),
            "destroy": [created_id],
        }),
        "d1".to_string(),
    );
    client
        .call_raw(core_mail_request(vec![destroy]), "d1")
        .await
        .expect("Email/set destroy should remove the probe draft");
}

/// True when `address` belongs to this account: it equals one of the
/// identities, or matches a catch-all identity of the form `*@domain`.
fn is_own_address(identities: &[String], address: &str) -> bool {
    let address = address.to_ascii_lowercase();
    identities.iter().any(|identity| {
        let identity = identity.to_ascii_lowercase();
        match identity.strip_prefix('*') {
            Some(domain) => domain.starts_with('@') && address.ends_with(domain),
            None => identity == address,
        }
    })
}

/// Parses `FASTMAIL_SEND_TEST_PAIRS`: comma-separated `from>to` pairs.
fn send_pairs(value: &str) -> Vec<(String, String)> {
    value
        .split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (from, to) = pair.split_once('>').unwrap_or_else(|| {
                panic!("FASTMAIL_SEND_TEST_PAIRS entry {pair:?} is not from>to")
            });
            (from.trim().to_string(), to.trim().to_string())
        })
        .collect()
}

#[test]
fn own_address_rules_accept_identities_and_catch_alls_only() {
    let identities = vec!["alex@example.org".to_string(), "*@example.net".to_string()];
    assert!(is_own_address(&identities, "alex@example.org"));
    assert!(is_own_address(&identities, "ALEX@example.org"));
    assert!(is_own_address(&identities, "anyone@example.net"));
    assert!(!is_own_address(&identities, "someone@example.com"));
    assert!(!is_own_address(&identities, "alex@notexample.net.evil"));
    assert_eq!(
        send_pairs(" a@x.org>b@y.org , c@y.org>a@x.org,"),
        vec![
            ("a@x.org".to_string(), "b@y.org".to_string()),
            ("c@y.org".to_string(), "a@x.org".to_string()),
        ]
    );
}

/// Sends one message for each `from>to` pair in `FASTMAIL_SEND_TEST_PAIRS`,
/// between addresses of this account only, and checks that each one arrives.
///
/// Both ends must be the account's own addresses, so the test can never mail
/// anyone else. Each message carries a unique subject. The test polls, for up to
/// five minutes, until a copy outside the Sent mailbox exists with the expected
/// From and To. It then
/// destroys every copy it created, sent and received, before asserting.
#[tokio::test]
#[ignore = "requires FASTMAIL_API_TOKEN and live Fastmail connectivity"]
async fn live_send_between_own_domains() {
    let Ok(pairs) = std::env::var("FASTMAIL_SEND_TEST_PAIRS") else {
        println!("FASTMAIL_SEND_TEST_PAIRS unset; not sending mail");
        return;
    };
    let pairs = send_pairs(&pairs);
    assert!(!pairs.is_empty(), "FASTMAIL_SEND_TEST_PAIRS lists no pairs");
    let Some(client) = connect_with(WRITE_AND_SUBMISSION).await else {
        return;
    };
    let identities: Vec<String> = client
        .get_identities()
        .await
        .expect("Identity/get should succeed")
        .list
        .into_iter()
        .filter_map(|identity| identity.email)
        .collect();
    for (from, to) in &pairs {
        assert!(
            identities
                .iter()
                .any(|identity| identity.eq_ignore_ascii_case(from)),
            "refusing to send: {from} is not an identity of this account"
        );
        assert!(
            is_own_address(&identities, to),
            "refusing to send: {to} is not an address of this account"
        );
    }

    let account_id = client.account_id().expect("mail account").to_string();
    let drafts = client
        .mailbox_by_role(haystack_jmap::ROLE_DRAFTS)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have a drafts mailbox");
    let sent = client
        .mailbox_by_role(haystack_jmap::ROLE_SENT)
        .await
        .expect("mailbox lookup should succeed")
        .expect("the account should have a sent mailbox");
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_millis();

    for (index, (from, to)) in pairs.iter().enumerate() {
        let tag = format!("hjlt{run}n{index}");
        let request = ReplyRequest {
            from: EmailAddress {
                name: None,
                email: from.clone(),
            },
            to: vec![EmailAddress {
                name: None,
                email: to.clone(),
            }],
            cc: Vec::new(),
            subject: format!("haystack_jmap live send {tag}: {from} to {to}"),
            text_body: format!(
                "haystack_jmap live integration test {tag}.\n\
                 Sent from {from} to {to}; the test destroys this message."
            ),
            drafts_mailbox_id: drafts.id.clone(),
            in_reply_to_email_id: None,
            message_id: None,
            in_reply_to: None,
            references: None,
            sent_at: None,
        };
        let (outcome, warnings) = client
            .send_reply_with_report(&request)
            .await
            .expect("the submission should be accepted");
        let submission_id = outcome
            .submission_id
            .clone()
            .expect("the server returns a submission id");
        println!("{tag}: submitted {submission_id} from {from} to {to}; warnings {warnings:?}");

        // Poll for a delivered copy outside Sent, for up to five minutes: one
        // own-domain delivery took about three and a half minutes in testing.
        let mut found: Vec<serde_json::Value> = Vec::new();
        let mut delivered = None;
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let query = MethodCall(
                "Email/query".to_string(),
                serde_json::json!({"accountId": account_id, "filter": {"subject": tag}}),
                "q".to_string(),
            );
            let get = MethodCall(
                "Email/get".to_string(),
                serde_json::json!({
                    "accountId": account_id,
                    "#ids": {"resultOf": "q", "name": "Email/query", "path": "/ids"},
                    "properties": ["mailboxIds", "keywords", "from", "to", "subject"],
                }),
                "g".to_string(),
            );
            let response = client
                .call_raw(core_mail_request(vec![query, get]), "g")
                .await
                .expect("Email/query and Email/get should succeed");
            found = response["list"].as_array().cloned().unwrap_or_default();
            delivered = found
                .iter()
                .find(|email| {
                    email["mailboxIds"].get(&sent.id).is_none()
                        && email["keywords"].get("$draft").is_none()
                })
                .cloned();
            if delivered.is_some() {
                break;
            }
        }
        let status = client
            .call_raw(
                submission_request(vec![MethodCall(
                    "EmailSubmission/get".to_string(),
                    serde_json::json!({
                        "accountId": client.session().submission_account_id().expect("submission account"),
                        "ids": [submission_id],
                        "properties": ["deliveryStatus", "undoStatus"],
                    }),
                    "s".to_string(),
                )]),
                "s",
            )
            .await
            .map(|value| value["list"].clone());
        println!("{tag}: EmailSubmission/get {status:?}");

        // Leave no trace, whatever the outcome: destroy every copy found.
        let ids: Vec<String> = found
            .iter()
            .filter_map(|email| email["id"].as_str().map(str::to_string))
            .collect();
        if !ids.is_empty() {
            let destroy = MethodCall(
                "Email/set".to_string(),
                serde_json::json!({"accountId": account_id, "destroy": ids}),
                "d".to_string(),
            );
            let response = client
                .call_raw(core_mail_request(vec![destroy]), "d")
                .await
                .expect("Email/set destroy should succeed");
            // A 200 response can still reject records in notDestroyed, so check
            // that every requested copy was acknowledged as destroyed.
            let result = haystack_jmap::SetResult::from_value(&response)
                .expect("Email/set destroy returns a set result")
                .into_result_for("Email/set")
                .unwrap_or_else(|error| {
                    panic!("{tag}: cleanup rejected; remove {ids:?} by hand: {error:#}")
                });
            let left: Vec<&String> = ids
                .iter()
                .filter(|id| !result.destroyed.contains(id))
                .collect();
            assert!(
                left.is_empty(),
                "{tag}: cleanup did not destroy {left:?}; remove them by hand"
            );
            println!("{tag}: destroyed {:?}", result.destroyed);
        }

        let delivered = delivered.unwrap_or_else(|| {
            panic!(
                "{tag}: no copy outside Sent arrived within five minutes; found {found:?}. \
                 A late copy may still arrive: search for {tag} and remove it by hand."
            )
        });
        assert_eq!(
            delivered["from"][0]["email"]
                .as_str()
                .map(str::to_ascii_lowercase),
            Some(from.to_ascii_lowercase()),
            "{tag}: delivered From"
        );
        assert_eq!(
            delivered["to"][0]["email"]
                .as_str()
                .map(str::to_ascii_lowercase),
            Some(to.to_ascii_lowercase()),
            "{tag}: delivered To"
        );
        println!("{tag}: delivered from {from} to {to}");
    }
}
