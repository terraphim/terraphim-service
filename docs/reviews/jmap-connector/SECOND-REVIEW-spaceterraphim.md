# Terraphim JMAP connector: independent second review (spaceterraphim), rev 2

Date: Fri 27 Nov 2026, about 10:30 London time (GMT). Reviewer: Grok Bot (second validator for Kaito).
The review was read-only throughout. No live mail calls were made, nothing was committed, pushed or sent, and no one was messaged. Kaito's files were not modified.

> **Superseded:** rev 1 of this file reviewed the stale GitHub copies (terraphim-ai `2f8884f`, terraphim-ai-desktop `67bd83a`, haystack_jmap 1.0.0) because the forge was unreachable. Those findings are replaced by this review of the real source. The status of each old finding (H1–H4, M1–M5) is in §4.

## 1. What was reviewed
| Item | Value |
|---|---|
| Connector | `terraphim-service` bundle, branch `feat/jmap-mail-connector`, **`7a70c8941250a7e04f546b196ec53cbeffd2e16e`** (2026-11-24 23:55 UTC), `crates/haystack_jmap` v2.1.0. It is one commit (+4190/−126, 26 files) on top of merge-base `72e290e`. The bundle's `main` is `cb63489bb14f034fd829646b59a31b04b73257f1` |
| tinyclaw | `terraphim-tinyclaw` bundle, `origin/main` **`591186933335b4b254ab6af7fcb3b29c58350383`** (2026-10-14). It pins `haystack_jmap = "2.0.0"` from the registry (Cargo.toml:159), **not 2.1.0** |
| Version history (from the bundle) | 1.20.2 `9b10a2d` → 2.0.0 `1ae32d0` (12 Oct) → 2.0.1 `5f07285` (20 Oct) → 2.1.0 `7a70c89` |
| Checkout | Both bundles are shallow, so `git clone <bundle>` fails on missing parents. I unpacked each pack with `git index-pack`, wrote the shallow boundary (2 and 1 commits) and set the refs. `git fsck --connectivity-only` passes. Paths: `/workspace/jmap-review-spaceterraphim/{terraphim-service,terraphim-tinyclaw}`. Both trees are clean (`git status` empty) |
| Commit hygiene | The author/committer name on 7a70c89 is the literal string `user.email` <alex@metacortex.engineer> (misconfigured git identity), and the commit body is empty |

## 2. Feature table (claims from crates/haystack_jmap/README.md, file:line)
| Claimed feature (README line) | Verdict | Evidence |
|---|---|---|
| CLI `jmap` with kebab-case subcommands, JSON output, `--args-json` (17, 58) | Implemented | bin/jmap.rs:15-60, 195-197 |
| MCP stdio server, permitted tools only (18, 24) | Implemented | bin/jmap-mcp.rs:20-34 (discovery filter), 61-72 (dispatch check) |
| ACP agent: plain text = search, slash commands, `/help` (19) | Implemented | bin/jmap-acp.rs:102-142, 55-75 |
| Token from `JMAP_ACCESS_TOKEN`/`FASTMAIL_API_TOKEN`; Fastmail default session (13) | Implemented | config.rs:11-19 |
| "Command discovery works before an account is connected" (13) | Implemented | lazy `OnceCell` connect: jmap-mcp.rs:77, jmap-acp.rs:191 |
| list_mailboxes / search_emails / get_emails / get_thread (33) | Implemented | operations.rs:245-249, 655-670; mail.rs:74-128 |
| email_changes subscription with hasMoreChanges and cannotCalculateChanges (34, 62-65) | Implemented (ops path) | operations.rs:671-677; mail.rs:44-70 (validates account, old state and cursor advance) |
| set_keyword, move_emails, create/rename_mailbox; "archive and trash are moves" (35) | Implemented | operations.rs:253-256, 683-717 |
| create/replace/reply/forward drafts, submit_draft, reply_email (36) | Implemented | operations.rs:257-262, 718-742; draft_edit.rs:18-119; mail.rs:189-275; client.rs:468-522 |
| "Replacing a draft yields a new email ID" (36) | Implemented, ifInState-guarded | draft_edit.rs:67-115 |
| upload/download blob, 4 MiB / 8 MiB caps (37) | Implemented | composition.rs:12, ~55-100; mail.rs:22-23, 131-185; operations.rs:85-100 |
| Paging with `--position`/`--limit` (39) | **Partial**: no sort, anchor or calculateTotal | request.rs:256-280; operations.rs:346-383 |
| Read-only by default; `JMAP_ALLOWED_WRITES` list beats `JMAP_ALLOW_WRITES=1` (69, 71) | Implemented for MCP/ACP; **not for the CLI** | config.rs:21-68; README:71 says the CLI uses the operator's token |
| "ACP editor asks for one-time permission for each granted write" (71) | Implemented (but see ME-1) | jmap-acp.rs:156-181 |
| Send outcome-unknown guidance (73) | Implemented as error contexts | client.rs:484-495; mail.rs:240-252 |
| Delete / destroy email | **Not offered** (not claimed). Internal only: draft_edit.rs:94-100, `call_raw` client.rs:227 | — |
| Push / EventSource, Email/queryChanges | Not offered (not claimed) | — |
| `cargo test`/`clippy -D warnings` pass (78-79) | Verified (see §6) | — |

