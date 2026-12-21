use super::common::{
    CcusageTotals, UsageFuture, provider_usage, query_ccusage, spend_line, text_line,
};
use crate::{MetricLine, UsageProvider};
use std::time::Duration;

pub struct ClaudeProvider {
    ccusage: std::sync::Mutex<terraphim_ccusage::CcusageClient>,
}

impl ClaudeProvider {
    pub fn new() -> Self {
        Self {
            ccusage: std::sync::Mutex::new(
                terraphim_ccusage::CcusageClient::new(terraphim_ccusage::CcusageProvider::Claude)
                    .with_cache_ttl(Duration::from_secs(300)),
            ),
        }
    }
}

impl Default for ClaudeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageProvider for ClaudeProvider {
    fn id(&self) -> &str {
        "claude"
    }

    fn display_name(&self) -> &str {
        "Claude Code"
    }

    fn fetch_usage(&self) -> UsageFuture<'_> {
        Box::pin(async move {
            let report = query_ccusage(&self.ccusage, "claude", 7)?;
            Ok(provider_usage(
                "claude",
                "Claude Code",
                Some("Subscription".to_string()),
                claude_lines(&CcusageTotals::of(&report)),
            ))
        })
    }
}

/// The 7-day view of a ccusage report, with input and output split.
fn claude_lines(t: &CcusageTotals) -> Vec<MetricLine> {
    vec![
        spend_line("7-day spend", t.cost, Some(7)),
        text_line(
            "Today",
            format!("${:.2} ({} tokens)", t.today_cost, t.today_tokens),
        ),
        text_line(
            "7-day total",
            format!(
                "${:.2} ({} in / {} out / {} days)",
                t.cost, t.input_tokens, t.output_tokens, t.days
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_claude_provider_id() {
        let provider = ClaudeProvider::new();
        assert_eq!(provider.id(), "claude");
    }

    #[test]
    fn test_claude_provider_display_name() {
        let provider = ClaudeProvider::new();
        assert_eq!(provider.display_name(), "Claude Code");
    }

    #[test]
    fn test_claude_provider_default() {
        let provider = ClaudeProvider::default();
        assert_eq!(provider.id(), "claude");
    }

    #[test]
    fn claude_lines_from_the_fixture_report() {
        let report = crate::providers::common::tests::ccusage_fixture();
        let lines = claude_lines(&CcusageTotals::of(&report));
        assert_eq!(lines.len(), 3);
        assert!(
            matches!(&lines[0], MetricLine::Progress { label, used, period_duration_ms, .. }
            if label == "7-day spend" && (*used - 4.5).abs() < 1e-9
                && *period_duration_ms == Some(7 * 24 * 3600 * 1000))
        );
        assert!(matches!(&lines[1], MetricLine::Text { label, value, .. }
            if label == "Today" && value == "$0.75 (500 tokens)"));
        assert!(matches!(&lines[2], MetricLine::Text { label, value, .. }
            if label == "7-day total" && value == "$4.50 (2400 in / 1100 out / 3 days)"));
    }
}
