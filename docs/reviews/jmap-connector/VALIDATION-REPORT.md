# Terraphim JMAP connector: live validation report

Date: Fri 27 Nov 2026, 10:00-10:10 UK time (GMT). Validator: Grok Bot (executor). No secrets in this file. Nothing pushed, sent, moved, flagged or deleted.

## 1. What was tested
| Item | Value |
|---|---|
| Repo | terraphim/terraphim-service (Gitea), crate `crates/haystack_jmap` v2.1.0 |
| Branch | `feat/jmap-mail-connector` (**local only on Alexander's Mac**, `~/projects/terraphim/terraphim-service-jmap`; not on the Gitea remote. Remote has `fix/jmap-fastmail-compat` 5f07285, `task/25-jmap-cursor`, `task/29-publish-haystack-jmap`) |
| Commit | `7a70c8941250a7e04f546b196ec53cbeffd2e16e` (2026-11-24 23:55 UTC) "feat(jmap): expose the mail connector through CLI, MCP and ACP", on main `72e290e` |
| Clean tree? | Mac working copy clean at that commit; Mac clone is shallow |
| tinyclaw | terraphim/terraphim-tinyclaw main `5911869` (14 Oct) unchanged; still pins `haystack_jmap = 2.0.0` (registry). It does **not** consume 2.1.0 yet; 2.1.0 is not published to the Terraphim registry (only 1.20.2, 2.0.0) |
| How source got to the box | git.terraphim.cloud returns 403 "Not available" to the box for git/web/API. Source copied from the Mac (`git archive` of 7a70c89) -> `/workspace/src/terraphim-service-jmap`; also the parent's bundles in `src-bundles/` |

## 2. Build
- Toolchain: repo pins Rust **1.99.0**; rustup auto-installed it under `RUSTUP_HOME=/workspace/tools/rust/rustup`.
- **Standalone** build (`/workspace/src/jmap-mini`, workspace trimmed to haystack_core + haystack_jmap; both use crates.io `terraphim_types`): `cargo build -p haystack_jmap --features mcp,acp --bins` -> OK (bins: `jmap`, `jmap-mcp`, `jmap-acp`, `jmap_search`).
- **Full-workspace resolution** (`/workspace/src/tsvc-full`): the 14 registry crates from `terraphim-crates.tgz` served via directory-source replacement (`/workspace/tools/rust/tsvc-vendor/{terraphim,mirror}`) for registries `terraphim` and `terraphim-mirror`. `cargo test -p haystack_jmap --features haystack_jmap/mcp,haystack_jmap/acp` -> OK; `cargo clippy -p haystack_jmap --all-features --all-targets -D warnings` -> **clean**.
- Toolchain issue noted: no Cargo.lock in the commit (the workspace lock is generated); registry config (`[registries.terraphim*]`) is not in the repo's `.cargo/config.toml`, so a fresh checkout needs it from the user's cargo config.

## 3. Test suite
- Offline: **97 passed, 0 failed** (unit 13, acp_stdio 4, attachments 2, connector_cli 8, connector_flow 4, connector_mcp 2, cursor_store 5, draft_edit 3, mail_lifecycle 7, reply_threading 5, rfc_examples 44). Same 97/0 under full-workspace resolution.
- Live (`tests/live_fastmail.rs`, opt-in, `#[ignore]`): ran only the read-only ones. Not run (they change real mail): `live_email_set_keyword_round_trip`, `live_email_set_flag_round_trip`, `live_email_set_create_draft_is_accepted_and_cleaned_up`.

| Live test | Result | Why |
|---|---|---|
| live_mailbox_get_resolves_the_inbox_role | PASS | |
| live_query_inbox_and_get_emails | PASS | |
| live_changes_cursor_round_trip | PASS | |
| live_mailbox_lookup_reports_available_names | PASS | |
| live_session_exposes_mail_and_submission | FAIL (token scope) | session has no `urn:ietf:params:jmap:submission` |
| live_identity_get_returns_a_sending_address | FAIL (token scope) | Identity/get -> HTTP 403 |
| live_reply_headers_are_built_from_a_real_message | FAIL (token scope) | needs Identity/get (would not send: FASTMAIL_SEND_TEST_TO unset) |
| live_changed_emails_in_mailbox_drops_mail_outside_the_mailbox | FAIL (token scope) | needs Identity/get |

## 4. Token scope (JMAP_TOKEN, account u29294019 / alexmikhalev@imap.cc)
Session capabilities: `core`, `mail` only. Account `isReadOnly: true`. No `submission` capability. So **every write is blocked by token scope** (server answers `accountReadOnly`); Identity/get returns HTTP 403. Blob upload is allowed (it does not touch mail). Full write and send validation needs a read-write token with submission scope.

## 5. Feature-by-feature (live, against Fastmail, via the `jmap` CLI unless stated)
| Feature | Result | Evidence |
|---|---|---|
| Session discovery (+ HTTPS enforcement) | PASS | connects; bad token -> `401 Unauthorized`, exit 1; `http://` session URL refused "JMAP requires HTTPS or a loopback HTTP endpoint" |
| list-mailboxes (Mailbox/get) | PASS | ids, roles, `isSubscribed`, total/unread counts (old 2.0.0 `subscribed` bug fixed) |
| search-emails (Email/query) | PASS | sorted newest first; filters `--from --subject --after --before --query --unread --mailbox-id --keyword` accepted; negative sender filter -> 0 ids; `--position` paging consistent (pos 2 = 3rd id of pos 0). `total` always null (no calculateTotal) |
| get-emails (Email/get, bodies, headers) | PASS | text bodyValues (4.3 KB), textBody/htmlBody, attachments, threading headers in RFC 8621 parsed forms (`:asMessageIds`; old 2.0.0 `:asText` bug fixed), `Authentication-Results`; unknown id -> `notFound` |
| get-thread (Thread/get + Email/get) | PASS | 2 messages, chronological, one threadId |
| email-changes (Email/changes sync) | PASS | baseline; delta from older state: 5 created, `hasMoreChanges` true, chained paging; bad state -> `cannotCalculateChanges`, exit 1 |
| download-blob (attachment) | PASS | 815,787-byte .docx; `--raw` and base64 SHA-256 identical to a direct JMAP download |
| upload-blob | PASS | 58-byte text/plain -> blobId returned (see section 8) |
| list-identities (Identity/get) | BLOCKED (token scope) | HTTP 403 |
| create-draft | BLOCKED (token scope) | `accountReadOnly`, exit 1 (from/to alexmikhalev@imap.cc only) |
| set-keyword / move-emails | BLOCKED (token scope) | `accountReadOnly` (run on a fake id only) |
| create-mailbox / rename-mailbox | BLOCKED (token scope) | `accountReadOnly` |
| create-reply-draft | BLOCKED (token scope) | `accountReadOnly` (draft only, to self) |
| replace-draft | not exercised live | fake id -> client-side "Original draft not found" (needs a real draft first) |
| forward-draft, submit-draft, reply-email | NOT RUN | test run was interrupted at forward-draft; not retried. Would be token-blocked anyway (read-only, no submission). Covered offline by wiremock tests |
| Delete / destroy email | NOT SUPPORTED | no operation (only `call_raw` in the library) |
| Push / EventSource | NOT SUPPORTED | polling via email-changes only (Fastmail advertises eventSourceUrl) |
| Email/queryChanges, Mailbox/changes | NOT SUPPORTED | |
| MCP server (`jmap-mcp`) | PASS | initialize (2025-06-18, terraphim-jmap 2.1.0); tools/list default = 7 read tools; tools/call list_mailboxes, search_emails, get_thread OK; ungranted `set_keyword` -> "Tool unavailable in this server"; `JMAP_ALLOWED_WRITES=set_keyword,create_draft` adds exactly those 2; read op in the allowlist -> startup error |
| ACP agent (`jmap-acp`) | PASS | initialize, session/new, `/help` (available_commands_update), plain-text search, `/get_thread` with tool_call updates; ungranted `/set_keyword` -> "This operation is disabled for this agent" |
| Legacy `jmap_search` bin | PASS | 50 results JSON |

## 6. Bugs / issues found
1. **Identity/get ignores missing submission capability -> opaque 403.** `crates/haystack_jmap/src/client.rs:360-364` (`get_identities`) sends with `submission_request` even when `Session::supports_submission()` (client.rs:80) is false. Users see "JMAP request failed: 403 Forbidden". Fix: `ensure!(self.session.supports_submission(), "token lacks urn:ietf:params:jmap:submission; use a token with send scope")` at the top of `get_identities`, `submit`/`reply` paths; same check in `operations.rs` before dispatching `list_identities`, `submit_draft`, `reply_email`.
2. **Read-only account not surfaced up front.** Session says `isReadOnly: true` but writes go to the server and fail with `accountReadOnly`. Fix: expose `isReadOnly` from the session and fail writes early with a clear message; MCP/ACP could hide write tools when the account is read-only.
3. **Live test suite assumes a send-capable token.** `tests/live_fastmail.rs:69` asserts submission; tests at :270, :311, :509 `expect` Identity/get. Fix: skip (print and return) when `!supports_submission()`, like the token-unset skip.
4. **`total` is always null** in search results (no `calculateTotal`). Minor: add an optional `calculate_total` flag, or document "page until ids is empty".
5. **No delete/destroy operation** and no EventSource push. Not bugs, but gaps against "fully featured"; drafts created by tests or users cannot be removed through CLI/MCP/ACP.
6. **Branch not pushed.** 7a70c89 exists only on the Mac; tinyclaw still uses 2.0.0. To roll out: push the branch, open the PR, publish 2.1.0, bump tinyclaw.

## 7. SpaceTerraphim second-review findings, re-checked on 7a70c89
| Finding (stale baseline) | Status on 7a70c89 | Evidence |
|---|---|---|
| H1 token printed in Debug | FIXED | manual `Debug` for `JMAPClient` with `finish_non_exhaustive()`, client.rs:106-110; request logs carry method names/call ids only, client.rs:188-197 |
| H2 no HTTPS / origin check on apiUrl | MOSTLY FIXED | `validate_endpoint` (config.rs:71) on session URL, apiUrl (client.rs:156), upload (composition.rs:79) and download (mail.rs) URLs; custom redirect policy stops non-HTTPS/downgrade/>10 hops (client.rs:122-131); timeouts 10 s/60 s. Residual: no same-origin pin (would break Fastmail, whose download host differs), so HTTPS-only is the control |
| H3 method errors swallowed as empty results | FIXED | live: `accountReadOnly`, `cannotCalculateChanges` returned as errors with exit 1; `notFound` surfaced |
| M1 send() a no-op | FIXED | connector has real `EmailSubmission/set` (client.rs:444+); tinyclaw main `send()` calls `reply_to_outbound` (email.rs:2244-2248). Not live-verified (token scope) |
| H4 unmarked bodies / spoofable From allowlist | PARTLY FIXED | tinyclaw main gates on own addresses **and** Fastmail's authenticated-submission marker (`email_trust::evaluate_trust`, email.rs:2255-2263). The connector's MCP/ACP results still return raw bodies with no untrusted-content wrapper; writes are off by default for agents (allowlist), which limits the injection blast radius |

## 8. Left behind
- Fastmail account: **no emails, drafts, mailboxes or flag changes** (search for the test subject returns 0). One unreferenced uploaded blob (58 bytes, `G86b66cfa0f1c547e43294ad3246def2e4b1a3789`); JMAP has no blob delete, and the server discards unreferenced uploads on its own.
- Alexander's Mac: three files I created in `~/agent-tools/`: `tsvc-jmap.bundle`, `tsvc-jmap-7a70c89.tar.gz`, `tsvc-jmap-last3.patch` (not deleted: Mac deletions need his approval).
- Box: sources `/workspace/src/terraphim-service-jmap`, `/workspace/src/jmap-mini`, `/workspace/src/tsvc-full`; vendor dir `/workspace/tools/rust/tsvc-vendor`; Rust 1.99.0 toolchain; drivers `mcp_drive.py`, `acp_drive.py`; logs in `evidence/` (mailbox list JSON contains folder names and counts, private).
