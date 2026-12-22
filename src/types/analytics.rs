//! Activity (analytics) types matching the OpenRouter `GET /activity` spec.
//!
//! The endpoint returns user activity grouped by endpoint for the last 30
//! completed UTC days. Filters: `date`, `api_key_hash`, `user_id`,
//! `group_by=workspace`, `workspace_id`. A management API key is required.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Constants for analytics validation and calculations
pub mod constants {
    /// Standard date format length (YYYY-MM-DD)
    pub const DATE_FORMAT_LENGTH: usize = 10;

    /// Tokens per million for cost calculations
    pub const TOKENS_PER_MILLION: f64 = 1_000_000.0;
}

/// Grouping selector for activity queries.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum GroupBy {
    /// Split each row per workspace and include `workspace_id` on every item.
    Workspace,
}

/// One activity row: usage grouped by (date, model, endpoint).
///
/// `date` and `model` are always present; other fields are optional to stay
/// tolerant of older or partial responses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[non_exhaustive]
pub struct ActivityItem {
    /// Date of the activity (YYYY-MM-DD, UTC).
    pub date: String,
    /// Model slug (e.g. "openai/gpt-4.1").
    pub model: String,
    /// Model permaslug (e.g. "openai/gpt-4.1-2025-04-14").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_permaslug: Option<String>,
    /// Unique identifier for the endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// Name of the provider serving this endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// Total cost in USD (OpenRouter credits spent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<f64>,
    /// BYOK inference cost in USD (external credits spent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byok_usage_inference: Option<f64>,
    /// Number of requests made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    /// Total prompt tokens used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    /// Total completion tokens generated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    /// Total reasoning tokens used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Prompt tokens read from the provider prompt cache (cache hits).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    /// Workspace this activity is attributed to.
    /// Only present when `group_by=workspace` is passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl ActivityItem {
    /// Total tokens (prompt + completion), when both are reported.
    pub fn total_tokens(&self) -> Option<u64> {
        match (self.prompt_tokens, self.completion_tokens) {
            (Some(prompt), Some(completion)) => Some(prompt + completion),
            (Some(tokens), None) | (None, Some(tokens)) => Some(tokens),
            (None, None) => None,
        }
    }

    /// Cost per token, when cost and token count are available.
    pub fn cost_per_token(&self) -> Option<f64> {
        match (self.usage, self.total_tokens()) {
            (Some(cost), Some(tokens)) if tokens > 0 && cost.is_finite() && cost >= 0.0 => {
                Some(cost / tokens as f64)
            }
            _ => None,
        }
    }

    /// Cost per million tokens, when cost and token count are available.
    pub fn cost_per_million_tokens(&self) -> Option<f64> {
        self.cost_per_token()
            .map(|cost| cost * constants::TOKENS_PER_MILLION)
    }
}

/// Request parameters for `GET /activity`.
///
/// All filters are optional; with none set, the server returns the last 30
/// completed UTC days aggregated across workspaces.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct ActivityRequest {
    /// Filter by a single UTC date in the last 30 days (YYYY-MM-DD).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Filter by API key hash (SHA-256 hex, as returned by the keys API).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_hash: Option<String>,
    /// Filter by org member user ID (organization accounts only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Set to `workspace` to split rows per workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
    /// Filter by workspace ID (UUID) belonging to the authenticated account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl ActivityRequest {
    /// Creates a new activity request with no filters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Filters by a single UTC date (YYYY-MM-DD).
    pub fn with_date(mut self, date: impl Into<String>) -> Self {
        self.date = Some(date.into());
        self
    }

    /// Filters by API key hash.
    pub fn with_api_key_hash(mut self, hash: impl Into<String>) -> Self {
        self.api_key_hash = Some(hash.into());
        self
    }

    /// Filters by org member user ID.
    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Splits rows per workspace (`group_by=workspace`).
    pub fn with_group_by_workspace(mut self) -> Self {
        self.group_by = Some(GroupBy::Workspace);
        self
    }

    /// Filters by workspace ID.
    pub fn with_workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    /// Validates the request parameters.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(date) = &self.date {
            if !is_valid_date_format(date) {
                return Err("Invalid date format. Use YYYY-MM-DD".to_string());
            }
        }
        if let Some(workspace_id) = &self.workspace_id {
            if workspace_id.trim().is_empty() {
                return Err("workspace_id cannot be empty".to_string());
            }
        }
        if let Some(hash) = &self.api_key_hash {
            if hash.trim().is_empty() {
                return Err("api_key_hash cannot be empty".to_string());
            }
        }
        Ok(())
    }
}