## 3. Findings ranked by severity (7a70c89 unless marked tinyclaw `5911869`)

### High
**HI-1. The CLI bypasses the agent write allowlist and has no confirmation or dry-run.** `bin/jmap.rs:195-197` calls `operations::validate` and then `operations::execute` directly. There is no `AgentPermissions` check, no `--yes`, no TTY prompt and no `--dry-run` (none exists anywhere in the crate). The CLI uses the same env token as MCP/ACP (config.rs:11-19). So any agent with a shell and that env (including a terminal-capable host running `jmap-mcp` read-only) can run `jmap reply-email …`, `submit-draft` or `move-emails`. The README accepts this (README:71). *Inferred impact:* the MCP/ACP allowlist is not a security boundary while the CLI binary and token are reachable from the same agent. *Fix:* apply `AgentPermissions::from_env()` to the CLI when stdin is not a TTY; require `--yes` or an interactive confirm for mutating operations; add `--dry-run` that prints the resolved JMAP request (recipients, mailbox moves) without sending.

**HI-2. MCP write tools have no connector-side human gate, and email content can steer them.** When writes are granted, `jmap-mcp` executes them immediately (jmap-mcp.rs:61-94). Gating relies entirely on the MCP host; the only hint is `readOnlyHint: false` (operations.rs:272). Tool results return raw message text and headers with no untrusted-content envelope (operations.rs:665-670). Injection routes once the matching write is granted:
- `reply_email` sends at once to the original's **Reply-To**, which the sender controls (operations.rs:458-466, 738-742).
- `create_draft`/`forward_draft` + `submit_draft` go to arbitrary recipients (operations.rs:139-157, 170-183). There is **no recipient or domain allowlist** anywhere.
- Draft `attachments` accept any `blob_id` (operations.rs:393-399; composition.rs `draft_create_call`), including the blob of any other message from `get_emails`. That is an exfiltration path for mailbox content. `forward_draft` attaches the complete original as `.eml` (operations.rs:481-501).
- `move_emails` to the Trash mailbox ID is a soft delete (operations.rs:254).

Mitigating factor: the default is reads only, and an explicit list overrides the blanket grant (config.rs:29-67, verified by test config.rs:95-110). *Fix:* add a `JMAP_ALLOWED_RECIPIENTS` (address/domain) check in `Draft::check`/`Reply` and again before submission. Restrict attachments to blobs uploaded in-session or to the forwarded email. Wrap returned bodies in an explicit untrusted envelope. Do not expose `reply_email` over MCP; offer draft + human `submit` only.

### Medium
**ME-1. The ACP approval prompt hides who the mail goes to.** The permission request shows only `raw_input`, the caller's arguments (jmap-acp.rs:144-150, 157-175). For `reply_email`, recipients are resolved later from the original's Reply-To/From (operations.rs:458-466, 631-635). For `submit_draft`, the arguments are just `email_id` and `identity_id` (operations.rs:187-191). A human approves without seeing the recipients, subject or attachments. *Fix:* resolve the envelope (To/Cc/Bcc, subject, attachment names) before `request_permission` and put it in the tool-call content.

**ME-2 (tinyclaw + connector). ifInState conflicts become hard errors and never reach the `StateMismatch` handling.** `apply_guarded_patch` uses `client.call_raw` (tinyclaw email.rs:1701-1709). `call_raw` → `JMAPResponse::result` returns `Err` for any `"error"` method response (haystack request.rs:122-133; the same in 2.0.0, `1ae32d0` request.rs:129). So the method-level `stateMismatch` branch in `guarded_set_outcome` (email.rs:1668-1679) is unreachable through this path. The `notUpdated` stateMismatch branch (email.rs:1681-1694) is not how RFC 8620 reports an `ifInState` failure. *Inferred effect:* fails closed (no write), but quarantine and processed moves error out instead of re-planning. Unit tests that feed `guarded_set_outcome` a value directly would not catch this. *Fix:* expose a raw-response call, or map an `Err` whose type is `stateMismatch` to `GuardedSet::StateMismatch`.

