# Changelog

All notable changes to `terraphim-session-analyzer` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.24.0] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). **`terraphim_automata` 2.2.3** (major), `terraphim_types` 1.23.2, `terraphim_config` 1.20.7 (all optional, `terraphim` feature).
- `rusqlite` 0.32 -> 0.41 (optional, `connectors` feature). Both `rusqlite` lines link the native `sqlite3` library (`links = "sqlite3"`), and `terraphim_persistence` 1.21 uses 0.41, so the two could not coexist in one graph.
