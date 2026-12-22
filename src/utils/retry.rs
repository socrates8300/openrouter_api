//! Retry utilities for HTTP requests with exponential backoff

use crate::client::RetryConfig;
use crate::error::{Error, Result};
use fastrand::Rng;
use reqwest::{
    header::{HeaderMap, RETRY_AFTER},
    RequestBuilder, Response,
};
use std::time::{Duration, Instant, SystemTime};
use tokio::time::{sleep, timeout};

/// Operation names for retry logging and error context
pub mod operations {
    pub const TEXT_COMPLETION: &str = "text_completion";
    pub const WEB_SEARCH: &str = "web_search";
    pub const LIST_MODELS: &str = "list_models";
    pub const GET_BALANCE: &str = "get_balance";
    pub const GET_ACTIVITY: &str = "get_activity";
    pub const GET_PROVIDERS: &str = "get_providers";
    pub const GET_GENERATION: &str = "get_generation";
    pub const STRUCTURED_GENERATE: &str = "structured_generate";
    pub const CHAT_COMPLETION: &str = "chat_completion";
    pub const GET_KEY_INFO: &str = "get_key_info";
    pub const GET_EMBEDDINGS: &str = "get_embeddings";
}

/// Cap for draining retryable error bodies (they are discarded, not parsed).
const RETRY_BODY_DRAIN_LIMIT: usize = 1024 * 1024;

/// Executes an HTTP request with retry logic using a closure for request building
///
/// This version recreates the request for each retry attempt, avoiding request builder consumption.
/// Retries are performed on selected HTTP status codes **and** transient network errors/timeouts.
pub async fn execute_with_retry_builder<F>(
    config: &RetryConfig,
    operation_name: &str,
    mut request_builder: F,
) -> Result<Response>
where
    F: FnMut() -> RequestBuilder,
{
    let mut retry_count = 0usize;
    let mut backoff_ms = config.initial_backoff_ms;
    let mut rng = Rng::new();
    let start_time = Instant::now();

    loop {
        // Remaining time against the overall cap.
        let remaining = config.total_timeout.saturating_sub(start_time.elapsed());
        if remaining.is_zero() {
            return Err(Error::TimeoutError(format!(
                "Retry timeout exceeded for {}: {}ms limit",
                operation_name,
                config.total_timeout.as_millis()
            )));
        }

        // Rebuild the request and inspect its method: a timed-out
        // non-idempotent request (POST) may already have been processed and
        // billed by the server, so it is not retried by default.
        let builder = request_builder();
        let method = builder
            .try_clone()
            .and_then(|b| b.build().ok())
            .map(|r| r.method().clone());
        let timeout_retryable = match &method {
            Some(m) => m.is_safe() || config.retry_post_timeouts,
            // Body could not be cloned for inspection: assume non-idempotent.
            None => config.retry_post_timeouts,
        };

        // We use the remaining time as the timeout for this attempt
        match timeout(remaining, builder.send()).await {
            // Outer timeout (this single attempt took too long relative to global timeout)
            Err(_) => {
                if timeout_retryable && retry_count < config.max_retries as usize {
                    retry_count += 1;

                    // Wait with jitter, but never sleep past the remaining overall time.
                    let sleep_ms =
                        jittered_backoff_ms(backoff_ms, config.max_backoff_ms, &mut rng, remaining);
                    sleep(Duration::from_millis(sleep_ms)).await;

                    // Exponential step for next time.
                    backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
                    continue;
                } else {
                    return Err(Error::TimeoutError(format!(
                        "Request timeout for {} after {:?}{}",
                        operation_name,
                        config.total_timeout,
                        if timeout_retryable {
                            ""
                        } else {
                            " (not retried: a timed-out non-idempotent request may already have been processed; set RetryConfig::retry_post_timeouts to override)"
                        }
                    )));
                }
            }

            // The send completed; now check whether it succeeded or failed with a network error.
            Ok(Err(e)) => {
                // Connection failures mean the request was never sent, so they
                // are safe to retry for any method. Timeouts follow the
                // idempotency policy above.
                let retryable = e.is_connect() || (e.is_timeout() && timeout_retryable);
                if retryable && retry_count < config.max_retries as usize {
                    retry_count += 1;

                    let sleep_ms =
                        jittered_backoff_ms(backoff_ms, config.max_backoff_ms, &mut rng, remaining);
                    sleep(Duration::from_millis(sleep_ms)).await;

                    backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
                    continue;
                }

                // Non-retryable or out of retries.
                return Err(e.into());
            }

            Ok(Ok(response)) => {
                let status = response.status();
                let status_code = status.as_u16();

                // HTTP status-based retries.
                if config.retry_on_status_codes.contains(&status_code)
                    && retry_count < config.max_retries as usize
                {
                    // Parse Retry-After (delta-seconds or HTTP date), capped to 1 hour.
                    let retry_after_ms = parse_retry_after_ms(response.headers());

                    // Never retry earlier than the server asked. If Retry-After
                    // exceeds max_retry_interval or the remaining overall time,
                    // return the response to the caller instead of sleeping
                    // less than requested.
                    if let Some(ra) = retry_after_ms {
                        let cap_ms = config.max_retry_interval.as_millis() as u64;
                        let remaining_ms = remaining.as_millis() as u64;
                        if ra > cap_ms || ra > remaining_ms {
                            return Ok(response);
                        }
                    }

                    retry_count += 1;

                    // Drain the body (bounded) to free the connection for reuse.
                    if let Err(e) = read_body_bounded(response, RETRY_BODY_DRAIN_LIMIT).await {
                        #[cfg(feature = "tracing")]
                        tracing::warn!(
                            operation = operation_name,
                            error = %e,
                            "Failed to consume response body during retry"
                        );
                        #[cfg(not(feature = "tracing"))]
                        eprintln!(
                            "Warning: Failed to consume response body during retry for {}: {}",
                            operation_name, e
                        );
                        // Continue anyway since we're retrying
                    }

                    // Decide sleep time: honor Retry-After exactly (no
                    // downward jitter), else exponential backoff with jitter.
                    let sleep_ms = match retry_after_ms {
                        Some(ra) => ra,
                        None => jittered_backoff_ms(
                            backoff_ms,
                            config.max_backoff_ms,
                            &mut rng,
                            remaining,
                        ),
                    };

                    sleep(Duration::from_millis(sleep_ms)).await;

                    // Only grow exponential backoff if we didn't use Retry-After.
                    if retry_after_ms.is_none() {
                        backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
                    }
                    continue;
                }

                // Either success, or a non-retryable status (return as-is).
                return Ok(response);
            }
        }
    }
}

