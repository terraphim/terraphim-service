//! Deterministic mail agent for Agent Client Protocol v1 editors.
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use agent_client_protocol::{self as acp, Client as _};
use haystack_jmap::{AgentPermissions, JMAPClient, Session, connect_from_env, operations};
use serde_json::{Value, json};
use tokio::sync::{OnceCell as AsyncOnceCell, watch};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};
use uuid::Uuid;

struct MailAgent {
    connection: Rc<OnceCell<acp::AgentSideConnection>>,
    mail: AsyncOnceCell<JMAPClient>,
    initialized: Cell<bool>,
    sessions: RefCell<HashMap<acp::SessionId, Option<watch::Sender<bool>>>>,
    permissions: AgentPermissions,
}

/// Tools granted to this agent and, once connected, servable by the account.
fn visible_tools<'a>(
    permissions: &'a AgentPermissions,
    session: Option<&'a Session>,
) -> impl Iterator<Item = Value> + 'a {
    operations::catalogue().into_iter().filter(move |t| {
        t["name"].as_str().is_some_and(|name| {
            permissions.allows(name)
                && session.is_none_or(|s| operations::check_available(s, name).is_ok())
        })
    })
}

fn commands(
    permissions: &AgentPermissions,
    session: Option<&Session>,
) -> Vec<acp::AvailableCommand> {
    let mut commands = vec![acp::AvailableCommand::new(
        "help",
        "List mail commands or inspect an operation's JSON arguments",
    )];
    for tool in visible_tools(permissions, session) {
        let Some(name) = tool["name"].as_str() else {
            continue;
        };
        let description = tool["description"].as_str().unwrap_or(name);
        let mut cmd = acp::AvailableCommand::new(name, description);
        if tool["inputSchema"]["properties"]
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            cmd = cmd.input(acp::AvailableCommandInput::Unstructured(
                acp::UnstructuredCommandInput::new(format!("JSON object (see /help {name})")),
            ));
        }
        commands.push(cmd);
    }
    commands
}

fn help(permissions: &AgentPermissions, session: Option<&Session>, name: &str) -> String {
    if !name.is_empty() {
        return match visible_tools(permissions, session).find(|t| t["name"] == name) {
            Some(t) => format!(
                "/{} {}\n{}",
                name,
                t["description"].as_str().unwrap_or(""),
                t["inputSchema"]
            ),
            None => format!("Unknown or unavailable operation: {name}"),
        };
    }
    let list = commands(permissions, session)
        .into_iter()
        .map(|c| format!("/{} — {}", c.name, c.description))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Enter text to search your mail, or use /help <command> for operation arguments.\n{list}"
    )
}

impl MailAgent {
    /// The connected account's session, if a connection has been made.
    fn session(&self) -> Option<&Session> {
        self.mail.get().map(JMAPClient::session)
    }

    fn connection(&self) -> &acp::AgentSideConnection {
        self.connection
            .get()
            .expect("connection installed before serving")
    }

    async fn update(
        &self,
        session: &acp::SessionId,
        update: acp::SessionUpdate,
    ) -> acp::Result<()> {
        self.connection()
            .session_notification(acp::SessionNotification::new(session.clone(), update))
            .await
    }

