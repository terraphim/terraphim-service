//! Integration tests for LLM proxy functionality
//!
//! These tests verify that the z.ai proxy integration works correctly
//! with environment variables and fallback mechanisms.
//!
//! A test that needs environment variables runs its body as an `#[ignore]`d
//! `_child` test in a child process, with the variables set or removed on the
//! child only (`child_env`; terraphim-core #28). The parent keeps the
//! `RUN_LLM_PROXY_INTEGRATION_TESTS` gate where the test had it.

mod child_env;

use std::time::Duration;
use terraphim_service::llm_proxy::{LlmProxyClient, ProxyConfig};

#[test]
fn test_llm_proxy_auto_configuration() {
    if std::env::var("RUN_LLM_PROXY_INTEGRATION_TESTS")
        .map(|v| v != "1" && !v.eq_ignore_ascii_case("true"))
        .unwrap_or(true)
    {
        eprintln!(
            "Skipping: set RUN_LLM_PROXY_INTEGRATION_TESTS=1 to run llm proxy integration tests"
        );
        return;
    }
    child_env::run_child_test(
        "test_llm_proxy_auto_configuration_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token-123")),
        ],
    );
}

#[tokio::test]
#[ignore = "child process of test_llm_proxy_auto_configuration"]
async fn test_llm_proxy_auto_configuration_child() {
    child_env::require_child_of("test_llm_proxy_auto_configuration_child");
    // z.ai proxy environment variables: set by the parent on this process.

    // Create proxy client
    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Verify auto-configuration
    assert!(
        client
            .configured_providers()
            .contains(&"anthropic".to_string())
    );

    let config = client.get_config("anthropic").unwrap();
    assert_eq!(config.provider, "anthropic");
    assert_eq!(
        config.base_url.as_ref().unwrap(),
        "https://api.z.ai/api/anthropic"
    );
    assert_eq!(config.api_key.as_ref().unwrap(), "test-token-123");

    // Test effective URL resolution
    let effective_url = client.get_effective_url("anthropic").unwrap();
    assert_eq!(effective_url, "https://api.z.ai/api/anthropic");

    // Verify proxy detection
    assert!(client.is_using_proxy("anthropic"));
}

#[test]
fn test_llm_proxy_fallback_mechanism() {
    if std::env::var("RUN_LLM_PROXY_INTEGRATION_TESTS")
        .map(|v| v != "1" && !v.eq_ignore_ascii_case("true"))
        .unwrap_or(true)
    {
        eprintln!(
            "Skipping: set RUN_LLM_PROXY_INTEGRATION_TESTS=1 to run llm proxy integration tests"
        );
        return;
    }
    child_env::run_child_test(
        "test_llm_proxy_fallback_mechanism_child",
        &[("ANTHROPIC_BASE_URL", None), ("ANTHROPIC_AUTH_TOKEN", None)],
    );
}

#[tokio::test]
#[ignore = "child process of test_llm_proxy_fallback_mechanism"]
async fn test_llm_proxy_fallback_mechanism_child() {
    child_env::require_child_of("test_llm_proxy_fallback_mechanism_child");
    // Proxy env vars removed by the parent, so this tests the true fallback path.

    // Test without proxy configuration (fallback to direct)
    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Should fall back to direct endpoint
    let effective_url = client.get_effective_url("anthropic").unwrap();
    assert_eq!(effective_url, "https://api.anthropic.com");

    // Should not be using proxy
    assert!(!client.is_using_proxy("anthropic"));
}

#[test]
fn test_multiple_provider_configuration() {
    if std::env::var("RUN_LLM_PROXY_INTEGRATION_TESTS")
        .map(|v| v != "1" && !v.eq_ignore_ascii_case("true"))
        .unwrap_or(true)
    {
        eprintln!(
            "Skipping: set RUN_LLM_PROXY_INTEGRATION_TESTS=1 to run llm proxy integration tests"
        );
        return;
    }
    child_env::run_child_test(
        "test_multiple_provider_configuration_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("anthropic-token")),
            (
                "OPENROUTER_BASE_URL",
                Some("https://proxy.openrouter.ai/api/v1"),
            ),
            ("OPENROUTER_API_KEY", Some("openrouter-token")),
            ("OLLAMA_BASE_URL", Some("http://custom-ollama:11434")),
        ],
    );
}

