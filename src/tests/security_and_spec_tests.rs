//! Regression tests for the 5e5dde6 review fixes.
//!
//! Each test names the defect it locks out: key leakage in Debug output,
//! unbounded response reads, wrong provider-preference wire names, ZDR not
//! reaching chat requests, hidden streaming errors, 429 misclassification,
//! base-URL path loss, total-timeout stream cutoff, Retry-After shortening,
//! Referer attribution, and duplicate-billing POST timeout retries.

#[cfg(test)]
mod tests {
    use crate::client::{OpenRouterClient, RetryConfig, Unconfigured};
    use crate::error::Error;
    use crate::tests::test_helpers::TEST_API_KEY;
    use crate::types::chat::{ChatCompletionRequest, ChatRole, Message};
    use crate::utils::retry::execute_with_retry_builder;
    use futures::StreamExt;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

    const CHAT_RESPONSE: &str = r#"{
        "id": "gen-1",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "openai/gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }"#;

    fn chat_request() -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: "openai/gpt-4o".to_string(),
            messages: vec![Message::text(ChatRole::User, "hi")],
            ..Default::default()
        }
    }

    async fn mock_chat_server() -> MockServer {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/api/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(CHAT_RESPONSE))
            .mount(&mock)
            .await;
        mock
    }

    fn client_for(mock: &MockServer) -> OpenRouterClient<crate::client::Ready> {
        OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .with_api_key(TEST_API_KEY)
            .unwrap()
    }

    // === B1: Debug output must not leak the API key =========================

    #[test]
    fn client_debug_does_not_leak_api_key() {
        let client = OpenRouterClient::<Unconfigured>::new()
            .skip_url_configuration()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let debug = format!("{client:?}");
        assert!(
            !debug.contains(TEST_API_KEY),
            "Full client Debug must not contain the API key"
        );
        assert!(!debug.contains(&format!("Bearer {TEST_API_KEY}")));

        // The cached ApiConfig headers are also Debug-printable.
        let api_debug = format!("{:?}", client.chat().unwrap().config);
        assert!(!api_debug.contains(TEST_API_KEY));
    }

    // === B2: max_response_bytes must actually bound reads ===================

    #[tokio::test]
    async fn response_size_limit_is_enforced() {
        let mock = MockServer::start().await;
        let huge = "x".repeat(200 * 1024);
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(huge))
            .mount(&mock)
            .await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .with_max_response_bytes(100)
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let result = client.models().unwrap().list_models(None).await;
        match result {
            Err(Error::ResponseTooLarge(size, limit)) => {
                assert_eq!(limit, 100);
                assert!(size > 100);
            }
            other => panic!("Expected ResponseTooLarge, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn handle_response_text_enforces_limit_without_content_length() {
        use crate::utils::retry::handle_response_text_bounded;

        let mock = MockServer::start().await;
        let huge = "x".repeat(4096);
        Mock::given(matchers::method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(huge)
                    .append_header("Transfer-Encoding", "chunked"),
            )
            .mount(&mock)
            .await;

        let response = reqwest::Client::new().get(mock.uri()).send().await.unwrap();
        let result = handle_response_text_bounded(response, "test", 100).await;
        assert!(
            matches!(result, Err(Error::ResponseTooLarge(_, 100))),
            "Expected ResponseTooLarge, got {result:?}"
        );
    }

    // === B3: provider preferences use spec wire names =======================

    #[test]
    fn provider_preferences_serialize_spec_names() {
        use crate::models::provider_preferences::{DataCollection, ProviderPreferences};

        let prefs = ProviderPreferences::new()
            .with_allow(vec!["openai".to_string()])
            .with_allow_fallbacks(false)
            .with_data_collection(DataCollection::Deny)
            .with_zdr(true);
        let value = serde_json::to_value(&prefs).unwrap();
        assert_eq!(value["only"][0], "openai");
        assert_eq!(value["allow_fallbacks"], false);
        assert_eq!(value["data_collection"], "deny");
        assert_eq!(value["zdr"], true);
        assert!(value.get("allow").is_none());
        assert!(value.get("allowFallbacks").is_none());
        assert!(value.get("dataCollection").is_none());
    }

    #[test]
    fn request_payload_uses_response_format_snake_case() {
        use crate::api::request::RequestBuilder;
        use crate::models::structured::{JsonSchemaConfig, JsonSchemaDefinition};

        let schema = JsonSchemaConfig {
            name: "answer".to_string(),
            strict: true,
            schema: JsonSchemaDefinition {
                schema_type: "object".to_string(),
                properties: serde_json::Map::new(),
                required: None,
                additional_properties: None,
            },
        };
        let payload = RequestBuilder::new("openai/gpt-4o", vec![], json!({}))
            .with_response_schema(schema)
            .build();
        let value = serde_json::to_value(&payload).unwrap();
        assert!(value.get("response_format").is_some());
        assert!(value.get("responseFormat").is_none());
        assert_eq!(value["response_format"]["type"], "json_schema");
    }

    // === B4: with_zdr reaches chat() wire bodies ============================

    #[tokio::test]
    async fn zdr_preferences_reach_chat_request_body() {
        let mock = mock_chat_server().await;
        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .with_zdr()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        client
            .chat()
            .unwrap()
            .chat_completion(chat_request())
            .await
            .unwrap();

        let requests = mock.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["provider"]["zdr"], true);
        assert_eq!(body["provider"]["data_collection"], "deny");
    }

    #[tokio::test]
    async fn zdr_preferences_reach_streaming_request_body() {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string("data: [DONE]\n\n"),
            )
            .mount(&mock)
            .await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .with_zdr()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let chat = client.chat().unwrap();
        let mut stream = chat.chat_completion_stream(chat_request());
        while let Some(item) = stream.next().await {
            item.unwrap();
        }

        let requests = mock.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["provider"]["zdr"], true);
        assert_eq!(body["provider"]["data_collection"], "deny");
        assert_eq!(body["stream"], true);
    }

    #[tokio::test]
    async fn explicit_request_provider_overrides_client_preferences() {
        use crate::models::provider_preferences::ProviderPreferences;

        let mock = mock_chat_server().await;
        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .with_zdr()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let mut request = chat_request();
        request.provider =
            Some(ProviderPreferences::new().with_allow(vec!["anthropic".to_string()]));
        client
            .chat()
            .unwrap()
            .chat_completion(request)
            .await
            .unwrap();

        let requests = mock.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["provider"]["only"][0], "anthropic");
        assert!(body["provider"].get("zdr").is_none());
    }

    // === B5: streaming errors must surface ==================================

    async fn stream_items(
        body: &str,
    ) -> Vec<crate::error::Result<crate::types::chat::ChatCompletionChunk>> {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body.to_string()),
            )
            .mount(&mock)
            .await;
        let client = client_for(&mock);
        let chat = client.chat().unwrap();
        let mut stream = chat.chat_completion_stream(chat_request());
        let mut items = Vec::new();
        while let Some(item) = stream.next().await {
            items.push(item);
        }
        items
    }

    const CHUNK: &str = concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
        "\"model\":\"openai/gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},",
        "\"finish_reason\":null}]}\n\n"
    );

    #[tokio::test]
    async fn stream_error_event_surfaces_as_error() {
        let body = format!(
            "{CHUNK}event: error\ndata: {{\"error\":{{\"message\":\"Provider disconnected\",\"code\":502}}}}\n\ndata: [DONE]\n\n"
        );
        let items = stream_items(&body).await;
        assert_eq!(items.len(), 2, "Expected 1 chunk + 1 error, got {items:?}");
        assert!(items[0].is_ok());
        match &items[1] {
            Err(Error::StreamingError(msg)) => {
                assert!(msg.contains("Provider disconnected"), "got: {msg}");
            }
            other => panic!("Expected StreamingError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stream_error_payload_without_event_line_surfaces() {
        let body = format!(
            "{CHUNK}data: {{\"error\":{{\"message\":\"Upstream failed\",\"code\":\"server_error\"}}}}\n\ndata: [DONE]\n\n"
        );
        let items = stream_items(&body).await;
        assert!(matches!(
            items.last(),
            Some(Err(Error::StreamingError(msg))) if msg.contains("Upstream failed")
        ));
    }

    #[tokio::test]
    async fn stream_malformed_json_surfaces_as_error() {
        let body = format!("{CHUNK}data: {{\"id\": \"broken\"\n\ndata: [DONE]\n\n");
        let items = stream_items(&body).await;
        assert_eq!(items.len(), 2);
        assert!(items[0].is_ok());
        assert!(matches!(items[1], Err(Error::StreamingError(_))));
    }

    #[tokio::test]
    async fn stream_ending_without_done_surfaces_as_error() {
        let items = stream_items(CHUNK).await;
        assert_eq!(items.len(), 2, "Expected 1 chunk + truncation error");
        assert!(items[0].is_ok());
        match &items[1] {
            Err(Error::StreamingError(msg)) => assert!(msg.contains("[DONE]"), "got: {msg}"),
            other => panic!("Expected StreamingError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stream_http_429_maps_to_rate_limit_with_server_message() {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({
                "error": {"message": "Rate limit exceeded", "code": 429}
            })))
            .mount(&mock)
            .await;
        let client = client_for(&mock);
        let chat = client.chat().unwrap();
        let mut stream = chat.chat_completion_stream(chat_request());
        let first = stream.next().await.expect("at least one item");
        match first {
            Err(Error::RateLimitExceeded(msg)) => {
                assert!(msg.contains("Rate limit exceeded"), "got: {msg}");
            }
            other => panic!("Expected RateLimitExceeded, got {other:?}"),
        }
    }

    // === I2: JSON 429 replies become RateLimitExceeded ======================

    #[tokio::test]
    async fn json_429_maps_to_rate_limit_exceeded() {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({
                "error": {
                    "message": "Rate limit exceeded",
                    "code": 429,
                    "metadata": {"retry_after": 1}
                }
            })))
            .mount(&mock)
            .await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .without_retries()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let result = client.chat().unwrap().chat_completion(chat_request()).await;
        match result {
            Err(Error::RateLimitExceeded(msg)) => {
                assert!(msg.contains("Rate limit exceeded"), "got: {msg}");
            }
            other => panic!("Expected RateLimitExceeded, got {other:?}"),
        }
    }

    #[test]
    fn from_response_text_parses_nested_error_envelope() {
        let body = r#"{"error":{"message":"Bad model","code":400,"metadata":{"raw":"x"}}}"#;
        match Error::from_response_text(400, body) {
            Error::ApiError {
                code,
                message,
                metadata,
            } => {
                assert_eq!(code, 400);
                assert!(message.contains("Bad model"), "got: {message}");
                let meta = metadata.unwrap();
                assert_eq!(meta["error_code"], 400);
                assert_eq!(meta["error_metadata"]["raw"], "x");
            }
            other => panic!("Expected ApiError, got {other:?}"),
        }

        // Non-JSON 429 still maps to RateLimitExceeded.
        assert!(matches!(
            Error::from_response_text(429, "slow down"),
            Error::RateLimitExceeded(_)
        ));
    }

    // === I3: base URL without trailing slash ================================

    #[tokio::test]
    async fn base_url_without_trailing_slash_hits_correct_path() {
        let mock = mock_chat_server().await;
        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1", mock.uri()))
            .unwrap()
            .with_api_key(TEST_API_KEY)
            .unwrap();

        assert!(client.config.base_url.as_str().ends_with("/api/v1/"));
        client
            .chat()
            .unwrap()
            .chat_completion(chat_request())
            .await
            .unwrap();

        // The mock only matches /api/v1/chat/completions; a wrong path 404s.
        let requests = mock.received_requests().await.unwrap();
        assert_eq!(requests[0].url.path(), "/api/v1/chat/completions");
    }

    // === I6: app attribution uses HTTP-Referer ==============================

    #[tokio::test]
    async fn app_attribution_sends_http_referer_header() {
        let mock = mock_chat_server().await;
        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(format!("{}/api/v1/", mock.uri()))
            .unwrap()
            .configure(TEST_API_KEY, Some("https://myapp.com"), Some("My App"))
            .unwrap();

        client
            .chat()
            .unwrap()
            .chat_completion(chat_request())
            .await
            .unwrap();

        let requests = mock.received_requests().await.unwrap();
        let headers = &requests[0].headers;
        assert_eq!(
            headers.get("http-referer").unwrap().to_str().unwrap(),
            "https://myapp.com"
        );
        assert_eq!(headers.get("x-title").unwrap().to_str().unwrap(), "My App");
    }

    // === I4 + decision 2: raw TCP helpers for timing-sensitive tests ========

    /// Read a full HTTP request (headers + Content-Length body) from the socket.
    async fn read_full_request(sock: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
        let content_length: usize = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        while buf.len() < header_end + content_length {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Spawn a one-shot HTTP server that trickles SSE chunks with gaps.
    /// Returns the base URL. `stall_after` optionally holds the connection
    /// open without sending anything further.
    async fn spawn_sse_server(
        chunks: Vec<String>,
        gap: Duration,
        stall_after: Option<Duration>,
    ) -> String {
        spawn_stream_server("200 OK", chunks, gap, stall_after).await
    }

    async fn spawn_stream_server(
        status: &'static str,
        chunks: Vec<String>,
        gap: Duration,
        stall_after: Option<Duration>,
    ) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            read_full_request(&mut sock).await;
            sock.write_all(
                format!("HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
            for chunk in chunks {
                sock.write_all(chunk.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
                tokio::time::sleep(gap).await;
            }
            if let Some(stall) = stall_after {
                tokio::time::sleep(stall).await;
            }
        });
        format!("http://{addr}/api/v1/")
    }

    /// Spawn a server that accepts POSTs, counts them, and responds slowly.
    async fn spawn_slow_post_server(
        response_delay: Duration,
        connections: Arc<AtomicUsize>,
    ) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    read_full_request(&mut sock).await;
                    tokio::time::sleep(response_delay).await;
                    let body = CHAT_RESPONSE;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(body.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}/api/v1/")
    }

    #[tokio::test]
    async fn idle_timeout_does_not_cut_off_healthy_stream() {
        // Total stream time (~1.2s) exceeds the 500ms timeout, but each gap
        // (300ms) is under it: a healthy stream must complete.
        let base = spawn_sse_server(
            vec![
                CHUNK.to_string(),
                CHUNK.to_string(),
                CHUNK.to_string(),
                "data: [DONE]\n\n".to_string(),
            ],
            Duration::from_millis(300),
            None,
        )
        .await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(base)
            .unwrap()
            .with_timeout(Duration::from_millis(500))
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let chat = client.chat().unwrap();
        let mut stream = chat.chat_completion_stream(chat_request());
        let mut chunks = 0;
        while let Some(item) = stream.next().await {
            match item {
                Ok(_) => chunks += 1,
                Err(e) => panic!("Healthy stream was cut off: {e:?}"),
            }
        }
        assert_eq!(chunks, 3);
    }

    #[tokio::test]
    async fn stalled_stream_fails_with_idle_timeout() {
        let base = spawn_sse_server(
            vec![CHUNK.to_string()],
            Duration::from_millis(10),
            Some(Duration::from_secs(10)),
        )
        .await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(base)
            .unwrap()
            .with_timeout(Duration::from_millis(300))
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let start = std::time::Instant::now();
        let chat = client.chat().unwrap();
        let mut stream = chat.chat_completion_stream(chat_request());
        let mut last = None;
        while let Some(item) = stream.next().await {
            last = Some(item);
        }
        assert!(
            matches!(last, Some(Err(Error::TimeoutError(_)))),
            "Expected idle TimeoutError, got {last:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn post_timeout_is_not_retried_by_default() {
        let connections = Arc::new(AtomicUsize::new(0));
        let base = spawn_slow_post_server(Duration::from_secs(2), connections.clone()).await;

        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(base)
            .unwrap()
            .with_timeout(Duration::from_millis(300))
            .with_retries(3, 50)
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let result = client.chat().unwrap().chat_completion(chat_request()).await;
        assert!(result.is_err(), "Slow POST should time out");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            connections.load(Ordering::SeqCst),
            1,
            "A timed-out POST may already be billed; it must not be retried by default"
        );
    }

    #[tokio::test]
    async fn post_timeout_retries_when_explicitly_enabled() {
        let connections = Arc::new(AtomicUsize::new(0));
        let base = spawn_slow_post_server(Duration::from_secs(2), connections.clone()).await;

        let retry = RetryConfig::default()
            .with_retry_post_timeouts(true)
            .with_total_timeout(Duration::from_secs(10));
        let client = OpenRouterClient::<Unconfigured>::new()
            .with_base_url(base)
            .unwrap()
            .with_timeout(Duration::from_millis(200))
            .with_retries(2, 50)
            .with_retry_config(retry)
            .with_api_key(TEST_API_KEY)
            .unwrap();

        let result = client.chat().unwrap().chat_completion(chat_request()).await;
        assert!(result.is_err());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            connections.load(Ordering::SeqCst) >= 2,
            "Opt-in should retry timed-out POSTs"
        );
    }

    #[tokio::test]
    async fn get_timeout_is_still_retried() {
        let connections = Arc::new(AtomicUsize::new(0));
        let base = spawn_slow_post_server(Duration::from_secs(2), connections.clone()).await;

        let config = RetryConfig {
            max_retries: 1,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
            retry_on_status_codes: vec![429],
            total_timeout: Duration::from_secs(10),
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let url = format!("{base}models");
        let result =
            execute_with_retry_builder(&config, "get_timeout_retry", || client.get(&url)).await;
        assert!(result.is_err());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            connections.load(Ordering::SeqCst),
            2,
            "GET timeouts are safe to retry"
        );
    }

    // === I5: Retry-After is honored, never shortened ========================

    #[tokio::test]
    async fn retry_after_within_interval_is_honored_exactly() {
        let mock = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
            .up_to_n_times(1)
            .mount(&mock)
            .await;
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&mock)
            .await;

        let config = RetryConfig {
            max_retries: 2,
            initial_backoff_ms: 50,
            max_backoff_ms: 100, // smaller than Retry-After: must NOT shorten it
            retry_on_status_codes: vec![429],
            total_timeout: Duration::from_secs(10),
            max_retry_interval: Duration::from_secs(30),
            retry_post_timeouts: false,
        };
        let client = reqwest::Client::new();
        let start = std::time::Instant::now();
        let result =
            execute_with_retry_builder(&config, "retry_after_honored", || client.get(mock.uri()))
                .await;
        assert!(result.is_ok(), "{result:?}");
        assert!(
            start.elapsed() >= Duration::from_millis(950),
            "Must wait at least the server-requested 1s, got {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn profile_selection_preserves_privacy_in_both_orders() {
        use crate::types::routing::PredefinedModelCoverageProfile::HighestQuality;
        let server = mock_chat_server().await;
        for profile_first in [true, false] {
            let builder = OpenRouterClient::new()
                .with_base_url(format!("{}/api/v1/", server.uri()))
                .unwrap();
            let builder = if profile_first {
                builder
                    .with_model_coverage_profile(HighestQuality)
                    .with_zdr()
            } else {
                builder
                    .with_zdr()
                    .with_model_coverage_profile(HighestQuality)
            };
            let client = builder.with_api_key(TEST_API_KEY).unwrap();
            let payload =
                serde_json::to_value(client.chat_request_builder(vec![]).build()).unwrap();
            assert_eq!(
                payload["provider"],
                json!({"zdr":true,"data_collection":"deny"})
            );
            client
                .chat()
                .unwrap()
                .chat_completion(chat_request())
                .await
                .unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests {
            let body = request.body_json::<Value>().unwrap();
            assert_eq!(
                body["provider"],
                json!({"zdr":true,"data_collection":"deny"})
            );
        }
    }

    #[test]
    fn saved_provider_preferences_keep_restrictions_under_new_names() {
        use crate::models::provider_preferences::ProviderPreferences;
        let prefs: ProviderPreferences = serde_json::from_value(json!({
            "allow":["openai"], "dataCollection":"deny", "allowFallbacks":false, "requireParameters":true
        })).unwrap();
        assert_eq!(
            serde_json::to_value(prefs).unwrap(),
            json!({
                "only":["openai"], "data_collection":"deny", "allow_fallbacks":false, "require_parameters":true
            })
        );
        assert!(serde_json::from_value::<ProviderPreferences>(json!({
            "allow":["openai"],"only":["other"]
        }))
        .is_err());
    }

    #[test]
    fn null_extras_accept_preferences_and_incompatible_extras_fail_closed() {
        use crate::{
            api::request::RequestBuilder, models::provider_preferences::ProviderPreferences,
        };
        let prefs = ProviderPreferences::new().with_zdr(true);
        let payload = RequestBuilder::new("model", vec![], Value::Null)
            .with_provider_preferences(prefs.clone())
            .unwrap()
            .build();
        assert_eq!(
            serde_json::to_value(payload).unwrap()["provider"]["zdr"],
            true
        );
        for extras in [json!(1), json!([]), json!("bad"), json!(true)] {
            let result = RequestBuilder::new("model", vec![], extras)
                .with_provider_preferences(prefs.clone());
            assert!(matches!(result, Err(Error::ConfigError(_))));
        }
    }

    #[test]
    fn nested_error_details_hide_credentials_and_keep_provider_diagnostics() {
        let payload = json!({"error":{"message":format!("invalid {TEST_API_KEY}"),"code":TEST_API_KEY,
            "metadata":{"details":[{"raw":TEST_API_KEY,"sessionId":"opaque-id","API_KEY":"opaque-key","status":400}]}}});
        let error = Error::from_response_text(400, &payload.to_string());
        let debug = format!("{error:?}");
        for marker in [TEST_API_KEY, "opaque-id", "opaque-key"] {
            assert!(!debug.contains(marker));
        }
        let Error::ApiError {
            metadata: Some(metadata),
            ..
        } = error
        else {
            panic!("expected provider error")
        };
        assert_eq!(metadata["error_metadata"]["details"][0]["status"], 400);
    }

    #[tokio::test]
    async fn configured_transport_headers_reach_streaming_chat() {
        let server = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .and(matchers::header("x-client-policy", "present"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-client-policy", "present".parse().unwrap());
        let transport = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let config = crate::client::ClientConfig {
            base_url: server.uri().parse().unwrap(),
            ..Default::default()
        };
        let api = crate::api::chat::ChatApi::new(transport, &config).unwrap();
        assert!(api
            .chat_completion_stream(chat_request())
            .next()
            .await
            .is_none());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn oversized_stream_line_fails_before_parsing() {
        let body = format!(": {}\n\ndata: [DONE]\n\n", "x".repeat(65536));
        let items = stream_items(&body).await;
        assert!(
            matches!(items.as_slice(), [Err(Error::StreamingError(message))] if message.contains("Failed to read stream line"))
        );
    }

    #[tokio::test]
    async fn stream_rejects_line_10001() {
        let body = format!("{}data: [DONE]\n\n", ": keepalive\n".repeat(10_000));
        let items = stream_items(&body).await;
        assert!(
            matches!(items.as_slice(), [Err(Error::StreamingError(message))] if message.contains("Too many chunks: 10001"))
        );
    }

    #[tokio::test]
    async fn streaming_byte_limit_applies_with_and_without_content_length() {
        let body = format!("{CHUNK}data: [DONE]\n\n");
        let server = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body.clone()))
            .mount(&server)
            .await;
        let raw = spawn_sse_server(vec![body.clone()], Duration::ZERO, None).await;
        for url in [server.uri(), raw] {
            let client = OpenRouterClient::new()
                .with_base_url(url)
                .unwrap()
                .with_max_response_bytes(20)
                .with_api_key(TEST_API_KEY)
                .unwrap();
            let items = client
                .chat()
                .unwrap()
                .chat_completion_stream(chat_request())
                .collect::<Vec<_>>()
                .await;
            assert!(
                matches!(items.as_slice(), [Err(Error::ResponseTooLarge(size,20))] if *size>20)
            );
        }
        let client = OpenRouterClient::new()
            .with_base_url(server.uri())
            .unwrap()
            .with_max_response_bytes(body.len())
            .with_api_key(TEST_API_KEY)
            .unwrap();
        let items = client
            .chat()
            .unwrap()
            .chat_completion_stream(chat_request())
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(items.as_slice(), [Ok(_)]));
    }

    #[tokio::test]
    async fn stalled_error_body_obeys_stream_idle_timeout() {
        let url = spawn_stream_server(
            "429 Too Many Requests",
            vec!["{".into()],
            Duration::ZERO,
            Some(Duration::from_secs(5)),
        )
        .await;
        let client = OpenRouterClient::new()
            .with_base_url(url)
            .unwrap()
            .with_timeout(Duration::from_millis(200))
            .with_api_key(TEST_API_KEY)
            .unwrap();
        let api = client.chat().unwrap();
        let mut stream = api.chat_completion_stream(chat_request());
        let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("read stalled");
        assert!(
            matches!(item, Some(Err(Error::TimeoutError(msg))) if msg.contains("response data"))
        );
    }

    #[tokio::test]
    async fn slow_headers_leave_insufficient_retry_budget_and_preserve_body() {
        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .respond_with(
                ResponseTemplate::new(429)
                    .set_delay(Duration::from_millis(300))
                    .insert_header("Retry-After", "1")
                    .set_body_string("retry later"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let config = RetryConfig::default().with_total_timeout(Duration::from_millis(1150));
        let http = reqwest::Client::new();
        let response =
            execute_with_retry_builder(&config, "slow_headers", || http.get(server.uri()))
                .await
                .unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(response.text().await.unwrap(), "retry later");
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn original_two_argument_helpers_retain_their_default_limit() {
        use crate::utils::{handle_response_json, handle_response_text};
        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("42"))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let response = http.get(server.uri()).send().await.unwrap();
        assert_eq!(
            handle_response_json::<u64>(response, "legacy")
                .await
                .unwrap(),
            42
        );
        let response = http.get(server.uri()).send().await.unwrap();
        assert_eq!(
            handle_response_text(response, "legacy").await.unwrap(),
            "42"
        );
        let oversized = "x".repeat(crate::client::DEFAULT_MAX_RESPONSE_BYTES + 1);
        Mock::given(matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(oversized))
            .mount(&server)
            .await;
        for text in [true, false] {
            let response = http.post(server.uri()).send().await.unwrap();
            let result = if text {
                handle_response_text(response, "legacy").await
            } else {
                handle_response_json::<String>(response, "legacy").await
            };
            assert!(matches!(result,Err(Error::ResponseTooLarge(_,limit)) if limit==10*1024*1024));
        }
    }
}