**ME-3. `replace_draft` guards on the whole Email collection state.** See draft_edit.rs:68 and :97. Any change in the account (for example new mail arriving) between the get and the create, or between the create and the destroy, causes `stateMismatch`. The edit then fails, or leaves the replacement plus the original (reported via `cleanup_context`, draft_edit.rs:80-115). *Inferred:* this will be frequent on a busy Fastmail inbox. *Fix:* on stateMismatch, re-read the original, check it is still an unchanged `$draft` in Drafts, and retry with bounded attempts.

**ME-4. No rate-limit or retry handling, and no session refresh.** `send` fails on any non-2xx (client.rs:199-215). There is no 429/503/`Retry-After` handling or backoff anywhere (grep finds none). `sessionState` is parsed (request.rs:65-66) but never compared, and the session is fetched once (client.rs:117-164). In MCP/ACP the client lives in a `OnceCell` for the process lifetime (jmap-mcp.rs:77, jmap-acp.rs:191), so after token rotation or an apiUrl change the process stays broken until restart. Timeouts are present (client.rs:119-121). *Fix:* re-fetch the session when `sessionState` changes or on 401; add bounded backoff for 429/503 on **reads only** (writes are not idempotent).

**ME-5. Pagination and server limits are partial.**
- `Email/query` never sends `sort` (request.rs:256-280, despite the doc comment "optionally … sorted"), `anchor` or `calculateTotal`. Order is server-default; Kaito saw newest-first on Fastmail.
- Position paging shifts when mail arrives mid-scan, and `queryState` is returned but not compared across pages.
- `get_emails` accepts up to 256 IDs (operations.rs:48, 300-304) and sends one `Email/get` (client.rs:296-314) regardless of `maxObjectsInGet`. Only `get_thread` chunks by it (mail.rs:101-109).
- No `maxBodyValueBytes` by default (request.rs:337-348, 399-401), so one call can return up to 256 full bodies to an agent.
- `maxCallsInRequest` is not read, which is harmless today (≤2 calls per request).

*Fix:* send `sort:[{property:"receivedAt",isAscending:false}]`, offer anchor paging and `calculateTotal`, chunk `Email/get`, and set a default `maxBodyValueBytes`.

**ME-6 (tinyclaw). The forwarded-content fence can be spoofed.** `quote_body` skips fencing when the body already contains the marker substring `UNTRUSTED FORWARDED CONTENT` anywhere (email.rs:239-241, 276-288). A third-party message forwarded by Alex that contains a fake `----- END UNTRUSTED FORWARDED CONTENT -----` line, followed by instructions, reaches the agent unfenced. Only trusted (own, Fastmail-authenticated) mail reaches the bus (email_trust.rs:157-193), so this needs Alex to forward the crafted mail. *Fix:* always fence, neutralise marker strings inside content, and use a per-message random boundary.

