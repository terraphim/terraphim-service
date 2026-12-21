use super::common::{
    HttpError, HttpReply, UsageFuture, auth_failed, bearer_get, fetch_failed, provider_usage,
};
use crate::{MetricLine, ProgressFormat, Result, UsageProvider};
use chrono::{DateTime, Utc};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ZaiApiResponse {
    code: i64,
    data: ZaiUsageData,
}

#[derive(Debug, Deserialize)]
struct ZaiUsageData {
    limits: Vec<ZaiLimit>,
}

#[derive(Debug, Deserialize)]
struct ZaiLimit {
    #[serde(rename = "type")]
    limit_type: String,
    unit: i64,
    number: i64,
    usage: i64,
    #[serde(rename = "currentValue")]
    current_value: i64,
    #[serde(rename = "nextResetTime")]
    next_reset_time: Option<i64>,
    #[serde(rename = "usageDetails")]
    usage_details: Option<Vec<ZaiUsageDetail>>,
}

#[derive(Debug, Deserialize)]
struct ZaiUsageDetail {
    #[serde(rename = "modelCode")]
    model_code: String,
    usage: i64,
}

#[derive(Debug, Deserialize)]
struct ZaiSubscription {
    data: Vec<ZaiSubscriptionItem>,
}

#[derive(Debug, Deserialize)]
struct ZaiSubscriptionItem {
    #[serde(rename = "productName")]
    product_name: String,
}

pub struct ZaiProvider {
    api_key: Option<String>,
    client: reqwest::Client,
}

impl ZaiProvider {
    pub fn new() -> Self {
        Self {
            api_key: std::env::var("ZAI_API_KEY")
                .ok()
                .or_else(|| std::env::var("GLM_API_KEY").ok()),
            client: terraphim_types::http_client::client_builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
        }
    }

    pub fn with_api_key(api_key: String) -> Self {
        Self {
            api_key: Some(api_key),
            client: terraphim_types::http_client::client_builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
        }
    }

    async fn fetch_plan(&self) -> Option<String> {
        let api_key = self.api_key.as_ref()?;
        match bearer_get(
            &self.client,
            "https://api.z.ai/api/biz/subscription/list",
            api_key,
        )
        .await
        {
            Ok(HttpReply::Body(text)) => serde_json::from_str::<ZaiSubscription>(&text)
                .ok()?
                .data
                .first()
                .map(|s| s.product_name.clone()),
            _ => None,
        }
    }
}

impl Default for ZaiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageProvider for ZaiProvider {
    fn id(&self) -> &str {
        "zai"
    }

    fn display_name(&self) -> &str {
        "Z.ai"
    }

    fn fetch_usage(&self) -> UsageFuture<'_> {
        Box::pin(async move {
            let api_key = self.api_key.as_ref().ok_or_else(|| {
                auth_failed(
                    "zai",
                    "No ZAI_API_KEY or GLM_API_KEY found. Set environment variable first.",
                )
            })?;

            let text = match bearer_get(
                &self.client,
                "https://api.z.ai/api/monitor/usage/quota/limit",
                api_key,
            )
            .await
            {
                Ok(HttpReply::Body(text)) => text,
                Ok(HttpReply::Unauthorised) => {
                    return Err(auth_failed(
                        "zai",
                        "API key invalid. Check your Z.ai API key.",
                    ));
                }
                Ok(HttpReply::Status(status)) => {
                    return Err(fetch_failed(
                        "zai",
                        format!("Request failed (HTTP {}). Try again later.", status),
                    ));
                }
                Err(HttpError::Send(e) | HttpError::Body(e)) => {
                    return Err(fetch_failed("zai", e));
                }
            };

            let data = parse_zai(&text)?;
            let plan = self.fetch_plan().await;
            Ok(provider_usage("zai", "Z.ai", plan, zai_lines(&data)))
        })
    }
}

/// The quota response, rejected unless the API reports code 200.
fn parse_zai(text: &str) -> Result<ZaiApiResponse> {
    let data: ZaiApiResponse = serde_json::from_str(text).map_err(|e| {
        fetch_failed(
            "zai",
            format!("Usage response invalid: {}. Try again later.", e),
        )
    })?;
    if data.code != 200 {
        return Err(fetch_failed(
            "zai",
            format!("API returned code {}. Try again later.", data.code),
        ));
    }
    Ok(data)
}

