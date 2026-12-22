//! MCP transport contracts exercised at the network boundary.
use crate::mcp_types::{
    ClientCapabilities, Implementation, McpConfig, RootsCapability, MCP_PROTOCOL_VERSION,
};
use crate::tests::test_helpers::TEST_API_KEY;
use crate::{Error, MCPClient};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use wiremock::{matchers, Mock, MockServer, Request, ResponseTemplate};

const SESSION: &str = "first-session-marker";

fn initialization(id: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{
        "protocolVersion":MCP_PROTOCOL_VERSION, "serverInfo":{"name":"mock","version":"1"},
        "capabilities":{"tools":{}}
    }})
}

async fn initialize(client: &MCPClient) -> crate::Result<()> {
    client
        .initialize(
            Implementation::new("test", "1"),
            ClientCapabilities::default(),
        )
        .await?;
    Ok(())
}

async fn server_with(
    respond: impl Fn(&Request, &Value) -> ResponseTemplate + Send + Sync + 'static,
) -> MockServer {
    let server = MockServer::start().await;
    let sessions = AtomicUsize::new(0);
    Mock::given(matchers::method("POST"))
        .respond_with(move |request: &Request| {
            let message = request.body_json::<Value>().unwrap();
            if message["method"] == "initialize" {
                let session = if sessions.fetch_add(1, Ordering::SeqCst) == 0 {
                    SESSION
                } else {
                    "renewed"
                };
                return ResponseTemplate::new(200)
                    .insert_header("mcp-session-id", session)
                    .set_body_json(initialization(&message["id"]));
            }
            respond(request, &message)
        })
        .mount(&server)
        .await;
    server
}

async fn connected(server: &MockServer) -> MCPClient {
    let client = MCPClient::new(server.uri()).unwrap();
    initialize(&client).await.unwrap();
    client
}

#[test]
fn roots_use_list_changed_wire_name() {
    let roots = RootsCapability {
        list_changed: Some(false),
    };
    assert_eq!(
        serde_json::to_value(roots).unwrap(),
        json!({"listChanged":false})
    );
}

#[test]
fn invalid_concurrency_limits_fail_during_construction() {
    for limit in [0, usize::MAX] {
        let result = MCPClient::new_with_config(
            "http://localhost/mcp",
            McpConfig {
                max_concurrent_requests: limit,
                ..Default::default()
            },
        );
        assert!(matches!(result, Err(Error::ConfigError(_))));
    }
}

#[tokio::test]
async fn rejected_notification_leaves_no_usable_session() {
    let server = server_with(|_, _| ResponseTemplate::new(500)).await;
    let client = MCPClient::new(server.uri()).unwrap();
    assert!(matches!(
        initialize(&client).await,
        Err(Error::ApiError { code: 500, .. })
    ));
    assert_eq!(client.protocol_version().await, None);
    assert!(client.capabilities().await.is_none());
    assert!(matches!(
        client.list_tools().await,
        Err(Error::ConfigError(_))
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn redirects_never_forward_tool_arguments_or_session_headers() {
    let sink = MockServer::start().await;
    let dest = sink.uri();
    let server = server_with(move |_, msg| {
        if msg["method"] == "notifications/initialized" {
            return ResponseTemplate::new(202);
        }
        ResponseTemplate::new(307).insert_header("location", dest.as_str())
    })
    .await;
    let client = connected(&server).await;
    let result = client
        .call_tool("echo", Some(json!({"query":"private"})))
        .await;
    assert!(matches!(result, Err(Error::ApiError { code: 307, .. })));
    assert_eq!(sink.received_requests().await.unwrap().len(), 0);
    assert!(!format!("{client:?}").contains(SESSION));
}

#[tokio::test]
async fn expired_session_reinitializes_once_and_replays_only_list_requests() {
    for tool_call in [true, false] {
        let server = server_with(|request, msg| {
            if msg["method"] == "notifications/initialized" {
                return ResponseTemplate::new(202);
            }
            if request.headers["mcp-session-id"] == SESSION {
                return ResponseTemplate::new(404);
            }
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[]}}))
        })
        .await;
        let client = connected(&server).await;
        if tool_call {
            let result = client.call_tool("write", None).await;
            assert!(matches!(result, Err(Error::ApiError { code: 404, .. })));
        }
        assert!(client.list_tools().await.unwrap().tools.is_empty());
        let requests = server.received_requests().await.unwrap();
        let methods: Vec<Value> = requests
            .iter()
            .map(|r| r.body_json::<Value>().unwrap()["method"].clone())
            .collect();
        let original = if tool_call {
            "tools/call"
        } else {
            "tools/list"
        };
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                original,
                "initialize",
                "notifications/initialized",
                "tools/list"
            ]
        );
        assert!(!requests[3].headers.contains_key("mcp-session-id"));
        assert_eq!(requests[4].headers["mcp-session-id"], "renewed");
        assert_eq!(requests[5].headers["mcp-session-id"], "renewed");
        assert_eq!(
            requests[0].body_json::<Value>().unwrap()["params"],
            requests[3].body_json::<Value>().unwrap()["params"]
        );
    }
}

