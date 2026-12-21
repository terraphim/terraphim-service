//! What the providers' `fetch_usage` implementations share.
//!
//! The five providers (zai, minimax, opencode-go, claude, ccusage) repeated the
//! same scaffolding: error construction, the HTTP bearer GET with its
//! 401/403 mapping, the ccusage window query and totals, metric-line
//! construction and the final `ProviderUsage` (terraphim-service#90). The
//! per-provider parts -- endpoints, response shapes, labels, windows and
//! retry policy -- stay in each provider file, as pure functions where they
//! turn a response into metric lines.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use terraphim_ccusage::{CcusageClient, DailyUsageReport};

use crate::{MetricLine, ProgressFormat, ProviderUsage, Result, UsageError};

/// The future every `UsageProvider::fetch_usage` returns.
pub(crate) type UsageFuture<'a> = Pin<Box<dyn Future<Output = Result<ProviderUsage>> + Send + 'a>>;

pub(crate) fn fetch_failed(
    provider: &str,
    source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> UsageError {
    UsageError::FetchFailed {
        provider: provider.to_string(),
        source: source.into(),
    }
}

pub(crate) fn auth_failed(provider: &str, message: impl Into<String>) -> UsageError {
    UsageError::AuthFailed {
        provider: provider.to_string(),
        message: message.into(),
    }
}

/// The finished report, stamped with the current time.
pub(crate) fn provider_usage(
    provider_id: &str,
    display_name: &str,
    plan: Option<String>,
    lines: Vec<MetricLine>,
) -> ProviderUsage {
    ProviderUsage {
        provider_id: provider_id.to_string(),
        display_name: display_name.to_string(),
        plan,
        lines,
        fetched_at: chrono::Utc::now().to_rfc3339(),
    }
}

pub(crate) fn text_line(label: &str, value: String) -> MetricLine {
    MetricLine::Text {
        label: label.to_string(),
        value,
        color: None,
        subtitle: None,
    }
}

/// A dollar-spend bar against the providers' common $50 reference limit.
pub(crate) fn spend_line(label: &str, used: f64, period_days: Option<u64>) -> MetricLine {
    MetricLine::Progress {
        label: label.to_string(),
        used,
        limit: 50.0,
        format: ProgressFormat::Dollars,
        resets_at: None,
        period_duration_ms: period_days.map(|days| days * 24 * 3600 * 1000),
        color: None,
    }
}

/// Outcome of an authenticated JSON GET.
pub(crate) enum HttpReply {
    /// 2xx, with the response body.
    Body(String),
    /// 401 or 403.
    Unauthorised,
    /// Any other status.
    Status(reqwest::StatusCode),
}

/// Why an authenticated GET produced no reply.
pub(crate) enum HttpError {
    /// The request could not be sent (connection, timeout).
    Send(reqwest::Error),
    /// A 2xx arrived but its body could not be read.
    Body(reqwest::Error),
}

/// GET `url` with `Authorization: Bearer <api_key>` and `Accept:
/// application/json`.
pub(crate) async fn bearer_get(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
) -> std::result::Result<HttpReply, HttpError> {
    let resp = client
        .get(url)
        .header("Authorization", format!("Bearer {}", api_key))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(HttpError::Send)?;
    let status = resp.status();
    if status.is_success() {
        return resp
            .text()
            .await
            .map(HttpReply::Body)
            .map_err(HttpError::Body);
    }
    Ok(classify_status(status))
}

fn classify_status(status: reqwest::StatusCode) -> HttpReply {
    match status.as_u16() {
        401 | 403 => HttpReply::Unauthorised,
        _ => HttpReply::Status(status),
    }
}

/// The ccusage daily report for the last `days` days.
pub(crate) fn query_ccusage(
    client: &Mutex<CcusageClient>,
    provider: &str,
    days: i64,
) -> Result<DailyUsageReport> {
    let since = chrono::Utc::now()
        .checked_sub_signed(chrono::Duration::days(days))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "2020-01-01".to_string());
    let mut client = client
        .lock()
        .map_err(|e| fetch_failed(provider, format!("Lock poisoned: {}", e)))?;
    client
        .query(&since, None)
        .map_err(|e| fetch_failed(provider, e))
}

/// Totals over a ccusage daily report. "Today" is the last day in the report.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CcusageTotals {
    pub cost: f64,
    pub tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub today_cost: f64,
    pub today_tokens: u64,
    pub days: usize,
}

impl CcusageTotals {
    pub(crate) fn of(report: &DailyUsageReport) -> Self {
        let today = report.daily.last();
        Self {
            cost: report
                .daily
                .iter()
                .filter_map(|d| d.total_cost.or(d.cost_usd))
                .sum(),
            tokens: report.daily.iter().filter_map(|d| d.total_tokens).sum(),
            input_tokens: report.daily.iter().filter_map(|d| d.input_tokens).sum(),
            output_tokens: report.daily.iter().filter_map(|d| d.output_tokens).sum(),
            today_cost: today
                .and_then(|d| d.total_cost.or(d.cost_usd))
                .unwrap_or(0.0),
            today_tokens: today.and_then(|d| d.total_tokens).unwrap_or(0),
            days: report.daily.len(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// tests/fixtures/ccusage_daily.json: three days in ccusage's camelCase
    /// shape; the last day reports `costUSD` instead of `totalCost`.
    pub(crate) fn ccusage_fixture() -> DailyUsageReport {
        serde_json::from_str(include_str!("../../tests/fixtures/ccusage_daily.json"))
            .expect("ccusage fixture parses")
    }

    #[test]
    fn ccusage_totals_sum_the_report_and_take_today_from_the_last_day() {
        let totals = CcusageTotals::of(&ccusage_fixture());
        assert_eq!(
            totals,
            CcusageTotals {
                cost: 1.25 + 2.5 + 0.75,
                tokens: 1000 + 2000 + 500,
                input_tokens: 600 + 1500 + 300,
                output_tokens: 400 + 500 + 200,
                today_cost: 0.75,
                today_tokens: 500,
                days: 3,
            }
        );
    }

    #[test]
    fn ccusage_totals_of_an_empty_report_are_zero() {
        let totals = CcusageTotals::of(&DailyUsageReport { daily: Vec::new() });
        assert_eq!(totals.cost, 0.0);
        assert_eq!((totals.tokens, totals.today_tokens, totals.days), (0, 0, 0));
    }

    #[test]
    fn unauthorised_statuses_are_401_and_403_only() {
        use reqwest::StatusCode;
        for code in [401u16, 403] {
            assert!(matches!(
                classify_status(StatusCode::from_u16(code).unwrap()),
                HttpReply::Unauthorised
            ));
        }
        for code in [400u16, 404, 429, 500, 503] {
            assert!(matches!(
                classify_status(StatusCode::from_u16(code).unwrap()),
                HttpReply::Status(s) if s.as_u16() == code
            ));
        }
    }

    #[test]
    fn spend_line_converts_the_period_to_milliseconds() {
        match spend_line("7-day spend", 3.5, Some(7)) {
            MetricLine::Progress {
                label,
                used,
                limit,
                period_duration_ms,
                ..
            } => {
                assert_eq!(label, "7-day spend");
                assert_eq!((used, limit), (3.5, 50.0));
                assert_eq!(period_duration_ms, Some(7 * 24 * 3600 * 1000));
            }
            other => panic!("expected a progress line, got {other:?}"),
        }
    }
}
