//! MCP client over the Streamable HTTP transport.
//!
//! Implements the Model Context Protocol (MCP) JSON-RPC 2.0 flow:
//! `initialize` → `notifications/initialized` → `tools/list`, `tools/call`,
//! `resources/list`, `resources/read`, `prompts/list`, `prompts/get`.
//!
//! Both `application/json` and `text/event-stream` responses are accepted.
//! Remote servers must use HTTPS (localhost is exempt for development).
//!
//! Limitation: server-initiated requests (sampling, elicitation, roots
//! listing) require the standalone GET SSE channel and are not supported;
//! this client covers the client-initiated request flow.

use std::sync::Arc;
use tokio::sync::Mutex;
use url::Url;

use crate::error::{Error, Result};
use crate::mcp::types::*;
use crate::utils::security::create_safe_error_message;

/// Negotiated session state established by `initialize`.
#[derive(Debug, Clone)]
struct Session {
    capabilities: ServerCapabilities,
    protocol_version: String,
    session_id: Option<String>,
}

/// MCP client for connecting to and interacting with MCP servers.
#[derive(Clone, Debug)]
pub struct MCPClient {
    /// The HTTP client for making requests
    client: reqwest::Client,
    /// The base URL of the MCP server
    server_url: Url,
    /// Session state once initialized
    session: Arc<Mutex<Option<Session>>>,
    /// Client configuration for security and performance
    config: McpConfig,
    /// Semaphore for limiting concurrent requests
    semaphore: Arc<tokio::sync::Semaphore>,
}

impl MCPClient {
    /// Create a new MCP client for the given server URL with default configuration.
    ///
    /// Remote URLs must use HTTPS; `http://` is allowed only for
    /// localhost/127.0.0.1 (or anywhere with the `allow-http` feature).
    pub fn new(server_url: impl AsRef<str>) -> Result<Self> {
        Self::new_with_config(server_url, McpConfig::default())
    }

    /// Create a new MCP client for the given server URL with custom configuration.
    pub fn new_with_config(server_url: impl AsRef<str>, config: McpConfig) -> Result<Self> {
        let server_url = Url::parse(server_url.as_ref())
            .map_err(|e| Error::ConfigError(format!("Invalid server URL: {e}")))?;
        crate::utils::https::enforce_https(&server_url)?;

        let client = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(|e| Error::ConfigError(format!("Failed to create HTTP client: {e}")))?;

        Ok(Self {
            client,
            server_url,
            session: Arc::new(Mutex::new(None)),
            config: config.clone(),
            semaphore: Arc::new(tokio::sync::Semaphore::new(config.max_concurrent_requests)),
        })
    }

    /// Generate a unique request ID
    fn generate_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    /// Initialize the connection to the MCP server.
    ///
    /// Sends `initialize` with the client's protocol version, capabilities,
    /// and identification, validates the server's negotiated version, then
    /// sends the required `notifications/initialized` notification.
    pub async fn initialize(
        &self,
        client_info: Implementation,
        client_capabilities: ClientCapabilities,
    ) -> Result<InitializeResult> {
        let params = InitializeParams {
            protocol_version: MCP_PROTOCOL_VERSION.to_string(),
            capabilities: client_capabilities,
            client_info,
        };
        let (result, headers) = self
            .send_request(
                "initialize",
                Some(serde_json::to_value(&params).map_err(Error::SerializationError)?),
                None,
            )
            .await?;

        let init: InitializeResult =
            serde_json::from_value(result).map_err(Error::SerializationError)?;

        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&init.protocol_version.as_str()) {
            return Err(Error::ConfigError(format!(
                "MCP server negotiated unsupported protocol version '{}'; supported: {:?}",
                init.protocol_version, SUPPORTED_PROTOCOL_VERSIONS
            )));
        }

        let session_id = headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        *self.session.lock().await = Some(Session {
            capabilities: init.capabilities.clone(),
            protocol_version: init.protocol_version.clone(),
            session_id,
        });

        // Required by the spec before any other requests.
        self.send_notification("notifications/initialized", None)
            .await?;

