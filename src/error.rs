use reqwest::Response;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::utils::security::{create_safe_error_message, redact_metadata};

/// OpenRouter API error details
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApiErrorDetails {
    /// Error code (e.g., "insufficient_quota")
    pub code: Option<String>,

    /// HTTP status code
    pub status: Option<u16>,

    /// Provider-specific error details
    pub provider: Option<serde_json::Value>,

    /// Additional error metadata
    pub metadata: Option<serde_json::Value>,
}

/// Centralized error type for the OpenRouter client library.
#[derive(Error, Debug)]
pub enum Error {
    #[error("HTTP error: {0}")]
    HttpError(#[from] reqwest::Error),

    #[error("API error (status {code}): {message}")]
    ApiError {
        code: u16,
        message: String,
        metadata: Option<Value>,
    },

    #[error("Rate limit exceeded: {0}")]
    RateLimitExceeded(String),

    #[error("Invalid configuration: {0}")]
    ConfigError(String),

    #[error("Structured output not supported by the provider/model")]
    StructuredOutputNotSupported,

    #[error("Schema validation error: {0}")]
    SchemaValidationError(String),

    #[error("Validation error: {0}")]
    ValidationError(String),

    #[error("Serialization error: {0}")]
    SerializationError(#[from] serde_json::Error),

    #[error("Model not available: {0}")]
    ModelNotAvailable(String),

    #[error("Missing required credential: {0}")]
    MissingCredential(String),

    #[error("Streaming error: {0}")]
    StreamingError(String),

    #[error("Context length exceeded for model {model}: {message}")]
    ContextLengthExceeded { model: String, message: String },

    #[error("Timeout error: {0}")]
    TimeoutError(String),

    #[error("Response too large: {0} bytes (limit: {1} bytes)")]
    ResponseTooLarge(usize, usize),

    #[error("Resource exhausted: {0}")]
    ResourceExhausted(String),

    #[error("Deserialization error (status {status_code}): {message}")]
    DeserializationError { message: String, status_code: u16 },

    #[error("Unknown error")]
    Unknown,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Original signed JSON-RPC code for an MCP error, independent of HTTP status.
    pub fn rpc_code(&self) -> Option<i64> {
        match self {
            Self::ApiError {
                metadata: Some(metadata),
                ..
            } => metadata.get("rpc_code")?.as_i64(),
            _ => None,
        }
    }

    /// Creates an API error from a given HTTP response.
    ///
    /// The body read is bounded to 10MB (best-effort: an oversized body is
    /// treated as empty for parsing purposes).
    pub async fn from_response(response: Response) -> Self {
        let status = response.status().as_u16();
        let bytes = crate::utils::retry::read_body_bounded(
            response,
            crate::client::DEFAULT_MAX_RESPONSE_BYTES,
        )
        .await
        .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        Self::from_response_text(status, &text)
    }

    /// Creates an API error from status code and response text.
    ///
    /// OpenRouter returns errors as `{"error": {"message", "code", "metadata"}}`.
    /// A 429 always becomes [`Error::RateLimitExceeded`] with the server's
    /// message, whether or not the body parses.
    pub fn from_response_text(status: u16, text: &str) -> Self {
        // Parse the documented nested error envelope. `message` is required;
        // `code` may be a number or a string depending on the endpoint.
        #[derive(Deserialize)]
        struct ErrorEnvelope {
            error: ErrorBody,
        }
        #[derive(Deserialize)]
        struct ErrorBody {
            message: String,
            #[serde(default)]
            code: Option<Value>,
            #[serde(default)]
            metadata: Option<Value>,
        }

        let envelope = serde_json::from_str::<ErrorEnvelope>(text).ok();

        // Handle rate limiting first, so a parseable 429 body still maps to
        // RateLimitExceeded instead of a generic ApiError.
        if status == 429 {
            let message = match &envelope {
                Some(env) => create_safe_error_message(&env.error.message, "Rate limit exceeded"),
                None => create_safe_error_message(text, "Rate limit exceeded"),
            };
            return Error::RateLimitExceeded(message);
        }

        // Structured API error with the server's message and metadata.
        if let Some(env) = envelope {
            return Error::ApiError {
                code: status,
                message: create_safe_error_message(&env.error.message, "API error occurred"),
                metadata: Some(serde_json::json!({
                    "error_code": env.error.code.map(|value| redact_metadata(value, None)),
                    "error_metadata": env.error.metadata.map(|value| redact_metadata(value, None)),
                    "response_text_length": text.len(),
                    "timestamp": chrono::Utc::now().to_rfc3339()
                })),
            };
        }

        Error::ApiError {
            code: status,
            message: create_safe_error_message(text, "API error occurred"),
            metadata: Some(serde_json::json!({
                "response_text_length": text.len(),
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "has_structured_error": false
            })),
        }
    }
}

#[cfg(test)]
mod tests;
