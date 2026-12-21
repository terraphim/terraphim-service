use crate::{indexer::IndexMiddleware, Result};
use terraphim_config::Haystack;
use terraphim_types::{Document, Index};

/// MCP client haystack indexer
///
/// Expects haystack.location to be an MCP server URL or identifier and
/// extra_parameters to include any required connection info.
#[derive(Default)]
pub struct McpHaystackIndexer;

#[async_trait::async_trait]
impl IndexMiddleware for McpHaystackIndexer {
    fn index(
        &self,
        needle: &str,
        haystack: &Haystack,
    ) -> impl std::future::Future<Output = Result<Index>> + Send {
        // Placeholder SSE client: verify MCP server is reachable and return empty index.
        // Configuration:
        // - base_url: from haystack.location or extra_parameters["base_url"] (default http://127.0.0.1:8001)
        let base = if !haystack.location.is_empty() {
            haystack.location.clone()
        } else {
            haystack
                .get_extra_parameters()
                .get("base_url")
                .cloned()
                .unwrap_or_else(|| "http://127.0.0.1:8001".to_string())
        };
        let base = base.trim_end_matches('/').to_string();
        let _needle = needle.to_string();
        #[cfg(feature = "mcp-rust-sdk")]
        let stdio_server = StdioServer::from_parameters(haystack.get_extra_parameters());
        async move {
            let client = terraphim_types::http_client::client();

            // Transport selection
            let transport = haystack
                .get_extra_parameters()
                .get("transport")
                .map(|s| s.as_str())
                .unwrap_or("sse");

            // Try SSE reachability (server-everything)
            if transport == "sse" {
                let sse_url = format!("{}/sse", base);
                match client.get(&sse_url).send().await {
                    Ok(resp) => {
                        if !resp.status().is_success() {
                            log::warn!("MCP SSE returned status {} at {}", resp.status(), sse_url);
                        } else {
                            log::info!("MCP SSE endpoint reachable at {}", sse_url);
                        }
                    }
                    Err(e) => log::warn!("SSE connect failed at {}: {}", sse_url, e),
                }
            } else if transport == "stdio" {
                #[cfg(feature = "mcp-rust-sdk")]
                if let Ok(server) = &stdio_server {
                    log::info!(
                        "Using MCP stdio transport: launching `{}` {:?}",
                        server.command,
                        server.args
                    );
                }
                #[cfg(not(feature = "mcp-rust-sdk"))]
                log::info!(
                    "MCP stdio transport needs feature `mcp-rust-sdk`; \
                     not launched, using the HTTP fallback"
                );
            } else if transport == "oauth" {
                // Placeholder: add OAuth header on requests
                log::info!("Using MCP oauth transport placeholder");
            }

            // Invoke via rust-sdk client if enabled; otherwise fallback to HTTP best-effort
            #[cfg(feature = "mcp-rust-sdk")]
            {
                match transport {
                    // A stdio haystack has no HTTP endpoint to fall back to:
                    // a failure is the result.
                    "stdio" => return query_mcp_stdio(&stdio_server?, &_needle).await,
                    "oauth" => {
                        let token = haystack.get_extra_parameters().get("oauth_token").cloned();
                        match query_mcp_sse(&base, &_needle, token.as_deref()).await {
                            Ok(index) => return Ok(index),
                            Err(e) => log::warn!("MCP oauth SSE query failed: {}", e),
                        }
                    }
                    _ => match query_mcp_sse(&base, &_needle, None).await {
                        Ok(index) => return Ok(index),
                        Err(e) => log::warn!("MCP SSE query failed: {}", e),
                    },
                }
            }

            // Fallback
            if transport == "oauth" {
                let bearer = haystack
                    .get_extra_parameters()
                    .get("oauth_token")
                    .map(|s| s.to_string());
                Ok(http_fallback_list_or_search(&client, &base, &_needle, bearer.as_deref()).await)
            } else {
                Ok(http_fallback_list_or_search(&client, &base, &_needle, None).await)
            }
        }
    }
}

/// Convert a generic JSON item into a `Document` best-effort.
fn item_to_document(item: &serde_json::Value) -> Option<Document> {
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(id);
    let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let body = item
        .get("content")
        .or_else(|| item.get("body"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if title.is_empty() {
        return None;
    }
    let doc = Document {
        id: if !id.is_empty() {
            id.to_string()
        } else if !url.is_empty() {
            url.to_string()
        } else {
            title.to_string()
        },
        title: title.to_string(),
        url: url.to_string(),
        body: body.to_string(),
        description: Some(body.chars().take(180).collect()),
        ..Document::default()
    };
    Some(doc)
}

async fn http_fallback_list_or_search(
    client: &reqwest::Client,
    base: &str,
    needle: &str,
    bearer: Option<&str>,
) -> Index {
    let mut index = Index::new();
    let try_endpoints = vec![format!("{}/search", base), format!("{}/list", base)];
    for url in try_endpoints {
        let mut req = client
            .post(&url)
            .json(&serde_json::json!({ "query": needle }));
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(items) = json.as_array() {
                        for item in items {
                            if let Some(doc) = item_to_document(item) {
                                index.insert(doc.id.clone(), doc);
                            }
                        }
                        break;
                    }
                    // Some servers return an object with `items`
                    if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                        for item in items {
                            if let Some(doc) = item_to_document(item) {
                                index.insert(doc.id.clone(), doc);
                            }
                        }
                        break;
                    }
                }
            }
            Ok(resp) => {
                log::debug!("MCP tool call {} returned {}", url, resp.status());
            }
            Err(e) => log::debug!("MCP tool call {} failed: {}", url, e),
        }
    }
    index
}