### Low
- **LO-1** The legacy `JMAPClient::email_changes` stores the new cursor before the caller has processed the page (client.rs:593-600; at-most-once). It also drops `hasMoreChanges` (response.rs:218-236; `EmailChanges` has no field, types.rs:403-430). The ops path `changes_since` is correct (mail.rs:42-70). It uses `response.error()` (any error) and string-matches `cannotCalculateChanges` (client.rs:554-557, 576). Deprecate it, or return `has_more_changes`.
- **LO-2** There is no same-origin pin for apiUrl/upload/download URLs. HTTPS (or loopback) only: client.rs:156, mail.rs:157, composition.rs:79. The custom redirect policy follows to any HTTPS host (client.rs:122-131). *Inferred:* reqwest removes `Authorization` on cross-host redirects, but I did not verify this here. This is acceptable because the session URL is operator-configured.
- **LO-3** The submission capability is not checked before Identity/get or submit (client.rs:80-83, 360-364). A read-only token produces an opaque 403. Kaito saw the same live.
- **LO-4 (tinyclaw)** `EmailConfig.account_id` is never used (email.rs:69-70, 96). The client always uses the session's primary mail account (client.rs:182-185). *Inferred from grep:* this is a misleading config knob.
- **LO-5 (tinyclaw)** The sent ledger is keyed on Message-ID. A message without one always plans `Send` (email.rs:2311-2318), so a crash between submission and the ledger write can double-reply.
- **LO-6 (tinyclaw)** `text_body_of` takes only the first `textBody` part, then falls back to an arbitrary `bodyValues` entry (email.rs:329-342).
- **LO-7** `set_keyword` accepts any IMAP-atom keyword, including `$draft`/`$answered` (operations.rs:333-344).
- **LO-8** The token is a plain `String` (client.rs:100), with no zeroize or secret type. Debug is redacted (see H1).
- **LO-9 (build/supply chain)** `haystack_jmap` and `haystack_core` take `terraphim_types = "1.0.0"` from **crates.io** (haystack_jmap/Cargo.toml:28; resolved 1.22.3), while the workspace pins private 1.23.1 (Cargo.toml:42).
  - The private `terraphim_config 1.20.5`, `terraphim_persistence 1.20.2` and `terraphim_settings 1.20.2` .crate files have the same name and version as crates.io releases but **different checksums**. If the `terraphim` registry config is missing, that is a dependency-confusion trap.
  - The 10 `terraphim-mirror` crates **match crates.io checksums** (I verified all 10).
  - Registry definitions are not in the repo's `.cargo/config.toml`.
- **LO-10** The live-test header says the tests "never destroy mail" (tests/live_fastmail.rs:17-20). But the draft test creates and destroys a draft (:401), and a reply test can send if `FASTMAIL_SEND_TEST_TO` is set (:333). README:82 is accurate. Fix the header.

## 4. Status of earlier findings
| Old finding | Status on 7a70c89 / tinyclaw 5911869 | Evidence |
|---|---|---|
| H1 token in Debug | **Fixed** | manual `Debug` with `finish_non_exhaustive` client.rs:106-110; logs carry method names and call IDs only (client.rs:189-197); session URL no longer logged (client.rs:134). Residual LO-8 |
| H2 apiUrl trusted, no HTTPS | **Mostly fixed** | `validate_endpoint` (config.rs:71-88) on the session URL (client.rs:118), apiUrl (:156), download (mail.rs:157) and upload (composition.rs:79); userinfo rejected; redirect policy client.rs:122-131. Residual LO-2 |
| H3 method errors swallowed | **Fixed** in the connector | request.rs:122-135; `into_result_for` response.rs:395-420; `confirmed_updates`/`confirmed_create` operations.rs:597-622. Residual: consumer side ME-2 |
| H4 unmarked content + spoofable From | **Split** | tinyclaw inbound: **fixed** (Fastmail authserv + `x-me-sender=pass` + envelope and From both own, email_trust.rs:157-193; untrusted mail goes to Quarantine), with residual ME-6. Connector MCP/ACP: **open** (HI-2, ME-1) |
| M1 send stub | **Fixed** | client.rs:444-522, mail.rs:189-275; tinyclaw `send()` email.rs:2244-2248 |
| M2 timeouts/retries/lock | Timeouts **fixed** (client.rs:119-121); tinyclaw no longer holds the lock across I/O (clones the client, email.rs:953-959); 429/503 **open** (ME-4) | |
| M3 session refresh | **Open** (ME-4) | |
| M4 pagination | **Partial** (ME-5); Email/changes paging is good (mail.rs:44-70) | |
| M5 body selection | **Mostly fixed** in tinyclaw (textBody order) | LO-6 |

## 5. Write-path review
| Operation | Guards | Concurrency / idempotency |
|---|---|---|
| upload_blob | allowlist; 4 MiB cap and server `maxSizeUpload`; receipt checked (account, size) | not idempotent (harmless) |
| set_keyword | allowlist; ID and keyword validation; every ID must be confirmed (operations.rs:597-611) | no ifInState (fine for keywords) |
| move_emails | allowlist; source ≠ destination; one add/remove patch keeps other memberships (client.rs:416-434) | no ifInState; a move to Trash is the effective delete |
| create_mailbox / rename_mailbox | allowlist; confirmed create/update | — |
| create_draft / create_reply_draft / forward_draft | allowlist; address and subject validation; only into Drafts with `$draft` | a retry creates a duplicate draft |
| replace_draft | must be `$draft` in Drafts; create then destroy, both with ifInState (draft_edit.rs:43-115) | safe ordering, but brittle (ME-3) |
| submit_draft | draft must be `$draft` in Drafts (mail.rs:209-213); preflight looks up an existing submission for the email, and `ifInState` on the EmailSubmission state stops double sends (mail.rs:214-245); `onSuccessUpdateEmail` files to Sent (mail.rs:256-275); filing failure reports the receipt (mail.rs:281-304) | **good** |
| reply_email | allowlist only; sends immediately to Reply-To/From | not idempotent (README:73); original marked `$seen $answered` only after acceptance (client.rs:501-520) |
| delete/destroy | no public operation | — |

