use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use cached::proc_macro::cached;
use fff_search::{
    parse_grep_query, FFFMode, FilePicker, FilePickerOptions, GrepMode, GrepSearchOptions,
    SharedFrecency,
};
use terraphim_config::Haystack;
use terraphim_persistence::Persistable;
use terraphim_types::{Document, DocumentType, Index};
use tokio::fs as tfs;

use super::IndexMiddleware;
use crate::Result;

/// fff-search 0.11.0 `FRESH_MMAP_THRESHOLD` (`src/constants.rs`) at its Linux
/// value. On a cache miss, `FileItem::get_content_for_search` (`src/types.rs`)
/// reads a file at or over that size through a fresh `memmap2::Mmap`, which a
/// concurrent truncation turns into SIGBUS (dmtrKovalenko/fff#926,
/// terraphim-ai#3734). Upstream uses 1 MiB on macOS and 256 KiB on other Unix
/// targets; the 256 KiB value is used on every platform so one bound holds
/// everywhere.
const FRESH_MMAP_THRESHOLD_LINUX: u64 = 256 * 1024;

/// Upper bound on the size of a file the indexer greps: one byte under
/// [`FRESH_MMAP_THRESHOLD_LINUX`]. fff-search skips a file when `size >
/// max_file_size` (in its prefilter and again before the mmap), so no file it
/// would mmap is ever read. Shared by the content-cache budget and
/// `GrepSearchOptions` so the two cannot drift.
const MAX_GREP_FILE_SIZE: u64 = FRESH_MMAP_THRESHOLD_LINUX - 1;

/// A content-cache budget that refuses fff-search's persistent mmap cache.
///
/// `max_files: 0` makes `get_cached_content` return `None` at its count guard
/// before it reaches `Mmap::map`, so no persistent cache mmap is created and
/// cached reads land in an owned buffer. `max_file_size` must stay non-zero:
/// it also gates the slow path, and zero would silence grep entirely.
/// `ContentCacheBudget::from_overrides` reads `max_files: 0` as "use the
/// default", hence the struct literal.
fn no_mmap_budget() -> fff_search::ContentCacheBudget {
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fff_search::ContentCacheBudget {
        max_files: 0,
        max_bytes: 0,
        max_file_size: MAX_GREP_FILE_SIZE,
        cached_count: AtomicUsize::new(0),
        cached_bytes: AtomicU64::new(0),
    }
}

/// Find the largest byte index <= `index` that is a valid UTF-8 char boundary.
/// Polyfill for str::floor_char_boundary (stable since Rust 1.91).
fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Middleware that uses fff-search to index Markdown haystacks.
///
/// Replaces `RipgrepIndexer` with a pure-Rust implementation that does
/// not require the external `rg` binary.
///
/// Supports optional knowledge-graph path scoring and frecency tracking
/// via builder methods.
pub struct FffIndexer {
    /// Optional KG path scorer for boosting results by knowledge-graph
    /// concept matches. When `None`, no KG boosting is applied.
    kg_scorer: Option<Arc<terraphim_file_search::kg_scorer::KgPathScorer>>,
    /// Optional persistent frecency tracker (LMDB-backed) for access-frequency scoring.
    frecency: Option<SharedFrecency>,
}

impl Default for FffIndexer {
    fn default() -> Self {
        let frecency = std::env::var("FFF_FRECENCY_PATH").ok().and_then(|path| {
            fff_search::FrecencyTracker::open(&path)
                .map(|tracker| {
                    let shared = SharedFrecency::default();
                    shared.init(tracker).ok();
                    shared
                })
                .ok()
        });

        Self {
            kg_scorer: None,
            frecency,
        }
    }
}

/// Cached wrapper that performs fff-search indexing for a given haystack/query.
#[cached(
    result = true,
    size = 64,
    key = "String",
    convert = r#"{ format!("{}::{}::{:?}", haystack.location, needle, haystack.get_extra_parameters()) }"#
)]
async fn cached_fff_index(needle: &str, haystack: &Haystack) -> Result<Index> {
    let indexer = FffIndexer::default();
    indexer.index_inner(needle, haystack).await
}