/// Response from the activity endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[non_exhaustive]
pub struct ActivityResponse {
    /// List of activity items.
    pub data: Vec<ActivityItem>,
}

impl ActivityResponse {
    /// Total OpenRouter credit cost (USD) across all rows.
    pub fn total_cost(&self) -> f64 {
        self.data.iter().filter_map(|item| item.usage).sum()
    }

    /// Total BYOK (external) cost (USD) across all rows.
    pub fn total_byok_cost(&self) -> f64 {
        self.data
            .iter()
            .filter_map(|item| item.byok_usage_inference)
            .sum()
    }

    /// Total requests across all rows.
    pub fn total_requests(&self) -> u64 {
        self.data.iter().filter_map(|item| item.requests).sum()
    }

    /// Total tokens (prompt + completion) across all rows.
    pub fn total_tokens(&self) -> u64 {
        self.data
            .iter()
            .filter_map(|item| item.total_tokens())
            .sum()
    }

    /// Total prompt tokens across all rows.
    pub fn total_prompt_tokens(&self) -> u64 {
        self.data.iter().filter_map(|item| item.prompt_tokens).sum()
    }

    /// Total completion tokens across all rows.
    pub fn total_completion_tokens(&self) -> u64 {
        self.data
            .iter()
            .filter_map(|item| item.completion_tokens)
            .sum()
    }

    /// Average cost per request, when requests and cost are reported.
    pub fn average_cost_per_request(&self) -> Option<f64> {
        let requests = self.total_requests();
        if requests == 0 {
            None
        } else {
            Some(self.total_cost() / requests as f64)
        }
    }

    /// Average cost per million tokens, when tokens and cost are reported.
    pub fn average_cost_per_million_tokens(&self) -> Option<f64> {
        let tokens = self.total_tokens();
        let cost = self.total_cost();
        if tokens == 0 || !cost.is_finite() || cost < 0.0 {
            None
        } else {
            Some(cost * constants::TOKENS_PER_MILLION / tokens as f64)
        }
    }

    /// Groups activity rows by model slug.
    pub fn group_by_model(&self) -> HashMap<String, Vec<&ActivityItem>> {
        let mut groups: HashMap<String, Vec<&ActivityItem>> = HashMap::new();
        for item in &self.data {
            groups.entry(item.model.clone()).or_default().push(item);
        }
        groups
    }

    /// Groups activity rows by provider name.
    pub fn group_by_provider(&self) -> HashMap<String, Vec<&ActivityItem>> {
        let mut groups: HashMap<String, Vec<&ActivityItem>> = HashMap::new();
        for item in &self.data {
            if let Some(provider) = &item.provider_name {
                groups.entry(provider.clone()).or_default().push(item);
            }
        }
        groups
    }

    /// Usage statistics for a specific model slug.
    pub fn model_stats(&self, model: &str) -> ModelUsageStats {
        let rows: Vec<&ActivityItem> = self
            .data
            .iter()
            .filter(|item| item.model == model)
            .collect();
        let request_count: u64 = rows.iter().filter_map(|item| item.requests).sum();
        let total_cost: f64 = rows.iter().filter_map(|item| item.usage).sum();
        ModelUsageStats {
            model: model.to_string(),
            request_count,
            total_cost,
            total_tokens: rows.iter().filter_map(|item| item.total_tokens()).sum(),
            average_cost_per_request: if request_count == 0 {
                None
            } else {
                Some(total_cost / request_count as f64)
            },
        }
    }

    /// Usage statistics for a specific provider name.
    pub fn provider_stats(&self, provider: &str) -> ProviderUsageStats {
        let rows: Vec<&ActivityItem> = self
            .data
            .iter()
            .filter(|item| item.provider_name.as_deref() == Some(provider))
            .collect();
        let request_count: u64 = rows.iter().filter_map(|item| item.requests).sum();
        let total_cost: f64 = rows.iter().filter_map(|item| item.usage).sum();
        ProviderUsageStats {
            provider: provider.to_string(),
            request_count,
            total_cost,
            total_tokens: rows.iter().filter_map(|item| item.total_tokens()).sum(),
            average_cost_per_request: if request_count == 0 {
                None
            } else {
                Some(total_cost / request_count as f64)
            },
        }
    }
}

/// Usage statistics for a specific model.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ModelUsageStats {
    pub model: String,
    pub request_count: u64,
    pub total_cost: f64,
    pub total_tokens: u64,
    pub average_cost_per_request: Option<f64>,
}

