//! Analytics (activity) API: `GET /activity`.
//!
//! Returns user activity grouped by endpoint for the last 30 completed UTC
//! days. Requires a management API key.

use crate::error::{Error, Result};
use crate::types::analytics::{ActivityRequest, ActivityResponse};
use crate::utils::retry::operations::GET_ACTIVITY;
use crate::utils::{retry::execute_with_retry_builder, retry::handle_response_json_bounded};
use reqwest::Client;

/// API endpoint for analytics and activity data.
pub struct AnalyticsApi {
    pub(crate) client: Client,
    pub(crate) config: crate::client::ApiConfig,
}

impl AnalyticsApi {
    /// Creates a new AnalyticsApi with the given reqwest client and configuration.
    #[must_use = "returns an API client that should be used for analytics operations"]
    pub fn new(client: Client, config: &crate::client::ClientConfig) -> Result<Self> {
        Ok(Self {
            client,
            config: config.to_api_config()?,
        })
    }

    /// Retrieves activity data for the authenticated user.
    ///
    /// The server returns activity grouped by endpoint for the last 30
    /// completed UTC days. Optional filters: a single `date`, `api_key_hash`,
    /// `user_id`, `workspace_id`, and `group_by=workspace`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request parameters are invalid, the API
    /// request fails, the server returns an error status, or the response
    /// cannot be parsed.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use openrouter_api::OpenRouterClient;
    /// use openrouter_api::types::analytics::ActivityRequest;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let client = OpenRouterClient::from_env()?;
    ///
    ///     // Activity for a single UTC date, split per workspace.
    ///     let request = ActivityRequest::new()
    ///         .with_date(chrono::Utc::now().date_naive().pred_opt().unwrap().to_string())
    ///         .with_group_by_workspace();
    ///
    ///     let response = client.analytics()?.get_activity(request).await?;
    ///
    ///     println!("Rows: {}", response.data.len());
    ///     println!("Total requests: {}", response.total_requests());
    ///     println!("Total cost: ${:.6}", response.total_cost());
    ///     println!("Total tokens: {}", response.total_tokens());
    ///
    ///     for (model, rows) in response.group_by_model() {
    ///         let stats = response.model_stats(&model);
    ///         println!("Model {}: {} requests, ${:.6} ({} rows)",
    ///                  model, stats.request_count, stats.total_cost, rows.len());
    ///     }
    ///
    ///     Ok(())
    /// }
    /// ```
    #[must_use = "returns an activity response that should be processed"]
    pub async fn get_activity(&self, request: ActivityRequest) -> Result<ActivityResponse> {
        // Validate the request parameters
        request.validate().map_err(Error::ConfigError)?;

        // Build the URL for the activity endpoint
        let url = self
            .config
            .base_url
            .join("activity")
            .map_err(|e| Error::ApiError {
                code: 400,
                message: format!("Invalid URL for activity endpoint: {e}"),
                metadata: None,
            })?;

        // Execute request with retry logic. `.query()` serializes and
        // percent-encodes each value exactly once.
        let response = execute_with_retry_builder(&self.config.retry_config, GET_ACTIVITY, || {
            self.client
                .get(url.clone())
                .headers((*self.config.headers).clone())
                .query(&request)
        })
        .await?;

        // Handle response with consistent error parsing
        handle_response_json_bounded::<ActivityResponse>(
            response,
            GET_ACTIVITY,
            self.config.max_response_bytes,
        )
        .await
    }

    /// Retrieves activity for a single UTC date (YYYY-MM-DD) within the last
    /// 30 completed days.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use openrouter_api::OpenRouterClient;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let client = OpenRouterClient::from_env()?;
    ///     let yesterday = chrono::Utc::now().date_naive().pred_opt().unwrap();
    ///     let response = client.analytics()?
    ///         .get_activity_by_date(&yesterday.to_string())
    ///         .await?;
    ///     println!("Found {} rows", response.data.len());
    ///     Ok(())
    /// }
    /// ```
    #[must_use = "returns the activity response that should be processed"]
    pub async fn get_activity_by_date(&self, date: &str) -> Result<ActivityResponse> {
        self.get_activity(ActivityRequest::new().with_date(date))
            .await
    }