impl IndexMiddleware for FffIndexer {
    /// Index the haystack using fff-search and return an index of documents.
    ///
    /// # Errors
    ///
    /// Returns an error if the haystack path does not exist, `FilePicker`
    /// initialisation fails, or file I/O errors occur during document
    /// construction.
    async fn index(&self, needle: &str, haystack: &Haystack) -> Result<Index> {
        if self.is_stateful() {
            self.index_inner(needle, haystack).await
        } else {
            cached_fff_index(needle, haystack).await
        }
    }
}

impl FffIndexer {
    /// Create a new `FffIndexer` with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true if this indexer has state that should bypass the cache.
    pub(crate) fn is_stateful(&self) -> bool {
        self.kg_scorer.is_some() || self.frecency.is_some()
    }

    /// Determine which file extensions are allowed for this haystack.
    fn allowed_extensions(haystack: &Haystack) -> Vec<String> {
        let params = haystack.get_extra_parameters();
        if let Some(value) = params.get("extensions") {
            return value.split(',').map(|s| s.trim().to_string()).collect();
        }
        if let Some(value) = params.get("extension") {
            return value.split(',').map(|s| s.trim().to_string()).collect();
        }
        if params
            .get("type")
            .is_some_and(|v| v == "markdown" || v == "md")
        {
            return vec!["md".to_string(), "markdown".to_string()];
        }
        vec!["md".to_string()]
    }

    /// Returns true if the given file extension is in the allowed list.
    fn file_extension_allowed(relative_path: &str, allowed: &[String]) -> bool {
        Path::new(relative_path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| allowed.iter().any(|a| a == ext))
    }

    /// Attach a knowledge-graph path scorer for boosting results by
    /// knowledge-graph concept matches in file paths.
    ///
    /// This follows the same builder pattern as `McpService::with_kg_scorer()`.
    pub fn with_kg_scorer(
        mut self,
        scorer: Arc<terraphim_file_search::kg_scorer::KgPathScorer>,
    ) -> Self {
        self.kg_scorer = Some(scorer);
        self
    }

    /// Update the underlying Markdown file on disk with the edited document body.
    ///
    /// The `Document.url` field is expected to hold an absolute or haystack-relative
    /// path to the original file. When haystacks are marked as read-only this
    /// method SHOULD NOT be called.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub async fn update_document(&self, document: &Document) -> Result<()> {
        let path = Path::new(&document.url);

        if let Some(parent) = path.parent() {
            if !parent.exists() {
                log::warn!("Parent directory does not exist for {:?}", path);
            }
        }

        let mut content = document.body.clone();
        // Heuristically detect HTML (presence of tags). If HTML detected, convert to Markdown.
        if content.contains('<') && content.contains('>') {
            log::debug!("Converting HTML content to Markdown for file {:?}", path);
            content = html2md::parse_html(&content);
        }

