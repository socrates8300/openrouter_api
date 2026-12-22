# OpenRouter API Client Library

A production-ready Rust client for the OpenRouter API with comprehensive security, ergonomic design, and extensive testing. The library uses a type‑state builder pattern for compile-time configuration validation, ensuring robust and secure API interactions.

## Features

### 🏗️ **Architecture & Safety**
- **Type‑State Builder Pattern:** Compile-time configuration validation ensures all required settings are provided before making requests
- **Secure Memory Management:** API keys are zeroed on drop using the `zeroize` crate (copies inside HTTP headers persist for the client's lifetime)
- **Comprehensive Error Handling:** Centralized error management with safe error message redaction to prevent sensitive data leakage
- **Modular Organization:** Clean separation of concerns across modules for models, API endpoints, types, and utilities

### 🚀 **Ergonomic API Design**
- **Convenient Constructors:** Quick setup with `from_api_key()`, `from_env()`, `quick()`, and `production()` methods
- **Flexible Configuration:** Fluent builder pattern with timeout, retry, and header configuration
- **Environment Integration:** Automatic API key loading from `OPENROUTER_API_KEY` or `OR_API_KEY` environment variables

### 🔒 **Security & Reliability**
- **Standardized Error Handling:** Enterprise-grade retry logic with exponential backoff and jitter across all endpoints
- **Memory Safety:** Secure API key handling with automatic memory zeroing
- **Response Redaction:** Automatic sanitization of error messages to prevent sensitive data exposure
- **Bounded Response Reading:** Strict, configurable size limits on response body reading to prevent OOM attacks (default 10MB)
- **Streaming Safety:** Buffer limits and backpressure handling for streaming responses
- **Input Validation:** Comprehensive validation of requests and parameters
- **Automatic Retries:** Configurable retry behavior for network failures and rate limiting
- **Production Reliability:** Enterprise-grade error handling with exponential backoff and jitter

### 🌐 **OpenRouter API Support**
- **Chat Completions:** Full support for OpenRouter's chat completion API with streaming
- **Text Completions:** Traditional text completion endpoint with customizable parameters
- **Tool Calling:** Define and invoke function tools with proper validation
- **Structured Outputs:** JSON Schema validation for structured response formats
- **Web Search:** Via the `web` plugin on chat requests (the standalone endpoint is deprecated)
- **Provider Preferences:** Configure model routing, fallbacks, and provider selection
- **Analytics API:** Activity grouped by endpoint for the last 30 UTC days, with date/key/workspace filters
- **Guardrails Management API:** CRUD plus key/member assignment workflows for management API keys
- **Providers API:** Provider information management with search and filtering
- **Enhanced Models API:** Advanced model discovery with filtering, sorting, and search
- **Multimodal Support:** Audio and File (PDF) input support
- **Policy Controls:** Granular routing control with allow/deny lists and Zero Data Retention (ZDR)
- **Plugins:** Response Healing, context compression, web search, and file parser
- **Reasoning Config:** Control extended thinking effort, summaries, and token budget for reasoning-capable models

### 📡 **Model Context Protocol (MCP)**
- **MCP Client:** [Model Context Protocol](https://modelcontextprotocol.io/) client over Streamable HTTP (`initialize`, tools, resources, prompts)
- **Resource Access:** List and read resources from MCP servers (`resources/list`, `resources/read`)
- **Tool Invocation:** List and call tools provided by MCP servers (`tools/list`, `tools/call`)
- **Prompt Access:** List and fetch prompts (`prompts/list`, `prompts/get`)
- **Concurrency Control:** Semaphore-based limiting for concurrent requests
- **Secure ID Generation:** UUID v4 usage for request tracking

### 🧪 **Quality & Testing**
- **Extensive Test Coverage:** Unit, integration, compile-fail, and doc tests across the crate
- **CI/CD Pipeline:** Automated quality gates with formatting, linting, security audits, and documentation checks
- **Production Ready:** Extensive error handling, standardized retry logic, and timeout management

## Getting Started

### Installation

Add the following to your project's `Cargo.toml`:

```bash
cargo add openrouter_api

# With optional tracing support for better error logging
cargo add openrouter_api --features tracing
```

**Available Features:**
- `tls-rustls` (default): Use rustls for TLS
- `tls-native-tls`: Use system TLS (mutually exclusive with `tls-rustls`)
- `tracing`: Enhanced error logging with tracing support
- `allow-http`: Permit non-HTTPS base URLs (off by default)

> The shorter aliases `rustls` and `native-tls` are kept for backward compatibility but new code should prefer `tls-rustls` / `tls-native-tls`.

The **Minimum Supported Rust Version (MSRV)** is 1.85. Git ignores this library’s local `Cargo.lock`.
Follow [the compatibility check](CONTRIBUTING.md#prerequisites) to test Rust 1.85 in a temporary directory.
Run `scripts/pre_quality.sh` for formatting, linting, both transport backends, tests, dependency auditing and documentation.

### Quick Start Examples

#### Simple Chat Completion

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};
use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};

#[tokio::main]
async fn main() -> Result<()> {
    // Quick setup from environment variable (OPENROUTER_API_KEY)
    let client = OpenRouterClient::from_env()?;

    // Or directly from API key
    // let client = OpenRouterClient::from_api_key("sk-or-v1-...")?;

    let request = ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message::text(ChatRole::User, "Hello, world!")],
        ..Default::default()
    };

    let response = client.chat()?.chat_completion(request).await?;

    if let Some(choice) = response.choices.first() {
        println!("Response: {:?}", choice.message.content);
    }
    Ok(())
}
```

#### Multimodal Chat (Audio & PDF)

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};
use openrouter_api::types::chat::{
    ChatCompletionRequest, ChatRole, Message, MessageContent, ContentPart,
    TextContent, AudioContent, AudioUrl, FileContent, FileUrl, ContentType,
};

#[tokio::main]
async fn main() -> Result<()> {
    let client = OpenRouterClient::from_env()?;

    let request = ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message {
            role: ChatRole::User,
            content: MessageContent::Parts(vec![
                ContentPart::Text(TextContent {
                    content_type: ContentType::Text,
                    text: "Analyze this audio and document".to_string(),
                }),
                ContentPart::Audio(AudioContent {
                    content_type: ContentType::AudioUrl,
                    audio_url: AudioUrl {
                        url: "https://example.com/audio.mp3".to_string(),
                    },
                }),
                ContentPart::File(FileContent {
                    content_type: ContentType::FileUrl,
                    file_url: FileUrl {
                        url: "https://example.com/document.pdf".to_string(),
                    },
                }),
            ]),
            ..Default::default()
        }],
        ..Default::default()
    };

    let response = client.chat()?.chat_completion(request).await?;
    Ok(())
}
```

