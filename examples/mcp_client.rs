//! # MCP Client Example
//!
//! This example demonstrates how to use the `MCPClient` to interact with a
//! Model Context Protocol (MCP) server over the Streamable HTTP transport.
//!
//! **Note:** This example requires a running MCP server. The URL used here
//! (`https://mcp-server.example.com/mcp`) is a placeholder.
//! You will need to replace it with the actual URL of your MCP server.

use openrouter_api::mcp_types::{ClientCapabilities, Implementation, RootsCapability};
use openrouter_api::{MCPClient, Result};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<()> {
    // Create a new MCP client.
    // Replace this URL with the actual URL of your MCP server.
    let client = MCPClient::new("https://mcp-server.example.com/mcp")?;

    // 1. Initialize the connection (sends `initialize`, then the required
    //    `notifications/initialized` notification).
    println!("Initializing MCP client...");
    let init = client
        .initialize(
            Implementation::new("openrouter_api-example", env!("CARGO_PKG_VERSION")),
            ClientCapabilities {
                roots: Some(RootsCapability {
                    list_changed: Some(false),
                }),
                sampling: None,
                elicitation: None,
            },
        )
        .await?;

    println!(
        "Connected to {} (protocol {}), capabilities: {:?}",
        init.server_info.name, init.protocol_version, init.capabilities
    );

    // 2. Discover and call a tool (`tools/list`, `tools/call`).
    if init.capabilities.supports_tools() {
        let tools = client.list_tools().await?;
        for tool in &tools.tools {
            println!("Tool: {} — {:?}", tool.name, tool.description);
        }

        let result = client
            .call_tool("search", Some(json!({ "query": "Rust programming" })))
            .await?;
        println!("Tool call result: {}", result.text_content());
    }

    // 3. Read a resource (`resources/read`).
    if init.capabilities.supports_resources() {
        let resources = client.list_resources().await?;
        if let Some(first) = resources.resources.first() {
            let read = client.read_resource(&first.uri).await?;
            println!("Read {} content item(s)", read.contents.len());
        }
    }

    // 4. Fetch a prompt (`prompts/get`).
    if init.capabilities.supports_prompts() {
        let prompts = client.list_prompts().await?;
        if let Some(first) = prompts.prompts.first() {
            let prompt = client.get_prompt(&first.name, None).await?;
            println!(
                "Prompt '{}' has {} message(s)",
                first.name,
                prompt.messages.len()
            );
        }
    }

    Ok(())
}
