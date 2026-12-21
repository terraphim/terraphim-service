//! The thesaurus cache is content-addressed by the knowledge graph's source
//! hash (terraphim_persistence 3.0, ADR-3756 revision 2,
//! terraphim-ai#3756 comment 134090):
//! - an unchanged knowledge graph is served from the cache, with no rebuild;
//! - a changed one is a different key, so it is rebuilt, and the entry for
//!   the old hash is removed.
//!
//! Real files: a knowledge graph in a temp directory, built by the real
//! Logseq builder.

use ahash::AHashMap;
use serial_test::serial;
use std::fs;
use tempfile::tempdir;
use terraphim_automata::builder::compute_kg_source_hash;
use terraphim_config::{Config, ConfigId, ConfigState, KnowledgeGraph, KnowledgeGraphLocal, Role};
use terraphim_persistence::{DeviceStorage, Persistable};
use terraphim_service::TerraphimService;
use terraphim_types::{
    KnowledgeGraphInputType, NormalizedTerm, NormalizedTermValue, RelevanceFunction, RoleName,
    Thesaurus,
};

fn role(name: &RoleName, kg: &std::path::Path) -> Role {
    Role {
        shortname: Some("ca".to_string()),
        name: name.clone(),
        relevance_function: RelevanceFunction::TitleScorer,
        terraphim_it: false,
        theme: "default".to_string(),
        kg: Some(KnowledgeGraph {
            automata_path: None,
            knowledge_graph_local: Some(KnowledgeGraphLocal {
                input_type: KnowledgeGraphInputType::Markdown,
                path: kg.to_path_buf(),
            }),
            public: false,
            publish: false,
        }),
        haystacks: vec![],
        llm_enabled: false,
        llm_api_key: None,
        llm_model: None,
        llm_auto_summarize: false,
        llm_chat_enabled: false,
        llm_chat_system_prompt: None,
        llm_chat_model: None,
        llm_context_window: None,
        extra: AHashMap::new(),
        llm_router_enabled: false,
        llm_router_config: None,
    }
}

#[tokio::test]
#[serial]
async fn an_unchanged_graph_hits_the_cache_and_a_changed_one_rebuilds() {
    DeviceStorage::init_memory_only().await.unwrap();
    let kg = tempdir().unwrap();
    fs::write(
        kg.path().join("concept.md"),
        "# Concept\n\nsynonyms:: first-synonym\n",
    )
    .unwrap();
    let role_name = RoleName::new("Content Addressed Role");
    let mut config = Config {
        id: ConfigId::Embedded,
        default_role: role_name.clone(),
        selected_role: role_name.clone(),
        ..Config::default()
    };
    config
        .roles
        .insert(role_name.clone(), role(&role_name, kg.path()));
    let config_state = ConfigState::new(&mut config).await.unwrap();
    let mut service = TerraphimService::new(config_state);

    // First load: built from the knowledge graph and cached under its hash.
    let first = service.ensure_thesaurus_loaded(&role_name).await.unwrap();
    let hash1 = compute_kg_source_hash(kg.path()).unwrap().unwrap();
    assert_eq!(first.source_hash.as_deref(), Some(hash1.as_str()));
    let storage = DeviceStorage::instance().await.unwrap();
    let prefix = terraphim_persistence::thesaurus::role_prefix(first.name());
    let key1 = format!("{prefix}{hash1}.json");
    assert_eq!(storage.fastest().list(&prefix).await.unwrap(), [key1]);

    // Mark the cached entry: a second load that returns the mark came from
    // the cache, not from a rebuild.
    let mut marked = Thesaurus::new(first.name().to_string()).with_source_hash(hash1.clone());
    marked.insert(
        NormalizedTermValue::from("cache-marker"),
        NormalizedTerm::new(99, NormalizedTermValue::from("cache-marker")),
    );
    marked.save().await.unwrap();
    let second = service.ensure_thesaurus_loaded(&role_name).await.unwrap();
    assert!(
        second
            .get(&NormalizedTermValue::from("cache-marker"))
            .is_some(),
        "an unchanged knowledge graph must be served from the cache"
    );

    // Change the knowledge graph: a new hash, so the cache misses, the
    // thesaurus is rebuilt, and only the new hash's entry remains.
    fs::write(
        kg.path().join("concept.md"),
        "# Concept\n\nsynonyms:: second-synonym\n",
    )
    .unwrap();
    let hash2 = compute_kg_source_hash(kg.path()).unwrap().unwrap();
    assert_ne!(hash1, hash2);
    let third = service.ensure_thesaurus_loaded(&role_name).await.unwrap();
    assert_eq!(third.source_hash.as_deref(), Some(hash2.as_str()));
    assert!(
        third
            .get(&NormalizedTermValue::from("cache-marker"))
            .is_none(),
        "a changed knowledge graph must never be served from the old cache"
    );
    assert_eq!(
        storage.fastest().list(&prefix).await.unwrap(),
        [format!("{prefix}{hash2}.json")]
    );
}
