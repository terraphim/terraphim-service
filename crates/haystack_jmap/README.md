# Terraphim JMAP mail connector

Use one Fastmail or JMAP mail account from a shell, an MCP tool host, or an Agent Client Protocol editor. The Rust library continues to implement Terraphim's `HaystackProvider`. The CLI and both stdio processes call the same typed operations and return JMAP IDs that can be used across interfaces.

## Install and connect

From the terraphim-service checkout, with its Rust toolchain and registry configured:

```sh
cargo install --path crates/haystack_jmap --features mcp,acp --bins
```

Provide `JMAP_ACCESS_TOKEN` or `FASTMAIL_API_TOKEN` through the launching process's environment. `JMAP_SESSION_URL` defaults to `https://api.fastmail.com/jmap/session`. For another service use its session discovery URL. Use a token with mail read access for triage and the provider's send capability for submission. Credentials stay in the connector process. Command discovery works before an account is connected.

| Interface | Entry point | What to expect |
|---|---|---|
| CLI | `jmap --help` | Kebab-case subcommands, named flags, JSON results and nonzero exit on failure. The original `jmap_search QUERY --output-format markdown` remains available. |
| MCP | Launch `jmap-mcp` over stdio | Discover the permitted snake_case tools with `tools/list`, then invoke them with `tools/call`. The binary negotiates the MCP revision with the client. |
| ACP | Register `jmap-acp` as a local ACP command in T3 Code or an Agent Client Protocol editor | Start a session. Plain text searches mail. Use `/help`, `/help get_thread` or a slash command such as `/get_thread {"thread_id":"…"}`. The editor receives tool activity and results in the conversation. Sessions last for the process lifetime. Configure an empty list of additional MCP servers for this mail provider. |

For an MCP host that accepts the common server configuration format, launch it with:

```json
{"mcpServers":{"terraphim-mail":{"command":"jmap-mcp","args":[]}}}
```

Ensure the host can find the installed binary and receives its environment from your credential manager. For GUI hosts, an absolute executable path also works.

## Mail workflows

| Goal | Operations |
|---|---|
| Find a conversation | `list_mailboxes`, `search_emails`, `get_emails`, `get_thread` |
| Consume incoming changes | `email_changes` |
| Organise a mailbox | `set_keyword`, `move_emails`, `create_mailbox`, `rename_mailbox`. Archive and trash are moves to the corresponding mailbox role. |
| Prepare and send | `list_identities`, `create_draft`, `replace_draft`, `create_reply_draft`, `forward_draft`, `submit_draft`, `reply_email`. Reply and forward drafts can be reviewed before sending. Replacing a draft yields a new email ID because JMAP message content is immutable. Include the Cc, Bcc and attachments you want to keep. Submission sends it. A threaded reply selects Reply-To or From and sends immediately. |
| Attach or retrieve a file | `upload_blob`, `download_blob`. Reuse a blob ID in the attachments array of a draft. In-memory limits are 4 MiB per upload and 8 MiB per download, subject to lower provider limits. |

Search returns IDs and query state. Read the selected messages or an entire thread to obtain text, headers and attachment metadata. Page search with `--position` and `--limit`. The `total` is null unless you pass `--calculate-total true` (`calculate_total` in MCP and ACP), which asks the server to count every match and can be slower on a large mailbox. Reads request at most the server's `maxObjectsInGet` messages per `Email/get` and cap each body value at 256 KiB; the server marks a longer body `isTruncated`. The following reads operate on the configured account:

```sh
jmap list-mailboxes
jmap search-emails --from "$CI_SENDER" --subject "failed" --unread true --limit 10
jmap get-emails --ids "$EMAIL_ID"
jmap get-thread --thread-id "$THREAD_ID"
jmap download-blob --blob-id "$BLOB_ID" --raw > attachment.pdf
```

A user or workflow granted these writes (for example `JMAP_ALLOWED_WRITES=upload_blob,create_draft,submit_draft`) may upload a local file, create a draft with the returned blob ID, review the draft and submit it separately. Add `--dry-run` to any of them to see the resolved request first:

```sh
jmap upload-blob --content-type application/pdf --file report.pdf
jmap create-draft --from "$SENDER" --to "$RECIPIENT" --subject "$SUBJECT" \
  --attachments "$ATTACHMENT_JSON" --body - < cover-note.txt
jmap submit-draft --email-id "$DRAFT_ID" --identity-id "$IDENTITY_ID"
```