#[tokio::test]
async fn protocol_errors_keep_the_signed_code_and_hide_credentials() {
    let server = server_with(|_, msg| {
        if msg["method"] == "notifications/initialized" {
            return ResponseTemplate::new(202);
        }
        ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":msg["id"],
            "error":{"code":-32601,"message":format!("unknown {TEST_API_KEY} in {SESSION}"),
            "data":{"raw":TEST_API_KEY,"token":"opaque-value","echo":SESSION,"detail":"unknown tool"}}}))
    })
    .await;
    let client = connected(&server).await;
    let error = client.call_tool("missing", None).await.unwrap_err();
    assert_eq!(error.rpc_code(), Some(-32601));
    let diagnostic = format!("{error} {error:?}");
    assert!(!diagnostic.contains(TEST_API_KEY));
    assert!(!diagnostic.contains(SESSION));
    assert!(!diagnostic.contains("opaque-value"));
    let Error::ApiError {
        metadata: Some(metadata),
        ..
    } = error
    else {
        panic!("missing RPC error")
    };
    assert_eq!(metadata["rpc_code"], -32601);
    assert_eq!(metadata["data"]["detail"], "unknown tool");
}

#[tokio::test]
async fn invalid_rpc_envelopes_and_missing_tool_content_never_succeed() {
    let server = server_with(|_, msg| {
        if msg["method"] == "notifications/initialized" {
            return ResponseTemplate::new(202);
        }
        let mut reply = json!({"jsonrpc":"2.0","id":msg["id"],"result":{"content":[]}});
        match msg["params"]["name"].as_str().unwrap() {
            "version" => reply["jsonrpc"] = json!("1.0"),
            "id" => reply["id"] = json!("other"),
            "neither" => {
                reply.as_object_mut().unwrap().remove("result");
            }
            "both" => reply["error"] = json!({"code":-32601,"message":"also error"}),
            "missing" => reply["result"] = json!({}),
            _ => unreachable!(),
        }
        ResponseTemplate::new(200).set_body_json(reply)
    })
    .await;
    let client = connected(&server).await;
    for name in ["version", "id", "both", "neither"] {
        let result = client.call_tool(name, None).await;
        assert!(
            matches!(result, Err(Error::ConfigError(_))),
            "{name}: {result:?}"
        );
    }
    assert!(matches!(
        client.call_tool("missing", None).await,
        Err(Error::SerializationError(_))
    ));
}

// These tests control the gap between headers and body, which Wiremock delays together.
async fn accept(listener: &TcpListener) -> (TcpStream, Value) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut length = None;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = Some(size.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    (reader.into_inner(), serde_json::from_slice(&body).unwrap())
}

async fn serve_handshake(listener: &TcpListener) {
    let (mut stream, request) = accept(listener).await;
    let body = initialization(&request["id"]).to_string();
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    stream.write_all(reply.as_bytes()).await.unwrap();
    let (mut notification, request) = accept(listener).await;
    assert_eq!(request["method"], "notifications/initialized");
    notification
        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
}

async fn local_client() -> (TcpListener, MCPClient) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let client = MCPClient::new_with_config(
        format!("http://{}", listener.local_addr().unwrap()),
        McpConfig {
            max_concurrent_requests: 1,
            request_timeout: Duration::from_secs(3),
            ..Default::default()
        },
    )
    .unwrap();
    (listener, client)
}

#[tokio::test]
async fn multiline_event_completes_without_waiting_for_connection_close() {
    let (listener, client) = local_client().await;
    let server = async {
        serve_handshake(&listener).await;
        let (mut stream, request) = accept(&listener).await;
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n: heartbeat\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\r\n\r\n").await.unwrap();
        let event = format!(
            "data: {{\"jsonrpc\":\"2.0\",\r\ndata: \"id\":{},\"result\":{{\"tools\":[]}}}}\r\n\r\n",
            request["id"]
        );
        stream.write_all(event.as_bytes()).await.unwrap();
        // Keep the body open until the caller receives the event.
        stream
    };
    let caller = async {
        initialize(&client).await.unwrap();
        client.list_tools().await.unwrap()
    };
    let (_open_stream, result) = timeout(Duration::from_secs(2), async {
        tokio::join!(server, caller)
    })
    .await
    .expect("client waited for EOF");
    assert!(result.tools.is_empty());
}

#[tokio::test]
async fn concurrent_limit_covers_the_entire_response_body() {
    let (listener, client) = local_client().await;
    let server = async {
        serve_handshake(&listener).await;
        for position in 0..2 {
            let (mut stream, request) = accept(&listener).await;
            let body =
                json!({"jsonrpc":"2.0","id":request["id"],"result":{"tools":[]}}).to_string();
            let headers = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
            stream.write_all(headers.as_bytes()).await.unwrap();
            if position == 0 {
                assert!(
                    timeout(Duration::from_millis(150), listener.accept())
                        .await
                        .is_err(),
                    "second request arrived before first response body finished"
                );
            }
            stream.write_all(body.as_bytes()).await.unwrap();
        }
    };
    let caller = async {
        initialize(&client).await.unwrap();
        let (first, second) = tokio::join!(client.list_tools(), client.list_tools());
        assert!(first.unwrap().tools.is_empty());
        assert!(second.unwrap().tools.is_empty());
    };
    timeout(Duration::from_secs(4), async {
        tokio::join!(server, caller)
    })
    .await
    .expect("request queue stalled");
}