/// Robust Retry-After parsing with single assignment and 1h cap.
/// Supports both `delta-seconds` and RFC 1123 HTTP-date.
fn parse_retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    const MAX_SECONDS: u64 = 3600; // 1 hour cap

    let value = headers.get(RETRY_AFTER)?;
    let s = value.to_str().ok()?.trim();

    // 1) delta-seconds
    if let Ok(seconds) = s.parse::<u64>() {
        return Some(seconds.min(MAX_SECONDS) * 1000);
    }

    // 2) HTTP date
    if let Ok(http_date) = httpdate::parse_http_date(s) {
        let now = SystemTime::now();
        let dur = match http_date.duration_since(now) {
            Ok(d) => d,
            Err(_) => Duration::ZERO, // Past date → treat as 0
        };
        return Some(dur.min(Duration::from_secs(MAX_SECONDS)).as_millis() as u64);
    }

    None
}

/// Jittered backoff capped by both config.max_backoff_ms and remaining overall time.
/// Also safety-caps any single sleep to ≤5 minutes.
fn jittered_backoff_ms(
    base_ms: u64,
    max_backoff_ms: u64,
    rng: &mut Rng,
    remaining_overall: Duration,
) -> u64 {
    // Safety cap: never exceed 5 minutes for any single sleep.
    let safe_base = base_ms.min(300_000);

    // Respect configured max_backoff.
    let capped = safe_base.min(max_backoff_ms);

    // Jitter in [0.75, 1.25]
    let jitter = rng.f64() * 0.5 + 0.75;
    let jittered = (capped as f64 * jitter) as u64;

    // Never sleep longer than remaining overall time (minus a tiny buffer).
    let remaining_ms = remaining_overall.as_millis().saturating_sub(25) as u64;
    jittered.min(remaining_ms)
}

