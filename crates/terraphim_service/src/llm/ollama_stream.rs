//! Decode the newline-delimited responses from one Ollama chat request.
use std::io;
use std::pin::Pin;
use std::time::Duration;

use futures_util::{Stream, StreamExt, TryStreamExt};
use once_cell::sync::Lazy;
use serde::Deserialize;
use tokio_util::codec::{FramedRead, LinesCodec, LinesCodecError};
use tokio_util::io::StreamReader;

use super::{ChatStream, StreamTokenUsage};
use crate::{Result, ServiceError};

// Allow large tool-call arguments while bounding memory for an unterminated record.
const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;

// A total request deadline would interrupt models that are still producing
// tokens. Bound connection setup and each wait for new bytes independently.
pub(super) fn http_client() -> Result<&'static reqwest::Client> {
    static CLIENT: Lazy<reqwest::Result<reqwest::Client>> = Lazy::new(|| {
        terraphim_types::http_client::client_builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .user_agent(crate::http_client::DEFAULT_USER_AGENT)
            .build()
    });
    CLIENT
        .as_ref()
        .map_err(|error| ServiceError::Config(format!("Ollama streaming client: {error}")))
}

pub(super) struct OllamaChatStream {
    records: Pin<Box<dyn Stream<Item = std::result::Result<String, LinesCodecError>> + Send>>,
    done: bool,
    usage: Option<StreamTokenUsage>,
}

impl OllamaChatStream {
    pub(super) fn new(response: reqwest::Response) -> Self {
        let reader = StreamReader::new(response.bytes_stream().map_err(io::Error::other));
        Self::from_reader(reader)
    }

