use crate::error::{Error, Result};
use crate::models::tool::ToolType;
use crate::types::chat::{
    ChatCompletionChunk, ChatCompletionRequest, ChatCompletionResponse, ChatRole, Message,
    MessageContent,
};
use crate::utils::{
    retry::execute_with_retry_builder, retry::handle_response_json_bounded,
    retry::operations::CHAT_COMPLETION, security::create_safe_error_message, validation,
};
use async_stream::try_stream;
use futures::stream::Stream;
use futures::StreamExt;
use futures::TryStreamExt;
use reqwest::Client;
use serde_json;
use std::pin::Pin;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

// Streaming safety limits to prevent memory exhaustion
const MAX_LINE_LENGTH: usize = 64 * 1024; // 64KB per line
const MAX_TOTAL_CHUNKS: usize = 10_000; // Maximum chunks per stream

/// API endpoint for chat completions.
pub struct ChatApi {
    pub(crate) client: Client,
    pub(crate) config: crate::client::ApiConfig,
}

impl ChatApi {
    /// Uses the supplied transport for both ordinary requests and streams.
    /// Any total timeout configured on that transport also applies to streams.
    #[must_use = "returns an API client that should be used for chat operations"]
    pub fn new(client: Client, config: &crate::client::ClientConfig) -> Result<Self> {
        let config = config.to_api_config_with_stream_client(client.clone())?;
        Ok(Self { client, config })
    }

    /// Sends a chat completion request and returns a complete ChatCompletionResponse.
    #[must_use = "returns the chat completion response that should be processed"]
    pub async fn chat_completion(
        &self,
        mut request: ChatCompletionRequest,
    ) -> Result<ChatCompletionResponse> {
        // Apply client-level provider preferences (e.g. `with_zdr()`) when the
        // request does not set its own.
        if request.provider.is_none() {
            request.provider = self.config.provider_preferences.clone();
        }

        // Validate the request
        validation::validate_chat_request(&request)?;
        validation::check_token_limits(&request)?;

        // Build the complete URL for the chat completions endpoint.
        let url = self
            .config
            .base_url
            .join("chat/completions")
            .map_err(|e| Error::ApiError {
                code: 400,
                message: format!("Invalid URL: {e}"),
                metadata: None,
            })?;

        // Execute request with retry logic
        let response =
            execute_with_retry_builder(&self.config.retry_config, CHAT_COMPLETION, || {
                self.client
                    .post(url.clone())
                    .headers((*self.config.headers).clone())
                    .json(&request)
            })
            .await?;

        // Handle response with consistent error parsing
        let chat_response: ChatCompletionResponse =
            handle_response_json_bounded::<ChatCompletionResponse>(
                response,
                CHAT_COMPLETION,
                self.config.max_response_bytes,
            )
            .await?;

        // Validate any tool calls in the response
        for choice in &chat_response.choices {
            if let Some(tool_calls) = &choice.message.tool_calls {
                for tc in tool_calls {
                    if tc.kind != ToolType::Function {
                        return Err(Error::SchemaValidationError(format!(
                            "Invalid tool call kind: {}. Expected 'function'",
                            tc.kind
                        )));
                    }
                }
            }
        }

        Ok(chat_response)
    }

    /// Returns a stream for a chat completion request.
    /// Each yielded item is a ChatCompletionChunk.
    #[must_use = "returns a stream that should be consumed to receive completion chunks"]
    pub fn chat_completion_stream(
        &self,
        mut request: ChatCompletionRequest,
    ) -> Pin<Box<dyn Stream<Item = Result<ChatCompletionChunk>> + Send + '_>> {
        let client = self.config.stream_client.clone();
        let headers = Arc::clone(&self.config.headers);
        let idle_timeout = self.config.timeout;
        let max_response_bytes = self.config.max_response_bytes;

        // Apply client-level provider preferences (e.g. `with_zdr()`) when the
        // request does not set its own.
        if request.provider.is_none() {
            request.provider = self.config.provider_preferences.clone();
        }

        // Validate the request before streaming
        if let Err(e) = validation::validate_chat_request(&request) {
            return Box::pin(futures::stream::once(async { Err(e) }));
        }

        if let Err(e) = validation::check_token_limits(&request) {
            return Box::pin(futures::stream::once(async { Err(e) }));
        }

        // Build the URL for the chat completions endpoint.
        let url = match self.config.base_url.join("chat/completions") {
            Ok(url) => url,
            Err(e) => {
                return Box::pin(futures::stream::once(async move {
                    Err(Error::ApiError {
                        code: 400,
                        message: format!("Invalid URL: {e}"),
                        metadata: None,
                    })
                }));
            }
        };