#[cfg(feature = "mcp-rust-sdk")]
async fn query_mcp_sse(base: &str, needle: &str, _bearer: Option<&str>) -> Result<Index> {
    // Using rmcp for MCP client functionality - SSE transport not yet implemented
    // TODO: Implement SSE transport for MCP
    let _ = (base, needle);
    Err(crate::Error::Indexation(
        "MCP SSE transport not yet implemented".to_string(),
    ))
}

/// The stdio MCP server a haystack launches: `extra_parameters["command"]`
/// and `extra_parameters["args"]` (a JSON array of strings). Without a
/// command it is `npx -y @modelcontextprotocol/server-everything`.
#[cfg(feature = "mcp-rust-sdk")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioServer {
    pub command: String,
    pub args: Vec<String>,
}

#[cfg(feature = "mcp-rust-sdk")]
impl StdioServer {
    pub const DEFAULT_COMMAND: &'static str = "npx";
    pub const DEFAULT_ARGS: [&'static str; 2] = ["-y", "@modelcontextprotocol/server-everything"];

    pub fn from_parameters(params: &std::collections::HashMap<String, String>) -> Result<Self> {
        let args = |raw: &String| {
            serde_json::from_str::<Vec<String>>(raw).map_err(|e| {
                crate::Error::Indexation(format!(
                    "MCP stdio `args` must be a JSON array of strings, got {raw:?}: {e}"
                ))
            })
        };
        match (params.get("command"), params.get("args")) {
            (Some(command), raw) => Ok(Self {
                command: command.clone(),
                args: raw.map(args).transpose()?.unwrap_or_default(),
            }),
            (None, None) => Ok(Self {
                command: Self::DEFAULT_COMMAND.to_string(),
                args: Self::DEFAULT_ARGS.iter().map(|a| a.to_string()).collect(),
            }),
            (None, Some(_)) => Err(crate::Error::Indexation(
                "MCP stdio `args` given without `command`".to_string(),
            )),
        }
    }
}

#[cfg(feature = "mcp-rust-sdk")]
async fn query_mcp_stdio(server: &StdioServer, needle: &str) -> Result<Index> {
    use rmcp::{
        model::CallToolRequestParams,
        service::ServiceExt,
        transport::{ConfigureCommandExt, TokioChildProcess},
    };
    use tokio::process::Command;

    let failed = |e: &dyn std::fmt::Display| {
        crate::Error::Indexation(format!("MCP stdio server `{}`: {e}", server.command))
    };
    let transport = TokioChildProcess::new(Command::new(&server.command).configure(|cmd| {
        cmd.args(&server.args);
    }))
    .map_err(|e| failed(&e))?;
    let service = ().serve(transport).await.map_err(|e| failed(&e))?;

    // List tools
    let tools = service
        .list_tools(Default::default())
        .await
        .map_err(|e| failed(&e))?;

    let tool_name = tools
        .tools
        .iter()
        .find(|t| t.name == "search" || t.name == "list")
        .map(|t| t.name.clone())
        .unwrap_or_else(|| "list".to_string().into());

    let arguments = if tool_name == "search" {
        serde_json::json!({ "query": needle }).as_object().cloned()
    } else {
        serde_json::json!({}).as_object().cloned()
    };

    // Call tool
    let call = service
        .call_tool(match arguments {
            Some(arguments) => {
                CallToolRequestParams::new(tool_name.clone()).with_arguments(arguments)
            }
            None => CallToolRequestParams::new(tool_name.clone()),
        })
        .await
        .map_err(|e| failed(&e))?;
    if call.is_error == Some(true) {
        let message: Vec<&str> = call
            .content
            .iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        let message = message.join("; ");
        let _ = service.cancel().await;
        return Err(failed(&format!("tool `{tool_name}` failed: {message}")));
    }

    let mut index = Index::new();
    for content in call.content {
        match content {
            rmcp::model::ContentBlock::Text(text) => {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text.text) {
                    if let Some(items) = value.as_array() {
                        for item in items {
                            if let Some(doc) = item_to_document(item) {
                                index.insert(doc.id.clone(), doc);
                            }
                        }
                    }
                }
            }
            _ => {
                // Handle other content types if needed
                continue;
            }
        }
        // Note: Handling resources with the rmcp API might be different
        // This would need to be adjusted based on the actual rmcp response structure
    }

    // Cancel the service
    service.cancel().await.map_err(|e| failed(&e))?;

    Ok(index)
}
