//! The external Terraphim Proxy data-plane client.
use std::{net::IpAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::{Client, Method, RequestBuilder, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use terraphim_config::Role;

use super::{ChatOptions, ChatStream, LlmClient, SummarizeOptions, proxy_stream::ProxyChatStream};
use crate::{Result, ServiceError};

const DEFAULT_URL: &str = "http://127.0.0.1:3456";

pub(super) struct ProxyLlmClient {
    origin: Url,
    http: Client,
    model: String,
    conversation_id: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

impl ProxyLlmClient {
    pub(super) fn for_role(
        role: &Role,
        legacy_url: Option<&str>,
        conversation_id: Option<uuid::Uuid>,
    ) -> Option<Arc<dyn LlmClient>> {
        let origin = std::env::var("LLM_PROXY_URL").ok();
        let key = std::env::var("LLM_PROXY_API_KEY").ok();
        let model = role
            .extra
            .get("extra")
            .and_then(|v| v.get("llm_model"))
            .and_then(Value::as_str)
            .or_else(|| role.extra.get("llm_model").and_then(Value::as_str))
            .or(role.llm_chat_model.as_deref())
            .or(role.llm_model.as_deref())
            .unwrap_or("auto");
        match Self::new(origin.as_deref(), legacy_url, key.as_deref(), model) {
            Ok(client) => Some(Arc::new(Self {
                conversation_id,
                ..client
            })),
            Err(e) => {
                log::warn!("Terraphim Proxy configuration: {e}");
                None
            }
        }
    }

    fn new(
        trusted_url: Option<&str>,
        legacy_url: Option<&str>,
        key: Option<&str>,
        model: &str,
    ) -> Result<Self> {
        let origin = Url::parse(trusted_url.or(legacy_url).unwrap_or(DEFAULT_URL))
            .map_err(|_| ServiceError::Config("Invalid Terraphim Proxy origin".into()))?;
        if !matches!(origin.scheme(), "http" | "https")
            || origin.host().is_none()
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
            || !origin.username().is_empty()
            || origin.password().is_some()
        {
            return Err(ServiceError::Config(
                "Terraphim Proxy needs an HTTP(S) origin without credentials or a path".into(),
            ));
        }
        let mut headers = header::HeaderMap::new();
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            let is_loopback = origin
                .host_str()
                .and_then(|name| name.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback());
            if trusted_url.is_none() || (origin.scheme() != "https" && !is_loopback) {
                return Err(ServiceError::Config("Set LLM_PROXY_URL to a trusted HTTPS or loopback origin when using LLM_PROXY_API_KEY".into()));
            }
            let mut bearer =
                header::HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
                    ServiceError::Config("Invalid Terraphim Proxy data-plane key".into())
                })?;
            bearer.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, bearer);
        }
        let http = terraphim_types::http_client::client_builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .user_agent(crate::http_client::DEFAULT_USER_AGENT)
            .build()
            .map_err(http_error)?;
        Ok(Self {
            origin,
            http,
            model: model.to_owned(),
            conversation_id: None,
        })
    }

    fn request(&self, method: Method, path: &'static str) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        self.http.request(method, url)
    }

    fn completion_request(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
        stream: bool,
        conversation_id: Option<uuid::Uuid>,
    ) -> RequestBuilder {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "stream": stream,
            "temperature": opts.temperature.unwrap_or(0.7),
            "max_tokens": opts.max_tokens.unwrap_or(1024),
        });
        let request = self
            .request(Method::POST, "/v1/chat/completions")
            .json(&body);
        let request = if let Some(id) = conversation_id {
            request.header("x-terraphim-session", id.hyphenated().to_string())
        } else {
            request
        };
        if stream {
            request.header(header::ACCEPT, "text/event-stream")
        } else {
            request
                .header(header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(60))
        }
    }

    async fn buffered(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
        conversation_id: Option<uuid::Uuid>,
    ) -> Result<String> {
        let response = self
            .completion_request(messages, opts, false, conversation_id)
            .send()
            .await
            .map_err(http_error)?;
        let completion: Completion = success(response)?.json().await.map_err(http_error)?;
        completion
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .ok_or_else(|| {
                ServiceError::Config("Terraphim Proxy returned no completion choices".into())
            })
    }
}

fn http_error(error: reqwest::Error) -> ServiceError {
    ServiceError::Config(format!(
        "Terraphim Proxy request failed: {}",
        error.without_url()
    ))
}

fn success(response: reqwest::Response) -> Result<reqwest::Response> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(ServiceError::Config(format!(
            "Terraphim Proxy returned HTTP {}",
            response.status()
        )))
    }
}