        request.stream = true;
        let stream = try_stream! {
            // Bound the connect + response-headers phase.
            let response = tokio::time::timeout(
                idle_timeout,
                client
                    .post(url)
                    .headers((*headers).clone())
                    .json(&request)
                    .send(),
            )
            .await
            .map_err(|_| {
                Error::TimeoutError(format!(
                    "Streaming request did not start within {idle_timeout:?}"
                ))
            })?
            .map_err(|e| Error::ApiError {
                code: 500,
                message: format!("Request failed: {e}"),
                metadata: None,
            })?;

            let status = response.status();
            let response = if status.is_success() {
                response
            } else {
                let body_bytes = crate::utils::retry::read_body_with_idle_timeout(
                    response, max_response_bytes, Some(idle_timeout),
                ).await?;
                let body = String::from_utf8_lossy(&body_bytes);
                Err(Error::from_response_text(status.as_u16(), &body))?
            };

            if let Some(size) = response.content_length() {
                if size > max_response_bytes as u64 {
                    Err(Error::ResponseTooLarge(size as usize, max_response_bytes))?;
                }
            }

            // Process the bytes stream as an asynchronous line stream.
            let byte_stream = response.bytes_stream().map_err(std::io::Error::other);
            // Read at most one byte past the budget, even on chunked transfers.
            let byte_limit = (max_response_bytes as u64).saturating_add(1);
            let stream_reader = StreamReader::new(byte_stream).take(byte_limit);
            let mut lines = FramedRead::new(stream_reader, LinesCodec::new_with_max_length(MAX_LINE_LENGTH));

            let mut current_chunk = 0usize;
            let mut saw_done = false;
            let mut current_event: Option<String> = None;

            loop {
                // Idle read timeout: a stalled stream fails instead of hanging,
                // while a healthy long stream keeps going.
                let next = tokio::time::timeout(idle_timeout, lines.next())
                    .await
                    .map_err(|_| {
                        Error::TimeoutError(format!(
                            "No stream data received for {idle_timeout:?}; stream may be stalled"
                        ))
                    })?;
                if lines.get_ref().limit() == 0 {
                    Err(Error::ResponseTooLarge(max_response_bytes.saturating_add(1), max_response_bytes))?;
                }
                let line_result = match next {
                    Some(result) => result,
                    None => break,
                };
                let line = line_result.map_err(|e| Error::StreamingError(format!("Failed to read stream line: {e}")))?;

                // Skip empty lines before incurring chunk budget or backpressure cost
                if line.trim().is_empty() {
                    continue;
                }

                // Safety check: Chunk count limit
                current_chunk += 1;
                if current_chunk > MAX_TOTAL_CHUNKS {
                    Err(Error::StreamingError(format!(
                        "Too many chunks: {current_chunk} (max: {MAX_TOTAL_CHUNKS})"
                    )))?;
                }

                if let Some(event) = line.strip_prefix("event:") {
                    current_event = Some(event.trim().to_string());
                    continue;
                }
                if line.starts_with(':') {
                    // Ignore SSE comment lines (e.g. keep-alive processing notes).
                    continue;
                }

                // SSE `data:` lines, or a bare JSON message (non-SSE format).
                let data_part = match line.strip_prefix("data:") {
                    Some(payload) => payload.trim(),
                    None => line.trim(),
                };
                if data_part == "[DONE]" {
                    saw_done = true;
                    break;
                }

                // Surface error events and error payloads instead of dropping
                // them: a cut-off stream must not look like a complete one.
                let parsed: Option<serde_json::Value> = serde_json::from_str(data_part).ok();
                let provider_error = parsed.as_ref().and_then(|value| value.get("error"));
                if current_event.as_deref() == Some("error") || provider_error.is_some() {
                    Err(stream_error_from_data(data_part, provider_error))?;
                }
                current_event = None;

                match serde_json::from_str::<ChatCompletionChunk>(data_part) {
                    Ok(chunk) => {
                        yield chunk;
                    },
                    Err(e) => {
                        // Unparseable data is a stream error, not a silent skip.
                        Err(Error::StreamingError(create_safe_error_message(
                            &format!("Failed to parse streaming chunk: {e}. Data: {data_part}"),
                            "Streaming chunk parse error",
                        )))?;
                    }
                }
            }

            if !saw_done {
                Err(Error::StreamingError(
                    "Stream ended without a [DONE] marker; output may be truncated".into(),
                ))?;
            }
        };

        Box::pin(stream)
    }
}

/// Build a [`Error::StreamingError`] from an SSE error event payload.
///
/// Handles the documented `{"error": {"message", "code"}}` shape and falls
/// back to a redacted snippet for anything else.
fn stream_error_from_data(payload: &str, provider_error: Option<&serde_json::Value>) -> Error {
    let Some(error) = provider_error else {
        let diagnostic = format!("Unparseable streaming error event: {payload}");
        let message = create_safe_error_message(&diagnostic, "Streaming error event");
        return Error::StreamingError(message);
    };
    let message = error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Unknown streaming error");
    let code = match error.get("code") {
        Some(code) => code.to_string(),
        None => "unknown".to_string(),
    };
    let diagnostic = format!("Provider error during streaming (code {code}): {message}");
    let message = create_safe_error_message(&diagnostic, "Provider error during streaming");
    Error::StreamingError(message)
}

impl ChatApi {
    /// Simple function to complete a chat with a single user message
    pub async fn simple_completion(&self, model: &str, user_message: &str) -> Result<String> {
        let request = ChatCompletionRequest {
            model: model.to_string(),
            messages: vec![Message::text(ChatRole::User, user_message)],
            ..Default::default()
        };

        let response = self.chat_completion(request).await?;

        let choice = response.choices.first().ok_or_else(|| Error::ApiError {
            code: 500,
            message: "API returned no choices".into(),
            metadata: None,
        })?;

        match &choice.message.content {
            MessageContent::Text(content) => Ok(content.clone()),
            MessageContent::Parts(_) => Err(Error::ConfigError(
                "Unexpected multimodal content in simple completion response".into(),
            )),
        }
    }
}