/// Next exponential backoff step with both config and safety cap.
fn next_backoff(current_ms: u64, max_backoff_ms: u64) -> u64 {
    let doubled = current_ms.saturating_mul(2);
    doubled.min(max_backoff_ms).min(300_000) // ≤ 5 minutes
}

/// Read a response body with a hard byte limit.
///
/// Checks `Content-Length` first, then enforces the limit on the actual bytes
/// read, so a missing or understated header cannot bypass it.
pub(crate) async fn read_body_bounded(response: Response, max_bytes: usize) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length() {
        if len > max_bytes as u64 {
            return Err(Error::ResponseTooLarge(len as usize, max_bytes));
        }
    }

    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > max_bytes {
            return Err(Error::ResponseTooLarge(body.len() + chunk.len(), max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Handles HTTP response with consistent error parsing.
/// `max_bytes` bounds the response body read (see `ClientConfig::max_response_bytes`).
pub async fn handle_response_text(
    response: Response,
    operation_name: &str,
    max_bytes: usize,
) -> Result<String> {
    let status = response.status();
    let status_code = status.as_u16();
    let body_bytes = read_body_bounded(response, max_bytes).await?;
    let body = String::from_utf8(body_bytes).map_err(|e| Error::ApiError {
        code: status_code,
        message: format!("Invalid UTF-8 in response body for {operation_name}: {e}"),
        metadata: None,
    })?;

    if !status.is_success() {
        // Avoid `?` inside `Err(...)` which could bubble an internal parse failure
        // instead of returning a best-effort API error. Fall back gracefully.
        let err = Error::from_response_text(status_code, &body);
        return Err(err);
    }

    if body.trim().is_empty() {
        return Err(Error::ApiError {
            code: status_code,
            message: format!("Empty response body for {}", operation_name),
            metadata: None,
        });
    }

    Ok(body)
}

/// Handles HTTP response with JSON deserialization.
/// `max_bytes` bounds the response body read (see `ClientConfig::max_response_bytes`).
pub async fn handle_response_json<T: serde::de::DeserializeOwned>(
    response: Response,
    operation_name: &str,
    max_bytes: usize,
) -> Result<T> {
    let status = response.status();
    let status_code = status.as_u16();
    let body_bytes = read_body_bounded(response, max_bytes).await?;
    let body = String::from_utf8(body_bytes).map_err(|e| Error::ApiError {
        code: status_code,
        message: format!("Invalid UTF-8 in response body for {operation_name}: {e}"),
        metadata: None,
    })?;

    if !status.is_success() {
        let err = Error::from_response_text(status_code, &body);
        return Err(err);
    }

    if body.trim().is_empty() {
        return Err(Error::ApiError {
            code: status_code,
            message: format!("Empty response body for {}", operation_name),
            metadata: None,
        });
    }

    // Decode JSON with a safe error message.
    serde_json::from_str::<T>(&body).map_err(|e| Error::DeserializationError {
        status_code,
        message: crate::utils::security::create_safe_error_message(
            &format!(
                "Failed to decode JSON response for {}: {}. Body (elided) was: {}",
                operation_name,
                e,
                elide(&body, 2_000)
            ),
            &format!("{} JSON parsing error", operation_name),
        ),
    })
}

/// Small helper to keep logs/errors short but useful.
fn elide(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        // Walk back from `max` to find a valid char boundary (avoids panicking on multi-byte UTF-8)
        let mut end = max;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}… ({} bytes total)", &s[..end], s.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::RetryConfig;
    use reqwest::header::HeaderValue;

    #[test]
    fn test_retry_config_default() {
        let config = RetryConfig::default();
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.initial_backoff_ms, 500);
        assert_eq!(config.max_backoff_ms, 10000);
        assert!(config.retry_on_status_codes.contains(&429));
        assert!(config.retry_on_status_codes.contains(&500));
    }

    #[test]
    fn test_exponential_backoff_calculation() {
        let config = RetryConfig::default();
        let mut backoff_ms = config.initial_backoff_ms;

        assert_eq!(backoff_ms, 500);

        backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
        assert_eq!(backoff_ms, 1000);

        backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
        assert_eq!(backoff_ms, 2000);

        for _ in 0..10 {
            backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
        }
        assert_eq!(backoff_ms, config.max_backoff_ms.min(300_000));
    }

    #[test]
    fn test_parse_retry_after_delta_seconds() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(parse_retry_after_ms(&h), Some(120_000));
    }

    #[test]
    fn test_parse_retry_after_http_date_future() {
        let mut h = HeaderMap::new();
        let future = SystemTime::now() + Duration::from_secs(5);
        let s = httpdate::fmt_http_date(future);
        h.insert(RETRY_AFTER, HeaderValue::from_str(&s).unwrap());
        let ms = parse_retry_after_ms(&h).unwrap();
        assert!(ms <= 5000 && ms > 0);
    }

    #[test]
    fn test_parse_retry_after_http_date_past() {
        let mut h = HeaderMap::new();
        let past = SystemTime::now() - Duration::from_secs(5);
        let s = httpdate::fmt_http_date(past);
        h.insert(RETRY_AFTER, HeaderValue::from_str(&s).unwrap());
        assert_eq!(parse_retry_after_ms(&h), Some(0));
    }

    #[tokio::test]
    async fn test_retry_config_status_codes() {
        let config = RetryConfig::default();

        assert!(config.retry_on_status_codes.contains(&429)); // Rate limited
        assert!(config.retry_on_status_codes.contains(&500)); // Internal server error
        assert!(config.retry_on_status_codes.contains(&502)); // Bad gateway
        assert!(config.retry_on_status_codes.contains(&503)); // Service unavailable
        assert!(config.retry_on_status_codes.contains(&504)); // Gateway timeout

        assert!(!config.retry_on_status_codes.contains(&200));
        assert!(!config.retry_on_status_codes.contains(&201));

        assert!(!config.retry_on_status_codes.contains(&400));
        assert!(!config.retry_on_status_codes.contains(&401));
        assert!(!config.retry_on_status_codes.contains(&404));
    }

    #[tokio::test]
    async fn test_retry_config_new_fields() {
        use std::time::Duration;

        let config = RetryConfig::default();

        // Test new default values
        assert_eq!(config.total_timeout, Duration::from_secs(120));

        // Test builder methods
        let custom_config = config.with_total_timeout(Duration::from_secs(300));

        assert_eq!(custom_config.total_timeout, Duration::from_secs(300));
    }

    #[tokio::test]
    async fn test_total_timeout_enforcement() {
        // Create a client that always times out by using an invalid URL
        let config = RetryConfig {
            max_retries: 3,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
            retry_on_status_codes: vec![429, 500, 502, 503, 504],
            total_timeout: Duration::from_millis(200), // Very short timeout
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };

        let client = reqwest::Client::new();
        let result = execute_with_retry_builder(&config, "test_timeout", || {
            // Use an invalid URL that will cause immediate timeout/network error
            client.get("http://192.0.2.1:99999") // Invalid IP and port
        })
        .await;

        // Should fail due to timeout or network errors
        assert!(result.is_err());
        let error = result.unwrap_err();
        match &error {
            Error::TimeoutError(msg) => {
                // This is the expected outcome - timeout exceeded
                assert!(
                    msg.contains("timeout") || msg.contains("Timeout"),
                    "Expected timeout message, got: {}",
                    msg
                );
            }
            Error::HttpError(_) => {
                // Network errors are also acceptable - they should trigger timeout logic
            }
            _ => panic!("Expected timeout or network error, got: {:?}", error),
        }
    }

    #[tokio::test]
    async fn test_individual_retry_capping() {
        use reqwest::StatusCode;
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        // Mock server that always returns 500
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(StatusCode::INTERNAL_SERVER_ERROR))
            .mount(&mock_server)
            .await;

        let config = RetryConfig {
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 5000, // High max backoff
            retry_on_status_codes: vec![500],
            total_timeout: Duration::from_secs(10), // Generous timeout
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };

        let start_time = std::time::Instant::now();
        let client = reqwest::Client::new();
        let result =
            execute_with_retry_builder(&config, "test_capping", || client.get(mock_server.uri()))
                .await;
        let elapsed = start_time.elapsed();

        // Test the retry behavior - should return the final response after max retries
        match result {
            Ok(response) => {
                // After max retries, should return the last response (500 in this case)
                assert_eq!(response.status().as_u16(), 500);
            }
            Err(error) => {
                match &error {
                    Error::ApiError {
                        code: _,
                        message: _,
                        metadata: _,
                    } => {} // Expected - server returns 500 after retries
                    Error::TimeoutError(_) => {
                        // If we get timeout instead, that's also acceptable
                    }
                    _ => panic!("Expected API error or timeout, got: {:?}", error),
                }
            }
        }

        // Should not take longer than expected due to retry interval capping
        // 1 initial attempt + 3 retries, each capped at 300ms = ~900ms max for waits
        assert!(
            elapsed < Duration::from_millis(1500),
            "Took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn test_concurrent_retry_limits() {
        use reqwest::StatusCode;
        use std::sync::Arc;
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        // Mock server that returns 500 for first request, 200 for others
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(StatusCode::INTERNAL_SERVER_ERROR))
            .up_to_n_times(1)
            .mount(&mock_server)
            .await;

        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(StatusCode::OK))
            .mount(&mock_server)
            .await;

        let config = RetryConfig {
            max_retries: 2,
            initial_backoff_ms: 50,
            max_backoff_ms: 200,
            retry_on_status_codes: vec![500],
            total_timeout: Duration::from_secs(5),
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };

        let config = Arc::new(config);
        let server_url = mock_server.uri();

        // Launch multiple concurrent requests
        let handles: Vec<_> = (0..5)
            .map(|_| {
                let config = config.clone();
                let url = server_url.clone();
                tokio::spawn(async move {
                    let client = reqwest::Client::new();
                    execute_with_retry_builder(&config, "concurrent_test", || client.get(&url))
                        .await
                })
            })
            .collect();

        let results: Vec<_> = futures::future::join_all(handles).await;

        // All should eventually succeed (after retries)
        let mut successes = 0;
        let mut failures = 0;

        for result in results {
            match result {
                Ok(Ok(_)) => successes += 1,
                Ok(Err(_)) => failures += 1,
                Err(_) => failures += 1, // Join error
            }
        }

        // Most should succeed
        assert!(
            successes >= 3,
            "Expected at least 3 successes, got {}",
            successes
        );
        assert_eq!(failures, 0, "Expected no failures, got {}", failures);
    }

    #[tokio::test]
    async fn test_retry_performance_impact() {
        use reqwest::StatusCode;
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        // Mock server that succeeds immediately
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(StatusCode::OK))
            .mount(&mock_server)
            .await;

        let config = RetryConfig::default();

        let start_time = std::time::Instant::now();
        let client = reqwest::Client::new();
        let result = execute_with_retry_builder(&config, "performance_test", || {
            client.get(mock_server.uri())
        })
        .await;
        let elapsed = start_time.elapsed();

        // Should succeed quickly
        assert!(result.is_ok());

        // Should take minimal time (no retries needed)
        assert!(
            elapsed < Duration::from_millis(100),
            "Took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn test_backoff_jitter_variation() {
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;

        // Mock server that always returns 429
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&mock_server)
            .await;

        let config = RetryConfig {
            max_retries: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 200,
            retry_on_status_codes: vec![429],
            total_timeout: Duration::from_secs(5),
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };

        let start_time = std::time::Instant::now();
        let client = reqwest::Client::new();
        let result =
            execute_with_retry_builder(&config, "jitter_test", || client.get(mock_server.uri()))
                .await;
        let elapsed = start_time.elapsed();

        // Test the retry behavior - should return the final response after max retries
        match result {
            Ok(response) => {
                // After max retries, should return the last response (429 in this case)
                assert_eq!(response.status().as_u16(), 429);
            }
            Err(error) => {
                match &error {
                    Error::ApiError {
                        code: _,
                        message: _,
                        metadata: _,
                    } => {} // Expected - server returns 429 after retries
                    Error::TimeoutError(_) => {
                        // If we get timeout instead, that's also acceptable
                    }
                    _ => panic!("Expected API error or timeout, got: {:?}", error),
                }
            }
        }

        // Total time should be reasonable with jitter (capped at 150ms each retry)
        // 3 retries at ~150ms each = ~450ms total for waits
        assert!(
            elapsed > Duration::from_millis(300),
            "Too fast, likely no retries: {:?}",
            elapsed
        );
        assert!(
            elapsed < Duration::from_millis(1000),
            "Too slow, possible issue: {:?}",
            elapsed
        );
    }
}