/// Token limits as progress bars (5-hour session, 7-day weekly, other) and
/// web-search calls as text.
fn zai_lines(data: &ZaiApiResponse) -> Vec<MetricLine> {
    let mut lines = Vec::new();
    for limit in &data.data.limits {
        match limit.limit_type.as_str() {
            "TOKENS_LIMIT" => {
                // unit: 3 = 5-hour session, unit: 6 = 7-day weekly
                let label = if limit.unit == 3 && limit.number == 5 {
                    "Session"
                } else if limit.unit == 6 && limit.number == 7 {
                    "Weekly"
                } else {
                    "Tokens"
                };

                let resets_at = limit.next_reset_time.map(|ms| {
                    DateTime::<Utc>::from_timestamp_millis(ms)
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_default()
                });

                lines.push(MetricLine::Progress {
                    label: label.to_string(),
                    used: limit.current_value as f64,
                    limit: limit.usage as f64,
                    format: ProgressFormat::Percent,
                    resets_at,
                    period_duration_ms: None,
                    color: None,
                });
            }
            "TIME_LIMIT" => {
                // Web search/reader calls
                if let Some(details) = &limit.usage_details {
                    let total_used: i64 = details.iter().map(|d| d.usage).sum();
                    lines.push(MetricLine::Text {
                        label: "Web Searches".to_string(),
                        value: format!("{} / {}", total_used, limit.usage),
                        color: None,
                        subtitle: Some(
                            details
                                .iter()
                                .map(|d| format!("{}: {}", d.model_code, d.usage))
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                    });
                }
            }
            _ => {}
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_zai_usage_response() {
        let json = r#"{
            "code": 200,
            "data": {
                "limits": [
                    {
                        "type": "TOKENS_LIMIT",
                        "unit": 3,
                        "number": 5,
                        "usage": 800000000,
                        "currentValue": 127694464,
                        "remaining": 672305536,
                        "percentage": 15,
                        "nextResetTime": 1770648402389
                    },
                    {
                        "type": "TIME_LIMIT",
                        "unit": 5,
                        "number": 1,
                        "usage": 4000,
                        "currentValue": 1828,
                        "remaining": 2172,
                        "percentage": 45,
                        "usageDetails": [
                            {"modelCode": "search-prime", "usage": 1433},
                            {"modelCode": "web-reader", "usage": 462}
                        ]
                    }
                ]
            },
            "success": true
        }"#;

        let data: ZaiApiResponse = serde_json::from_str(json).unwrap();
        assert_eq!(data.data.limits.len(), 2);
        assert_eq!(data.data.limits[0].limit_type, "TOKENS_LIMIT");
        assert_eq!(data.data.limits[0].current_value, 127_694_464);
        assert_eq!(data.data.limits[1].usage_details.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn test_parse_zai_subscription_response() {
        let json = r#"{
            "code": 200,
            "data": [
                {
                    "productName": "GLM Coding Max",
                    "nextRenewTime": "2026-02-12"
                }
            ],
            "success": true
        }"#;

        let subs: ZaiSubscription = serde_json::from_str(json).unwrap();
        assert_eq!(subs.data[0].product_name, "GLM Coding Max");
    }

    #[test]
    fn test_zai_provider_no_api_key() {
        let has_key = std::env::var("ZAI_API_KEY")
            .or_else(|_| std::env::var("GLM_API_KEY"))
            .is_ok();
        if has_key {
            return;
        }
        let provider = ZaiProvider::new();
        assert!(
            provider.api_key.is_none(),
            "ZaiProvider should have no API key when ZAI_API_KEY and GLM_API_KEY are unset"
        );
    }

    #[test]
    fn test_zai_provider_with_explicit_key() {
        let provider = ZaiProvider::with_api_key("test-key".to_string());
        assert_eq!(provider.api_key.as_deref(), Some("test-key"));
    }

    #[test]
    fn zai_lines_from_the_fixture_quota() {
        let data = parse_zai(include_str!("../../tests/fixtures/zai_quota.json")).unwrap();
        let lines = zai_lines(&data);
        assert_eq!(lines.len(), 3);
        assert!(
            matches!(&lines[0], MetricLine::Progress { label, used, limit, resets_at, .. }
            if label == "Session" && *used == 40.0 && *limit == 100.0
                && resets_at.as_deref() == Some("2025-12-10T20:53:20+00:00"))
        );
        assert!(
            matches!(&lines[1], MetricLine::Progress { label, used, limit, resets_at, .. }
            if label == "Weekly" && *used == 250.0 && *limit == 1000.0 && resets_at.is_none())
        );
        assert!(
            matches!(&lines[2], MetricLine::Text { label, value, subtitle, .. }
            if label == "Web Searches" && value == "5 / 100"
                && subtitle.as_deref() == Some("search-prime: 3, web-reader: 2"))
        );
    }

    #[test]
    fn parse_zai_rejects_a_non_200_code_and_invalid_json() {
        let err = parse_zai(r#"{"code": 500, "data": {"limits": []}}"#).unwrap_err();
        assert!(err.to_string().contains("API returned code 500"), "{err}");
        let err = parse_zai("not json").unwrap_err();
        assert!(err.to_string().contains("Usage response invalid"), "{err}");
    }
}