/// Usage statistics for a specific provider.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ProviderUsageStats {
    pub provider: String,
    pub request_count: u64,
    pub total_cost: f64,
    pub total_tokens: u64,
    pub average_cost_per_request: Option<f64>,
}

/// Validates date format (YYYY-MM-DD) with proper calendar validation
fn is_valid_date_format(date: &str) -> bool {
    if date.len() != constants::DATE_FORMAT_LENGTH {
        return false;
    }

    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() != 3 {
        return false;
    }

    // Check year (4 digits)
    if parts[0].len() != 4 || !parts[0].chars().all(|c| c.is_ascii_digit()) {
        return false;
    }

    // Check month (2 digits, 01-12)
    if parts[1].len() != 2 || !parts[1].chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let month = match parts[1].parse::<u32>() {
        Ok(m) if (1..=12).contains(&m) => m,
        _ => return false,
    };

    // Check day (2 digits, valid for the month)
    if parts[2].len() != 2 || !parts[2].chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let day = match parts[2].parse::<u32>() {
        Ok(d) if (1..=31).contains(&d) => d,
        _ => return false,
    };

    let year = parts[0].parse::<u32>().ok();
    is_valid_day_for_month(day, month, year)
}

/// Validates that a day is valid for a given month and year
fn is_valid_day_for_month(day: u32, month: u32, year: Option<u32>) -> bool {
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => match year {
            Some(y) if is_leap_year(y) => 29,
            _ => 28,
        },
        _ => return false,
    };

    day <= max_day
}