#### Routing Shortcuts & Web Search

```rust,no_run
use openrouter_api::{OpenRouterClient, Result, client::ROUTING_NITRO};
use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message, Plugin};

#[tokio::main]
async fn main() -> Result<()> {
    let client = OpenRouterClient::from_env()?;

    // Use routing shortcuts
    let model = OpenRouterClient::model_with_shortcut("openai/gpt-4o", ROUTING_NITRO);

    let request = ChatCompletionRequest {
        model,
        messages: vec![Message::text(ChatRole::User, "Search for latest Rust news")],
        // Enable web search plugin
        plugins: Some(vec![Plugin::web_search()]),
        ..Default::default()
    };

    let response = client.chat()?.chat_completion(request).await?;
    Ok(())
}
```

#### Production Configuration

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};

#[tokio::main]
async fn main() -> Result<()> {
    // Production-ready client with optimized settings
    let client = OpenRouterClient::production(
        "sk-or-v1-...",           // API key
        "My Production App",       // App name
        "https://myapp.com"       // App URL
    )?;
    
    // Client is now configured with:
    // - 60 second timeout
    // - 5 retries with exponential backoff
    // - Proper headers for app identification
    
    // Use the client...
    Ok(())
}
```

#### Custom Configuration

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<()> {
    // Full control over client configuration
    let client = OpenRouterClient::new()
        .skip_url_configuration()  // Use default OpenRouter URL
        .with_timeout_secs(120)    // 2-minute timeout
        .with_retries(3, 500)      // 3 retries, 500ms initial backoff
        .with_http_referer("https://myapp.com")
        .with_site_title("My Application")
        .with_max_response_bytes(10 * 1024 * 1024) // 10MB limit (default)
        .with_api_key("sk-or-v1-...")?;
    
    // Ready to use
    Ok(())
}
```

#### Provider Preferences Example

Use `with_zdr()` on the client builder to require Zero Data Retention across chat and structured requests.
Selecting a model profile preserves this setting.
An explicit request provider replaces the client preferences. Include `.with_zdr(true)` on that provider to keep the restriction.

