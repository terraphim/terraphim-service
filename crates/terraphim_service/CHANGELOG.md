# Changelog
All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed (3.0.0, on the plain-file store: ADR-3756 revision 2, terraphim-ai#3756)

- **The thesaurus cache is content-addressed.** `ensure_thesaurus_loaded` computes the local knowledge graph's source hash before loading, and loads that hash's cache entry. A hit is current by construction; a changed graph is a different key, so the thesaurus is rebuilt. The load-then-compare staleness branch is gone. A role with an automata URL tries the unhashed entry that a URL load saves, then the current local-graph hash.
- **`update_selected_role` no longer rewrites the whole persisted Config.** That background save could lose a concurrent edit of the other fields. The caller persists the host's selection in the shared selection store (`terraphim_persistence::selection`), which takes precedence over `Config.selected_role`.
- **Conversations use `FileConversationPersistence`** (renamed from `OpenDALConversationPersistence`).

## [1.22.0] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `terraphim_config` 1.20.7 (was `=1.20.5` from the registry), **`terraphim_rolegraph` 2.0.2** (was `=1.20.4`), **`terraphim_automata` 2.2.3**, `terraphim_types` 1.23.2, `terraphim_persistence` 1.21.2, `terraphim_middleware` 1.22.0, optional `terraphim_router` 1.20.5.
- `terraphim_rolegraph` 2.0.2 no longer enables `terraphim_automata`'s `remote-loading` and `tokio-runtime`; this crate declares both itself (`load_thesaurus` needs `remote-loading`).

## [1.21.1] - 2026-08-28

### Fixed
- Restore `pub(crate)` on `enhance_descriptions_with_ai` so the `openrouter` feature compiles (regression from 1.20.6).

## [1.21.0] - 2026-08-28

### Changed
- Consume `terraphim_types` and `terraphim_automata` 1.21.0 from the Gitea `terraphim` registry.
- `replace_matches` now takes `&Thesaurus`; pass the KG thesaurus by reference instead of cloning or moving it.
- Pin config, persistence, middleware 1.21.0, rolegraph, and router to the `terraphim` registry so a published crate does not resolve those types from crates.io.

## [0.1.0](https://github.com/terraphim/terraphim-ai/releases/tag/terraphim_service-v0.1.0) - 2024-04-29

### Other
- Prefix all crates with `terraphim_` for consistency
