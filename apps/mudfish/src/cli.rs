use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "mudfish",
    version,
    about = "MudFish Crawler: a Rust-native web crawling and intelligence engine"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Crawl a website starting from a seed URL.
    Crawl(Box<CrawlArgs>),
    /// Inspect or purge a snapshot store written by `crawl --snapshot-store`.
    Snapshot(SnapshotArgs),
    /// Compare two crawl runs in a snapshot store: what appeared, changed,
    /// broke or disappeared.
    Diff(DiffArgs),
}

#[derive(clap::Args)]
pub struct DiffArgs {
    /// The snapshot store directory.
    #[arg(long)]
    pub store: PathBuf,

    /// The earlier run: a run id, a unique prefix of one, `previous` or
    /// `latest`.
    #[arg(default_value = "previous")]
    pub before: String,

    /// The later run (same forms as BEFORE).
    #[arg(default_value = "latest")]
    pub after: String,

    /// Also list unchanged and still-unavailable pages.
    #[arg(long)]
    pub include_unchanged: bool,

    /// Do not parse stored pages to report added and removed links.
    #[arg(long)]
    pub no_links: bool,

    /// Output format: `summary` (default) or `json`.
    #[arg(long, value_enum, default_value_t = DiffFormat::Summary)]
    pub output: DiffFormat,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DiffFormat {
    /// Counts per change, then one line per changed page.
    Summary,
    /// The whole comparison as one JSON object, including both snapshots
    /// of every listed page.
    Json,
}

#[derive(clap::Args)]
pub struct SnapshotArgs {
    /// The snapshot store directory.
    #[arg(long)]
    pub store: PathBuf,

    #[command(subcommand)]
    pub command: SnapshotCommand,
}

#[derive(Subcommand)]
pub enum SnapshotCommand {
    /// List recorded crawl runs, oldest first, as JSON lines.
    Runs,
    /// List every snapshot of one page, oldest first, as JSON lines.
    History {
        /// The page URL (normalized the way the crawler normalizes it).
        url: String,
    },
    /// Delete a page's stored content, keeping its history as a tombstone.
    /// Prints what was removed as JSON.
    Purge {
        /// The page URL (normalized the way the crawler normalizes it).
        url: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable crawl summary (default).
    Summary,
    /// A single JSON object with all pages, errors, and stats.
    Json,
    /// One JSON object per fetched page, newline-delimited.
    Jsonl,
}

#[derive(clap::Args)]
pub struct CrawlArgs {
    /// Seed URL to start crawling from.
    pub url: String,

    /// Maximum link-following depth from the seed.
    #[arg(long, default_value_t = 3)]
    pub depth: usize,

    /// Maximum number of requests in flight across the whole crawl.
    #[arg(long, default_value_t = 50)]
    pub concurrency: usize,

    /// Maximum number of requests in flight to a single host.
    #[arg(long, default_value_t = 4)]
    pub per_host_concurrency: usize,

    /// Follow links to other domains too (default: stay on the seed's domain).
    #[arg(long)]
    pub allow_cross_domain: bool,

    /// Stop after fetching this many URLs.
    #[arg(long, default_value_t = 10_000)]
    pub max_urls: u64,

    /// Stop after this many seconds, however far the crawl has gotten.
    #[arg(long)]
    pub max_duration_secs: Option<u64>,

    /// Per-request timeout, in seconds.
    #[arg(long, default_value_t = 30)]
    pub timeout_secs: u64,

    /// Minimum delay between consecutive requests to the same host, in milliseconds.
    #[arg(long, default_value_t = 0)]
    pub request_delay_ms: u64,

    /// Sustained requests per second allowed to a single host (token bucket).
    /// Set to 0 to disable rate limiting.
    #[arg(long, default_value_t = 2.0)]
    pub per_host_rate: f64,

    /// How many requests to one host may start back-to-back before the
    /// sustained `--per-host-rate` takes over.
    #[arg(long, default_value_t = 2)]
    pub per_host_burst: u32,

    /// Retries per URL after a 429, 5xx, or transport error.
    #[arg(long, default_value_t = 2)]
    pub max_retries: u32,

    /// Base delay for the first retry, in milliseconds. Doubles per attempt
    /// (with jitter) up to `--retry-max-ms`; `Retry-After` takes precedence.
    #[arg(long, default_value_t = 500)]
    pub retry_base_ms: u64,

    /// Ceiling for computed exponential backoff, in milliseconds.
    #[arg(long, default_value_t = 30_000)]
    pub retry_max_ms: u64,

    /// Maximum size of a single response body, in bytes.
    #[arg(long, default_value_t = 20 * 1024 * 1024)]
    pub max_response_bytes: u64,

    /// Do not consult or honor robots.txt. Off by default — only disable
    /// this for infrastructure you own or have explicit permission to crawl.
    #[arg(long)]
    pub no_robots: bool,

    /// Permit fetching loopback/private/link-local addresses. Only for
    /// crawling your own internal infrastructure or local test fixtures.
    #[arg(long)]
    pub allow_private_networks: bool,

    /// Re-render JavaScript-dependent pages with a real headless Chrome
    /// instance and parse the post-JS DOM. Requires Chrome/Chromium on the
    /// host; much slower than a plain HTTP fetch, so off by default.
    #[arg(long)]
    pub render_js: bool,

    /// When `--render-js` is set, how long (in milliseconds) a rendered page
    /// is allowed to settle before its DOM is captured.
    #[arg(long, default_value_t = 2000)]
    pub render_settle_ms: u64,

    /// Proxy URL to route requests through (e.g.
    /// `http://user:pass@host:port`). Repeat to supply a rotation pool; the
    /// fetcher round-robins across them and rotates away from a proxy that
    /// starts failing. Omit for a direct connection.
    #[arg(long = "proxy")]
    pub proxy: Vec<String>,

    /// Number of requests sent through a proxy before rotating to the next
    /// one (ignored when no `--proxy` is supplied).
    #[arg(long, default_value_t = 50)]
    pub proxy_rotate_after: u32,

    /// Explicit Chrome/Chromium (or `chrome-headless-shell`) binary to drive
    /// when `--render-js` is set. Defaults to host autodetection.
    #[arg(long)]
    pub chrome_path: Option<std::path::PathBuf>,

    /// Persistent frontier SQLite path. When set, a crashed/interrupted crawl
    /// resumes queued URLs instead of starting over.
    #[arg(long)]
    pub frontier_state: Option<PathBuf>,

    /// Include each HTML page's HTML (the rendered DOM when `--render-js`
    /// rendered it) in `json`/`jsonl` output as `html`, for a downstream
    /// extractor such as QuillSift. Holds every page in memory.
    #[arg(long)]
    pub include_html: bool,

    /// Record this crawl in a snapshot store directory (created if needed):
    /// the run, one snapshot per page, and each distinct body once. See
    /// docs/SNAPSHOT_FORMAT.md.
    #[arg(long)]
    pub snapshot_store: Option<PathBuf>,

    /// With `--snapshot-store`, always download pages instead of sending
    /// `If-None-Match`/`If-Modified-Since` from the last stored response.
    #[arg(long, requires = "snapshot_store")]
    pub no_revalidate: bool,

    /// Output format.
    #[arg(long, value_enum, default_value_t = OutputFormat::Summary)]
    pub output: OutputFormat,

    /// Write output to this file instead of stdout.
    #[arg(long)]
    pub out_file: Option<PathBuf>,
}