```rust,no_run
use openrouter_api::{OpenRouterClient, utils, Result};
use openrouter_api::models::provider_preferences::{DataCollection, ProviderPreferences, ProviderSort};
use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};

#[tokio::main]
async fn main() -> Result<()> {
    // Load API key from environment variables
    let api_key = utils::load_api_key_from_env()?;

    // Build the client
    let client = OpenRouterClient::new()
        .with_base_url("https://openrouter.ai/api/v1/")?
        .with_api_key(api_key)?;
    
    // Create provider preferences
    let preferences = ProviderPreferences::new()
        .with_order(vec!["OpenAI".to_string(), "Anthropic".to_string()])
        .with_allow_fallbacks(true)
        .with_data_collection(DataCollection::Deny)
        .with_zdr(true) // Require Zero Data Retention endpoints
        .with_allow(vec!["OpenAI".to_string(), "Anthropic".to_string()]) // Explicit allowlist
        .with_sort(ProviderSort::Throughput);
    
    // Create a request builder with provider preferences
    let request_builder = client.chat_request_builder(vec![
        Message::text(ChatRole::User, "Hello with provider preferences!"),
    ]);
    
    // Add provider preferences and build the payload
    let payload = request_builder
        .with_provider_preferences(preferences)?
        .build();
    
    // The payload now includes provider preferences!
    println!("Request payload: {}", serde_json::to_string_pretty(&payload)?);
    
    Ok(())
}
```

#### Model Context Protocol (MCP) Client Example

```rust,no_run
use openrouter_api::mcp_types::{ClientCapabilities, Implementation};
use openrouter_api::{MCPClient, Result};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<()> {
    // Create a new MCP client (HTTPS required for remote servers).
    let client = MCPClient::new("https://mcp-server.example.com/mcp")?;

    // Initialize: sends `initialize`, then `notifications/initialized`.
    let init = client
        .initialize(
            Implementation::new("my-app", "1.0.0"),
            ClientCapabilities::default(),
        )
        .await?;
    println!("Connected to {} (protocol {})", init.server_info.name, init.protocol_version);

    // Discover and call a tool (`tools/list`, `tools/call`).
    let tools = client.list_tools().await?;
    for tool in &tools.tools {
        println!("Tool: {}", tool.name);
    }
    let result = client
        .call_tool("search", Some(json!({ "query": "Rust programming" })))
        .await?;
    println!("Tool result: {}", result.text_content());

    // Read a resource (`resources/read`).
    let read = client.read_resource("file:///document-123").await?;
    println!("Read {} content item(s)", read.contents.len());

    Ok(())
}
```

#### Text Completion Example

```rust,no_run
use openrouter_api::{OpenRouterClient, utils, Result};
use openrouter_api::types::completion::CompletionRequest;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<()> {
    // Load API key from environment
    let api_key = utils::load_api_key_from_env()?;

    // Build the client
    let client = OpenRouterClient::new()
        .with_base_url("https://openrouter.ai/api/v1/")?
        .with_api_key(api_key)?;

    // Create a text completion request
    let request = CompletionRequest {
        model: "openai/gpt-3.5-turbo-instruct".to_string(),
        prompt: "Once upon a time".to_string(),
        // Additional generation parameters
        extra_params: json!({
            "temperature": 0.8,
            "max_tokens": 50
        }),
    };

    // Invoke the text completion endpoint
    let completions_api = client.completions()?;
    let response = completions_api.text_completion(request).await?;

    // Print out the generated text
    if let Some(choice) = response.choices.first() {
        println!("Text Completion: {}", choice.text);
    }
    Ok(())
}
```

#### Streaming Chat Example

```rust,no_run
use openrouter_api::{OpenRouterClient, utils, Result};
use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message, MessageContent};
use futures::StreamExt;
use std::io::Write;

#[tokio::main]
async fn main() -> Result<()> {
    // Load API key from environment
    let api_key = utils::load_api_key_from_env()?;

    // Build the client
    let client = OpenRouterClient::new()
        .with_base_url("https://openrouter.ai/api/v1/")?
        .with_api_key(api_key)?;

    // Create a chat completion request. Streaming is selected by calling
    // `chat_completion_stream` below; no need to set the `stream` field here.
    let request = ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message::text(ChatRole::User, "Tell me a story.")],
        ..Default::default()
    };

    // Invoke the streaming chat completion endpoint
    let chat_api = client.chat()?;
    let mut stream = chat_api.chat_completion_stream(request);

    // Process the stream - accumulating content and tracking usage
    let mut total_content = String::new();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(c) => {
                if let Some(choice) = c.choices.first() {
                    if let Some(MessageContent::Text(content)) = &choice.delta.content {
                        print!("{}", content);
                        total_content.push_str(content);
                        std::io::stdout().flush().unwrap();
                    }
                }
                
                // Check for usage information in final chunk
                if let Some(usage) = c.usage {
                    println!("\nUsage: {} prompt + {} completion = {} total tokens", 
                        usage.prompt_tokens, usage.completion_tokens, usage.total_tokens);
                }
            },
            Err(e) => eprintln!("Error during streaming: {}", e),
        }
    }
    println!();
    Ok(())
}
```