/// Checks if a year is a leap year
#[allow(clippy::manual_is_multiple_of)]
fn is_leap_year(year: u32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_item(model: &str, provider: &str) -> ActivityItem {
        ActivityItem {
            date: "2025-08-24".to_string(),
            model: model.to_string(),
            model_permaslug: Some(format!("{model}-2025-04-14")),
            endpoint_id: Some("550e8400-e29b-41d4-a716-446655440000".to_string()),
            provider_name: Some(provider.to_string()),
            usage: Some(0.015),
            byok_usage_inference: Some(0.012),
            requests: Some(5),
            prompt_tokens: Some(50),
            completion_tokens: Some(125),
            reasoning_tokens: Some(25),
            cached_tokens: Some(10),
            workspace_id: None,
        }
    }

    #[test]
    fn spec_shaped_response_parses() {
        // Exact example from OpenRouter's openapi.json.
        let body = json!({
            "data": [{
                "byok_usage_inference": 0.012,
                "cached_tokens": 10,
                "completion_tokens": 125,
                "date": "2025-08-24",
                "endpoint_id": "550e8400-e29b-41d4-a716-446655440000",
                "model": "openai/gpt-4.1",
                "model_permaslug": "openai/gpt-4.1-2025-04-14",
                "prompt_tokens": 50,
                "provider_name": "OpenAI",
                "reasoning_tokens": 25,
                "requests": 5,
                "usage": 0.015
            }]
        });
        let response: ActivityResponse = serde_json::from_value(body).unwrap();
        assert_eq!(response.data.len(), 1);
        let item = &response.data[0];
        assert_eq!(item.date, "2025-08-24");
        assert_eq!(item.model, "openai/gpt-4.1");
        assert_eq!(item.provider_name.as_deref(), Some("OpenAI"));
        assert_eq!(item.usage, Some(0.015));
        assert_eq!(item.total_tokens(), Some(175));
    }

    #[test]
    fn minimal_response_with_only_required_fields_parses() {
        let body = json!({"data": [{"date": "2025-08-24", "model": "openai/gpt-4.1"}]});
        let response: ActivityResponse = serde_json::from_value(body).unwrap();
        assert_eq!(response.data[0].usage, None);
        assert_eq!(response.total_tokens(), 0);
    }

    #[test]
    fn request_serializes_spec_query_names() {
        let request = ActivityRequest::new()
            .with_date("2025-08-24")
            .with_api_key_hash("abc123")
            .with_user_id("user_abc123")
            .with_group_by_workspace()
            .with_workspace_id("550e8400-e29b-41d4-a716-446655440000");
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["date"], "2025-08-24");
        assert_eq!(value["api_key_hash"], "abc123");
        assert_eq!(value["user_id"], "user_abc123");
        assert_eq!(value["group_by"], "workspace");
        assert_eq!(
            value["workspace_id"],
            "550e8400-e29b-41d4-a716-446655440000"
        );
        // Values are raw; reqwest's .query() encodes exactly once.
        assert_eq!(value["date"].as_str().unwrap(), "2025-08-24");
    }

    #[test]
    fn empty_request_serializes_to_empty_object() {
        let value = serde_json::to_value(ActivityRequest::new()).unwrap();
        assert_eq!(value, json!({}));
    }

    #[test]
    fn activity_request_validation() {
        assert!(ActivityRequest::new()
            .with_date("2024-01-01")
            .validate()
            .is_ok());
        assert!(ActivityRequest::new()
            .with_date("2024/01/01")
            .validate()
            .is_err());
        assert!(ActivityRequest::new()
            .with_date("2024-13-01")
            .validate()
            .is_err());
        assert!(ActivityRequest::new()
            .with_workspace_id("  ")
            .validate()
            .is_err());
        assert!(ActivityRequest::new()
            .with_api_key_hash("")
            .validate()
            .is_err());
        assert!(ActivityRequest::new().validate().is_ok());
    }

    #[test]
    fn date_format_validation() {
        assert!(is_valid_date_format("2024-01-01"));
        assert!(is_valid_date_format("2024-12-31"));
        assert!(!is_valid_date_format("2024-1-1"));
        assert!(!is_valid_date_format("2024/01/01"));
        assert!(!is_valid_date_format("24-01-01"));
        assert!(!is_valid_date_format("2024-13-01"));
        assert!(!is_valid_date_format("2024-01-32"));
        assert!(!is_valid_date_format("invalid"));
    }

    #[test]
    fn leap_year_validation() {
        assert!(is_valid_date_format("2024-02-29"));
        assert!(!is_valid_date_format("2023-02-29"));
        assert!(is_valid_date_format("2000-02-29"));
        assert!(!is_valid_date_format("1900-02-29"));
    }

    #[test]
    fn item_cost_helpers() {
        let item = sample_item("openai/gpt-4.1", "OpenAI");
        assert_eq!(item.total_tokens(), Some(175));
        let per_token = item.cost_per_token().unwrap();
        assert!((per_token - 0.015 / 175.0).abs() < 1e-12);
        assert!(item.cost_per_million_tokens().unwrap() > 0.0);

        let zero = ActivityItem {
            usage: Some(0.0),
            prompt_tokens: Some(0),
            completion_tokens: Some(0),
            ..Default::default()
        };
        assert_eq!(zero.cost_per_token(), None);

        let negative = ActivityItem {
            usage: Some(-0.001),
            prompt_tokens: Some(10),
            completion_tokens: Some(10),
            ..Default::default()
        };
        assert_eq!(negative.cost_per_token(), None);
    }

    #[test]
    fn response_aggregations() {
        let mut second = sample_item("anthropic/claude-3.5-sonnet", "Anthropic");
        second.usage = Some(0.002);
        second.requests = Some(3);
        second.prompt_tokens = Some(10);
        second.completion_tokens = Some(20);
        let response = ActivityResponse {
            data: vec![sample_item("openai/gpt-4.1", "OpenAI"), second],
        };

        assert!((response.total_cost() - 0.017).abs() < 1e-12);
        assert!((response.total_byok_cost() - 0.024).abs() < 1e-12);
        assert_eq!(response.total_requests(), 8);
        assert_eq!(response.total_tokens(), 175 + 30);
        assert_eq!(response.total_prompt_tokens(), 60);
        assert_eq!(response.total_completion_tokens(), 145);
        assert!(response.average_cost_per_request().is_some());
        assert!(response.average_cost_per_million_tokens().is_some());

        let by_model = response.group_by_model();
        assert_eq!(by_model.len(), 2);
        let by_provider = response.group_by_provider();
        assert_eq!(by_provider.len(), 2);

        let stats = response.model_stats("openai/gpt-4.1");
        assert_eq!(stats.request_count, 5);
        assert_eq!(stats.total_tokens, 175);
        let pstats = response.provider_stats("Anthropic");
        assert_eq!(pstats.request_count, 3);
    }

    #[test]
    fn empty_response_aggregations() {
        let response = ActivityResponse::default();
        assert_eq!(response.total_cost(), 0.0);
        assert_eq!(response.total_requests(), 0);
        assert_eq!(response.total_tokens(), 0);
        assert_eq!(response.average_cost_per_request(), None);
        assert_eq!(response.average_cost_per_million_tokens(), None);
        let stats = response.model_stats("missing");
        assert_eq!(stats.request_count, 0);
        assert_eq!(stats.average_cost_per_request, None);
        let pstats = response.provider_stats("missing");
        assert_eq!(pstats.request_count, 0);
    }
}
