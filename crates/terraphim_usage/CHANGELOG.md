# Changelog

All notable changes to `terraphim_usage` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed (3.0.0)

- **Listing every execution** (`usage/executions/` with no agent filter) now returns the execution records. On terraphim_persistence 3.0 a listing is recursive by key prefix; before, it listed one level, and the directory entries it returned were filtered out as not `.json`.

## [2.0.1] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `terraphim_persistence` 1.21.2 (optional), `terraphim_settings` 1.20.6, `terraphim_ccusage` 1.20.4 (optional), `terraphim_types` 1.23.2. No code change.