#### Analytics API Example

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};
use openrouter_api::types::analytics::ActivityRequest;

#[tokio::main]
async fn main() -> Result<()> {
    let client = OpenRouterClient::from_env()?;
    let analytics = client.analytics()?;

    // Recent activity: last 30 completed UTC days (management key required).
    let recent = analytics.get_recent_activity().await?;
    println!("Rows: {}", recent.data.len());
    println!("Total requests: {}", recent.total_requests());
    println!("Total cost: ${:.6}", recent.total_cost());
    println!("Total tokens: {}", recent.total_tokens());

    // A single UTC date, split per workspace.
    let by_date = analytics
        .get_activity(
            ActivityRequest::new()
                .with_date(chrono::Utc::now().date_naive().pred_opt().unwrap().to_string())
                .with_group_by_workspace(),
        )
        .await?;
    for item in &by_date.data {
        println!("{} {} {:?}: {} requests",
            item.date, item.model, item.workspace_id, item.requests.unwrap_or(0));
    }

    // Per-model statistics.
    for (model, rows) in recent.group_by_model() {
        let stats = recent.model_stats(&model);
        println!("Model {}: {} requests, ${:.6} ({} rows)",
            model, stats.request_count, stats.total_cost, rows.len());
    }

    Ok(())
}
```

#### Providers API Example

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let client = OpenRouterClient::from_env()?;
    let providers = client.providers()?;

    // List all available providers.
    let all = providers.get_providers().await?;
    println!("Found {} providers", all.data.len());
    for provider in &all.data {
        println!("{} ({})", provider.name, provider.slug);
    }

    // Look up one provider by name.
    let openai = providers.get_provider_by_name("OpenAI").await?;
    println!("OpenAI slug: {}", openai.slug);
    if let Some(domain) = openai.privacy_policy_domain() {
        println!("Privacy policy domain: {}", domain);
    }

    // Providers with a privacy policy / terms of service / status page.
    let with_privacy = providers.get_providers_with_privacy_policy().await?;
    println!("{} providers publish a privacy policy", with_privacy.len());

    Ok(())
}
```

#### Enhanced Models API Example

```rust,no_run
use openrouter_api::{OpenRouterClient, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let client = OpenRouterClient::from_env()?;
    let models = client.models()?;

    // List all available models.
    let all = models.list_models(None).await?;
    println!("Found {} models", all.data.len());

    // Filter client-side by id prefix and context length.
    let gpt4: Vec<_> = all
        .data
        .iter()
        .filter(|m| m.id.as_str().starts_with("openai/gpt-4"))
        .filter(|m| m.context_length >= 32_000)
        .collect();
    println!("{} GPT-4 models with 32k+ context", gpt4.len());

    // Inspect one model.
    if let Some(model) = all.data.iter().find(|m| m.id.as_str() == "openai/gpt-4o") {
        println!("Name: {}", model.name);
        println!("Context length: {}", model.context_length);
        println!("Prompt price: ${}/token", model.pricing.prompt_price());
        if let Some(description) = &model.description {
            println!("Description: {}", description);
        }
    }

    Ok(())
}
```

## Model Context Protocol (MCP) Client

