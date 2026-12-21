//! The `grepapp` feature gates the grep.app haystack; it is off by default in
//! 3.0.0 (terraphim-service#111). One test runs without the feature, one with
//! it. Both are network-free: a role searches a local Ripgrep haystack in a
//! temp dir next to a GrepApp haystack, and a small log sink records what the
//! indexer reports.

use std::sync::{Mutex, Once};

use serial_test::serial;
use tempfile::TempDir;
use terraphim_config::{ConfigBuilder, ConfigState, Haystack, Role, ServiceType};
use terraphim_middleware::search_haystacks;
use terraphim_types::{Index, RelevanceFunction, RoleName, SearchQuery};

const GREPAPP: &str = "https://grep.app";
const ROLE: &str = "GrepApp Feature";

/// Records every log message, so a test can check what the indexer reported.
struct LogSink;

static RECORDS: Mutex<Vec<(log::Level, String)>> = Mutex::new(Vec::new());
static INSTALL: Once = Once::new();

impl log::Log for LogSink {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        RECORDS
            .lock()
            .unwrap()
            .push((record.level(), record.args().to_string()));
    }
    fn flush(&self) {}
}

fn start_capture() {
    INSTALL.call_once(|| {
        log::set_boxed_logger(Box::new(LogSink)).expect("no other logger in this test binary");
        log::set_max_level(log::LevelFilter::Info);
    });
    RECORDS.lock().unwrap().clear();
}

fn logged(level: log::Level, needles: &[&str]) -> bool {
    RECORDS
        .lock()
        .unwrap()
        .iter()
        .any(|(l, m)| *l == level && needles.iter().all(|n| m.contains(n)))
}

/// A temp dir holding one markdown file that contains `grepfeature`.
fn local_haystack() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("local.md"),
        "# Local\n\nThis file mentions grepfeature once.\n",
    )
    .unwrap();
    dir
}

async fn search(dir: &TempDir, needle: &str) -> terraphim_middleware::Result<Index> {
    let mut role = Role::new(ROLE);
    role.relevance_function = RelevanceFunction::TitleScorer;
    role.haystacks = vec![
        Haystack {
            location: GREPAPP.to_string(),
            service: ServiceType::GrepApp,
            read_only: true,
            fetch_content: false,
            atomic_server_secret: None,
            extra_parameters: std::collections::HashMap::new(),
        },
        Haystack {
            location: dir.path().to_string_lossy().into_owned(),
            service: ServiceType::Ripgrep,
            read_only: true,
            fetch_content: false,
            atomic_server_secret: None,
            extra_parameters: std::collections::HashMap::new(),
        },
    ];
    let mut config = ConfigBuilder::new()
        .add_role(ROLE, role)
        .default_role(ROLE)
        .unwrap()
        .build()
        .unwrap();
    let config_state = ConfigState::new(&mut config).await.unwrap();
    let query = SearchQuery {
        search_term: needle.into(),
        search_terms: None,
        operator: None,
        skip: None,
        limit: None,
        role: Some(RoleName::new(ROLE)),
        layer: terraphim_types::Layer::default(),
        include_pinned: false,
        min_quality: None,
    };
    search_haystacks(config_state, query).await
}

/// Without the feature, the GrepApp haystack is skipped with a warning that
/// names it and the feature, and the search still returns the local document.
#[cfg(not(feature = "grepapp"))]
#[tokio::test]
#[serial]
async fn grepapp_haystack_is_skipped_with_a_warning_without_the_feature() {
    let dir = local_haystack();
    start_capture();

    let index = search(&dir, "grepfeature")
        .await
        .expect("a skipped GrepApp haystack must not fail the search");

    let titles: Vec<&str> = index.values().map(|d| d.title.as_str()).collect();
    assert_eq!(titles, vec!["local"], "only the local document is found");
    assert!(
        index
            .values()
            .all(|d| d.source_haystack.as_deref() != Some(GREPAPP)),
        "no document comes from the GrepApp haystack"
    );
    assert!(
        logged(log::Level::Warn, &[GREPAPP, "skipped", "`grepapp` feature"]),
        "the skip is reported as a warning naming the haystack and the feature"
    );
}

/// With the feature, the GrepApp haystack reaches the grep.app client. A
/// needle over the client's 1000-character limit is rejected before any
/// request is sent, so the test needs no network.
#[cfg(feature = "grepapp")]
#[tokio::test]
#[serial]
async fn grepapp_haystack_reaches_the_client_with_the_feature() {
    let dir = local_haystack();
    start_capture();
    let needle = "x".repeat(1001);

    let index = search(&dir, &needle)
        .await
        .expect("the search must not fail");

    assert!(index.is_empty(), "nothing matches the long needle");
    assert!(
        logged(log::Level::Info, &["GrepApp: Starting search"]),
        "the GrepApp indexer ran"
    );
    assert!(
        logged(
            log::Level::Warn,
            &["GrepApp search failed", "Query too long"]
        ),
        "the grep.app client rejected the query before sending it"
    );
    assert!(
        !logged(log::Level::Warn, &["skipped", "`grepapp` feature"]),
        "the haystack is not skipped when the feature is on"
    );
}
