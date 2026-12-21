//! Decode a single OpenAI-compatible server-sent event stream from Terraphim Proxy.
use std::{io, pin::Pin};

use futures_util::{Stream, StreamExt, TryStreamExt};
use serde::Deserialize;
use tokio_util::codec::{FramedRead, LinesCodec, LinesCodecError};
use tokio_util::io::StreamReader;

use super::ChatStream;
use crate::{Result, ServiceError};

const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct ProxyChatStream {
    lines: Pin<Box<dyn Stream<Item = std::result::Result<String, LinesCodecError>> + Send>>,
    done: bool,
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    index: usize,
    delta: Delta,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
}

impl ProxyChatStream {
    pub(super) fn new(response: reqwest::Response) -> Self {
        Self::from_reader(StreamReader::new(
            response.bytes_stream().map_err(io::Error::other),
        ))
    }

    fn from_reader(reader: impl tokio::io::AsyncRead + Send + 'static) -> Self {
        let lines = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_EVENT_BYTES));
        Self {
            lines: Box::pin(lines),
            done: false,
        }
    }
}

#[async_trait::async_trait]
impl ChatStream for ProxyChatStream {
    async fn next_delta(&mut self) -> Result<Option<String>> {
        let mut data = String::new();
        let mut is_error = false;
        while !self.done {
            let line = self
                .lines
                .next()
                .await
                .ok_or_else(|| {
                    ServiceError::Config("Terraphim Proxy stream ended before [DONE]".into())
                })?
                .map_err(|e| {
                    ServiceError::Config(format!("Terraphim Proxy stream read failed: {e}"))
                })?;
            if line.is_empty() {
                if is_error {
                    return Err(ServiceError::Config(
                        "Terraphim Proxy reported a streaming error".into(),
                    ));
                }
                if data.is_empty() {
                    continue;
                }
                if data.trim() == "[DONE]" {
                    self.done = true;
                    break;
                }
                let chunk: Chunk = serde_json::from_str(&data).map_err(|e| {
                    ServiceError::Config(format!("Invalid Terraphim Proxy completion event: {e}"))
                })?;
                data.clear();
                if let Some(fragment) = chunk
                    .choices
                    .into_iter()
                    .find(|choice| choice.index == 0)
                    .and_then(|choice| choice.delta.content)
                    .filter(|text| !text.is_empty())
                {
                    return Ok(Some(fragment));
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    if data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                        return Err(ServiceError::Config(
                            "Terraphim Proxy event exceeds size limit".into(),
                        ));
                    }
                    data.push_str(value);
                    data.push('\n');
                }
                "event" => is_error = value == "error",
                _ => {}
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_fragmented_multiline_events_comments_and_terminal() {
        use tokio::io::AsyncWriteExt;
        let (reader, mut writer) = tokio::io::duplex(2);
        let send = tokio::spawn(async move {
            writer.write_all(concat!(
                ": heartbeat\r\n\r\ndata: {\"choices\":[]}\r\n\r\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
                "data: {\"choices\":[\ndata: {\"index\":0,\"delta\":{\"content\":\"café ☕\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n").as_bytes()).await.unwrap();
        });
        let mut stream = ProxyChatStream::from_reader(reader);
        assert_eq!(
            stream.next_delta().await.unwrap().as_deref(),
            Some("café ☕")
        );
        assert_eq!(stream.next_delta().await.unwrap(), None);
        assert_eq!(stream.next_delta().await.unwrap(), None);
        send.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_truncation_errors_and_oversize_events() {
        for (wire, expected) in [
            ("data: [DONE]\n".into(), "before [DONE]"),
            ("event: error\ndata: {}\n\n".into(), "streaming error"),
            ("data: {}\n\n".into(), "Invalid Terraphim Proxy completion"),
            (
                format!(
                    "data: {}\ndata: {}\n\n",
                    "a".repeat(MAX_EVENT_BYTES / 2),
                    "a".repeat(MAX_EVENT_BYTES / 2)
                ),
                "size limit",
            ),
        ] {
            let mut stream = ProxyChatStream::from_reader(std::io::Cursor::new(wire.into_bytes()));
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
}
