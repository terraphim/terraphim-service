use std::path::Path;

use terraphim_config::Config;
use terraphim_types::{Document, RoleName};

pub fn configure_engineer(config: &mut Config) -> RoleName {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/src/kg");
    assert!(directory.join("terraphim-graph.md").is_file());
    let name = RoleName::new("Terraphim Engineer");
    let role = config.roles.get_mut(&name).expect("default engineer role");
    role.haystacks[0].location = directory.to_string_lossy().into_owned();
    let graph = role.kg.as_mut().expect("engineer graph");
    graph.knowledge_graph_local.as_mut().expect("local KG").path = directory;
    name
}

pub fn contains_graph_document(documents: &[Document]) -> bool {
    documents
        .iter()
        .any(|document| document.url.ends_with("terraphim-graph.md"))
}
