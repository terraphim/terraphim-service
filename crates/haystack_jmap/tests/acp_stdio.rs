//! Exercise the public ACP process exactly as an editor would.
#![cfg(feature = "acp")]

use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

mod common;

use common::{FIXTURE_DRAFT, IDENTITY, IDENTITY_EMAIL, INBOX, TOKEN, Twin, plain_email};

struct Editor {
    _agent: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Editor {
    fn start(writable: bool, endpoint: Option<&str>) -> Self {
        Self::with_grants(writable, None, endpoint)
    }

    fn with_grants(writable: bool, grants: Option<&str>, endpoint: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jmap-acp"));
        command
            .env_remove("JMAP_ALLOWED_WRITES")
            .env_remove("FASTMAIL_API_TOKEN")
            .env_remove("JMAP_ACCESS_TOKEN")
            .env("JMAP_ALLOW_WRITES", if writable { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if let Some(grants) = grants {
            command.env("JMAP_ALLOWED_WRITES", grants);
        }
        if let Some(endpoint) = endpoint {
            command
                .env("JMAP_ACCESS_TOKEN", TOKEN)
                .env("JMAP_SESSION_URL", endpoint);
        }
        let mut agent = command.spawn().unwrap();
        Self {
            input: agent.stdin.take().unwrap(),
            output: BufReader::new(agent.stdout.take().unwrap()).lines(),
            _agent: agent,
        }
    }

    async fn send(&mut self, mut frame: Value) {
        frame["jsonrpc"] = json!("2.0");
        self.input
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        self.input.flush().await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let line = timeout(Duration::from_secs(5), self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("agent closed stdout");
        serde_json::from_str(&line).unwrap()
    }

    async fn session(&mut self) -> (Value, Value) {
        self.send(json!({"id":1, "method":"initialize", "params":{"protocolVersion":2, "clientCapabilities":{}}})).await;
        assert_eq!(self.next().await["result"]["protocolVersion"], 1);
        self.new_session(2).await
    }

    /// Opens another session; returns its id and its advertised commands.
    async fn new_session(&mut self, id: u32) -> (Value, Value) {
        self.send(json!({"method":"session/new","id":id,"params":{"cwd":"/tmp","mcpServers":[]}}))
            .await;
        let mut frames = [self.next().await, self.next().await];
        frames.sort_by_key(|frame| frame["result"].is_null());
        let session = frames[0]["result"]["sessionId"].clone();
        assert!(session.is_string());
        assert_eq!(frames[1]["params"]["sessionId"], session);
        (
            session,
            frames[1]["params"]["update"]["availableCommands"].clone(),
        )
    }

    async fn prompt(&mut self, id: u32, session: &Value, text: &str) {
        self.send(json!({"method":"session/prompt","id":id,"params":{"sessionId":session,"prompt":[{"type":"text","text":text}]}})).await;
    }
}

#[tokio::test]
async fn help_and_unknown_session_work_without_mail_credentials() {
    let mut editor = Editor::start(false, None);
    let (session, commands) = editor.session().await;
    let names: Vec<_> = commands
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"help"));
    assert!(names.contains(&"list_mailboxes"));
    assert!(!names.contains(&"reply_email"));
    editor.prompt(3, &session, "/help").await;
    let help = editor.next().await;
    assert_eq!(
        help["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert!(
        help["params"]["update"]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("/help")
    );
    assert_eq!(editor.next().await["result"]["stopReason"], "end_turn");
    editor.prompt(4, &json!("unknown-session"), "/help").await;
    assert!(editor.next().await["error"]["code"].is_number());
}

#[tokio::test]
async fn cancellation_while_awaiting_permission_leaves_session_reusable() {
    let mut editor = Editor::start(true, None);
    let (session, _) = editor.session().await;
    editor
        .prompt(3, &session, r#"/create_mailbox {"name":"Project"}"#)
        .await;
    assert_eq!(
        editor.next().await["params"]["update"]["sessionUpdate"],
        "tool_call"
    );
    let permission = editor.next().await;
    assert_eq!(permission["method"], "session/request_permission");
    assert_eq!(
        permission["params"]["toolCall"]["rawInput"]["name"],
        "Project"
    );
    editor.prompt(4, &session, "/help").await;
    assert!(editor.next().await["error"]["code"].is_number());
    editor
        .send(json!({"method":"session/cancel","params":{"sessionId":session}}))
        .await;
    editor
        .send(json!({"id":permission["id"],"result":{"outcome":{"outcome":"cancelled"}}}))
        .await;
    assert_eq!(editor.next().await["params"]["update"]["status"], "failed");
    assert_eq!(
        editor.next().await["params"]["update"]["content"]["text"],
        "Turn cancelled."
    );
    assert_eq!(editor.next().await["result"]["stopReason"], "cancelled");
    editor.prompt(5, &session, "/help list_mailboxes").await;
    assert!(
        editor.next().await["params"]["update"]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("/list_mailboxes")
    );
    assert_eq!(editor.next().await["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_declined_write_never_connects_and_approved_write_is_executed_once() {
    let twin = Twin::start();
    let mut editor = Editor::start(true, Some(&twin.session_url()));
    let (session, _) = editor.session().await;
    for (id, choice) in [(3, "deny"), (4, "allow")] {
        editor
            .prompt(id, &session, r#"/create_mailbox {"name":"Project"}"#)
            .await;
        let tool = editor.next().await;
        let permission = editor.next().await;
        let shown = permission["params"]["toolCall"]["content"].to_string();
        assert!(shown.contains("Resolved before approval"), "{shown}");
        assert!(shown.contains("Project"), "{shown}");
        assert_eq!(
            tool["params"]["update"]["toolCallId"],
            permission["params"]["toolCall"]["toolCallId"]
        );
        editor.send(json!({"id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":choice}}})).await;
        if choice == "deny" {
            assert_eq!(editor.next().await["params"]["update"]["status"], "failed");
            assert!(
                editor.next().await["params"]["update"]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("declined")
            );
            assert!(twin.seen().is_empty(), "{:?}", twin.seen());
        } else {
            assert_eq!(
                editor.next().await["params"]["update"]["status"],
                "in_progress"
            );
            assert_eq!(
                editor.next().await["params"]["update"]["status"],
                "completed"
            );
            let text = editor.next().await["params"]["update"]["content"]["text"].clone();
            let mailboxes = twin.state().await["mailboxes"].clone();
            let project = mailboxes
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["name"] == "Project")
                .unwrap_or_else(|| panic!("no Project mailbox: {mailboxes}"));
            let id = project["id"].as_str().unwrap();
            assert!(text.as_str().unwrap().contains(id), "{text}");
        }
        assert_eq!(editor.next().await["result"]["stopReason"], "end_turn");
    }
    assert_eq!(twin.calls_to("Mailbox/set"), 1, "executed once");
    assert_eq!(twin.session_fetches(), 1);
}

#[tokio::test]
async fn scoped_triage_agent_searches_text_and_cannot_invoke_ungranted_write() {
    let twin = Twin::start();
    let email_id = twin
        .create_email(plain_email(INBOX, "failed CI", "2026-11-01T00:00:00Z"))
        .await;
    let mut editor = Editor::with_grants(true, Some("set_keyword"), Some(&twin.session_url()));
    let (session, commands) = editor.session().await;
    let names: Vec<_> = commands
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"set_keyword"));
    assert!(!names.contains(&"create_mailbox"));
    editor
        .prompt(3, &session, r#"/create_mailbox {"name":"test"}"#)
        .await;
    assert!(editor.next().await["error"]["code"].is_number());
    assert!(twin.seen().is_empty(), "{:?}", twin.seen());
    editor.prompt(4, &session, "failed CI").await;
    assert_eq!(
        editor.next().await["params"]["update"]["title"],
        "JMAP search_emails"
    );
    assert_eq!(
        editor.next().await["params"]["update"]["status"],
        "in_progress"
    );
    assert_eq!(
        editor.next().await["params"]["update"]["status"],
        "completed"
    );
    assert!(
        editor.next().await["params"]["update"]["content"]["text"]
            .as_str()
            .unwrap()
            .contains(&email_id)
    );
    assert_eq!(editor.next().await["result"]["stopReason"], "end_turn");
    assert_eq!(twin.calls_to("Email/query"), 1);
}

fn command_names(commands: &Value) -> Vec<String> {
    commands
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_account_without_submission_hides_and_refuses_identity_and_send_commands() {
    let twin = Twin::start();
    twin.without_submission().await;
    let grants = "create_draft,submit_draft,reply_email";
    let mut editor = Editor::with_grants(true, Some(grants), Some(&twin.session_url()));
    let (session, _) = editor.session().await;

    // The account is connected lazily; the first send connects and is
    // refused before any approval is requested.
    let submit = json!({"email_id": FIXTURE_DRAFT, "identity_id": IDENTITY});
    editor
        .prompt(3, &session, &format!("/submit_draft {submit}"))
        .await;
    let refused = editor.next().await;
    assert!(
        refused["error"]["data"]
            .as_str()
            .is_some_and(|data| data.contains("submission scope")),
        "{refused}"
    );

    // Once connected, the advertised commands omit what the account cannot serve.
    let (session, commands) = editor.new_session(4).await;
    let names = command_names(&commands);
    assert!(names.contains(&"create_draft".to_owned()), "{names:?}");
    for hidden in ["list_identities", "submit_draft", "reply_email"] {
        assert!(!names.contains(&hidden.to_owned()), "{hidden} listed");
    }

    let reply = json!({"email_id": FIXTURE_DRAFT, "from": IDENTITY_EMAIL, "body": "ok"});
    for (id, prompt) in [
        (5, "/list_identities {}".to_owned()),
        (6, format!("/reply_email {reply}")),
        (7, format!("/submit_draft {submit}")),
    ] {
        editor.prompt(id, &session, &prompt).await;
        let refused = editor.next().await;
        assert_eq!(refused["id"], id, "{refused}");
        assert!(
            refused["error"]["data"]
                .as_str()
                .is_some_and(|data| data.contains("submission scope")),
            "{prompt}: {refused}"
        );
    }
    let seen = twin.seen();
    assert_eq!(twin.session_fetches(), 1, "{seen:?}");
    assert_eq!(seen.len(), 1, "no JMAP request is sent: {seen:?}");
}