#[async_trait]
impl LlmClient for ProxyLlmClient {
    fn name(&self) -> &'static str {
        "external_proxy_llm"
    }

    fn configured_model(&self) -> Option<&str> {
        Some(&self.model)
    }

    async fn summarize(&self, content: &str, opts: SummarizeOptions) -> Result<String> {
        let prompt = format!(
            "Please summarize the following in {} characters or less:\n\n{}",
            opts.max_length, content
        );
        self.buffered(
            vec![json!({"role":"user","content":prompt})],
            ChatOptions {
                max_tokens: Some(opts.max_length.min(1024) as u32),
                temperature: Some(0.3),
            },
            None,
        )
        .await
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let response = success(
            self.request(Method::GET, "/v1/models")
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(http_error)?,
        )?;
        let models: ModelList = response.json().await.map_err(http_error)?;
        Ok(models.data.into_iter().map(|m| m.id).collect())
    }

    async fn chat_completion(&self, messages: Vec<Value>, opts: ChatOptions) -> Result<String> {
        self.buffered(messages, opts, self.conversation_id).await
    }

    fn supports_chat_stream(&self) -> bool {
        true
    }

    async fn chat_completion_stream(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
    ) -> Result<Box<dyn ChatStream>> {
        let response = success(
            self.completion_request(messages, opts, true, self.conversation_id)
                .send()
                .await
                .map_err(http_error)?,
        )?;
        let media = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or_default();
        if !media.trim().eq_ignore_ascii_case("text/event-stream") {
            return Err(ServiceError::Config(
                "Terraphim Proxy did not return a text/event-stream response".into(),
            ));
        }
        Ok(Box::new(ProxyChatStream::new(response)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_headers_preserve_the_conversation_across_response_modes() {
        let client = ProxyLlmClient::new(None, None, None, "auto").unwrap();
        let ids = [Some(uuid::Uuid::new_v4()), Some(uuid::Uuid::new_v4()), None];
        assert_ne!(ids[0], ids[1]);
        for id in ids {
            for stream in [false, true] {
                let request = client
                    .completion_request(
                        vec![json!({"role":"user","content":"Hello"})],
                        ChatOptions {
                            max_tokens: None,
                            temperature: None,
                        },
                        stream,
                        id,
                    )
                    .build()
                    .unwrap();
                let header = request.headers().get("x-terraphim-session");
                assert_eq!(
                    header.map(|value| value.to_str().unwrap()),
                    id.map(|v| v.to_string()).as_deref()
                );
            }
        }
        assert!(
            !client
                .request(Method::GET, "/v1/models")
                .build()
                .unwrap()
                .headers()
                .contains_key("x-terraphim-session")
        );
    }

    #[test]
    fn credentials_require_an_operator_origin_and_safe_transport() {
        for (trusted, legacy) in [
            (None, Some("https://role.example")),
            (None, None),
            (Some("http://elsewhere.example"), None),
            (Some("https://user:pass@host.example"), None),
            (Some("https://host.example/?token=test"), None),
            (Some("https://host.example/v1"), None),
        ] {
            assert!(ProxyLlmClient::new(trusted, legacy, Some("test"), "auto").is_err());
        }
        for origin in [
            "http://127.0.0.1:3456",
            "http://[::1]:3456",
            "https://proxy.example",
        ] {
            let client = ProxyLlmClient::new(
                Some(origin),
                Some("https://role.example"),
                Some("test"),
                "model",
            )
            .unwrap();
            assert_eq!(client.origin.as_str().trim_end_matches('/'), origin);
            assert_eq!(client.configured_model(), Some("model"));
        }
    }

    #[tokio::test]
    #[ignore = "requires an authenticated Terraphim Proxy and a real model"]
    async fn real_proxy_auth_stream_drop_and_buffered_followup() {
        let origin = std::env::var("LLM_PROXY_URL").expect("LLM_PROXY_URL");
        let key = std::env::var("LLM_PROXY_API_KEY").expect("LLM_PROXY_API_KEY");
        let model = std::env::var("LLM_PROXY_TEST_MODEL").expect("LLM_PROXY_TEST_MODEL");
        let client = ProxyLlmClient::new(Some(&origin), None, Some(&key), &model).unwrap();
        assert!(client.list_models().await.unwrap().contains(&model));
        let invalid =
            ProxyLlmClient::new(Some(&origin), None, Some("invalid-test-key"), &model).unwrap();
        assert!(
            invalid
                .list_models()
                .await
                .unwrap_err()
                .to_string()
                .contains("401")
        );
        let messages = |prompt| vec![json!({"role":"user","content":prompt})];
        let opts = ChatOptions {
            temperature: Some(0.0),
            max_tokens: Some(512),
        };
        let mut stream = client
            .chat_completion_stream(
                messages("Write a detailed 500-word history of the Atlantic Ocean."),
                opts.clone(),
            )
            .await
            .unwrap();
        let first = stream.next_delta().await.unwrap().unwrap();
        let second = stream.next_delta().await.unwrap().unwrap();
        assert!(!first.is_empty() && !second.is_empty());
        println!("two live proxy deltas: {first:?}, {second:?}; dropping stream");
        drop(stream);
        let short = ChatOptions {
            max_tokens: Some(12),
            ..opts
        };
        let followup = client
            .chat_completion(
                messages("In one word, what colour is the ocean?"),
                short.clone(),
            )
            .await
            .unwrap();
        assert!(!followup.trim().is_empty());
        let mut stream = client
            .chat_completion_stream(messages("In one word, name a colour."), short)
            .await
            .unwrap();
        let mut complete = String::new();
        while let Some(delta) = stream.next_delta().await.unwrap() {
            complete.push_str(&delta);
        }
        assert!(!complete.trim().is_empty());
        println!("buffered reply: {followup:?}; completed stream: {complete:?}");
    }
}
