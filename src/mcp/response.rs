//! Bounded MCP response decoding. A matching event completes a request even
//! when the server keeps the underlying event stream open.
use super::types::JsonRpcResponse;
use crate::error::{Error, Result};
use crate::utils::retry::read_body_bounded;
use reqwest::{header::CONTENT_TYPE, Response};
use serde_json::Value;

pub(super) async fn read_rpc(
    mut response: Response,
    expected_id: &str,
    limit: usize,
) -> Result<JsonRpcResponse> {
    let event_stream = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"));
    if !event_stream {
        let bytes = read_body_bounded(response, limit)
            .await
            .map_err(|error| match error {
                Error::ResponseTooLarge(..) => too_large(limit),
                Error::HttpError(error) => Error::HttpError(error.without_url()),
                other => other,
            })?;
        return validate(serde_json::from_slice(&bytes)?, expected_id);
    }

    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(too_large(limit));
    }
    let mut remaining = limit;
    let mut line = Vec::new();
    let mut event = Vec::new();
    let mut after_cr = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::HttpError(error.without_url()))?
    {
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| too_large(limit))?;
        for byte in chunk {
            // Treat CRLF as one delimiter, including across network chunks.
            if byte == b'\n' && after_cr {
                after_cr = false;
                continue;
            }
            after_cr = byte == b'\r';
            if !matches!(byte, b'\n' | b'\r') {
                line.push(byte);
                continue;
            }

            if line.is_empty() && !event.is_empty() {
                let message: Value = serde_json::from_slice(&event)?;
                event.clear();
                // Notifications and unrelated messages can precede the response.
                if message.get("id").and_then(Value::as_str) == Some(expected_id) {
                    return validate(message, expected_id);
                }
            } else if let Some(payload) = line.strip_prefix(b"data:") {
                if !event.is_empty() {
                    event.push(b'\n');
                }
                event.extend_from_slice(payload.strip_prefix(b" ").unwrap_or(payload));
            }
            line.clear();
        }
    }
    Err(Error::StreamingError(
        "MCP SSE stream ended without a response matching the request id".into(),
    ))
}

fn too_large(limit: usize) -> Error {
    Error::ResourceExhausted(format!("Response too large (max: {limit} bytes)"))
}

fn validate(message: Value, expected_id: &str) -> Result<JsonRpcResponse> {
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Error::ConfigError("Expected JSON-RPC version 2.0".into()));
    }
    if message.get("id").and_then(Value::as_str) != Some(expected_id) {
        return Err(Error::ConfigError("JSON-RPC response ID mismatch".into()));
    }
    match (message.get("result"), message.get("error")) {
        (Some(Value::Object(_)), None) | (None, Some(Value::Object(_))) => {}
        _ => {
            return Err(Error::ConfigError(
                "MCP response must contain exactly one result or error object".into(),
            ))
        }
    }
    Ok(serde_json::from_value(message)?)
}
