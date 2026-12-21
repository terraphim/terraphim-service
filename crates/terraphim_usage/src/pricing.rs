//! Per-model pricing table backed by `terraphim_types::spend::PriceBook`.
//!
//! All prices are stored as integer micro-USD per one million tokens. Legacy
//! TOML files that used floating point USD-per-million values are still loaded,
//! with values rounded to the nearest micro-USD.
//!
//! The price book version comes from a required top-level `version` string in
//! the price TOML, for example `version = "2026-11-01"`. Legacy files carry no
//! version and are given the version `legacy`.
//!
//! ## Migration to 2.0.0
//!
//! - `PricingTable::entries` is now `PricingTable::price_book`, a
//!   [`PriceBook`] holding the version and the entries.
//! - `PricingTable::find_pricing` now returns `Option<&TokenPrices>` (integer
//!   micro-USD per million tokens) instead of a floating point model pricing
//!   struct.
//! - `ExecutionRecord::cost_sub_cents` is now `cost_micro_usd`.
//! - New-format price TOML files must declare a top-level `version` string.

use std::path::Path;
use terraphim_types::spend::{PriceBook, PriceEntry, PriceVersion, TokenPrices};

/// TOML source for the embedded defaults.
const EMBEDDED_DEFAULTS_TOML: &str = r#"version = "embedded-2026-11-01"

[[entries]]
pattern = "openai/gpt-4o*"
input = 2500000
output = 10000000

[[entries]]
pattern = "openai/gpt-4o-mini*"
input = 150000
output = 600000

[[entries]]
pattern = "openai/gpt-4-turbo*"
input = 10000000
output = 30000000

[[entries]]
pattern = "openai/gpt-4"
input = 30000000
output = 60000000

[[entries]]
pattern = "openai/gpt-3.5-turbo*"
input = 500000
output = 1500000

[[entries]]
pattern = "openai/o1*"
input = 15000000
output = 60000000

[[entries]]
pattern = "openai/o3-mini*"
input = 1100000
output = 4400000

[[entries]]
pattern = "anthropic/claude-sonnet*"
input = 3000000
output = 15000000

[[entries]]
pattern = "anthropic/claude-opus*"
input = 15000000
output = 75000000

[[entries]]
pattern = "anthropic/claude-haiku*"
input = 800000
output = 4000000

[[entries]]
pattern = "anthropic/claude-3*"
input = 3000000
output = 15000000

[[entries]]
pattern = "google/gemini-2.5-pro*"
input = 1250000
output = 10000000

[[entries]]
pattern = "google/gemini-2.0-flash*"
input = 100000
output = 400000

[[entries]]
pattern = "google/gemini-1.5-pro*"
input = 1250000
output = 5000000

[[entries]]
pattern = "google/gemini-1.5-flash*"
input = 75000
output = 300000

[[entries]]
pattern = "meta/llama-3.3-70b*"
input = 560000
output = 760000

[[entries]]
pattern = "meta/llama-3.1-405b*"
input = 2400000
output = 2400000

[[entries]]
pattern = "deepseek/deepseek-chat*"
input = 270000
output = 1100000

[[entries]]
pattern = "deepseek/deepseek-r1*"
input = 550000
output = 2190000

[[entries]]
pattern = "mistral/mistral-large*"
input = 2000000
output = 6000000

[[entries]]
pattern = "mistral/mistral-small*"
input = 200000
output = 600000

[[entries]]
pattern = "ollama/*"
input = 0
output = 0
"#;

/// A thin wrapper around [`PriceBook`] that preserves the existing TOML loading
/// and lookup behaviour of this crate.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PricingTable {
    #[serde(flatten)]
    pub price_book: PriceBook,
}

impl PricingTable {
    /// Return the embedded default price book.
    pub fn embedded_defaults() -> Self {
        let raw: RawPricingTable =
            toml::from_str(EMBEDDED_DEFAULTS_TOML).expect("embedded defaults TOML is valid");
        Self {
            price_book: PriceBook {
                version: PriceVersion(raw.version),
                entries: raw.entries.into_iter().map(normalise_entry).collect(),
            },
        }
    }

