use super::common::{UsageFuture, fetch_failed, provider_usage, spend_line, text_line};
use crate::{MetricLine, UsageError, UsageProvider};
use std::path::PathBuf;

pub struct OpenCodeGoProvider {
    db_path: PathBuf,
}

impl OpenCodeGoProvider {
    pub fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        Self {
            db_path: PathBuf::from(format!("{}/.local/share/opencode/opencode.db", home)),
        }
    }

    pub fn with_db_path(path: PathBuf) -> Self {
        Self { db_path: path }
    }
}

impl Default for OpenCodeGoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeGoProvider {
    fn query_sqlite(&self, query: &str) -> std::result::Result<String, std::io::Error> {
        let output = std::process::Command::new("sqlite3")
            .arg("-json")
            .arg(&self.db_path)
            .arg(query)
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(std::io::Error::other(format!("sqlite3 failed: {}", stderr)));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

impl UsageProvider for OpenCodeGoProvider {
    fn id(&self) -> &str {
        "opencode-go"
    }

    fn display_name(&self) -> &str {
        "OpenCode Go"
    }

    fn fetch_usage(&self) -> UsageFuture<'_> {
        Box::pin(async move {
            if !self.db_path.exists() {
                return Err(UsageError::ProviderNotFound(
                    "opencode-go database not found".to_string(),
                ));
            }

            if which::which("sqlite3").is_err() {
                return Err(fetch_failed(
                    "opencode-go",
                    "sqlite3 CLI not found. Install sqlite3 to query OpenCode Go usage.",
                ));
            }

            let query = "SELECT json_extract(data, '$.role') as role, COUNT(*) as count, SUM(CASE WHEN json_extract(data, '$.cost') IS NOT NULL THEN json_extract(data, '$.cost') ELSE 0 END) as total_cost, SUM(json_extract(data, '$.tokens.input')) as input_tokens, SUM(json_extract(data, '$.tokens.output')) as output_tokens FROM message GROUP BY json_extract(data, '$.role')";

            let json_str = self
                .query_sqlite(query)
                .map_err(|e| fetch_failed("opencode-go", e))?;

            let rows: Vec<serde_json::Value> = serde_json::from_str(&json_str).unwrap_or_default();

            Ok(provider_usage(
                "opencode-go",
                "OpenCode Go",
                None,
                opencode_go_lines(&rows),
            ))
        })
    }
}

/// Metric lines from the per-role rows of the message query (sqlite3 -json).
fn opencode_go_lines(rows: &[serde_json::Value]) -> Vec<MetricLine> {
    let mut total_cost: f64 = 0.0;
    let mut total_messages: i64 = 0;
    let mut assistant_count: i64 = 0;
    let mut input_tokens: i64 = 0;
    let mut output_tokens: i64 = 0;

    for row in rows {
        if let Some(cost) = row.get("total_cost").and_then(|v| v.as_f64()) {
            total_cost += cost;
        }
        if let Some(count) = row.get("count").and_then(|v| v.as_i64()) {
            total_messages += count;
        }
        if let Some(tokens) = row.get("input_tokens").and_then(|v| v.as_i64()) {
            input_tokens += tokens;
        }
        if let Some(tokens) = row.get("output_tokens").and_then(|v| v.as_i64()) {
            output_tokens += tokens;
        }
        if row
            .get("role")
            .and_then(|v| v.as_str())
            .map(|r| r == "assistant")
            .unwrap_or(false)
        {
            assistant_count = row.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        }
    }

    vec![
        spend_line("Total spend", total_cost, None),
        text_line(
            "Messages",
            format!(
                "{} total ({} assistant responses)",
                total_messages, assistant_count
            ),
        ),
        text_line(
            "Tokens",
            format!("{} in / {} out", input_tokens, output_tokens),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_opencode_go_provider_id() {
        let provider = OpenCodeGoProvider::new();
        assert_eq!(provider.id(), "opencode-go");
    }

    #[test]
    fn test_opencode_go_provider_display_name() {
        let provider = OpenCodeGoProvider::new();
        assert_eq!(provider.display_name(), "OpenCode Go");
    }

    #[test]
    fn test_opencode_go_missing_db() {
        let provider = OpenCodeGoProvider::with_db_path(PathBuf::from("/nonexistent/opencode.db"));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(provider.fetch_usage());
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, UsageError::ProviderNotFound(ref msg) if msg.contains("not found")),
            "Expected ProviderNotFound, got {:?}",
            err
        );
    }

    #[test]
    fn opencode_go_lines_from_the_fixture_rows() {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/opencode_go_rows.json"))
                .unwrap();
        let lines = opencode_go_lines(&rows);
        assert_eq!(lines.len(), 3);
        assert!(
            matches!(&lines[0], MetricLine::Progress { label, used, period_duration_ms, .. }
            if label == "Total spend" && (*used - 1.5).abs() < 1e-9 && period_duration_ms.is_none())
        );
        assert!(matches!(&lines[1], MetricLine::Text { label, value, .. }
            if label == "Messages" && value == "7 total (3 assistant responses)"));
        assert!(matches!(&lines[2], MetricLine::Text { label, value, .. }
            if label == "Tokens" && value == "1000 in / 450 out"));
    }
}