        log::info!("Writing updated document back to markdown file: {:?}", path);
        tfs::write(path, content).await?;
        Ok(())
    }

    /// Normalise document ID to match persistence layer expectations.
    fn normalize_document_id(&self, file_path: &str) -> String {
        let dummy_doc = Document {
            id: "dummy".to_string(),
            title: "dummy".to_string(),
            body: "dummy".to_string(),
            url: "dummy".to_string(),
            description: None,
            summarization: None,
            stub: None,
            tags: None,
            rank: None,
            source_haystack: None,
            doc_type: DocumentType::KgEntry,
            synonyms: None,
            route: None,
            priority: None,
            quality_score: None,
            content_hash: None,
        };
        let original_id = format!("fff_{}", file_path);
        dummy_doc.normalize_key(&original_id)
    }

    /// Inner indexing logic using fff-search.
    async fn index_inner(&self, needle: &str, haystack: &Haystack) -> Result<Index> {
        let haystack_path = Path::new(&haystack.location);
        log::debug!(
            "FffIndexer::index called with needle: '{}' haystack: {:?}",
            needle,
            haystack_path
        );

        // Check if haystack path exists
        if !haystack_path.exists() {
            log::warn!("Haystack path does not exist: {:?}", haystack_path);
            return Ok(Index::default());
        }

        // Initialise FilePicker
        let mut picker = FilePicker::new(FilePickerOptions {
            base_path: haystack.location.clone(),
            mode: FFFMode::Ai,
            watch: false,
            cache_budget: Some(no_mmap_budget()),
            ..FilePickerOptions::default()
        })
        .map_err(|e| crate::Error::FileSearch(e.to_string()))?;

        picker
            .collect_files()
            .map_err(|e| crate::Error::FileSearch(e.to_string()))?;

        // Filter files by allowed extensions derived from haystack extra_parameters.
        // Defaults to markdown-only for parity with RipgrepIndexer's -tmarkdown default.
        let allowed = Self::allowed_extensions(haystack);
        let files: Vec<_> = picker
            .get_files()
            .iter()
            .filter(|f| Self::file_extension_allowed(&f.relative_path(&picker), &allowed))
            .collect();

        // Files the size bound keeps out of the grep are named, not dropped
        // silently.
        let skipped: Vec<String> = files
            .iter()
            .filter(|f| !f.is_binary() && f.size > MAX_GREP_FILE_SIZE)
            .map(|f| f.relative_path(&picker))
            .collect();
        if !skipped.is_empty() {
            log::warn!(
                "fff-search indexer: skipped {} file(s) of {} bytes or more in {:?}, not searched: {}",
                skipped.len(),
                FRESH_MMAP_THRESHOLD_LINUX,
                haystack_path,
                skipped.join(", ")
            );
        }

        log::debug!(
            "Found {} files (extensions: {:?}) in haystack: {:?}",
            files.len(),
            allowed,
            haystack_path
        );

        if files.is_empty() {
            return Ok(Index::default());
        }

        // FilePicker owns frecency updates in the published fff-search API.
        if let Some(ref frecency) = self.frecency {
            log::trace!("Frecency tracker configured for fff-search indexer");
            if let Ok(guard) = frecency.read() {
                let _ = guard.as_ref();
            }
        }

        // Parse grep query
        let fff_query = parse_grep_query(needle);
        // One match per file: the index keeps one document per file, built
        // from its first matching line. `page_limit` counts matches, so with
        // more matches per file a single file with many hits fills the page
        // and every file after it is left out. Every page is read by following
        // `next_file_offset`, so no matching file is dropped at any count.
        let mut options = GrepSearchOptions {
            max_file_size: MAX_GREP_FILE_SIZE,
            max_matches_per_file: 1,
            smart_case: true,
            file_offset: 0,
            page_limit: if self.kg_scorer.is_some() { 1000 } else { 200 },
            mode: GrepMode::PlainText,
            time_budget_ms: 0,
            before_context: 0,
            after_context: 0,
            classify_definitions: false,
            ..GrepSearchOptions::default()
        };

        let mut index = Index::default();
        let mut pages = 0usize;
        loop {
            // Run grep through FilePicker so fff-search owns arena and cache access.
            let result = picker.grep(&fff_query, &options);
            pages += 1;

            log::debug!(
                "fff-search page {} (file offset {}) returned {} matches across {} files",
                pages,
                options.file_offset,
                result.matches.len(),
                result.files.len()
            );

            let mut processed_files: HashSet<usize> = HashSet::new();
            for m in &result.matches {
                let file_index = m.file_index;

                // Skip if we've already processed this file
                if !processed_files.insert(file_index) {
                    continue;
                }

                let file = match result.files.get(file_index) {
                    Some(f) => f,
                    None => {
                        log::warn!("Match referenced invalid file_index: {}", file_index);
                        continue;
                    }
                };

                let relative_path = file.relative_path(&picker);
                if !Self::file_extension_allowed(&relative_path, &allowed) {
                    continue;
                }
                let full_path = haystack_path.join(relative_path);
                let path_str = full_path.to_string_lossy().to_string();

                // Read file body
                let body = match tfs::read_to_string(&full_path).await {
                    Ok(body) => body,
                    Err(e) => {
                        log::warn!("Failed to read file: {} - {:?}", full_path.display(), e);
                        continue;
                    }
                };

                // Extract title from file stem
                let title = full_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();

                // Build description from the first matching line
                let description = {
                    let cleaned = m.line_content.trim();
                    if cleaned.is_empty() {
                        None
                    } else if cleaned.len() > 200 {
                        let safe_end = floor_char_boundary(cleaned, 197);
                        Some(format!("{}...", &cleaned[..safe_end]))
                    } else {
                        Some(cleaned.to_string())
                    }
                };

                let document = Document {
                    id: self.normalize_document_id(&path_str),
                    title,
                    url: path_str,
                    body,
                    description,
                    summarization: None,
                    stub: None,
                    tags: None,
                    rank: None,
                    source_haystack: None, // Set by search_haystacks after indexing
                    doc_type: DocumentType::KgEntry,
                    synonyms: None,
                    route: None,
                    priority: None,
                    quality_score: None,
                    content_hash: None,
                };

                log::debug!(
                    "Inserting document into index: {} ({})",
                    document.title,
                    document.id
                );
                index.insert(document.id.clone(), document);
            }

            let next = result.next_file_offset;
            if next == 0 {
                break;
            }
            // fff-search only ever moves the cursor forward; stop rather than
            // loop if it does not.
            if next <= options.file_offset {
                log::warn!(
                    "fff-search returned a non-advancing file offset {} after {}; stopping",
                    next,
                    options.file_offset
                );
                break;
            }
            options.file_offset = next;
        }

        log::debug!(
            "FffIndexer completed: {} documents in final index",
            index.len()
        );

        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_document_id() {
        let indexer = FffIndexer::default();
        let id = indexer.normalize_document_id("/path/to/test.md");
        assert!(id.starts_with("fff_"));
        assert!(id.contains("test_md"));
    }

    #[test]
    fn test_normalize_document_id_with_spaces() {
        let indexer = FffIndexer::default();
        let id = indexer.normalize_document_id("/path/to/my file.md");
        assert!(id.starts_with("fff_"));
        assert!(id.contains("my_file_md"));
    }

    #[test]
    fn test_allowed_extensions_defaults_to_markdown() {
        let haystack = Haystack {
            location: "test".to_string(),
            service: terraphim_config::ServiceType::Ripgrep,
            read_only: true,
            fetch_content: false,
            atomic_server_secret: None,
            extra_parameters: std::collections::HashMap::new(),
        };
        let allowed = FffIndexer::allowed_extensions(&haystack);
        assert_eq!(allowed, vec!["md"]);
    }

    #[test]
    fn test_allowed_extensions_parses_comma_list() {
        let mut params = std::collections::HashMap::new();
        params.insert("extensions".to_string(), "rs,toml,md".to_string());
        let haystack = Haystack {
            location: "crates".to_string(),
            service: terraphim_config::ServiceType::Ripgrep,
            read_only: true,
            fetch_content: false,
            atomic_server_secret: None,
            extra_parameters: params,
        };
        let allowed = FffIndexer::allowed_extensions(&haystack);
        assert_eq!(allowed, vec!["rs", "toml", "md"]);
    }

    #[test]
    fn test_file_extension_allowed() {
        let allowed = vec!["rs".to_string(), "md".to_string()];
        assert!(FffIndexer::file_extension_allowed("lib.rs", &allowed));
        assert!(FffIndexer::file_extension_allowed("main.md", &allowed));
        assert!(!FffIndexer::file_extension_allowed("Cargo.toml", &allowed));
        assert!(!FffIndexer::file_extension_allowed("lib.py", &allowed));
        assert!(!FffIndexer::file_extension_allowed("lib", &allowed));
    }

    #[test]
    fn test_is_stateful_returns_false_when_no_scorer_or_frecency() {
        let indexer = FffIndexer::default();
        assert!(!indexer.is_stateful());
    }

    #[test]
    fn test_allowed_extensions_type_markdown() {
        let mut params = std::collections::HashMap::new();
        params.insert("type".to_string(), "markdown".to_string());
        let haystack = Haystack {
            location: "docs".to_string(),
            service: terraphim_config::ServiceType::Ripgrep,
            read_only: true,
            fetch_content: false,
            atomic_server_secret: None,
            extra_parameters: params,
        };
        let allowed = FffIndexer::allowed_extensions(&haystack);
        assert!(allowed.contains(&"md".to_string()));
    }
}
