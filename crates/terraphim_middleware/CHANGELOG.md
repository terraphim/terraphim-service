# Changelog
All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed (3.0.0, #111)

- **grep.app stays off by default, and the off path is tested.** The grep.app haystack is behind the `grepapp` feature, which is not in `default`, so a default build does not compile `grepapp_haystack`. A role that names a GrepApp haystack in a build without the feature now logs a warning that names the haystack location and the missing `grepapp` feature, and searches its other haystacks; the search does not fail. CI now builds and lints the crate with `--features grepapp` too, compiles its library tests with the feature, and runs the network-free `grepapp_feature` test with and without it.

### Fixed (3.0.0, #107)

- **The fff indexer no longer drops matching files.** It read only the first page of fff-search results and ignored `next_file_offset`. A page holds 200 matches (1000 with a KG scorer) and allowed 200 matches per file, so one file with many matching lines filled the page and every file after it was left out; more than 200 matching files were also cut off. It now asks for one match per file (the index keeps one document per file, built from its first matching line, so nothing used the other matches) and follows `next_file_offset` until the last page. This was also the cause of the intermittent `fff_indexer_survives_concurrent_truncation_of_a_large_file` failure: a large file caught mid-rewrite below the size bound with 200 or more matching lines filled the page.

### Changed (3.0.0, rmcp 3.12: RUSTSEC-2026-0189 and RUSTSEC-2026-0462, #104)

- **Behaviour change: the MCP stdio haystack fails closed** (feature `mcp-rust-sdk`). A server that cannot be spawned, exits before the handshake, drops the transport or answers the tool call with an error now fails the search with an error naming the command. Before, the failure was logged and the indexer fell back to an HTTP probe of a URL a stdio haystack does not have, returning an empty index: a silent wrong answer.
- **The stdio server is configurable.** The haystack's `extra_parameters["command"]` and `extra_parameters["args"]` (a JSON array of strings) name it; without a command it is still `npx -y @modelcontextprotocol/server-everything`. `args` without `command`, or `args` that is not a JSON array of strings, is an error.
- **rmcp 0.9.1 to `=3.12.0`**, the estate's rmcp, with default features off (no chrono). rmcp 0.9.1 is listed under RUSTSEC-2026-0189 and RUSTSEC-2026-0462; both concern its Streamable HTTP transports, which this crate does not use.
- The SSE and OAuth MCP branches are unchanged: they still return "MCP SSE transport not yet implemented".

## [1.22.0] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `terraphim_config` 1.20.7 (was `=1.20.5` from the registry), **`terraphim_rolegraph` 2.0.2** (was `=1.20.4`), **`terraphim_automata` 2.2.3**, `terraphim_types` 1.23.2, `terraphim_persistence` 1.21.2, `terraphim_file_search` 1.22.0, optional `haystack_jmap` 2.2.0 and `terraphim-session-analyzer` 1.24.0.
- Public API: `LearningIndexError::Graph` (`kg-integration` feature) and `FeedbackError::Graph` (`feedback-loop` feature) wrap `terraphim_rolegraph::Error`, which is now the 2.x type; the rolegraph, automata and config dependencies are also public types of this crate. Hence the minor version.
- `terraphim_rolegraph` 2.0.2 no longer enables `terraphim_automata`'s `tokio-runtime`; this crate declares `tokio-runtime` itself for the `builder` API it uses.

## [1.21.0] - 2026-08-28

### Changed
- Consume `terraphim_types` and `terraphim_automata` 1.21.0 from the Gitea `terraphim` registry.
- Depend on `terraphim_file_search` 1.21.0 (`find_matches` takes `&Thesaurus`).
- Pin config, persistence, and rolegraph to the `terraphim` registry so a published crate shares a single `ConfigState`/`Thesaurus` type with Gitea consumers.

## [0.1.0](https://github.com/terraphim/terraphim-ai/releases/tag/terraphim_middleware-v0.1.0) - 2024-04-29

### Other
- Prefix all crates with `terraphim_` for consistency
