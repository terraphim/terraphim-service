# terraphim-service

Service, middleware, routing, haystack providers, session analysis and the agent
spawner for Terraphim AI -- extracted from the `terraphim-ai` monorepo (Gitea
#1910). session-analyzer and spawner live here because middleware/router depend
on them (layering correction). Depends on terraphim-core and
terraphim-config-persistence via the Terraphim org registry.

[Fastmail / JMAP connector — CLI, MCP and ACP](crates/haystack_jmap/README.md)

## Assistant chat through Terraphim Proxy

Build the service consumer with the `terraphim_service/proxy` Cargo feature.
On the server, set `LLM_PROXY_URL` to the Proxy origin and provide the Proxy's
data-plane bearer key in `LLM_PROXY_API_KEY`. Use HTTPS for remote origins.
For a local Proxy, an explicit loopback origin such as `http://127.0.0.1:3456`
also accepts the key. Keep the key in the server environment. With a Proxy
configured for unauthenticated access, leave the key unset.

In the role configuration set `llm_enabled` to `true`, `llm_provider` to
`terraphim_proxy`, and `llm_model` to the exact model ID returned by the
Proxy's authenticated `GET /v1/models`. For example, a Proxy advertising a
local Ollama provider might return `ollama:qwen2.5:1.5b`. The service uses
`auto` if no model is specified. Both buffered JSON chat and incremental
OpenAI-compatible events use the same provider and credentials. Stopping
a stream drops its connection to the Proxy. Whether model execution stops
upstream depends on the selected Proxy adapter.
