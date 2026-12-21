//! The genai client must build where the system has no CA store. Linux only:
//! there `SSL_CERT_FILE` and `SSL_CERT_DIR` select the store, so an empty
//! directory stands in for a container without one. One test, because it
//! changes the environment of the whole process.
#![cfg(all(target_os = "linux", feature = "genai"))]

use terraphim_service::llm::build_llm_from_role;

#[test]
fn the_genai_client_builds_without_a_system_ca_store() {
    let empty = std::env::temp_dir().join(format!("genai-no-ca-store-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    // SAFETY: this is the only test in the binary and no other thread runs.
    unsafe {
        std::env::set_var("SSL_CERT_FILE", empty.join("missing.pem"));
        std::env::set_var("SSL_CERT_DIR", &empty);
    }

    let default = reqwest::Client::builder().build();
    let mut role = terraphim_config::Role::new("genai");
    role.llm_enabled = true;
    role.extra
        .insert("llm_provider".to_string(), serde_json::json!("genai"));
    role.extra.insert(
        "llm_model".to_string(),
        serde_json::json!("claude-haiku-5-5"),
    );
    let client = std::panic::catch_unwind(|| build_llm_from_role(&role).is_some());
    std::fs::remove_dir(&empty).unwrap();

    assert!(
        default.is_err(),
        "the store is not empty, so this test proves nothing"
    );
    assert!(client.expect("building the genai client does not panic"));
}