    fn from_reader(reader: impl tokio::io::AsyncRead + Send + 'static) -> Self {
        let records = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_RECORD_BYTES));
        Self {
            records: Box::pin(records),
            done: false,
            usage: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Record {
    Error {
        error: String,
    },
    Chunk {
        done: bool,
        message: Option<Message>,
        #[serde(default, deserialize_with = "optional_count")]
        prompt_eval_count: Option<u64>,
        #[serde(default, deserialize_with = "optional_count")]
        eval_count: Option<u64>,
    },
}

// Unsupported metadata must not discard a valid visible answer.
fn optional_count<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Ok(serde_json::Value::deserialize(value)?.as_u64())
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

#[async_trait::async_trait]
impl ChatStream for OllamaChatStream {
    async fn next_delta(&mut self) -> Result<Option<String>> {
        while !self.done {
            let line = self
                .records
                .next()
                .await
                .ok_or_else(|| {
                    ServiceError::Config("Ollama stream ended before its completion record".into())
                })?
                .map_err(|error| {
                    ServiceError::Config(format!("Ollama stream read failed: {error}"))
                })?;
            match serde_json::from_str(&line).map_err(|error| {
                ServiceError::Config(format!("Invalid Ollama stream record: {error}"))
            })? {
                Record::Error { error } => {
                    return Err(ServiceError::Config(format!(
                        "Ollama stream failed: {error}"
                    )));
                }
                Record::Chunk {
                    done,
                    message,
                    prompt_eval_count,
                    eval_count,
                } => {
                    if done {
                        self.usage = prompt_eval_count.zip(eval_count).map(
                            |(input_tokens, output_tokens)| StreamTokenUsage {
                                input_tokens,
                                output_tokens,
                            },
                        );
                    }
                    self.done = done;
                    if let Some(message) = message.filter(|message| !message.content.is_empty()) {
                        return Ok(Some(message.content));
                    }
                }
            }
        }
        Ok(None)
    }

    fn token_usage(&self) -> Option<StreamTokenUsage> {
        self.usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_fragmented_utf8_empty_records_and_final_content() {
        use tokio::io::AsyncWriteExt;
        let (reader, mut writer) = tokio::io::duplex(2);
        let write = tokio::spawn(async move {
            for line in [
                r#"{"done":false,"message":{"content":""}}"#,
                r#"{"done":false,"message":{"content":"café "},"prompt_eval_count":4,"eval_count":2}"#,
                r#"{"done":true,"message":{"content":"☕"},"prompt_eval_count":14,"eval_count":3}"#,
            ] {
                writer.write_all(line.as_bytes()).await.unwrap();
                writer.write_all(b"\r\n").await.unwrap();
            }
        });
        let mut stream = OllamaChatStream::from_reader(reader);
        assert_eq!(stream.next_delta().await.unwrap().as_deref(), Some("café "));
        assert_eq!(stream.token_usage(), None);
        assert_eq!(stream.next_delta().await.unwrap().as_deref(), Some("☕"));
        assert_eq!(stream.next_delta().await.unwrap(), None);
        assert_eq!(
            stream.token_usage(),
            Some(StreamTokenUsage {
                input_tokens: 14,
                output_tokens: 3
            })
        );
        write.await.unwrap();
    }

    #[tokio::test]
    async fn incomplete_counts_are_unknown_and_reported_zero_is_preserved() {
        for (record, expected) in [
            (r#"{"done":true}"#, None),
            (r#"{"done":true,"prompt_eval_count":12}"#, None),
            (r#"{"done":true,"eval_count":3}"#, None),
            (
                r#"{"done":true,"eval_count":"unavailable","prompt_eval_count":8}"#,
                None,
            ),
            (
                r#"{"done":true,"eval_count":2,"prompt_eval_count":-1}"#,
                None,
            ),
            (
                r#"{"done":true,"prompt_eval_count":0,"eval_count":0}"#,
                Some(StreamTokenUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                }),
            ),
        ] {
            let mut stream = OllamaChatStream::from_reader(record.as_bytes());
            assert_eq!(stream.next_delta().await.unwrap(), None);
            assert_eq!(stream.token_usage(), expected);
        }
    }

    #[tokio::test]
    async fn rejects_eof_errors_malformed_and_oversize_records() {
        for (bytes, expected) in [
            (
                br#"{"done":false,"message":{"content":""}}"#.to_vec(),
                "before its completion",
            ),
            (br#"{"error":"model unloaded"}"#.to_vec(), "model unloaded"),
            (b"{}".to_vec(), "Invalid Ollama stream record"),
            (vec![b'a'; MAX_RECORD_BYTES + 1], "stream read failed"),
        ] {
            let mut stream = OllamaChatStream::from_reader(std::io::Cursor::new(bytes));
            assert!(
                stream
                    .next_delta()
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
        }
    }

    // Use the real configured model. Ollama's runner log supplies the independent
    // cancellation evidence; this process can establish that the provider stream
    // was dropped and that a subsequent real generation completed successfully.
    #[tokio::test]
    #[ignore = "requires a running Ollama server and an installed model"]
    async fn real_ollama_drop_then_complete() {
        use super::super::{ChatOptions, LlmClient, OllamaClient};
        let client = OllamaClient {
            http: terraphim_types::http_client::client(),
            base_url: std::env::var("OLLAMA_TEST_URL").expect("OLLAMA_TEST_URL"),
            model: std::env::var("OLLAMA_TEST_MODEL").expect("OLLAMA_TEST_MODEL"),
        };
        assert!(client.supports_chat_stream());
        let messages = |text| vec![serde_json::json!({"role":"user","content":text})];
        let opts = ChatOptions {
            max_tokens: Some(512),
            temperature: Some(0.0),
        };
        let mut stream = client
            .chat_completion_stream(
                messages("Count from one to one thousand in words."),
                opts.clone(),
            )
            .await
            .unwrap();
        for _ in 0..2 {
            assert!(!stream.next_delta().await.unwrap().unwrap().is_empty());
        }
        assert_eq!(stream.token_usage(), None);
        drop(stream);
        let started = std::time::Instant::now();
        let mut next = client
            .chat_completion_stream(
                messages("Count upwards one number at a time, starting at one. Write out each number in words until reaching two hundred."),
                ChatOptions { max_tokens: Some(160), ..opts },
            )
            .await
            .unwrap();
        let mut count = 0;
        while let Some(delta) = next.next_delta().await.unwrap() {
            assert!(!delta.is_empty());
            count += 1;
        }
        eprintln!(
            "Completed {count} visible deltas in {:?}",
            started.elapsed()
        );
        let usage = next.token_usage().expect("Ollama terminal token counts");
        assert!(usage.input_tokens > 0 && usage.output_tokens > 0);
        eprintln!("Provider reported {usage:?}");
        assert!(count >= 2, "expected multiple model deltas, got {count}");
    }
}