    /// Load a price book from `path`, merging its entries into the embedded
    /// defaults. The price book version is the `version` string of the file, or
    /// `legacy` for the legacy shape.
    ///
    /// If the file cannot be read or parsed, the embedded defaults are returned
    /// unchanged.
    pub fn load(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let parsed = toml::from_str::<RawPricingTable>(&text)
                    .map_err(|e| e.to_string())
                    .and_then(|raw| {
                        if raw.version.is_empty()
                            || raw.version.len() > terraphim_types::spend::PRICE_VERSION_MAX_BYTES
                        {
                            return Err(format!(
                                "price version must be 1 to {} bytes, got {}",
                                terraphim_types::spend::PRICE_VERSION_MAX_BYTES,
                                raw.version.len()
                            ));
                        }
                        let entries = raw
                            .entries
                            .into_iter()
                            .map(normalise_entry)
                            .collect::<Vec<_>>();
                        Ok((PriceVersion(raw.version), entries))
                    })
                    .or_else(|new_err| {
                        tracing::warn!(
                            "Failed to parse pricing TOML at {} as new format: {}",
                            path.display(),
                            new_err
                        );
                        toml::from_str::<LegacyPricingTable>(&text)
                            .map_err(|e| e.to_string())
                            .and_then(|legacy| {
                                legacy
                                    .entries
                                    .into_iter()
                                    .map(|e| PriceEntry::try_from(e).map(normalise_entry))
                                    .collect::<Result<Vec<_>, String>>()
                            })
                            .map(|entries| (PriceVersion("legacy".to_string()), entries))
                            .map_err(|legacy_err| {
                                tracing::warn!(
                                    "Failed to parse pricing TOML at {} as legacy format: {}",
                                    path.display(),
                                    legacy_err
                                );
                                legacy_err
                            })
                    });

                match parsed {
                    Ok((version, entries)) => {
                        let mut merged = Self::embedded_defaults();
                        merged.price_book.version = version;
                        merged.price_book.entries.extend(entries);
                        merged
                    }
                    Err(_) => Self::embedded_defaults(),
                }
            }
            Err(_) => Self::embedded_defaults(),
        }
    }

    /// Load the default user pricing file, falling back to embedded defaults.
    pub fn load_default_path() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = Path::new(&home).join(".config/terraphim/pricing.toml");
        Self::load(&path)
    }

    /// Return the version of the price book source.
    pub fn version(&self) -> &PriceVersion {
        &self.price_book.version
    }

    /// Look up the prices for a `provider/model` string. Matching is
    /// case-insensitive.
    pub fn find_pricing(&self, model: &str) -> Option<&TokenPrices> {
        let lower = model.to_lowercase();
        let (provider, model_name) = lower.split_once('/')?;
        self.price_book.lookup(provider, model_name)
    }

    /// Calculate an approximate cost in USD for the given token counts.
    ///
    /// This method exists for backwards compatibility with callers that expect
    /// a floating point result. New code should call [`TokenPrices::cost`],
    /// which returns an exact [`MicroUsd`] value without precision loss.
    #[deprecated(
        since = "2.0.0",
        note = "Use TokenPrices::cost for exact micro-USD pricing instead of this f64 approximation."
    )]
    pub fn calculate_cost(
        &self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Option<f64> {
        self.find_pricing(model).map(|prices| {
            let tokens = terraphim_types::spend::TokenCounts {
                input_fresh: input_tokens,
                output: output_tokens,
                ..Default::default()
            };
            let micro = prices.cost(&tokens);
            micro.0 as f64 / 1_000_000.0
        })
    }
}

/// New-format TOML table. The `version` string is required.
#[derive(serde::Deserialize)]
struct RawPricingTable {
    version: String,
    entries: Vec<PriceEntry>,
}

/// Legacy TOML entry shape using `model_pattern` and f64 USD-per-million
/// prices.
#[derive(serde::Deserialize)]
struct LegacyModelPricing {
    model_pattern: String,
    input_cost_per_million_tokens: f64,
    output_cost_per_million_tokens: f64,
}

#[derive(serde::Deserialize)]
struct LegacyPricingTable {
    entries: Vec<LegacyModelPricing>,
}

impl TryFrom<LegacyModelPricing> for PriceEntry {
    type Error = String;

    fn try_from(legacy: LegacyModelPricing) -> Result<Self, Self::Error> {
        Ok(Self {
            pattern: legacy.model_pattern,
            prices: TokenPrices {
                input: usd_per_million_to_micro_usd(legacy.input_cost_per_million_tokens)?,
                output: usd_per_million_to_micro_usd(legacy.output_cost_per_million_tokens)?,
                cache_read: None,
                cache_write: None,
            },
        })
    }
}