Set `ATTACHMENT_JSON` to a JSON object with `blob_id`, `name` and `content_type`. Every CLI operation also accepts `--args-json -` for a complete argument object on stdin.

### Feed the Terraphim Inbox

1. Call `jmap email-changes` to obtain the current **Email collection** state for this account. This starts a subscription from now. To include existing mail, capture the state first, then page a mailbox-scoped search over the required history.
2. Call `jmap email-changes --since-state "$STATE" --limit 100`. Each page identifies created, updated and destroyed emails. Changes are account-wide. Use `get_emails` for current evidence and mailbox membership. A read flag change and an arrival can refer to the same message.
3. Store each page durably before acknowledging its `newState`. In the Inbox, deduplicate by connector account and source email ID, retain tombstones, and keep the thread ID for correlation. Continue immediately while `hasMoreChanges` is true. On a crash, replay the last unacknowledged page.
4. If the server returns `cannotCalculateChanges`, capture a fresh baseline, reconcile the authorised mailbox and time window, then replay from that baseline. A query state or session state cannot substitute for an Email collection state.

### Delegate to a workflow

Agent processes expose read operations by default. For a triage agent that may label or file messages, launch its process with `JMAP_ALLOWED_WRITES=set_keyword,move_emails`. To prepare drafts for human review, grant the corresponding operations such as `create_reply_draft` and `replace_draft`. Uploading a file also requires `upload_blob`. Granting `submit_draft` or `reply_email` permits external delivery. Start a separate connector process for each account or distinct workflow authority. The launching application can derive this list from a versioned Acora flow.

The token's own scope also applies. When the session marks the mail account read-only, every write fails before a request is sent, with an error naming the read-only token. Sending uses the session's `primaryAccounts` submission account, else the mail account, and only when that account lists `urn:ietf:params:jmap:submission` in its `accountCapabilities`; the server-wide `capabilities` say what the server implements, not what the token may do. Without such an account, `list_identities`, `submit_draft` and `reply_email` fail with an error naming the missing submission scope. When that submission account is a different account that the session marks read-only, `submit_draft` and `reply_email` fail before any request with an error naming the read-only submission account; `list_identities` stays available. Once connected, `jmap-mcp` omits these tools from `tools/list`. `jmap-acp` connects on the first operation, so that a declined write never reaches the account; after that, new sessions, `/help` and dispatch omit them too.

Message bodies, headers and attachment data returned to an agent host by `get_emails`, `get_thread` and `download_blob` are labelled as untrusted. MCP structured results put them under `result` beside an `untrustedContent` notice. Text results, including ACP messages, wrap them in `<untrusted-email-content source="jmap:…">…</untrusted-email-content>` after the same notice, and escape `</` inside the JSON so a message cannot close the marker. The CLI prints plain JSON.

Every write result names what it did. Draft, reply, forward and submission results carry an `envelope` with the sender, recipients, subject and attachments in plain fields. A reply's envelope also reports whether its recipients came from Reply-To, which the original sender controls, and whether Reply-To differs from From. The ACP approval request shows the same envelope before you allow the write; for a reply or submission the connector reads the stored message first so that the recipients are known.

An explicit allowlist takes precedence over `JMAP_ALLOW_WRITES=1`, which grants every published write to an agent. The ACP editor asks for one-time permission for each granted write. The CLI honours the same allowlist, so writes are off by default there too: grant them with `JMAP_ALLOWED_WRITES` or `JMAP_ALLOW_WRITES=1`. Every write subcommand accepts `--dry-run`, which prints the resolved envelope without performing the write. Both layers remain subject to the provider's account permissions.

If a send request loses its response or reports that submission succeeded but filing failed, inspect Sent and the submission receipt before retrying. A second explicit reply can create a second email.

## Verify

```sh
cargo test -p haystack_jmap --all-features
cargo clippy -p haystack_jmap --all-features --all-targets -- -D warnings
```

With both protocol features enabled, the suite drives the binaries over stdio and the JMAP client against a local HTTP server. Live Fastmail tests are opt-in. Some of those tests change mailbox state or send a reply; select a specific read-only test for production-account checks.