    async fn message(&self, session: &acp::SessionId, message: String) -> acp::Result<()> {
        self.update(
            session,
            acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(message.into())),
        )
        .await
    }

    async fn run(
        &self,
        session: &acp::SessionId,
        text: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> acp::Result<acp::StopReason> {
        let text = text.trim();
        let (name, arguments) = if let Some(command) = text.strip_prefix('/') {
            let (name, input) = command
                .split_once(char::is_whitespace)
                .unwrap_or((command, ""));
            let input = input.trim();
            if name == "help" {
                self.message(session, help(&self.permissions, self.session(), input))
                    .await?;
                return Ok(acp::StopReason::EndTurn);
            }
            let arguments = if input.is_empty() {
                json!({})
            } else {
                serde_json::from_str(input).map_err(|_| {
                    acp::Error::invalid_params()
                        .data("Expected a JSON object after the slash command")
                })?
            };
            (name, arguments)
        } else if text.is_empty() {
            self.message(session, help(&self.permissions, self.session(), ""))
                .await?;
            return Ok(acp::StopReason::EndTurn);
        } else {
            ("search_emails", json!({ "query": text }))
        };
        let write = operations::is_mutating(name)
            .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?;
        if !self.permissions.allows(name) {
            return Err(
                acp::Error::invalid_request().data("This operation is disabled for this agent")
            );
        }
        operations::validate(name, &arguments)
            .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?;
        // A reply or submission takes its recipients from a stored message, so
        // the account is read before approval to show who the mail will reach.
        // Other writes are resolved from their arguments without connecting.
        let envelope = if write {
            let client = if operations::preview_needs_account(name) {
                Some(
                    self.mail
                        .get_or_try_init(connect_from_env)
                        .await
                        .map_err(|e| acp::Error::internal_error().data(e.to_string()))?,
                )
            } else {
                self.mail.get()
            };
            if let Some(client) = client {
                // Refuse before asking the user to approve a write the token cannot make.
                operations::check_available(client.session(), name)
                    .map_err(|e| acp::Error::invalid_request().data(e.to_string()))?;
            }
            let preview = operations::preview(client, name, arguments.clone())
                .await
                .map_err(|e| acp::Error::internal_error().data(e.to_string()))?;
            Some(preview["envelope"].clone())
        } else {
            if let Some(account) = self.session() {
                operations::check_available(account, name)
                    .map_err(|e| acp::Error::invalid_request().data(e.to_string()))?;
            }
            None
        };

        let mut call = acp::ToolCall::new(Uuid::new_v4().to_string(), format!("JMAP {name}"))
            .kind(if write {
                acp::ToolKind::Edit
            } else {
                acp::ToolKind::Read
            })
            .raw_input(arguments.clone());
        if let Some(envelope) = envelope {
            let summary = format!(
                "Resolved before approval (recipients, subject and attachments):\n{}",
                serde_json::to_string_pretty(&envelope)?
            );
            call = call.content(vec![summary.into()]);
        }
        self.update(session, acp::SessionUpdate::ToolCall(call.clone()))
            .await?;

        let write_started = Cell::new(false);
        let perform = async {
            if write {
                let permission = self
                    .connection()
                    .request_permission(acp::RequestPermissionRequest::new(
                        session.clone(),
                        call.clone().into(),
                        vec![
                            acp::PermissionOption::new(
                                "deny",
                                "Decline",
                                acp::PermissionOptionKind::RejectOnce,
                            ),
                            acp::PermissionOption::new(
                                "allow",
                                "Allow once",
                                acp::PermissionOptionKind::AllowOnce,
                            ),
                        ],
                    ))
                    .await?;
                match permission.outcome {
                    acp::RequestPermissionOutcome::Selected(choice)
                        if choice.option_id.0.as_ref() == "allow" => {}
                    acp::RequestPermissionOutcome::Cancelled => return Ok(None),
                    _ => anyhow::bail!("Mail operation declined"),
                }
            }
            self.update(
                session,
                acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    call.tool_call_id.clone(),
                    acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::InProgress),
                )),
            )
            .await?;
            let client = self.mail.get_or_try_init(connect_from_env).await?;
            write_started.set(write);
            operations::execute(client, name, arguments).await.map(Some)
        };
        let result = tokio::select! {
            biased;
            _ = cancel.changed() => Ok(None),
            result = perform => result,
        };
        let (status, reason, message) = match result {
            Ok(Some(result)) => (
                acp::ToolCallStatus::Completed,
                acp::StopReason::EndTurn,
                if operations::returns_untrusted_content(name) {
                    // Mail bodies and headers reach the editor labelled as untrusted data.
                    operations::untrusted_text(name, &result)
                        .map_err(|e| acp::Error::internal_error().data(e.to_string()))?
                } else {
                    serde_json::to_string_pretty(&result)?
                },
            ),
            Ok(None) => (
                acp::ToolCallStatus::Failed,
                acp::StopReason::Cancelled,
                if write_started.get() {
                    "Turn cancelled during a write. Check mailbox state before repeating it.".into()
                } else {
                    "Turn cancelled.".into()
                },
            ),
            Err(e) => (
                acp::ToolCallStatus::Failed,
                acp::StopReason::EndTurn,
                e.to_string(),
            ),
        };
        self.update(
            session,
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                call.tool_call_id,
                acp::ToolCallUpdateFields::new().status(status),
            )),
        )
        .await?;
        self.message(session, message).await?;
        Ok(reason)
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for MailAgent {
    async fn initialize(&self, _: acp::InitializeRequest) -> acp::Result<acp::InitializeResponse> {
        self.initialized.set(true);
        Ok(
            acp::InitializeResponse::new(acp::ProtocolVersion::V1).agent_info(
                acp::Implementation::new("jmap-acp", env!("CARGO_PKG_VERSION"))
                    .title("Terraphim Mail"),
            ),
        )
    }

    async fn authenticate(
        &self,
        _: acp::AuthenticateRequest,
    ) -> acp::Result<acp::AuthenticateResponse> {
        Err(acp::Error::method_not_found())
    }

    async fn new_session(
        &self,
        args: acp::NewSessionRequest,
    ) -> acp::Result<acp::NewSessionResponse> {
        if !self.initialized.get() {
            return Err(acp::Error::invalid_request().data("Initialize the agent first"));
        }
        if !args.mcp_servers.is_empty() {
            return Err(acp::Error::invalid_params()
                .data("This mail provider accepts sessions with mcpServers: []"));
        }
        if !args.cwd.is_absolute() {
            return Err(acp::Error::invalid_params().data("cwd must be absolute"));
        }
        // The account is connected lazily so that a declined write never
        // reaches it. Once connected, the advertised commands, /help and
        // dispatch omit what the account cannot serve.
        let session = acp::SessionId::new(Uuid::new_v4().to_string());
        self.sessions.borrow_mut().insert(session.clone(), None);
        let connection = self.connection.clone();
        let notification = acp::SessionNotification::new(
            session.clone(),
            acp::SessionUpdate::AvailableCommandsUpdate(acp::AvailableCommandsUpdate::new(
                commands(&self.permissions, self.session()),
            )),
        );
        tokio::task::spawn_local(async move {
            if let Some(c) = connection.get() {
                let _ = c.session_notification(notification).await;
            }
        });
        Ok(acp::NewSessionResponse::new(session))
    }

    async fn prompt(&self, args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        let mut text = Vec::new();
        for block in args.prompt {
            match block {
                acp::ContentBlock::Text(t) => text.push(t.text),
                // Resource links are context; only explicit text invokes a mail operation.
                acp::ContentBlock::ResourceLink(_) => (),
                _ => {
                    return Err(
                        acp::Error::invalid_params().data("This mail agent accepts text commands")
                    );
                }
            }
        }
        let (sender, cancel) = watch::channel(false);
        {
            let mut sessions = self.sessions.borrow_mut();
            let slot = sessions
                .get_mut(&args.session_id)
                .ok_or_else(|| acp::Error::resource_not_found(Some(args.session_id.to_string())))?;
            if slot.is_some() {
                return Err(
                    acp::Error::invalid_request().data("A turn is already running in this session")
                );
            }
            *slot = Some(sender);
        }
        let result = self.run(&args.session_id, &text.join("\n"), cancel).await;
        self.sessions.borrow_mut().insert(args.session_id, None);
        result.map(acp::PromptResponse::new)
    }

    async fn cancel(&self, args: acp::CancelNotification) -> acp::Result<()> {
        if let Some(Some(sender)) = self.sessions.borrow().get(&args.session_id) {
            sender.send_replace(true);
        }
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> acp::Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tokio::task::LocalSet::new()
        .run_until(async {
            let connection = Rc::new(OnceCell::new());
            let agent = MailAgent {
                connection: connection.clone(),
                initialized: Cell::new(false),
                sessions: RefCell::default(),
                permissions: AgentPermissions::from_env()
                    .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?,
                mail: AsyncOnceCell::new(),
            };
            let (peer, io) = acp::AgentSideConnection::new(
                agent,
                tokio::io::stdout().compat_write(),
                tokio::io::stdin().compat(),
                |future| {
                    tokio::task::spawn_local(future);
                },
            );
            connection.set(peer).expect("new connection");
            io.await
        })
        .await
}
