use super::common::{
    CcusageTotals, UsageFuture, provider_usage, query_ccusage, spend_line, text_line,
};
use crate::{MetricLine, UsageProvider};
use std::time::Duration;

pub struct CcusageProvider {
    client: std::sync::Mutex<terraphim_ccusage::CcusageClient>,
}

impl CcusageProvider {
    pub fn new() -> Self {
        let client =
            terraphim_ccusage::CcusageClient::new(terraphim_ccusage::CcusageProvider::Claude)
                .with_cache_ttl(Duration::from_secs(300));
        Self {
            client: std::sync::Mutex::new(client),
        }
    }
}

impl Default for CcusageProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageProvider for CcusageProvider {
    fn id(&self) -> &str {
        "ccusage"
    }

    fn display_name(&self) -> &str {
        "Claude Code (ccusage)"
    }

    fn fetch_usage(&self) -> UsageFuture<'_> {
        Box::pin(async move {
            let report = query_ccusage(&self.client, "ccusage", 30)?;
            Ok(provider_usage(
                "ccusage",
                "Claude Code (ccusage)",
                None,
                ccusage_lines(&CcusageTotals::of(&report)),
            ))
        })
    }
}

/// The 30-day view of a ccusage report.
fn ccusage_lines(t: &CcusageTotals) -> Vec<MetricLine> {
    vec![
        spend_line("30-day spend", t.cost, Some(30)),
        text_line(
            "Today",
            format!("${:.2} ({} tokens)", t.today_cost, t.today_tokens),
        ),
        text_line(
            "30-day total",
            format!("${:.2} ({} tokens, {} days)", t.cost, t.tokens, t.days),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ccusage_provider_id() {
        let provider = CcusageProvider::new();
        assert_eq!(provider.id(), "ccusage");
    }

    #[test]
    fn test_ccusage_provider_display_name() {
        let provider = CcusageProvider::new();
        assert_eq!(provider.display_name(), "Claude Code (ccusage)");
    }

    #[test]
    fn ccusage_lines_from_the_fixture_report() {
        let report = crate::providers::common::tests::ccusage_fixture();
        let lines = ccusage_lines(&CcusageTotals::of(&report));
        assert_eq!(lines.len(), 3);
        assert!(matches!(&lines[0], MetricLine::Progress { label, used, .. }
            if label == "30-day spend" && (*used - 4.5).abs() < 1e-9));
        assert!(matches!(&lines[1], MetricLine::Text { label, value, .. }
            if label == "Today" && value == "$0.75 (500 tokens)"));
        assert!(matches!(&lines[2], MetricLine::Text { label, value, .. }
            if label == "30-day total" && value == "$4.50 (3500 tokens, 3 days)"));
    }
}
