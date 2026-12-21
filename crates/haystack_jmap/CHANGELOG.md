# Changelog

All notable changes to `haystack_jmap` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed (3.0.0, rmcp 3.12: RUSTSEC-2026-0189 and RUSTSEC-2026-0462, #104)

- **`jmap-mcp` on rmcp `=3.12.0`** (was 0.9.1), with default features off (no chrono). rmcp 0.9.1 is listed under RUSTSEC-2026-0189 and RUSTSEC-2026-0462; both concern its Streamable HTTP transports, and `jmap-mcp` serves stdio only. The server still advertises MCP 2025-06-18, and the tool surface is unchanged.

## [2.2.0] - 2026-12-09

### Added

- `READ_ONLY_SUBMISSION_ACCOUNT_ERROR`, `Session::is_submission_account_read_only` and `Session::require_sendable`: sending is refused when the selected JMAP submission account is read-only, even if the mail account is writable. These were on `main` but not in any release (the registry 2.1.0 predates them).

### Changed

- Published to crates.io and to the terraphim registry as the identical `.crate`, at a version above the maximum on either source; Terraphim dependencies resolve from crates.io (terraphim-ai#3720, #86). `haystack_core` 1.20.4, `terraphim_types` 1.23.2.
