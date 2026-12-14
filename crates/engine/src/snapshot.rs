//! Records a crawl into a [`SnapshotStore`] when `CrawlConfig::snapshot_store`
//! is set. Store I/O (SQLite and blob files) runs on Tokio's blocking pool so
//! it never stalls the fetch workers.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mudfish_core::{CrawlConfig, PageMetadata};
use mudfish_fetch::Conditional;
use mudfish_snapshot::{sha256_hex, Outcome, RunStatus, SnapshotRecord, SnapshotStore, Validators};
use tracing::warn;
use url::Url;

pub(crate) const CRAWLER: &str = concat!("mudfish/", env!("CARGO_PKG_VERSION"));

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// SHA-256 of `{"canonical","description","title"}` as compact JSON with
/// sorted keys, as `docs/SNAPSHOT_FORMAT.md` defines `metadata_sha256`.
pub(crate) fn metadata_sha256(metadata: &PageMetadata) -> String {
    let fields: BTreeMap<&str, Option<&str>> = BTreeMap::from([
        ("canonical", metadata.canonical.as_ref().map(Url::as_str)),
        ("description", metadata.meta_description.as_deref()),
        ("title", metadata.title.as_deref()),
    ]);
    let json = serde_json::to_string(&fields).expect("string map serializes");
    sha256_hex(json.as_bytes())
}

/// What one successful fetch contributes to its snapshot.
pub(crate) struct FetchedPage<'a> {
    pub url: &'a Url,
    pub depth: usize,
    pub discovered_from: Option<&'a Url>,
    pub final_url: &'a Url,
    pub status_code: u16,
    pub content_type: Option<String>,
    pub fetched_via: &'static str,
    pub observed_at_ms: u64,
    /// The body as received, or the stored body a `304` confirmed.
    pub body: bytes::Bytes,
    /// The rendered DOM, when the page went through Chrome.
    pub rendered: Option<String>,
    pub text_sha256: Option<String>,
    pub metadata_sha256: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// For a `304`: the snapshot whose body was confirmed.
    pub revalidated: Option<&'a Validators>,
}

pub(crate) struct Recorder {
    store: Arc<SnapshotStore>,
    run_id: String,
    revalidate: bool,
    /// Set when any write failed: the run's rows may be incomplete.
    write_failed: AtomicBool,
}

impl Recorder {
    /// Opens the store and records the run as started.
    pub async fn start(
        dir: &Path,
        config: &CrawlConfig,
        run_id: String,
        seed: &Url,
    ) -> anyhow::Result<Self> {
        let config_json = serde_json::json!({
            "max_depth": config.max_depth,
            "same_domain": config.same_domain,
            "respect_robots": config.respect_robots,
            "max_urls": config.max_urls,
            "max_duration_ms": config.max_duration.map(|d| d.as_millis() as u64),
        })
        .to_string();
        let dir = dir.to_path_buf();
        let seed = seed.to_string();
        let id = run_id.clone();
        let store = tokio::task::spawn_blocking(move || -> anyhow::Result<SnapshotStore> {
            let store = SnapshotStore::open(&dir).map_err(|e| {
                anyhow::anyhow!("cannot open snapshot store {}: {e}", dir.display())
            })?;
            store.begin_run(&id, &seed, now_ms(), CRAWLER, &config_json)?;
            Ok(store)
        })
        .await??;
        Ok(Self {
            store: Arc::new(store),
            run_id,
            revalidate: config.revalidate,
            write_failed: AtomicBool::new(false),
        })
    }

