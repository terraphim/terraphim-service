# Changelog

All notable changes to `terraphim_router` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.20.5] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `terraphim_types` 1.23.2, optional `terraphim_persistence` 1.21.2.
- For consumers of the crates.io 1.20.4: provider YAML frontmatter is parsed with `serde_saphyr` (strict booleans, merge keys not expanded, nesting depth bounded) instead of `serde_yaml`, and parse errors report only the line and column, never the input (Refs #31). The crates.io 1.20.4 was published from an older, modified tree that still used `serde_yaml`.
