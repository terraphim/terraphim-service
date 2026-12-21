//! The MCP haystack's rmcp client against a real rmcp stdio server.
//!
//! This test binary is both sides. Run with `serve`, `exit` or `fail` as its
//! first argument it is an MCP server on stdin and stdout; run by cargo it is
//! the client, and launches itself as that server through the haystack's
//! `command` and `args`. Both sides are rmcp 3.12 over a real pipe to a real
//! child process. `harness = false`, because libtest would write its own
//! lines to the server's stdout.
//!
//! - `serve`: one `search` tool over a fixed corpus, filtered by `query`.
//! - `fail`: the same tool, answering every call with a tool error.
//! - `exit`: exits with status 3 before the MCP handshake.

use std::{collections::HashMap, sync::Arc};

use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::stdio,
    ErrorData, RoleServer, ServerHandler, ServiceExt,
};
use serde_json::json;
use terraphim_config::{Haystack, ServiceType};
use terraphim_middleware::haystack::{mcp::StdioServer, McpHaystackIndexer};
use terraphim_middleware::indexer::IndexMiddleware;

const CORPUS: [(&str, &str, &str); 3] = [
    ("rust-1", "Rust ownership", "Borrowing in rust explained."),
    ("rust-2", "Async rust", "Futures, tasks and rust executors."),
    ("py-1", "Python typing", "Gradual types in python."),
];

struct SearchServer {
    fail: bool,
}

impl ServerHandler for SearchServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = json!({
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"],
        });
        let schema = schema.as_object().cloned().unwrap_or_default();
        Ok(ListToolsResult::with_all_items(vec![Tool::new(
            "search",
            "Search the test corpus",
            Arc::new(schema),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "search" {
            return Err(ErrorData::invalid_params("unknown tool", None));
        }
        if self.fail {
            return Ok(CallToolResult::error(vec![ContentBlock::text("corpus offline")]).into());
        }
        let query = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("query"))
            .and_then(|query| query.as_str())
            .ok_or_else(|| ErrorData::invalid_params("query is required", None))?
            .to_lowercase();
        let items: Vec<_> = CORPUS
            .iter()
            .filter(|(_, title, body)| {
                title.to_lowercase().contains(&query) || body.to_lowercase().contains(&query)
            })
            .map(|(id, title, body)| json!({"id": id, "title": title, "content": body}))
            .collect();
        Ok(CallToolResult::success(vec![ContentBlock::text(json!(items).to_string())]).into())
    }
}

fn stdio_haystack(command: &str, args: &[&str]) -> Haystack {
    Haystack::new("stdio-test".to_string(), ServiceType::Mcp, true)
        .with_extra_parameter("transport".into(), "stdio".into())
        .with_extra_parameter("command".into(), command.into())
        .with_extra_parameter("args".into(), json!(args).to_string())
}

fn this_binary() -> String {
    std::env::current_exe()
        .expect("test binary path")
        .to_string_lossy()
        .into_owned()
}

async fn search_returns_the_matching_documents() {
    let haystack = stdio_haystack(&this_binary(), &["serve"]);
    let index = McpHaystackIndexer
        .index("rust", &haystack)
        .await
        .expect("the stdio search succeeds");
    let mut ids: Vec<&str> = index.keys().map(String::as_str).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        ["rust-1", "rust-2"],
        "only the documents matching the needle"
    );
    let doc = &index["rust-2"];
    assert_eq!(doc.title, "Async rust");
    assert_eq!(doc.body, "Futures, tasks and rust executors.");

    let index = McpHaystackIndexer
        .index("python", &haystack)
        .await
        .expect("the stdio search succeeds");
    let ids: Vec<&str> = index.keys().map(String::as_str).collect();
    assert_eq!(ids, ["py-1"], "the needle reaches the server");
}

async fn a_server_that_exits_fails_the_search() {
    let command = this_binary();
    let haystack = stdio_haystack(&command, &["exit"]);
    let error = McpHaystackIndexer
        .index("rust", &haystack)
        .await
        .expect_err("a server that exits before the handshake must fail the search");
    let message = error.to_string();
    assert!(
        message.contains("MCP stdio server") && message.contains(&command),
        "the error names the server: {message}"
    );
}

async fn a_tool_error_fails_the_search() {
    let haystack = stdio_haystack(&this_binary(), &["fail"]);
    let error = McpHaystackIndexer
        .index("rust", &haystack)
        .await
        .expect_err("a tool error must fail the search, not return an empty index");
    let message = error.to_string();
    assert!(
        message.contains("tool `search` failed") && message.contains("corpus offline"),
        "the error carries the tool's message: {message}"
    );
}

async fn a_missing_command_fails_the_search() {
    let haystack = stdio_haystack("/nonexistent/terraphim-mcp-test-server", &[]);
    let error = McpHaystackIndexer
        .index("rust", &haystack)
        .await
        .expect_err("a command that cannot start must fail the search");
    assert!(
        error
            .to_string()
            .contains("/nonexistent/terraphim-mcp-test-server"),
        "the error names the command: {error}"
    );
}

fn server_configuration_is_read_from_extra_parameters() {
    let none = HashMap::new();
    assert_eq!(
        StdioServer::from_parameters(&none).expect("default"),
        StdioServer {
            command: "npx".into(),
            args: vec![
                "-y".into(),
                "@modelcontextprotocol/server-everything".into()
            ],
        },
        "without a command the server is still server-everything through npx"
    );

    let command_only = HashMap::from([("command".to_string(), "my-server".to_string())]);
    assert_eq!(
        StdioServer::from_parameters(&command_only).expect("command only"),
        StdioServer {
            command: "my-server".into(),
            args: vec![],
        }
    );

    let bad_args = HashMap::from([
        ("command".to_string(), "my-server".to_string()),
        ("args".to_string(), "--flag value".to_string()),
    ]);
    let error = StdioServer::from_parameters(&bad_args).expect_err("args must be JSON");
    assert!(
        error.to_string().contains("JSON array of strings"),
        "{error}"
    );

    let args_only = HashMap::from([("args".to_string(), "[\"x\"]".to_string())]);
    let error = StdioServer::from_parameters(&args_only).expect_err("args need a command");
    assert!(error.to_string().contains("without `command`"), "{error}");
}

async fn serve(fail: bool) {
    let running = SearchServer { fail }
        .serve(stdio())
        .await
        .expect("serve on stdio");
    running.waiting().await.expect("server loop");
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    match std::env::args().nth(1).as_deref() {
        Some("serve") => return runtime.block_on(serve(false)),
        Some("fail") => return runtime.block_on(serve(true)),
        Some("exit") => std::process::exit(3),
        _ => {}
    }

    server_configuration_is_read_from_extra_parameters();
    println!("test server_configuration_is_read_from_extra_parameters ... ok");
    runtime.block_on(async {
        search_returns_the_matching_documents().await;
        println!("test search_returns_the_matching_documents ... ok");
        a_server_that_exits_fails_the_search().await;
        println!("test a_server_that_exits_fails_the_search ... ok");
        a_tool_error_fails_the_search().await;
        println!("test a_tool_error_fails_the_search ... ok");
        a_missing_command_fails_the_search().await;
        println!("test a_missing_command_fails_the_search ... ok");
    });
    println!("mcp_stdio_client: 5 passed");
}