        Ok(init)
    }

    /// List the tools the server exposes (`tools/list`).
    pub async fn list_tools(&self) -> Result<ListToolsResult> {
        self.typed_request("tools/list", serde_json::json!({}))
            .await
    }

    /// Call a tool on the server (`tools/call`).
    pub async fn call_tool(
        &self,
        name: impl Into<String>,
        arguments: Option<serde_json::Value>,
    ) -> Result<CallToolResult> {
        let params = serde_json::json!({
            "name": name.into(),
            "arguments": arguments.unwrap_or_else(|| serde_json::json!({})),
        });
        self.typed_request("tools/call", params).await
    }

    /// List the resources the server exposes (`resources/list`).
    pub async fn list_resources(&self) -> Result<ListResourcesResult> {
        self.typed_request("resources/list", serde_json::json!({}))
            .await
    }

    /// Read a resource from the server (`resources/read`).
    pub async fn read_resource(&self, uri: impl Into<String>) -> Result<ReadResourceResult> {
        let params = serde_json::json!({ "uri": uri.into() });
        self.typed_request("resources/read", params).await
    }

    /// List the prompts the server exposes (`prompts/list`).
    pub async fn list_prompts(&self) -> Result<ListPromptsResult> {
        self.typed_request("prompts/list", serde_json::json!({}))
            .await
    }

    /// Get a prompt from the server (`prompts/get`).
    pub async fn get_prompt(
        &self,
        name: impl Into<String>,
        arguments: Option<serde_json::Value>,
    ) -> Result<GetPromptResult> {
        let mut params = serde_json::json!({ "name": name.into() });
        if let Some(args) = arguments {
            params["arguments"] = args;
        }
        self.typed_request("prompts/get", params).await
    }

    /// Send an arbitrary initialized MCP request (e.g. paginated list calls
    /// with a `cursor`). Returns the raw JSON-RPC `result`.
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let session = self.require_session().await?;
        let (result, _) = self
            .send_request(method, Some(params), Some(&session))
            .await?;
        Ok(result)
    }

    /// Get the server capabilities negotiated during `initialize`.
    pub async fn capabilities(&self) -> Option<ServerCapabilities> {
        self.session
            .lock()
            .await
            .as_ref()
            .map(|s| s.capabilities.clone())
    }

    /// Get the protocol version negotiated during `initialize`.
    pub async fn protocol_version(&self) -> Option<String> {
        self.session
            .lock()
            .await
            .as_ref()
            .map(|s| s.protocol_version.clone())
    }

    async fn require_session(&self) -> Result<Session> {
        self.session
            .lock()
            .await
            .clone()
            .ok_or_else(|| Error::ConfigError("MCP client not initialized".into()))
    }

    async fn typed_request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<T> {
        let result = self.request(method, params).await?;
        serde_json::from_value(result).map_err(Error::SerializationError)
    }

    /// Send a JSON-RPC request and return its `result` plus response headers.
    async fn send_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        session: Option<&Session>,
    ) -> Result<(serde_json::Value, reqwest::header::HeaderMap)> {
        let request_id = Self::generate_id();
        let request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: request_id.clone(),
            method: method.to_string(),
            params,
        };

        let response = self.post_jsonrpc(&request, session).await?;
        let headers = response.headers().clone();
        let rpc = self.parse_rpc_body(response, &request_id).await?;

        if let Some(error) = rpc.error {
            return Err(Error::ApiError {
                code: u16::try_from(error.code).unwrap_or(500),
                message: error.message,
                metadata: error.data,
            });
        }

        match rpc.result {
            Some(result) => Ok((result, headers)),
            None => Err(Error::ConfigError("Response contains no result".into())),
        }
    }

    /// Send a JSON-RPC notification (no id, no result expected).
    async fn send_notification(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<()> {
        #[derive(serde::Serialize)]
        struct Notification<'a> {
            jsonrpc: &'a str,
            method: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            params: Option<serde_json::Value>,
        }
        let notification = Notification {
            jsonrpc: "2.0",
            method,
            params,
        };
        let body = serde_json::to_string(&notification).map_err(Error::SerializationError)?;
        let session = self.session.lock().await.clone();
        let response = self.post_body(&body, session.as_ref()).await?;
        if !response.status().is_success() {
            let status_code = response.status().as_u16();
            let raw_body = self.read_error_body(response).await;
            return Err(Error::ApiError {
                code: status_code,
                message: create_safe_error_message(&raw_body, "MCP server error"),
                metadata: None,
            });
        }
        Ok(())
    }

    async fn post_jsonrpc(
        &self,
        request: &JsonRpcRequest,
        session: Option<&Session>,
    ) -> Result<reqwest::Response> {
        let body = serde_json::to_string(request).map_err(Error::SerializationError)?;
        self.post_body(&body, session).await
    }

    /// POST a JSON-RPC message with size limits, timeouts, and session headers.
    async fn post_body(&self, body: &str, session: Option<&Session>) -> Result<reqwest::Response> {
        // Acquire semaphore permit to limit concurrent requests
        let _permit = self.semaphore.acquire().await.map_err(|_| {
            Error::ResourceExhausted("Too many concurrent MCP requests".to_string())
        })?;

        if body.len() > self.config.max_request_size {
            return Err(Error::ResourceExhausted(format!(
                "Request too large: {} bytes (max: {})",
                body.len(),
                self.config.max_request_size
            )));
        }

        let mut builder = self
            .client
            .post(self.server_url.clone())
            .header("Content-Type", "application/json")
            // Streamable HTTP: accept both JSON and SSE responses.
            .header("Accept", "application/json, text/event-stream")
            .body(body.to_string());

        if let Some(session) = session {
            if let Some(session_id) = &session.session_id {
                builder = builder.header("Mcp-Session-Id", session_id);
            }
            builder = builder.header("MCP-Protocol-Version", session.protocol_version.as_str());
        }

        let response = tokio::time::timeout(self.config.request_timeout, builder.send())
            .await
            .map_err(|_| {
                Error::TimeoutError(format!(
                    "MCP request timeout after {:?}",
                    self.config.request_timeout
                ))
            })?
            .map_err(Error::HttpError)?;

        if !response.status().is_success() {
            let status_code = response.status().as_u16();
            let raw_body = self.read_error_body(response).await;
            return Err(Error::ApiError {
                code: status_code,
                message: create_safe_error_message(&raw_body, "MCP server error"),
                metadata: None,
            });
        }

        Ok(response)
    }

    /// Best-effort bounded read of an error body (never exceeds max_response_size).
    async fn read_error_body(&self, response: reqwest::Response) -> String {
        use futures::StreamExt;
        let mut stream = response.bytes_stream();
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else { break };
            if body.len() + chunk.len() > self.config.max_response_size {
                break;
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8_lossy(&body).into_owned()
    }

    /// Read a bounded response body and parse the JSON-RPC response,
    /// handling both `application/json` and `text/event-stream` payloads.
    async fn parse_rpc_body(
        &self,
        response: reqwest::Response,
        expected_id: &str,
    ) -> Result<JsonRpcResponse> {
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("text/event-stream"));

        // Check response size limit from Content-Length header
        if let Some(content_length) = response.content_length() {
            if content_length > self.config.max_response_size as u64 {
                return Err(Error::ResourceExhausted(format!(
                    "Response too large: {} bytes (max: {})",
                    content_length, self.config.max_response_size
                )));
            }
        }

        // Read body with strict size limit on actual bytes
        use futures::StreamExt;
        let mut stream = response.bytes_stream();
        let mut body_bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(Error::HttpError)?;
            if body_bytes.len() + chunk.len() > self.config.max_response_size {
                return Err(Error::ResourceExhausted(format!(
                    "Response body exceeded maximum size of {} bytes",
                    self.config.max_response_size
                )));
            }
            body_bytes.extend_from_slice(&chunk);
        }

        let body = String::from_utf8(body_bytes)
            .map_err(|e| Error::ConfigError(format!("Invalid UTF-8 in response: {}", e)))?;

        let rpc: JsonRpcResponse = if is_sse {
            // Scan SSE `data:` payloads for the response matching our id.
            let mut found = None;
            for line in body.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                if let Ok(candidate) = serde_json::from_str::<JsonRpcResponse>(data) {
                    if candidate.id.as_ref().and_then(|v| v.as_str()) == Some(expected_id) {
                        found = Some(candidate);
                        break;
                    }
                }
            }
            found.ok_or_else(|| {
                Error::StreamingError(
                    "MCP SSE stream ended without a response matching the request id".into(),
                )
            })?
        } else {
            serde_json::from_str(&body).map_err(Error::SerializationError)?
        };

        // Validate response ID matches request ID.
        let got_id = rpc.id.as_ref().and_then(|v| v.as_str());
        if got_id != Some(expected_id) {
            return Err(Error::ConfigError(format!(
                "JSON-RPC response ID mismatch: expected {}, got {:?}",
                expected_id, rpc.id
            )));
        }

        Ok(rpc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::time::Duration;
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    fn test_config() -> McpConfig {
        McpConfig {
            request_timeout: Duration::from_secs(2),
            max_response_size: 1024,
            max_request_size: 512,
            max_concurrent_requests: 2,
        }
    }

    fn client_info() -> Implementation {
        Implementation::new("test-client", "1.0.0")
    }

    /// Minimal spec-shaped MCP server: echoes request ids, answers the
    /// standard methods, and accepts notifications with 202.
    struct MockMcpServer {
        session_id: Option<String>,
        protocol_version: String,
        delay: Option<Duration>,
        sse: bool,
    }

    impl Default for MockMcpServer {
        fn default() -> Self {
            Self {
                session_id: None,
                protocol_version: MCP_PROTOCOL_VERSION.to_string(),
                delay: None,
                sse: false,
            }
        }
    }

    impl Respond for MockMcpServer {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let method = body["method"].as_str().unwrap_or("");

            // Notifications have no id.
            let Some(id) = body.get("id").cloned() else {
                return ResponseTemplate::new(202);
            };

            let result = match method {
                "initialize" => json!({
                    "protocolVersion": self.protocol_version,
                    "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                    "serverInfo": {"name": "mock-server", "version": "1.0.0"}
                }),
                "tools/list" => json!({
                    "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]
                }),
                "tools/call" => json!({
                    "content": [{"type": "text", "text": "tool output"}],
                    "isError": false
                }),
                "resources/list" => json!({
                    "resources": [{"uri": "file:///doc.txt", "name": "doc.txt"}]
                }),
                "resources/read" => json!({
                    "contents": [{"uri": "file:///doc.txt", "mimeType": "text/plain", "text": "hello"}]
                }),
                "prompts/list" => json!({"prompts": [{"name": "greet"}]}),
                "prompts/get" => json!({
                    "messages": [{"role": "user", "content": {"type": "text", "text": "hi"}}]
                }),
                _ => {
                    return ResponseTemplate::new(200).set_body_json(json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": "Method not found"}
                    }));
                }
            };

            let rpc = json!({"jsonrpc": "2.0", "id": id, "result": result});
            let mut template = if self.sse {
                ResponseTemplate::new(200).set_body_raw(
                    format!("event: message\ndata: {}\n\n", rpc),
                    "text/event-stream",
                )
            } else {
                ResponseTemplate::new(200).set_body_json(rpc)
            };
            if method == "initialize" {
                if let Some(session_id) = &self.session_id {
                    template = template.insert_header("mcp-session-id", session_id.as_str());
                }
            }
            if let Some(delay) = self.delay {
                template = template.set_delay(delay);
            }
            template
        }
    }

    async fn start_mock(server: MockMcpServer) -> MockServer {
        let mock_server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(server)
            .mount(&mock_server)
            .await;
        mock_server
    }

    async fn initialized_client(mock: &MockServer) -> MCPClient {
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        client
            .initialize(client_info(), ClientCapabilities::default())
            .await
            .expect("initialize should succeed");
        client
    }

    async fn request_bodies(mock: &MockServer) -> Vec<Value> {
        mock.received_requests()
            .await
            .expect("requests recorded")
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn initialize_sends_spec_shape_and_initialized_notification() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();

        let init = client
            .initialize(client_info(), ClientCapabilities::default())
            .await
            .unwrap();

        assert_eq!(init.protocol_version, MCP_PROTOCOL_VERSION);
        assert_eq!(init.server_info.name, "mock-server");
        assert!(init.capabilities.supports_tools());

        let bodies = request_bodies(&mock).await;
        assert_eq!(bodies.len(), 2);
        // initialize params carry protocolVersion + clientInfo; the
        // JSON-RPC envelope itself has no protocol_version field.
        assert_eq!(bodies[0]["method"], "initialize");
        assert_eq!(bodies[0]["params"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(bodies[0]["params"]["clientInfo"]["name"], "test-client");
        assert!(bodies[0].get("protocol_version").is_none());
        assert!(bodies[0].get("protocolVersion").is_none());
        // Required notification follows, without an id.
        assert_eq!(bodies[1]["method"], "notifications/initialized");
        assert!(bodies[1].get("id").is_none());
    }

    #[tokio::test]
    async fn call_tool_uses_tools_call_method_and_name_arguments() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = initialized_client(&mock).await;

        let result = client
            .call_tool("echo", Some(json!({"query": "rust"})))
            .await
            .unwrap();
        assert_eq!(result.text_content(), "tool output");
        assert!(!result.is_error());

        let bodies = request_bodies(&mock).await;
        let call = bodies.last().unwrap();
        assert_eq!(call["method"], "tools/call");
        assert_eq!(call["params"]["name"], "echo");
        assert_eq!(call["params"]["arguments"]["query"], "rust");
    }

    #[tokio::test]
    async fn read_resource_uses_resources_read_method_and_uri() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = initialized_client(&mock).await;

        let result = client.read_resource("file:///doc.txt").await.unwrap();
        match &result.contents[0] {
            ResourceContents::Text { uri, text, .. } => {
                assert_eq!(uri, "file:///doc.txt");
                assert_eq!(text, "hello");
            }
            other => panic!("Expected text contents, got {other:?}"),
        }

        let bodies = request_bodies(&mock).await;
        let call = bodies.last().unwrap();
        assert_eq!(call["method"], "resources/read");
        assert_eq!(call["params"]["uri"], "file:///doc.txt");
    }

    #[tokio::test]
    async fn list_methods_use_spec_names() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = initialized_client(&mock).await;

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.tools[0].name, "echo");
        let resources = client.list_resources().await.unwrap();
        assert_eq!(resources.resources[0].uri, "file:///doc.txt");
        let prompts = client.list_prompts().await.unwrap();
        assert_eq!(prompts.prompts[0].name, "greet");
        let prompt = client.get_prompt("greet", None).await.unwrap();
        assert_eq!(prompt.messages.len(), 1);

        let bodies = request_bodies(&mock).await;
        let methods: Vec<&str> = bodies
            .iter()
            .map(|b| b["method"].as_str().unwrap())
            .collect();
        assert!(methods.contains(&"tools/list"));
        assert!(methods.contains(&"resources/list"));
        assert!(methods.contains(&"prompts/list"));
        assert!(methods.contains(&"prompts/get"));
    }

    #[tokio::test]
    async fn session_id_and_protocol_version_headers_propagate() {
        let mock = start_mock(MockMcpServer {
            session_id: Some("session-abc".to_string()),
            ..Default::default()
        })
        .await;
        let client = initialized_client(&mock).await;
        client.list_tools().await.unwrap();

        let requests = mock.received_requests().await.unwrap();
        // Requests after initialize must carry the session and version headers.
        let last = requests.last().unwrap();
        assert_eq!(
            last.headers
                .get("mcp-session-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "session-abc"
        );
        assert_eq!(
            last.headers
                .get("mcp-protocol-version")
                .unwrap()
                .to_str()
                .unwrap(),
            MCP_PROTOCOL_VERSION
        );
    }

    #[tokio::test]
    async fn sse_response_is_parsed() {
        let mock = start_mock(MockMcpServer {
            sse: true,
            ..Default::default()
        })
        .await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        let init = client
            .initialize(client_info(), ClientCapabilities::default())
            .await
            .unwrap();
        assert_eq!(init.server_info.name, "mock-server");
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.tools[0].name, "echo");
    }

    #[tokio::test]
    async fn unsupported_protocol_version_is_rejected() {
        let mock = start_mock(MockMcpServer {
            protocol_version: "1999-01-01".to_string(),
            ..Default::default()
        })
        .await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        let result = client
            .initialize(client_info(), ClientCapabilities::default())
            .await;
        match result {
            Err(Error::ConfigError(msg)) => assert!(msg.contains("unsupported protocol version")),
            other => panic!("Expected ConfigError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn older_supported_protocol_version_is_accepted() {
        let mock = start_mock(MockMcpServer {
            protocol_version: "2025-03-26".to_string(),
            ..Default::default()
        })
        .await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        let init = client
            .initialize(client_info(), ClientCapabilities::default())
            .await
            .unwrap();
        assert_eq!(init.protocol_version, "2025-03-26");
        assert_eq!(
            client.protocol_version().await.as_deref(),
            Some("2025-03-26")
        );
    }

    #[tokio::test]
    async fn jsonrpc_error_is_surfaced() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = initialized_client(&mock).await;
        let result = client.request("no/such/method", json!({})).await;
        match result {
            Err(Error::ApiError { code, message, .. }) => {
                // JSON-RPC codes are negative; they map to 500 when they do
                // not fit the HTTP-style u16 code field.
                assert_eq!(code, 500);
                assert!(message.contains("Method not found"));
            }
            other => panic!("Expected ApiError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn requests_before_initialize_are_rejected() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        let result = client.list_tools().await;
        match result {
            Err(Error::ConfigError(msg)) => assert!(msg.contains("not initialized")),
            other => panic!("Expected ConfigError, got {other:?}"),
        }
    }

    #[tokio::test]
    #[cfg(not(feature = "allow-http"))]
    async fn remote_http_urls_are_rejected() {
        let result = MCPClient::new("http://mcp.example.com/mcp");
        match result {
            Err(Error::ConfigError(msg)) => assert!(msg.contains("HTTPS")),
            other => panic!("Expected ConfigError, got {other:?}"),
        }
        // Localhost stays allowed for development.
        assert!(MCPClient::new("http://localhost:8080/mcp").is_ok());
        assert!(MCPClient::new("http://127.0.0.1:8080/mcp").is_ok());
    }

    #[tokio::test]
    async fn request_timeout_is_enforced() {
        let mock = start_mock(MockMcpServer {
            delay: Some(Duration::from_secs(5)),
            ..Default::default()
        })
        .await;
        let client = MCPClient::new_with_config(
            mock.uri(),
            McpConfig {
                request_timeout: Duration::from_millis(300),
                ..test_config()
            },
        )
        .unwrap();
        let result = client
            .initialize(client_info(), ClientCapabilities::default())
            .await;
        assert!(result.is_err(), "Expected timeout, got {result:?}");
    }

    #[tokio::test]
    async fn response_size_limit_is_enforced() {
        let mock_server = MockServer::start().await;
        let large = "x".repeat(2048);
        struct BigEcho(Value);
        impl Respond for BigEcho {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                if body.get("id").is_none() {
                    return ResponseTemplate::new(202);
                }
                ResponseTemplate::new(200).set_body_json(json!({
                    "jsonrpc": "2.0", "id": body["id"], "result": {"data": self.0}
                }))
            }
        }
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(BigEcho(json!(large)))
            .mount(&mock_server)
            .await;

        let client = MCPClient::new_with_config(mock_server.uri(), test_config()).unwrap();
        let result = client
            .initialize(client_info(), ClientCapabilities::default())
            .await;
        match result {
            Err(Error::ResourceExhausted(msg)) => assert!(msg.contains("too large")),
            other => panic!("Expected ResourceExhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn request_size_limit_is_enforced() {
        let mock = start_mock(MockMcpServer::default()).await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();
        // A huge prompt name exceeds the 512B request limit.
        let result = client
            .initialize(
                Implementation::new("x".repeat(600), "1.0.0"),
                ClientCapabilities::default(),
            )
            .await;
        match result {
            Err(Error::ResourceExhausted(msg)) => assert!(msg.contains("Request too large")),
            other => panic!("Expected ResourceExhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn concurrent_requests_are_bounded() {
        let mock = start_mock(MockMcpServer {
            delay: Some(Duration::from_millis(300)),
            ..Default::default()
        })
        .await;
        let client = MCPClient::new_with_config(mock.uri(), test_config()).unwrap();

        let start = std::time::Instant::now();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let client = client.clone();
                tokio::spawn(async move {
                    client
                        .initialize(client_info(), ClientCapabilities::default())
                        .await
                })
            })
            .collect();
        let results: Vec<_> = futures::future::join_all(handles).await;
        let elapsed = start.elapsed();

        let successes = results.iter().filter(|r| matches!(r, Ok(Ok(_)))).count();
        assert_eq!(successes, 4, "All initializes should succeed: {results:?}");
        // Concurrency 2 with 300ms per request: at least 2 batches.
        assert!(
            elapsed >= Duration::from_millis(500),
            "Semaphore may not be limiting: {elapsed:?}"
        );
    }
}
