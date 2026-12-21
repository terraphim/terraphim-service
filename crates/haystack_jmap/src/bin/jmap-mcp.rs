//! A local MCP stdio server for the connector's shared mail operations.
use haystack_jmap::{AgentPermissions, JMAPClient, connect_from_env, operations};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        Tool,
    },
    service::RequestContext,
    transport::stdio,
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

struct MailServer {
    client: OnceCell<JMAPClient>,
    tools: Vec<Tool>,
}

impl MailServer {
    fn new(permissions: AgentPermissions) -> anyhow::Result<Self> {
        let mut tools = Vec::new();
        for entry in operations::catalogue() {
            let tool: Tool = serde_json::from_value(entry)?;
            if permissions.allows(&tool.name) {
                tools.push(tool);
            }
        }
        Ok(Self {
            client: OnceCell::new(),
            tools,
        })
    }
}

impl ServerHandler for MailServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_server_info(Implementation::new(
                "terraphim-jmap",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if request.and_then(|page| page.cursor).is_some() {
            return Err(ErrorData::invalid_params("Unknown tools/list cursor", None));
        }
        // Discovery works without credentials. Once an account is connected,
        // hide tools it cannot serve: writes on a read-only account and
        // identity or send tools without submission scope.
        let tools = match self.client.get_or_try_init(connect_from_env).await {
            Ok(client) => self
                .tools
                .iter()
                .filter(|tool| operations::check_available(client.session(), &tool.name).is_ok())
                .cloned()
                .collect(),
            Err(_) => self.tools.clone(),
        };
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Use the same launch-scoped allowlist for discovery and dispatch.
        if !self.tools.iter().any(|tool| tool.name == request.name) {
            return Err(ErrorData::invalid_params(
                "Tool unavailable in this server",
                None,
            ));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        operations::validate(&request.name, &args)
            .map_err(|error| ErrorData::invalid_params(format!("{error:#}"), None))?;
        let result = async {
            let client = self.client.get_or_try_init(connect_from_env).await?;
            operations::execute(client, &request.name, args).await
        }
        .await;
        let structured = context
            .peer
            .peer_info()
            .is_some_and(|info| info.protocol_version >= ProtocolVersion::V_2025_06_18);
        let untrusted = operations::returns_untrusted_content(&request.name);
        let result: CallToolResult = match result {
            // Mail bodies and headers reach the model labelled as untrusted data.
            Ok(value) if untrusted && !structured => {
                match operations::untrusted_text(&request.name, &value) {
                    Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                    Err(error) => {
                        CallToolResult::error(vec![ContentBlock::text(error.to_string())])
                    }
                }
            }
            Ok(value) if untrusted => {
                CallToolResult::structured(operations::untrusted_envelope(&request.name, value))
            }
            Ok(value) if !structured => {
                CallToolResult::success(vec![ContentBlock::text(value.to_string())])
            }
            // MCP structuredContent is an object. Preserve scalar/array responses inside one.
            Ok(value) if value.is_object() => CallToolResult::structured(value),
            Ok(value) => CallToolResult::structured(json!({ "result": value })),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        Ok(result.into())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let server = MailServer::new(AgentPermissions::from_env()?)?;
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
}