/// Lowercase a price entry pattern so lookups are case-insensitive.
fn normalise_entry(mut entry: PriceEntry) -> PriceEntry {
    entry.pattern = entry.pattern.to_lowercase();
    entry
}

/// Convert a legacy USD-per-million price to micro-USD per million tokens.
/// Values are rounded to the nearest micro-USD using half-away-from-zero.
/// Non-finite, negative and out-of-range values are rejected.
fn usd_per_million_to_micro_usd(value: f64) -> Result<i64, String> {
    if !value.is_finite() {
        return Err(format!("price {value} is not finite"));
    }
    if value < 0.0 {
        return Err(format!("price {value} is negative"));
    }
    let micro = (value * 1_000_000.0).round();
    // `i64::MAX as f64` rounds up to 2^63, which is itself out of range.
    if micro >= i64::MAX as f64 {
        return Err(format!("price {value} is out of range"));
    }
    Ok(micro as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_embedded_defaults_count() {
        let table = PricingTable::embedded_defaults();
        assert!(table.price_book.entries.len() >= 20);
    }

    #[test]
    fn test_exact_match() {
        let table = PricingTable::embedded_defaults();
        let p = table.find_pricing("openai/gpt-4").unwrap();
        assert_eq!(p.input, 30_000_000);
    }

    #[test]
    fn test_glob_match() {
        let table = PricingTable::embedded_defaults();
        let p = table.find_pricing("openai/gpt-4o-mini-2024-07-18").unwrap();
        assert_eq!(p.input, 150_000);
    }

    #[test]
    fn test_case_insensitive() {
        let table = PricingTable::embedded_defaults();
        assert!(table.find_pricing("OpenAI/GPT-4o-mini").is_some());
    }

    #[test]
    #[allow(deprecated)]
    fn test_ollama_free() {
        let table = PricingTable::embedded_defaults();
        let cost = table.calculate_cost("ollama/llama3", 1000, 500).unwrap();
        assert_eq!(cost, 0.0);
    }

    #[test]
    fn test_unknown_model() {
        let table = PricingTable::embedded_defaults();
        assert!(table.find_pricing("unknown/model").is_none());
    }

    #[test]
    #[allow(deprecated)]
    fn test_calculate_cost_known() {
        let table = PricingTable::embedded_defaults();
        let cost = table
            .calculate_cost("anthropic/claude-sonnet-4-20250514", 1_000_000, 500_000)
            .unwrap();
        assert!((cost - 10.50).abs() < 0.001);
    }

    #[test]
    fn test_load_missing_file() {
        let table = PricingTable::load(Path::new("/nonexistent/pricing.toml"));
        assert!(table.price_book.entries.len() >= 20);
    }

    #[test]
    fn test_toml_roundtrip() {
        let table = PricingTable::embedded_defaults();
        let toml_str = toml::to_string(&table).unwrap();
        let parsed: PricingTable = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            parsed.price_book.entries.len(),
            table.price_book.entries.len()
        );
        assert_eq!(parsed.price_book.version, table.price_book.version);
    }

    #[test]
    fn pricing_toml_with_cache_prices_round_trip() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "terraphim-pricing-cache-{}.toml",
            std::process::id()
        ));
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(
                br#"version = "test-1"

[[entries]]
pattern = "bailian/qwen3.8-*"
input = 100000
output = 200000
cache_read = 50000
cache_write = 150000
"#,
            )
            .unwrap();
        }

        let table = PricingTable::load(&path);
        let prices = table.find_pricing("bailian/qwen3.8-flash").unwrap();
        assert_eq!(prices.input, 100_000);
        assert_eq!(prices.output, 200_000);
        assert_eq!(prices.cache_read, Some(50_000));
        assert_eq!(prices.cache_write, Some(150_000));

        // Serialise back to TOML and ensure cache prices survive the round trip.
        let toml_str = toml::to_string(&table).unwrap();
        let reparsed: PricingTable = toml::from_str(&toml_str).unwrap();
        let reparsed_prices = reparsed.find_pricing("bailian/qwen3.8-flash").unwrap();
        assert_eq!(reparsed_prices.cache_read, Some(50_000));
        assert_eq!(reparsed_prices.cache_write, Some(150_000));

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn price_version_comes_from_toml() {
        let path = std::env::temp_dir().join(format!(
            "terraphim-pricing-version-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            b"version = \"2026-11-01\"\n\n[[entries]]\npattern = \"a/b*\"\ninput = 1\noutput = 2\n",
        )
        .unwrap();

        let table = PricingTable::load(&path);
        assert_eq!(table.version().0, "2026-11-01");
        assert_eq!(table.find_pricing("a/bc").unwrap().input, 1);
        assert_eq!(
            PricingTable::embedded_defaults().version().0,
            "embedded-2026-11-01"
        );

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn new_shape_toml_without_version_is_rejected() {
        let path = std::env::temp_dir().join(format!(
            "terraphim-pricing-noversion-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            b"[[entries]]\npattern = \"a/b*\"\ninput = 1\noutput = 2\n",
        )
        .unwrap();

        let table = PricingTable::load(&path);
        assert_eq!(table.version().0, "embedded-2026-11-01");
        assert!(table.find_pricing("a/bc").is_none());

        std::fs::remove_file(&path).unwrap();
    }

    fn load_with_version(tag: &str, version: &str) -> PricingTable {
        let path = std::env::temp_dir().join(format!(
            "terraphim-pricing-{}-{}.toml",
            tag,
            std::process::id()
        ));
        std::fs::write(
            &path,
            format!(
                "version = \"{}\"\n\n[[entries]]\npattern = \"v/m*\"\ninput = 1\noutput = 2\n",
                version
            ),
        )
        .unwrap();
        let table = PricingTable::load(&path);
        std::fs::remove_file(&path).unwrap();
        table
    }

    #[test]
    fn price_version_empty_is_rejected() {
        let table = load_with_version("emptyver", "");
        assert_eq!(table.version().0, "embedded-2026-11-01");
        assert!(table.find_pricing("v/mx").is_none());
    }

    #[test]
    fn price_version_over_64_bytes_is_rejected() {
        let table = load_with_version("longver", &"a".repeat(65));
        assert_eq!(table.version().0, "embedded-2026-11-01");
        assert!(table.find_pricing("v/mx").is_none());
    }

    #[test]
    fn price_version_of_64_bytes_is_accepted() {
        let label = "a".repeat(64);
        let table = load_with_version("maxver", &label);
        assert_eq!(table.version().0, label);
        assert!(table.find_pricing("v/mx").is_some());
    }

    #[test]
    fn legacy_toml_gets_legacy_version() {
        let path = std::env::temp_dir().join(format!(
            "terraphim-pricing-legacyver-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            b"[[entries]]\nmodel_pattern = \"l/m*\"\ninput_cost_per_million_tokens = 1.0\noutput_cost_per_million_tokens = 2.0\n",
        )
        .unwrap();
        assert_eq!(PricingTable::load(&path).version().0, "legacy");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn micro_usd_conversion_rounds_half_away_from_zero() {
        assert_eq!(usd_per_million_to_micro_usd(0.0000025), Ok(3));
        assert_eq!(usd_per_million_to_micro_usd(0.0000015), Ok(2));
        assert_eq!(usd_per_million_to_micro_usd(1.23), Ok(1_230_000));
    }

    #[test]
    fn micro_usd_conversion_rejects_invalid_values() {
        assert!(usd_per_million_to_micro_usd(f64::NAN).is_err());
        assert!(usd_per_million_to_micro_usd(f64::INFINITY).is_err());
        assert!(usd_per_million_to_micro_usd(f64::NEG_INFINITY).is_err());
        assert!(usd_per_million_to_micro_usd(-1.0).is_err());
        assert!(usd_per_million_to_micro_usd(1.0e20).is_err());
    }

    #[test]
    fn legacy_toml_with_invalid_price_falls_back_to_defaults() {
        let path = std::env::temp_dir().join(format!(
            "terraphim-pricing-legacybad-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            b"[[entries]]\nmodel_pattern = \"l/m*\"\ninput_cost_per_million_tokens = -1.0\noutput_cost_per_million_tokens = nan\n",
        )
        .unwrap();
        let table = PricingTable::load(&path);
        assert_eq!(table.version().0, "embedded-2026-11-01");
        assert!(table.find_pricing("l/m1").is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn legacy_toml_still_loads() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "terraphim-pricing-legacy-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &path,
            br#"[[entries]]
model_pattern = "legacy/model*"
input_cost_per_million_tokens = 1.23
output_cost_per_million_tokens = 4.56
"#,
        )
        .unwrap();

        let table = PricingTable::load(&path);
        let prices = table.find_pricing("legacy/model-v1").unwrap();
        assert_eq!(prices.input, 1_230_000);
        assert_eq!(prices.output, 4_560_000);

        std::fs::remove_file(&path).unwrap();
    }
}