The library includes a client implementation for the [Model Context Protocol](https://modelcontextprotocol.io/), which is an open protocol that standardizes how applications provide context to LLMs.

Key features of the MCP client include:

- **JSON-RPC Communication:** JSON-RPC 2.0 over the Streamable HTTP transport (JSON or SSE responses)
- **Spec Method Names:** `initialize`, `tools/list`, `tools/call`, `resources/list`, `resources/read`, `prompts/list`, `prompts/get`
- **Session Handling:** `Mcp-Session-Id` and `MCP-Protocol-Version` headers after `initialize`
- **Server Capabilities:** Discover and leverage server capabilities
- **Transport security** requires encrypted connections for remote servers by default. The client rejects redirects.

The client publishes a session only after the server accepts the initialization notification.
A 404 on a session request starts a fresh handshake. Only list requests are replayed, at most once.
Tool calls return the failure so callers can decide whether repeating the action is safe.
Use `error.rpc_code()` to read a signed protocol error code.

```rust,no_run
use openrouter_api::mcp_types::{ClientCapabilities, Implementation};
use openrouter_api::{MCPClient, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let client = MCPClient::new("https://mcp-server.example.com/mcp")?;
    let init = client
        .initialize(Implementation::new("my-app", "1.0.0"), ClientCapabilities::default())
        .await?;
    println!("Server: {}", init.server_info.name);

    let read = client.read_resource("file:///some-resource").await?;
    println!("{} content item(s)", read.contents.len());
    Ok(())
}
```

See the [Model Context Protocol specification](https://modelcontextprotocol.io/specification/2025-06-18) for more details. The client does not handle roots, sampling, or elicitation. For those server requests, use the official [`rmcp`](https://crates.io/crates/rmcp) SDK if you need them.

## Plugins

OpenRouter server-side plugins are enabled via `Plugin` convenience constructors on `ChatCompletionRequest`:

```rust
use openrouter_api::types::chat::{ChatCompletionRequest, Plugin};

// Response Healing (Dec 2025): auto-fixes malformed JSON before it reaches your code
let request = ChatCompletionRequest {
    model: "openai/gpt-4o".to_string(),
    messages: vec![/* ... */],
    plugins: Some(vec![Plugin::response_healing()]),
    ..Default::default()
};

// Combine plugins
let request = ChatCompletionRequest {
    model: "openai/gpt-4o".to_string(),
    messages: vec![/* ... */],
    plugins: Some(vec![Plugin::web_search(), Plugin::response_healing()]),
    ..Default::default()
};
```

Available constructors: `Plugin::response_healing()`, `Plugin::web_search()`, `Plugin::file_parser()`, `Plugin::context_compression()`.

You can also control the plugin enable flag and send plugin-specific top-level fields:

```rust
use openrouter_api::types::chat::Plugin;
use serde_json::json;

let plugin = Plugin::web_search()
    .with_enabled(true)
    .with_config(json!({
        "max_results": 5,
        "scope": "news"
    }));
```

## Reasoning Config

Control extended thinking effort, summaries, and token budgets for reasoning-capable models:

```rust
use openrouter_api::types::chat::{
    ChatCompletionRequest, ReasoningConfig, ReasoningEffort, ReasoningSummary,
};

// Set effort level and request a detailed reasoning summary
let request = ChatCompletionRequest {
    model: "openai/o3".to_string(),
    messages: vec![/* ... */],
    reasoning: Some(
        ReasoningConfig::with_effort(ReasoningEffort::High)
            .with_summary(ReasoningSummary::Detailed),
    ),
    ..Default::default()
};

// Or cap the token budget directly
let request = ChatCompletionRequest {
    model: "deepseek/deepseek-r1".to_string(),
    messages: vec![/* ... */],
    reasoning: Some(ReasoningConfig::with_max_tokens(4096)),
    ..Default::default()
};
```

## Guardrails Management

OpenRouter Guardrails management endpoints are available through `client.guardrails()?` for management API keys:

```rust,no_run
use openrouter_api::OpenRouterClient;
use openrouter_api::types::guardrails::{
    BulkAssignKeysRequest, GuardrailCreateRequest, GuardrailResetInterval,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = OpenRouterClient::from_env()?;

    let created = client
        .guardrails()?
        .create(
            &GuardrailCreateRequest::new("Production Guardrail")
                .with_limit_usd(100.0)
                .with_reset_interval(GuardrailResetInterval::Monthly)
                .with_enforce_zdr(true),
        )
        .await?;

    client
        .guardrails()?
        .bulk_assign_keys(
            &created.data.id,
            &BulkAssignKeysRequest::new(vec!["key-hash-123".to_string()]),
        )
        .await?;

    Ok(())
}
```

## Implementation Status

This is a production-ready library with comprehensive functionality:

### ✅ **Core Features (Completed)**
- **Client Framework:** Type‑state builder pattern with compile‑time validation
- **Security:** Secure API key handling with memory zeroing and error redaction
- **Chat Completions:** Full OpenRouter chat API support with streaming
- **Text Completions:** Traditional text completion endpoint
- **Web Search:** Via the `web` plugin on chat requests (standalone endpoint deprecated)
- **Tool Calling:** Function calling with validation
- **Structured Outputs:** JSON Schema validation
- **Provider Preferences:** Model routing and fallback configuration
- **Analytics API:** Activity grouped by endpoint for the last 30 UTC days, with date/key/workspace filters
- **Guardrails Management API:** CRUD plus key/member assignment workflows for management API keys
- **Providers API:** Provider information management with search and filtering
- **Enhanced Models API:** Advanced model discovery with filtering, sorting, and search
- **Credits API:** Account credit and usage tracking
- **Generation API:** Generation metadata and cost tracking
- **Model Context Protocol:** MCP client over Streamable HTTP (tools, resources, prompts)
- **Plugins:** Response Healing, context compression, web search, and file parser with typed constructors
- **Plugin Config:** Supports explicit `enabled` flags and flattened plugin-specific config payloads
- **Reasoning Config:** Extended thinking effort, summary, and token budget controls
- **Reasoning Details:** Structured `reasoning_details` support in chat responses
- **Prompt Token Details:** `cache_write_tokens` and `video_tokens` support in `PromptTokensDetails`

### ✅ **Quality Infrastructure (Completed)**
- **Extensive Test Coverage:** Unit, integration, compile-fail, and doc tests across the crate
- **Security Auditing:** Automated security vulnerability scanning
- **Quality Gates:** `scripts/pre_quality.sh` — formatting, clippy, builds, tests, security audit, docs
- **Documentation:** Complete API documentation with examples
- **Developer Experience:** Contributing guidelines, issue templates, PR templates
- **Error Handling Standardization:** Enterprise-grade retry logic across all endpoints

### ✅ **Ergonomic Improvements (Completed)**
- **Convenience Constructors:** `from_env()`, `from_api_key()`, `production()`, `quick()`
- **Flexible Configuration:** Timeout, retry, and header management
- **Error Handling:** Comprehensive error types with context and automatic retries
- **Memory Safety:** Automatic sensitive data cleanup
- **Filtering:** Spec-shaped activity filters; provider and model lookup helpers
- **Convenience Methods:** Helper methods for common operations like domain extraction
- **Production Reliability:** Exponential backoff with jitter, rate limit handling, and consistent retry behavior
- **Retry-After Support:** Respects server-provided retry guidance (headers) for rate limiting

### 🔄 **Future Enhancements**
- **Circuit Breaker Pattern:** Prevent cascading failures
- **Retry Budget Management:** Prevent excessive retries in high-throughput scenarios
- **Performance Optimizations:** Connection pooling and caching
- **Extended MCP Features:** Additional MCP protocol capabilities
- **Generation API Enhancements:** Additional generation endpoints and features

## Contributing

Contributions are welcome! Please open an issue or submit a pull request with your ideas or fixes. Follow the code style guidelines and ensure that all tests pass.

## License

Distributed under either the MIT license or the Apache License, Version 2.0. See [LICENSE](LICENSE) for details.

---

# OpenRouter API Rust Crate Documentation

_**License:** MIT / Apache‑2.0 — see [CHANGELOG.md](CHANGELOG.md) for the latest released version._

The `openrouter_api` crate is a comprehensive client for interacting with the [OpenRouter API](https://openrouter.ai/docs) and [Model Context Protocol](https://modelcontextprotocol.io/) servers. It provides strongly‑typed endpoints for chat completions, text completions, and MCP connections. The crate is built using asynchronous Rust and leverages advanced patterns for safe and flexible API usage.

---

## Table of Contents

- [Core Concepts](#core-concepts)
- [Installation](#installation)
- [Architecture & Module Overview](#architecture--module-overview)
- [Client Setup & Type‑State Pattern](#client-setup--type-state-pattern)
- [API Endpoints](#api-endpoints)
  - [Chat Completions](#chat-completions)
  - [Text Completions](#text-completions)
  - [Tool Calling & Structured Output](#tool-calling--structured-output)
  - [Model Context Protocol](#model-context-protocol)
- [Error Handling](#error-handling)
- [Best Practices](#best-practices)
- [Examples](#examples)
- [Additional Resources](#additional-resources)

---

## Core Concepts

- **Type‑State Client Configuration:**
  The client is built using a type‑state pattern to ensure that required parameters are set before making any API calls.

- **Provider Preferences:**
  Strongly-typed configuration for model routing, fallbacks, and provider selection.

- **Asynchronous Streaming:**
  Support for streaming responses via asynchronous streams.

- **Model Context Protocol:**
  Client implementation for connecting to MCP servers to access resources, tools, and prompts.

- **Error Handling & Validation:**
  Comprehensive error handling with detailed context and validation utilities.

---

## Architecture & Module Overview

The crate is organized into several modules:

- **`client`:** Type-state client implementation with builder pattern
- **`api`:** API endpoint implementations (chat, completions, web search, etc.)
- **`models`:** Domain models for structured outputs, provider preferences, tools
- **`types`:** Type definitions for requests and responses
- **`mcp`:** Model Context Protocol client implementation
- **`error`:** Centralized error handling
- **`utils`:** Utility functions and helpers

---

## Client Setup & Type‑State Pattern

```rust,no_run
# use openrouter_api::OpenRouterClient;
# use std::time::Duration;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
// Quick setup (recommended for most use cases)
let client = OpenRouterClient::from_env()?;

// Production setup with optimized settings
let client = OpenRouterClient::production(
    "sk-or-v1-...",
    "My App",
    "https://myapp.com"
)?;

// Full control with type-state pattern
let client = OpenRouterClient::new()
    .with_base_url("https://openrouter.ai/api/v1/")?
    .with_timeout(Duration::from_secs(30))
    .with_http_referer("https://your-app.com/")
    .with_api_key(std::env::var("OPENROUTER_API_KEY")?)?;
# let _ = client;
# Ok(())
# }
```

## API Endpoints

### Chat Completions

```rust,no_run
# use openrouter_api::OpenRouterClient;
# use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
# let client = OpenRouterClient::from_api_key("sk-or-v1-...")?;
// Basic chat completion
let response = client.chat()?.chat_completion(
    ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message::text(ChatRole::User, "Explain quantum computing")],
        ..Default::default()
    }
).await?;
# let _ = response;
# Ok(())
# }
```

### Tool Calling

```rust,no_run
# use openrouter_api::OpenRouterClient;
# use openrouter_api::models::tool::{FunctionDescription, Tool};
# use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
# let client = OpenRouterClient::from_api_key("sk-or-v1-...")?;
// Define a function tool
let weather_tool = Tool::Function {
    function: FunctionDescription {
        name: "get_weather".to_string(),
        description: Some("Get weather information for a location".to_string()),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "location": {
                    "type": "string",
                    "description": "City and state"
                }
            },
            "required": ["location"]
        }),
        strict: None,
    }
};

// Make a request with tool calling enabled
let response = client.chat()?.chat_completion(
    ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message::text(ChatRole::User, "What's the weather in Boston?")],
        tools: Some(vec![weather_tool]),
        ..Default::default()
    }
).await?;
# let _ = response;
# Ok(())
# }
```

### Model Context Protocol

```rust,no_run
# use openrouter_api::mcp_types::{ClientCapabilities, Implementation};
# use openrouter_api::{MCPClient, Result};
# #[tokio::main]
# async fn main() -> Result<()> {
// Create an MCP client
let mcp_client = MCPClient::new("https://mcp-server.example.com/mcp")?;

// Initialize (protocol version and capabilities are negotiated)
let init = mcp_client
    .initialize(Implementation::new("my-app", "1.0.0"), ClientCapabilities::default())
    .await?;
println!("Server: {}", init.server_info.name);

// Access a resource from the MCP server
let read = mcp_client.read_resource("file:///document-123").await?;
println!("{} content item(s)", read.contents.len());
# Ok(())
# }
```

## Error Handling

The library provides enterprise-grade error handling with automatic retries and consistent behavior across all endpoints.

### Standardized Retry Logic

All API endpoints automatically retry failed requests with:
- **Exponential Backoff:** Starting at 500ms, doubling up to 10 seconds maximum
- **Jitter:** ±25% random variation to prevent thundering herd effects
- **Smart Status Codes:** Retries on rate limiting (429) and server errors (500, 502, 503, 504)
- **Configurable Limits:** Customizable maximum retries and backoff settings

```rust,no_run
# use openrouter_api::{client::RetryConfig, OpenRouterClient};
# use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};
# use std::time::Duration;
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
// Custom retry configuration. `RetryConfig::default()` is a sensible base;
// apply only the fields you want to override.
let retry = RetryConfig {
    max_retries: 5,
    initial_backoff_ms: 1000,
    max_backoff_ms: 30000,
    retry_on_status_codes: vec![429, 500, 502, 503, 504],
    total_timeout: Duration::from_secs(120),
    max_retry_interval: Duration::from_secs(30),
    // Timed-out POSTs are not retried by default (duplicate-billing risk).
    retry_post_timeouts: false,
    ..Default::default()
};

// Retry config is set on the NoAuth state, BEFORE the final transition to
// Ready. `with_retry_config` consumes self and returns Self (no `?`);
// `with_base_url` and `with_api_key` are the state transitions and return
// Result. (If you just want defaults, `OpenRouterClient::from_env()?` returns
// a Ready client directly — but it cannot be re-configured afterwards.)
let client = OpenRouterClient::new()
    .with_base_url("https://openrouter.ai/api/v1/")?
    .with_retry_config(retry)
    .with_api_key(std::env::var("OPENROUTER_API_KEY")?)?;

// Automatic retries happen transparently
let request = ChatCompletionRequest {
    model: "openai/gpt-4o".to_string(),
    messages: vec![Message::text(ChatRole::User, "Hello")],
    ..Default::default()
};
let response = client.chat()?.chat_completion(request).await?;
# let _ = response;
# Ok(())
# }
```

### Error Types

```rust,no_run
# use openrouter_api::{Error, OpenRouterClient};
# use openrouter_api::types::chat::{ChatCompletionRequest, ChatRole, Message};
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
# let client = OpenRouterClient::from_api_key("sk-or-v1-...")?;
# let request = ChatCompletionRequest {
#     model: "openai/gpt-4o".to_string(),
#     messages: vec![Message::text(ChatRole::User, "Hello")],
#     ..Default::default()
# };
match client.chat()?.chat_completion(request).await {
    Ok(response) => {
        println!("Success: {:?}", response.choices[0].message.content);
    },
    Err(e) => match e {
        Error::ApiError { code, message, .. } => {
            eprintln!("API Error ({}): {}", code, message);
        },
        Error::RateLimitExceeded(msg) => {
            eprintln!("Rate limit exceeded: {}", msg);
        },
        Error::HttpError(ref err) if err.is_timeout() => {
            eprintln!("Request timed out!");
        },
        Error::ConfigError(msg) => {
            eprintln!("Configuration error: {}", msg);
        },
        Error::ContextLengthExceeded { model, message } => {
            eprintln!("Context limit exceeded for {}: {}", model, message);
        },
        _ => eprintln!("Other error: {:?}", e),
    }
}
# Ok(())
# }
```

### Retry Behavior

The library automatically handles:
- **Network Timeouts:** GET timeouts retry with increasing delays. Timed-out POST requests are **not** retried by default (they may already have been processed and billed); opt in with `RetryConfig::retry_post_timeouts`. Connection failures retry for any method.
- **Rate Limiting:** Respects HTTP 429. `Retry-After` is honored exactly — never shortened. If it exceeds `max_retry_interval`, the response is returned instead of retrying early.
- **Server Errors:** Retries 5xx errors to handle temporary failures
- **Connection Issues:** Retries connection failures and DNS errors

All retry attempts are logged with operation context for debugging:

```text
Retrying chat_completion request (1/3) after 625 ms (base: 500 ms, jitter: 25.00%) due to status code 429
Retrying chat_completion request (2/3) after 1250 ms (base: 1000 ms, jitter: 25.00%) due to status code 429
```

## Best Practices

1. **Use the Type‑State Pattern:**
   Let the compiler ensure your client is properly configured.

2. **Configure Retry Behavior:**
   Adjust retry settings based on your application's needs. Retry config is
   set on the `NoAuth` state, before the final `with_api_key` transition to
   `Ready` (once `Ready`, the client is immutable):
   ```rust,no_run
   # use openrouter_api::OpenRouterClient;
   # use std::env;
   # fn main() -> Result<(), Box<dyn std::error::Error>> {
   // with_retries(max_retries, initial_backoff_ms); returns Self (no `?`)
   let client = OpenRouterClient::new()
       .skip_url_configuration()        // -> NoAuth
       .with_retries(5, 1000)           // 5 retries, 1s initial backoff
       .with_api_key(env::var("OPENROUTER_API_KEY")?)?;  // -> Ready

   // To disable retries entirely:
   let client = OpenRouterClient::new()
       .skip_url_configuration()
       .without_retries()
       .with_api_key(env::var("OPENROUTER_API_KEY")?)?;
   # let _ = client;
   # Ok(())
   # }
   ```

3. **Set Appropriate Timeouts & Headers:**
   Configure reasonable timeouts and identify your application.

4. **Handle Errors Appropriately:**
   Implement proper error handling for each error type. The automatic retry logic handles most transient failures.

5. **Use Provider Preferences:**
   Configure provider routing for optimal model selection.

6. **Monitor Retry Behavior:**
   Watch retry logs in production to identify patterns and adjust configuration.

7. **Secure Your API Keys:**
   Store keys in environment variables or secure storage.

## Additional Resources

- [OpenRouter API Documentation](https://openrouter.ai/docs)
- [Model Context Protocol Specification](https://modelcontextprotocol.io/specification/2025-06-18)

---
