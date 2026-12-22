//! Retry utilities for HTTP requests with exponential backoff

use crate::client::{RetryConfig, DEFAULT_MAX_RESPONSE_BYTES};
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
    let remaining = || config.total_timeout.saturating_sub(start_time.elapsed());
    let timed_out = || {
        Error::TimeoutError(format!(
            "Retry timeout exceeded for {operation_name}: {:?} limit",
            config.total_timeout
        ))
    };

    loop {
        if remaining().is_zero() {
            return Err(timed_out());
        }
        let builder = request_builder();
        // A timed-out POST may already have been billed. Treat unknown methods as unsafe.
        let safe_method = match builder.try_clone() {
            Some(copy) => copy.build().is_ok_and(|request| request.method().is_safe()),
            None => false,
        };
        let can_retry = retry_count < config.max_retries as usize;
        let budget = remaining();
        if budget.is_zero() {
            return Err(timed_out());
        }
        // Expiring the outer timer exhausts the whole budget, including any backoff.
        let result = timeout(budget, builder.send())
            .await
            .map_err(|_| timed_out())?;
        let server_delay = match result {
            Err(error) => {
                let retry_timeout =
                    error.is_timeout() && (safe_method || config.retry_post_timeouts);
                if !can_retry || !(error.is_connect() || retry_timeout) {
                    return Err(error.into());
                }
                None
            }
            Ok(response) => {
                if !can_retry
                    || !config
                        .retry_on_status_codes
                        .contains(&response.status().as_u16())
                {
                    return Ok(response);
                }
                let delay = parse_retry_after(response.headers());
                let left = remaining();
                if left.is_zero()
                    || delay.is_some_and(|wait| wait > config.max_retry_interval || wait >= left)
                {
                    return Ok(response);
                }
                // Drop the response instead of waiting on a retryable server's stalled body.
                // The caller still gets the intact response when the delay cannot fit.
                delay
            }
        };

        let wait = match server_delay {
            Some(delay) => delay,
            None => {
                let millis =
                    jittered_backoff_ms(backoff_ms, config.max_backoff_ms, &mut rng, remaining());
                backoff_ms = next_backoff(backoff_ms, config.max_backoff_ms);
                Duration::from_millis(millis).min(config.max_retry_interval)
            }
        };
        retry_count += 1;
        #[cfg(feature = "tracing")]
        tracing::debug!(
            operation = operation_name,
            retry_count,
            ?wait,
            "Retrying request"
        );
        sleep(wait).await;
    }
}

/// Preserve the server's full delay until it can be compared with both budgets.
fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let header = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if !header.is_empty() && header.bytes().all(|byte| byte.is_ascii_digit()) {
        // An overflowing numeric delay also means "too long to retry".
        return Some(Duration::from_secs(header.parse().unwrap_or(u64::MAX)));
    }
    let date = httpdate::parse_http_date(header).ok()?;
    Some(date.duration_since(SystemTime::now()).unwrap_or_default())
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
    read_body_with_idle_timeout(response, max_bytes, None).await
}

pub(crate) async fn read_body_with_idle_timeout(
    mut response: Response,
    max_bytes: usize,
    idle_timeout: Option<Duration>,
) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length() {
        if len > max_bytes as u64 {
            return Err(Error::ResponseTooLarge(len as usize, max_bytes));
        }
    }

    let mut body = Vec::new();
    loop {
        let next = match idle_timeout {
            Some(limit) => timeout(limit, response.chunk()).await.map_err(|_| {
                Error::TimeoutError(format!("No response data received for {limit:?}"))
            })??,
            None => response.chunk().await?,
        };
        let Some(chunk) = next else { break };
        if body.len() + chunk.len() > max_bytes {
            return Err(Error::ResponseTooLarge(body.len() + chunk.len(), max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Reads a text response with the default 10 MiB limit.
#[deprecated(note = "Use handle_response_text_bounded(response, operation_name, max_bytes)")]
pub async fn handle_response_text(response: Response, operation_name: &str) -> Result<String> {
    handle_response_text_bounded(response, operation_name, DEFAULT_MAX_RESPONSE_BYTES).await
}

/// Reads a JSON response with the default 10 MiB limit.
#[deprecated(note = "Use handle_response_json_bounded(response, operation_name, max_bytes)")]
pub async fn handle_response_json<T: serde::de::DeserializeOwned>(
    response: Response,
    operation_name: &str,
) -> Result<T> {
    handle_response_json_bounded(response, operation_name, DEFAULT_MAX_RESPONSE_BYTES).await
}

/// Handles HTTP response with consistent error parsing.
/// `max_bytes` bounds the response body read (see `ClientConfig::max_response_bytes`).
pub async fn handle_response_text_bounded(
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
        return Err(Error::from_response_text(status_code, &body));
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
pub async fn handle_response_json_bounded<T: serde::de::DeserializeOwned>(
    response: Response,
    operation_name: &str,
    max_bytes: usize,
) -> Result<T> {
    let status_code = response.status().as_u16();
    let body = handle_response_text_bounded(response, operation_name, max_bytes).await?;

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
        assert_eq!(parse_retry_after(&h), Some(Duration::from_secs(120)));
    }

    #[test]
    fn retry_after_preserves_delays_above_one_hour() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("7200"));
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(7200)));
        let future = SystemTime::now() + Duration::from_secs(7200);
        let date = httpdate::fmt_http_date(future);
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&date).unwrap());
        assert!(parse_retry_after(&headers).unwrap() > Duration::from_secs(7100));
    }

    #[test]
    fn test_parse_retry_after_http_date_future() {
        let mut h = HeaderMap::new();
        let future = SystemTime::now() + Duration::from_secs(5);
        let s = httpdate::fmt_http_date(future);
        h.insert(RETRY_AFTER, HeaderValue::from_str(&s).unwrap());
        let wait = parse_retry_after(&h).unwrap();
        assert!(wait <= Duration::from_secs(5) && !wait.is_zero());
    }

    #[test]
    fn test_parse_retry_after_http_date_past() {
        let mut h = HeaderMap::new();
        let past = SystemTime::now() - Duration::from_secs(5);
        let s = httpdate::fmt_http_date(past);
        h.insert(RETRY_AFTER, HeaderValue::from_str(&s).unwrap());
        assert_eq!(parse_retry_after(&h), Some(Duration::ZERO));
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
