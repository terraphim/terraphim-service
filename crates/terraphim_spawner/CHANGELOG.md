# Changelog

All notable changes to `terraphim_spawner` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.23.1] - 2026-12-09

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `terraphim_types` 1.23.2.
- `sha2 =0.10.9` now comes from crates.io. It was declared from the `terraphim-mirror` registry, which crates.io rejects. Same version and bytes; no code change.
