use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FetchMethod {
    /// Plain HTTP GET, no JavaScript execution.
    Http,
    /// Fetched by first loading the page in a real headless Chrome instance
    /// and capturing the post-JavaScript DOM (see `mudfish_browser`).
    Browser,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UrlStatus {
    Pending,
    Fetching,
    Completed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub url: Url,
    pub anchor_text: Option<String>,
    pub rel: Option<String>,
}

/// A URL awaiting or undergoing processing in the frontier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UrlRecord {
    pub url: Url,
    pub depth: usize,
    pub discovered_from: Option<Url>,
    pub priority: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageMetadata {
    pub title: Option<String>,
    pub meta_description: Option<String>,
    pub canonical: Option<Url>,
}

/// Whether robots.txt was consulted before the fetch. Disallowed URLs are
/// never fetched, so a page is either allowed or fetched without checking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RobotsCheck {
    Allowed,
    #[default]
    NotChecked,
}

/// Where a page came from, so content extracted from it can be traced back
/// (and found again if it has to be corrected or removed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// When the response arrived, Unix epoch milliseconds.
    pub fetched_at_ms: u64,
    /// SHA-256 of the response body as received (before any browser render).
    pub content_sha256: String,
    pub robots: RobotsCheck,
    /// The page whose link led here; `None` for the seed.
    pub discovered_from: Option<Url>,
    /// `mudfish/<version>`.
    pub crawler: String,
    pub crawl_id: Option<Uuid>,
    /// Set when the server answered `304 Not Modified` to a revalidation:
    /// the crawl whose stored body this page reuses. `status_code` is then
    /// `304` and `content_sha256` hashes that stored body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revalidated_from: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub url: Url,
    pub final_url: Url,
    pub status_code: u16,
    pub content_type: Option<String>,
    pub depth: usize,
    pub metadata: PageMetadata,
    pub links: Vec<Link>,
    pub body_bytes: u64,
    pub fetched_via: FetchMethod,
    /// Absent in pages serialized before 0.1.6.
    #[serde(default)]
    pub provenance: Provenance,
    /// The HTML the crawler parsed, when `CrawlConfig::include_html` is set
    /// and the response was HTML: the rendered DOM if `fetched_via` is
    /// `Browser` (so it will not match `provenance.content_sha256`, which
    /// hashes the raw body), otherwise the body decoded as UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlErrorRecord {
    pub url: Url,
    pub message: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CrawlStats {
    pub urls_discovered: u64,
    pub urls_fetched: u64,
    pub urls_skipped: u64,
    pub errors: u64,
    pub bytes_downloaded: u64,
    pub duration_ms: u64,
}

impl CrawlStats {
    pub fn throughput_per_sec(&self) -> f64 {
        if self.duration_ms == 0 {
            return 0.0;
        }
        self.urls_fetched as f64 / (self.duration_ms as f64 / 1000.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlResult {
    pub crawl_id: Uuid,
    pub pages: Vec<Page>,
    pub errors: Vec<CrawlErrorRecord>,
    pub stats: CrawlStats,
}