- **Dry-run:** none on any surface.
- **Human confirmation:** ACP only (jmap-acp.rs:156-181). MCP has none beyond the host. The CLI has none (HI-1).
- **Can a read path write?** Connector operations: no. The read arms (operations.rs:655-682) only call get/query/changes/download, and the `email_changes` op is stateless. Library: the legacy `email_changes` writes only the local cursor file (LO-1). tinyclaw: yes, by design. The poll moves untrusted mail to Quarantine (ifInState-guarded, email.rs:1895-1940), and after a reply it marks the original `$seen` and moves it to Processed.
- **Prompt injection:** see HI-2, ME-1 and ME-6.
  - ACP itself is deterministic: no model, and only explicit text or slash commands invoke operations (jmap-acp.rs:284-297). So injection matters only when the ACP client is itself an LLM.
  - In tinyclaw, agent-initiated outbound goes only to `reply_to` of an inbound record (email.rs:2343-2347) or to robot-inbox recipients from config or the trusted sender (main.rs:1790-1797, gitea/poll.rs:55-70, 169-172). *Inferred:* the agent cannot pick arbitrary recipients there.

## 6. Tests and clippy (7a70c89)
- Build setup was reviewer-local and did not touch the repo or Kaito's files:
  - I extracted `terraphim-crates.tgz` into `/workspace/jmap-review-spaceterraphim/vendor-{terraphim,mirror}` as cargo `directory` sources.
  - `/workspace/jmap-review-spaceterraphim/.cargo/config.toml` (parent-directory config) defines the registries `terraphim` and `terraphim-mirror` and replaces both with the local sources.
  - Toolchain: Rust **1.99.0** (rust-toolchain.toml), installed with rustup. Target dir: `/tmp/jmap-7a70-target`.
- `cargo test -p haystack_jmap --all-features --no-fail-fast`: **97 passed, 0 failed, 11 ignored**. The first run fetched public crates from crates.io; the re-run with `--offline` also gave 97/0/11. Logs: `test-7a70c89.log`, `test-7a70c89-offline.log`.
- `cargo clippy -p haystack_jmap --all-features --all-targets -- -D warnings`: **clean** (exit 0). Log: `clippy-7a70c89.log`.
- **Skipped (live/token):** all 11 in tests/live_fastmail.rs (`#[ignore]`): session_exposes_mail_and_submission, mailbox_get_resolves_the_inbox_role, query_inbox_and_get_emails, changes_cursor_round_trip, email_set_keyword_round_trip *(writes)*, mailbox_lookup_reports_available_names, identity_get_returns_a_sending_address, reply_headers_are_built_from_a_real_message *(can send)*, email_set_flag_round_trip *(writes)*, email_set_create_draft_is_accepted_and_cleaned_up *(writes)*, changed_emails_in_mailbox_drops_mail_outside_the_mailbox.
- **tinyclaw: not built.** It needs private crates that are not in the tgz: haystack_jmap 2.0.0, terraphim_mcp_search, terraphim_rlm, terraphim_spawner 1.22.x, terraphim_engine_events, terraphim_orchestrator and others (Cargo.toml:115-180). The tinyclaw review is by code reading only.
- Test gaps: no test for the CLI permission bypass, 429/503, session refresh, an apiUrl on another origin, ACP prompt content for derived recipients, the tinyclaw stateMismatch path through `call_raw`, or fence spoofing.

## 7. Live checks
I made none. There is no Fastmail token in my environment, and I did not source one. Kaito's REPORT.md (read after forming this view) records live read checks with a **read-only** token (`isReadOnly: true`, no submission capability). Its live results agree with H1/H3 fixed, H2 mostly fixed, LO-3 and the missing `calculateTotal`.

## 8. Not verified
- Any write or send behaviour against a real server.
- tinyclaw compiled against 2.1.0. It still pins 2.0.0, and 2.1.0 is unpublished.
- reqwest's header stripping on cross-host redirects (LO-2).
- The frequency of ME-3 on Fastmail.
