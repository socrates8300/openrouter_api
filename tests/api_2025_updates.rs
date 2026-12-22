use openrouter_api::client::{
    OpenRouterClient, Unconfigured, ROUTING_FLOOR, ROUTING_NITRO, ROUTING_ONLINE,
};
use openrouter_api::models::provider_preferences::{DataCollection, ProviderPreferences};
use openrouter_api::types::chat::{
    AudioContent, AudioUrl, ChatCompletionRequest, ChatRole, ContentPart, ContentType, FileContent,
    FileUrl, Message, Plugin,
};

#[test]
fn test_multimodal_serialization() {
    let audio_part = ContentPart::Audio(AudioContent {
        content_type: ContentType::AudioUrl,
        audio_url: AudioUrl {
            url: "https://example.com/audio.mp3".to_string(),
        },
    });

    let file_part = ContentPart::File(FileContent {
        content_type: ContentType::FileUrl,
        file_url: FileUrl {
            url: "https://example.com/document.pdf".to_string(),
        },
    });

    let json_audio = serde_json::to_value(&audio_part).unwrap();
    assert_eq!(json_audio["type"], "audio_url");
    assert_eq!(
        json_audio["audio_url"]["url"],
        "https://example.com/audio.mp3"
    );

    let json_file = serde_json::to_value(&file_part).unwrap();
    assert_eq!(json_file["type"], "file_url");
    assert_eq!(
        json_file["file_url"]["url"],
        "https://example.com/document.pdf"
    );
}

#[test]
fn test_routing_shortcuts() {
    assert_eq!(ROUTING_NITRO, ":nitro");
    assert_eq!(ROUTING_FLOOR, ":floor");
    assert_eq!(ROUTING_ONLINE, ":online");

    let model = "openai/gpt-4o";
    let model_with_nitro =
        OpenRouterClient::<Unconfigured>::model_with_shortcut(model, ROUTING_NITRO);
    assert_eq!(model_with_nitro, "openai/gpt-4o:nitro");
}

#[test]
fn test_policy_controls() {
    let prefs = ProviderPreferences {
        allow: Some(vec!["OpenAI".to_string(), "Anthropic".to_string()]),
        data_collection: Some(DataCollection::Deny), // ZDR
        allow_fallbacks: Some(false),
        ..ProviderPreferences::default()
    };

    let json_prefs = serde_json::to_value(&prefs).unwrap();
    // Wire names must match the OpenRouter spec: `only`, `data_collection`,
    // `allow_fallbacks` — not camelCase, not `allow`.
    assert_eq!(json_prefs["only"][0], "OpenAI");
    assert_eq!(json_prefs["data_collection"], "deny");
    assert_eq!(json_prefs["allow_fallbacks"], false);
    assert!(json_prefs.get("allow").is_none());
    assert!(json_prefs.get("dataCollection").is_none());
    assert!(json_prefs.get("allowFallbacks").is_none());
}

#[test]
fn test_web_search_plugin() {
    let request = ChatCompletionRequest {
        model: "openai/gpt-4o".to_string(),
        messages: vec![Message::text(ChatRole::User, "Search for Rust news")],
        plugins: Some(vec![Plugin::web_search()]),
        ..Default::default()
    };

    let json_req = serde_json::to_value(&request).unwrap();
    assert_eq!(json_req["plugins"][0]["id"], "web");
}

#[test]
fn test_zdr_helper() {
    let client = OpenRouterClient::<Unconfigured>::new()
        .skip_url_configuration()
        .with_zdr()
        .with_api_key("sk-test123456789012345678901234567890")
        .expect("valid test key");

    // ZDR must reach the request payload: both the `zdr` flag and the
    // data-collection opt-out, under the spec field names.
    let payload = client.chat_request_builder(vec![]).build();
    let provider = &payload.extra_params["provider"];
    assert_eq!(provider["zdr"], true);
    assert_eq!(provider["data_collection"], "deny");
}