    pub fn write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Relaxed)
    }

    fn failed<E: std::fmt::Display>(&self, url: &Url, error: E) {
        warn!(url = %url, error = %error, "snapshot store write failed");
        self.write_failed.store(true, Ordering::Relaxed);
    }

    async fn blocking<T, F>(&self, work: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&SnapshotStore) -> mudfish_snapshot::Result<T> + Send + 'static,
    {
        let store = self.store.clone();
        match tokio::task::spawn_blocking(move || work(&store)).await {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(join) => Err(join.to_string()),
        }
    }

    /// The validators to revalidate `url` with, if revalidation is on and
    /// the store holds a usable earlier response.
    pub async fn validators(&self, url: &Url) -> Option<(Validators, Conditional)> {
        if !self.revalidate {
            return None;
        }
        let key = url.to_string();
        match self.blocking(move |store| store.validators(&key)).await {
            Ok(found) => found.map(|v| {
                let conditional = Conditional {
                    etag: v.etag.clone(),
                    last_modified: v.last_modified.clone(),
                };
                (v, conditional)
            }),
            Err(error) => {
                // Not a write: the page is simply downloaded in full.
                warn!(url = %url, error = %error, "snapshot store read failed");
                None
            }
        }
    }

    /// The stored body for a `304`, or `None` if it is gone (purged).
    pub async fn stored_body(&self, sha256: &str) -> Option<Vec<u8>> {
        let sha = sha256.to_owned();
        self.blocking(move |store| store.read_blob(&sha))
            .await
            .ok()
            .flatten()
    }

    /// Records a page that was not requested or whose fetch failed.
    pub async fn record_unfetched(
        &self,
        url: &Url,
        depth: usize,
        discovered_from: Option<&Url>,
        outcome: Outcome,
        error: Option<String>,
    ) {
        let mut record =
            SnapshotRecord::new(&self.run_id, url.as_str(), now_ms(), outcome, depth as u32);
        record.discovered_from = discovered_from.map(Url::to_string);
        record.error = error;
        if let Err(error) = self.blocking(move |store| store.record(&record)).await {
            self.failed(url, error);
        }
    }

    /// Stores the page's bodies (unless the page was purged) and records it.
    pub async fn record_fetched(&self, page: FetchedPage<'_>) {
        let mut record = SnapshotRecord::new(
            &self.run_id,
            page.url.as_str(),
            page.observed_at_ms,
            if page.revalidated.is_some() {
                Outcome::NotModified
            } else {
                Outcome::Fetched
            },
            page.depth as u32,
        );
        record.discovered_from = page.discovered_from.map(Url::to_string);
        record.final_url = Some(page.final_url.to_string());
        record.status_code = Some(page.status_code);
        record.content_type = page.content_type;
        record.fetched_via = Some(page.fetched_via.to_owned());
        record.text_sha256 = page.text_sha256;
        record.metadata_sha256 = page.metadata_sha256;
        record.etag = page.etag;
        record.last_modified = page.last_modified;
        record.revalidated_from_run = page.revalidated.map(|v| v.run_id.clone());

        let observed = page.observed_at_ms;
        let body = page.body;
        let rendered = page.rendered;
        let result = self
            .blocking(move |store| {
                let keep_content = !store.is_purged(&record.url)?;
                record.body_sha256 = Some(if keep_content {
                    store.put_blob(&body, observed)?
                } else {
                    sha256_hex(&body)
                });
                record.rendered_sha256 = match rendered {
                    Some(html) if keep_content => Some(store.put_blob(html.as_bytes(), observed)?),
                    Some(html) => Some(sha256_hex(html.as_bytes())),
                    None => None,
                };
                store.record(&record)
            })
            .await;
        if let Err(error) = result {
            self.failed(page.url, error);
        }
    }

    /// Records how the run ended.
    pub async fn finish(&self, status: RunStatus, truncated_by: Option<&'static str>) {
        let run_id = self.run_id.clone();
        let result = self
            .blocking(move |store| store.finish_run(&run_id, status, truncated_by, now_ms()))
            .await;
        if let Err(error) = result {
            warn!(error = %error, "snapshot store: could not record the end of the run");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_hash_is_sorted_compact_json() {
        let metadata = PageMetadata {
            title: Some("T".into()),
            meta_description: None,
            canonical: Some(Url::parse("https://e.com/c").unwrap()),
        };
        assert_eq!(
            metadata_sha256(&metadata),
            sha256_hex(br#"{"canonical":"https://e.com/c","description":null,"title":"T"}"#)
        );
    }
}