    /// Retrieves recent activity: the last 30 completed UTC days, aggregated
    /// across workspaces (the server's default window).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use openrouter_api::OpenRouterClient;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let client = OpenRouterClient::from_env()?;
    ///     let response = client.analytics()?.get_recent_activity().await?;
    ///     println!("Total cost: ${:.6}", response.total_cost());
    ///     Ok(())
    /// }
    /// ```
    #[must_use = "returns the activity response that should be processed"]
    pub async fn get_recent_activity(&self) -> Result<ActivityResponse> {
        self.get_activity(ActivityRequest::new()).await
    }

    /// Retrieves activity attributed to a single workspace.
    #[must_use = "returns the activity response that should be processed"]
    pub async fn get_activity_by_workspace(&self, workspace_id: &str) -> Result<ActivityResponse> {
        self.get_activity(ActivityRequest::new().with_workspace_id(workspace_id))
            .await
    }

    /// Retrieves activity for a single API key (by its SHA-256 hash, as
    /// returned by the keys API).
    #[must_use = "returns the activity response that should be processed"]
    pub async fn get_activity_by_api_key(&self, api_key_hash: &str) -> Result<ActivityResponse> {
        self.get_activity(ActivityRequest::new().with_api_key_hash(api_key_hash))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_analytics_api_new() {
        use crate::tests::test_helpers::test_client_config;

        let config = test_client_config();
        let client = Client::new();
        let analytics_api = AnalyticsApi::new(client, &config).unwrap();

        // The API key should NOT be stored in the API config for security
        // reasons; only the (sensitive-marked) Authorization header carries it.
        assert!(!analytics_api.config.headers.is_empty());
        assert!(analytics_api.config.headers.contains_key("authorization"));
    }

    #[test]
    fn test_activity_request_builder() {
        let request = ActivityRequest::new()
            .with_date("2025-08-24")
            .with_api_key_hash("abc123")
            .with_user_id("user_abc123")
            .with_group_by_workspace()
            .with_workspace_id("550e8400-e29b-41d4-a716-446655440000");

        assert_eq!(request.date, Some("2025-08-24".to_string()));
        assert_eq!(request.api_key_hash, Some("abc123".to_string()));
        assert_eq!(request.user_id, Some("user_abc123".to_string()));
        assert_eq!(
            request.group_by,
            Some(crate::types::analytics::GroupBy::Workspace)
        );
        assert_eq!(
            request.workspace_id,
            Some("550e8400-e29b-41d4-a716-446655440000".to_string())
        );
        assert!(request.validate().is_ok());
    }

    #[tokio::test]
    async fn activity_filters_reach_server_encoded_exactly_once() {
        use crate::tests::test_helpers::TEST_API_KEY;
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/activity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
            .mount(&server)
            .await;
        let client =
            crate::OpenRouterClient::from_api_key_and_url(TEST_API_KEY, server.uri()).unwrap();
        let request = ActivityRequest::new()
            .with_user_id("a/b+ c%")
            .with_group_by_workspace();
        let result = client
            .analytics()
            .unwrap()
            .get_activity(request)
            .await
            .unwrap();
        assert!(result.data.is_empty());
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].url.query(),
            Some("user_id=a%2Fb%2B+c%25&group_by=workspace")
        );
    }

    #[test]
    fn test_analytics_api_base_url_resolves_correct_path() {
        use crate::tests::test_helpers::test_client_config;

        let config = test_client_config();
        let client = Client::new();
        let analytics_api = AnalyticsApi::new(client, &config).unwrap();
        let url = analytics_api.config.base_url.join("activity").unwrap();

        assert!(
            url.path().ends_with("/activity"),
            "Expected path ending with /activity, got: {}",
            url.path()
        );
        assert!(
            !url.path().contains("/api/v1/api/v1/"),
            "activity endpoint must not duplicate /api/v1/: {}",
            url.path()
        );
    }
}