#[tokio::test]
#[ignore = "child process of test_multiple_provider_configuration"]
async fn test_multiple_provider_configuration_child() {
    child_env::require_child_of("test_multiple_provider_configuration_child");
    // Multiple providers: configured by the parent through the environment.

    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Verify all providers are configured
    let providers = client.configured_providers();
    assert!(providers.contains(&"anthropic".to_string()));
    assert!(providers.contains(&"openrouter".to_string()));
    assert!(providers.contains(&"ollama".to_string()));

    // Test effective URLs for each provider
    assert_eq!(
        client.get_effective_url("anthropic").unwrap(),
        "https://api.z.ai/api/anthropic"
    );
    assert_eq!(
        client.get_effective_url("openrouter").unwrap(),
        "https://proxy.openrouter.ai/api/v1"
    );
    assert_eq!(
        client.get_effective_url("ollama").unwrap(),
        "http://custom-ollama:11434"
    );
}

#[tokio::test]
async fn test_custom_proxy_configuration() {
    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Create custom proxy configuration
    let config = ProxyConfig::new(
        "anthropic".to_string(),
        "claude-3-sonnet-20240229".to_string(),
    )
    .with_base_url("https://custom-proxy.example.com/anthropic".to_string())
    .with_api_key("custom-api-key".to_string())
    .with_timeout(Duration::from_secs(60))
    .with_fallback(true);

    // Apply configuration
    let mut client = client;
    client.configure(config);

    // Verify configuration
    let stored_config = client.get_config("anthropic").unwrap();
    assert_eq!(stored_config.model, "claude-3-sonnet-20240229");
    assert_eq!(
        stored_config.base_url.as_ref().unwrap(),
        "https://custom-proxy.example.com/anthropic"
    );
    assert_eq!(stored_config.api_key.as_ref().unwrap(), "custom-api-key");
    assert_eq!(stored_config.timeout, Duration::from_secs(60));
    assert!(stored_config.enable_fallback);
}

#[test]
fn test_connectivity_testing() {
    child_env::run_child_test(
        "test_connectivity_testing_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token")),
        ],
    );
}

#[tokio::test]
#[ignore = "child process of test_connectivity_testing"]
async fn test_connectivity_testing_child() {
    child_env::require_child_of("test_connectivity_testing_child");
    // Test proxy configuration: set by the parent through the environment.

    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Test connectivity (this will likely fail with test token, but should not panic)
    let result = client.test_connectivity("anthropic").await;

    // The result should be either Ok(false) (connection worked but auth failed)
    // or Err (network error), but never panic
    match result {
        Ok(success) => {
            println!("Connectivity test result: {}", success);
        }
        Err(e) => {
            println!("Connectivity test error: {}", e);
        }
    }

    // Test connectivity for all providers
    let results = client.test_all_connectivity().await;
    assert!(results.contains_key("anthropic"));
}

#[test]
fn test_proxy_url_detection() {
    // z.ai URL, then a non-z.ai URL: two children, one environment each.
    child_env::run_child_test(
        "test_proxy_url_detection_zai_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token")),
        ],
    );
    child_env::run_child_test(
        "test_proxy_url_detection_other_child",
        &[
            (
                "ANTHROPIC_BASE_URL",
                Some("https://api.other-provider.com/anthropic"),
            ),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token")),
        ],
    );
}

#[test]
#[ignore = "child process of test_proxy_url_detection"]
fn test_proxy_url_detection_zai_child() {
    child_env::require_child_of("test_proxy_url_detection_zai_child");
    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();
    let config = client.get_config("anthropic").unwrap();

    assert!(config.base_url.clone().unwrap().contains("z.ai"));
}

#[test]
#[ignore = "child process of test_proxy_url_detection"]
fn test_proxy_url_detection_other_child() {
    child_env::require_child_of("test_proxy_url_detection_other_child");
    let client2 = LlmProxyClient::new("anthropic".to_string()).unwrap();
    let config2 = client2.get_config("anthropic").unwrap();

    assert!(!config2.base_url.clone().unwrap().contains("z.ai"));
}

#[test]
fn test_configuration_logging() {
    child_env::run_child_test(
        "test_configuration_logging_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token")),
            ("OPENROUTER_API_KEY", Some("openrouter-token")),
        ],
    );
}

#[tokio::test]
#[ignore = "child process of test_configuration_logging"]
async fn test_configuration_logging_child() {
    child_env::require_child_of("test_configuration_logging_child");
    // Multiple providers: configured by the parent through the environment.

    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // This should not panic and should log configuration
    client.log_configuration();

    // Verify default provider is set
    assert_eq!(client.default_provider, "anthropic");
}

#[test]
fn test_proxy_config_builder() {
    // Test configuration builder pattern
    let config = ProxyConfig::new("test-provider".to_string(), "test-model".to_string())
        .with_base_url("https://test-proxy.com".to_string())
        .with_api_key("test-key".to_string())
        .with_timeout(Duration::from_secs(45))
        .with_fallback(false);

    assert_eq!(config.provider, "test-provider");
    assert_eq!(config.model, "test-model");
    assert_eq!(config.base_url.unwrap(), "https://test-proxy.com");
    assert_eq!(config.api_key.unwrap(), "test-key");
    assert_eq!(config.timeout, Duration::from_secs(45));
    assert!(!config.enable_fallback);
}

#[test]
fn test_environment_variable_precedence() {
    if std::env::var("RUN_LLM_PROXY_INTEGRATION_TESTS")
        .map(|v| v != "1" && !v.eq_ignore_ascii_case("true"))
        .unwrap_or(true)
    {
        eprintln!(
            "Skipping: set RUN_LLM_PROXY_INTEGRATION_TESTS=1 to run llm proxy integration tests"
        );
        return;
    }
    child_env::run_child_test(
        "test_environment_variable_precedence_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("auth-token-value")),
            ("ANTHROPIC_API_KEY", Some("api-key-value")),
        ],
    );
}

#[test]
#[ignore = "child process of test_environment_variable_precedence"]
fn test_environment_variable_precedence_child() {
    child_env::require_child_of("test_environment_variable_precedence_child");
    // Test that ANTHROPIC_AUTH_TOKEN takes precedence over ANTHROPIC_API_KEY

    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();
    let config = client.get_config("anthropic").unwrap();

    // Should prefer ANTHROPIC_AUTH_TOKEN
    assert_eq!(config.api_key.clone().unwrap(), "auth-token-value");
}

#[test]
fn test_error_handling() {
    // Test client creation with invalid provider
    let client = LlmProxyClient::new("invalid-provider".to_string());
    assert!(client.is_ok());

    let client = client.unwrap();

    // Test get_config for non-existent provider
    assert!(client.get_config("non-existent").is_none());

    // Test get_effective_url for unsupported provider
    assert!(client.get_effective_url("unsupported-provider").is_none());

    // Test is_using_proxy for non-existent provider
    assert!(!client.is_using_proxy("non-existent"));
}

#[test]
fn test_concurrent_connectivity_tests() {
    child_env::run_child_test(
        "test_concurrent_connectivity_tests_child",
        &[
            ("ANTHROPIC_BASE_URL", Some("https://api.z.ai/api/anthropic")),
            ("ANTHROPIC_AUTH_TOKEN", Some("test-token")),
            ("OPENROUTER_API_KEY", Some("test-token")),
        ],
    );
}

#[tokio::test]
#[ignore = "child process of test_concurrent_connectivity_tests"]
async fn test_concurrent_connectivity_tests_child() {
    child_env::require_child_of("test_concurrent_connectivity_tests_child");
    // Multiple providers: configured by the parent through the environment.

    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Test concurrent connectivity checks
    let results = client.test_all_connectivity().await;

    // Should have results for all configured providers
    assert!(!results.is_empty());
    for provider in client.configured_providers() {
        assert!(results.contains_key(&provider));
    }
}

#[tokio::test]
#[ignore = "flaky: hits external httpbin.org, timing-dependent on network conditions"]
async fn test_timeout_configuration() {
    let client = LlmProxyClient::new("anthropic".to_string()).unwrap();

    // Create configuration with short timeout for testing
    let config = ProxyConfig::new(
        "anthropic".to_string(),
        "claude-3-sonnet-20240229".to_string(),
    )
    .with_base_url("https://httpbin.org/delay/10".to_string()) // Will timeout
    .with_timeout(Duration::from_millis(100))
    .with_fallback(false);

    let mut client = client;
    client.configure(config);

    // Test connectivity with short timeout
    let start = std::time::Instant::now();
    let result = client.test_connectivity("anthropic").await;
    let duration = start.elapsed();

    // Should timeout quickly (under 5 seconds)
    assert!(duration < Duration::from_secs(5));

    match result {
        Ok(_) => println!("Unexpected success"),
        Err(e) => println!("Expected timeout/error: {}", e),
    }
}
