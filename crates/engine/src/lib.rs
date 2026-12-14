use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use mudfish_browser::BrowserRenderer;
use mudfish_core::{
    CrawlConfig, CrawlErrorRecord, CrawlResult, CrawlStats, FetchMethod, Page, Provenance,
    RobotsCheck,
};
use mudfish_fetch::{
    DomainHealthTracker, FetchResponse, HttpFetcher, PolitenessManager, RobotsManager,
};
use mudfish_frontier::{DepthPriority, Frontier};
use mudfish_parser::{parse_html, parse_html_with_text, static_html_looks_js_dependent};
use mudfish_snapshot::{sha256_hex, Outcome, RunStatus};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Semaphore};
use tracing::{debug, warn};
use uuid::Uuid;

pub mod snapshot;

use snapshot::{FetchedPage, Recorder};

/// Updates `lock` to `new_host` if it differs, recovering from poisoning
/// instead of propagating it.
///
/// A single worker panicking while briefly holding this write lock (e.g. a
/// future bug elsewhere in the crawl loop) must not cascade into every
/// other worker panicking on their next `read`/`write` of the resolved
/// scope host — that would take down the whole worker pool over what was,
/// structurally, just a `String` write. The recovered value is safe to
/// keep using: the only mutation this lock ever guards is a whole-`String`
/// replacement, so a panic can't leave it partially written.
fn update_scope_host(lock: &RwLock<String>, new_host: &str) {
    let mut guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.as_str() != new_host {
        *guard = new_host.to_string();
    }
}

/// Reads the current scope host, recovering from poisoning instead of
/// propagating it. See `update_scope_host` for why this is safe.
fn read_scope_host(lock: &RwLock<String>) -> String {
    lock.read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Best-effort pre-render SSRF check: resolves `url`'s host and refuses to
/// hand it to the browser if any resolved address is loopback/private/
/// link-local (unless `allow_private` is set). The regular HTTP path is
/// guarded by `mudfish_fetch`'s resolver-based SSRF filter; the headless
/// browser navigates directly, so it needs its own check.
///
/// This is necessarily weaker than the HTTP path's per-connection check: it
/// is a time-of-check/time-of-use pre-check done before Chrome resolves the
/// host itself, so a DNS-rebinding host could still slip through. Closing
/// that gap needs a proxying/DNS-pinning solution, not another version of
/// this check — treat this as a safety net, not a hard guarantee.
async fn render_target_is_blocked(url: &url::Url, allow_private: bool) -> bool {
    if allow_private {
        return false;
    }
    let Some(host) = url.host_str() else {
        return true;
    };
    let port = url.port_or_known_default().unwrap_or(443);
    match tokio::net::lookup_host((host, port)).await {
        Ok(addrs) => {
            let mut resolved_any = false;
            for addr in addrs {
                resolved_any = true;
                if mudfish_fetch::security::is_blocked_ip(addr.ip()) {
                    return true;
                }
            }
            // Couldn't resolve anything: don't render.
            !resolved_any
        }
        Err(_) => true,
    }
}

/// Why a crawl stopped before draining its frontier, for snapshot coverage.
#[derive(Default)]
struct Truncation {
    max_urls: AtomicBool,
    max_duration: AtomicBool,
}

impl Truncation {
    fn reason(&self) -> Option<&'static str> {
        if self.max_duration.load(Ordering::Relaxed) {
            Some("max_duration")
        } else if self.max_urls.load(Ordering::Relaxed) {
            Some("max_urls")
        } else {
            None
        }
    }
}

#[derive(Default)]
struct StatsCounter {
    discovered: AtomicU64,
    fetched: AtomicU64,
    skipped: AtomicU64,
    errors: AtomicU64,
    bytes: AtomicU64,
}

/// Runs a crawl to completion and returns the result. This is the shared
/// core consumed by both the CLI (`apps/mudfish`) and the Python bindings
/// (`crates/python`) — neither layer duplicates the orchestration logic.
///
/// Only `config.seeds[0]` is used as the crawl's starting point and as the
/// basis for same-domain scoping; multi-seed crawls across different hosts
/// are not yet supported (both current callers only ever pass one seed).
pub async fn crawl(config: &CrawlConfig) -> anyhow::Result<CrawlResult> {
    let seed = config
        .seeds
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("CrawlConfig must have at least one seed URL"))?;

    // The seed itself may redirect (e.g. `www.example.com` -> `example.com`);
    // same-domain scoping must follow that resolved host, not the literal
    // seed host, or every link on the real page would be misclassified as
    // cross-domain. Safe to update from a single worker with no lock
    // contention concerns: no depth>0 item can exist in the frontier until
    // the seed (depth 0) has been processed once.
    let scope_host = Arc::new(RwLock::new(seed.host_str().unwrap_or_default().to_string()));

    let crawl_id = Uuid::new_v4();
    let started_at = Instant::now();

    let fetcher = Arc::new(HttpFetcher::new(config)?);
    let robots = Arc::new(RobotsManager::new(config.user_agent.clone()));
    let politeness = Arc::new(PolitenessManager::with_rate_limit(
        config.request_delay,
        config.per_host_concurrency,
        config.per_host_rate,
        config.per_host_burst,
    ));
    // Opens a host's circuit (and skips further requests to it for a
    // cooldown period) after repeated 429/403/5xx responses, instead of
    // retrying it into the ground -- see `mudfish_fetch::health` for the
    // full breaker semantics. This is "detect -> slow down -> cool down",
    // never an attempt to get around whatever is blocking the crawler.
    let health = Arc::new(DomainHealthTracker::default());
    let frontier = Arc::new(match &config.frontier_state {
        Some(path) => {
            Frontier::with_store(Box::new(DepthPriority), config.normalization.clone(), path)
                .map_err(|e| {
                    anyhow::anyhow!("cannot open frontier state {}: {e}", path.display())
                })?
        }
        None => Frontier::new(Box::new(DepthPriority), config.normalization.clone()),
    });

    // A frontier restored from `frontier_state` has already seen the URLs
    // an earlier process visited, so this run will not observe them again.
    let resumed = frontier.visited_count() > 0;
    frontier.try_push(seed.clone(), 0, None);

    let recorder = match &config.snapshot_store {
        Some(dir) => Some(Arc::new(
            Recorder::start(dir, config, crawl_id.to_string(), &seed).await?,
        )),
        None => None,
    };
    let truncation = Arc::new(Truncation::default());

    let pages = Arc::new(Mutex::new(Vec::<Page>::new()));
    let errors = Arc::new(Mutex::new(Vec::<CrawlErrorRecord>::new()));
    let stats = Arc::new(StatsCounter::default());
    let global_sem = Arc::new(Semaphore::new(config.concurrency.max(1)));

    // Optional JS-rendering fallback: one shared headless-Chrome instance,
    // launched once and reused across workers (see `BrowserRenderer`'s doc
    // comment on why it must not be launched per page). A launch failure
    // (no Chrome binary on the host) is non-fatal -- we log and fall back to
    // static HTML for the whole crawl rather than aborting it.
    let renderer = if config.render_js {
        let chrome_path = config.chrome_path.as_deref().map(std::path::Path::new);
        match BrowserRenderer::launch(chrome_path).await {
            Ok(r) => Some(Arc::new(r)),
            Err(e) => {
                warn!(error = %e, "render_js requested but headless Chrome could not be launched; falling back to static HTML");
                None
            }
        }
    } else {
        None
    };

    let deadline = config.max_duration.map(|d| started_at + d);
    let max_urls = config.max_urls;

    let mut workers = Vec::with_capacity(config.concurrency.max(1));
    for _ in 0..config.concurrency.max(1) {
        let frontier = frontier.clone();
        let fetcher = fetcher.clone();
        let robots = robots.clone();
        let politeness = politeness.clone();
        let pages = pages.clone();
        let errors = errors.clone();
        let stats = stats.clone();
        let config = config.clone();
        let scope_host = scope_host.clone();
        let global_sem = global_sem.clone();
        let health = health.clone();
        let renderer = renderer.clone();
        let recorder = recorder.clone();
        let truncation = truncation.clone();

        workers.push(tokio::spawn(async move {
            'worker: loop {
                if let Some(deadline) = deadline {
                    if Instant::now() >= deadline {
                        truncation.max_duration.store(true, Ordering::Relaxed);
                        frontier.stop();
                        break;
                    }
                }
                if let Some(max) = max_urls {
                    // Cheap fast-path: avoids popping from the frontier when
                    // the budget is clearly already exhausted. Not itself
                    // race-free under concurrent workers -- the actual cap
                    // is enforced atomically below, right before the fetch.
                    if stats.fetched.load(Ordering::Relaxed) >= max {
                        truncation.max_urls.store(true, Ordering::Relaxed);
                        frontier.stop();
                        break;
                    }
                }

                let item = match frontier.pop().await {
                    Some(item) => item,
                    None => break,
                };

                let _global_permit = global_sem.acquire().await.expect("semaphore not closed");
                let host = item.url.host_str().unwrap_or("").to_string();

                if !health.is_available(&host) {
                    // The circuit is open (this host has been repeatedly
                    // 429/403/5xx-ing us) and still cooling down -- skip
                    // without even trying, same bookkeeping as a
                    // robots-disallowed URL below.
                    stats.skipped.fetch_add(1, Ordering::Relaxed);
                    if let Some(recorder) = &recorder {
                        recorder
                            .record_unfetched(
                                &item.url,
                                item.depth,
                                item.discovered_from.as_ref(),
                                Outcome::HostUnavailable,
                                None,
                            )
                            .await;
                    }
                    frontier.complete(&item);
                    continue;
                }

                if config.respect_robots && !robots.is_allowed(&fetcher, &item.url).await {
                    stats.skipped.fetch_add(1, Ordering::Relaxed);
                    if let Some(recorder) = &recorder {
                        recorder
                            .record_unfetched(
                                &item.url,
                                item.depth,
                                item.discovered_from.as_ref(),
                                Outcome::RobotsDisallowed,
                                None,
                            )
                            .await;
                    }
                    frontier.complete(&item);
                    continue;
                }

                // Atomically reserve a fetch slot against `max_urls` right
                // before committing to the fetch. The load-then-branch check
                // above is only a fast path -- with N workers racing it
                // concurrently, all N can observe `fetched < max` and proceed
                // before any of them increments, overshooting the "hard
                // limit" by up to `concurrency` (e.g. --max-urls 5
                // --concurrency 10 previously fetched 14 real pages). A
                // compare-exchange loop makes the admit-or-reject decision
                // atomic, so at most `max` reservations can ever succeed.
                if let Some(max) = max_urls {
                    let mut current = stats.fetched.load(Ordering::SeqCst);
                    loop {
                        if current >= max {
                            truncation.max_urls.store(true, Ordering::Relaxed);
                            frontier.stop();
                            frontier.complete(&item);
                            break 'worker;
                        }
                        match stats.fetched.compare_exchange_weak(
                            current,
                            current + 1,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => break,
                            Err(actual) => current = actual,
                        }
                    }
                }

                let host_sem = politeness.host_semaphore(&host);
                let _host_permit = host_sem.acquire().await.expect("semaphore not closed");
                politeness.wait_for_slot(&host).await;

                let robots_check = if config.respect_robots {
                    RobotsCheck::Allowed
                } else {
                    RobotsCheck::NotChecked
                };
                let prior = match &recorder {
                    Some(recorder) => recorder.validators(&item.url).await,
                    None => None,
                };
                let mut revalidated = None;
                let mut fetched = fetcher
                    .fetch_conditional(&item.url, prior.as_ref().map(|(_, c)| c))
                    .await;
                if let (Ok(resp), Some((validators, _)), Some(recorder)) =
                    (&fetched, &prior, &recorder)
                {
                    if resp.status == 304 {
                        stats.bytes.fetch_add(resp.body.len() as u64, Ordering::Relaxed);
                        match recorder.stored_body(&validators.body_sha256).await {
                            Some(body) => {
                                revalidated = Some(validators.clone());
                                fetched = Ok(FetchResponse {
                                    content_type: resp
                                        .content_type
                                        .clone()
                                        .or_else(|| validators.content_type.clone()),
                                    body: body.into(),
                                    ..resp.clone()
                                });
                            }
                            // The stored body vanished (purged meanwhile):
                            // download the page after all.
                            None => fetched = fetcher.fetch(&item.url).await,
                        }
                    }
                }
                match fetched {
                    Ok(resp) => {
                        let fetched_at_ms = snapshot::now_ms();
                        let content_sha256 = hex::encode(Sha256::digest(&resp.body));
                        health.record_response(&host, resp.status);
                        if revalidated.is_none() {
                            stats
                                .bytes
                                .fetch_add(resp.body.len() as u64, Ordering::Relaxed);
                        }

                        let is_html = resp
                            .content_type
                            .as_deref()
                            .map(|ct| ct.contains("text/html"))
                            .unwrap_or(false);

                        let mut fetched_via = FetchMethod::Http;
                        let mut text_sha256 = None;
                        let mut rendered = None;
                        let (metadata, links, html) = if is_html {
                            let body_str = String::from_utf8_lossy(&resp.body).into_owned();

                            // Escalate to a real browser render only for pages
                            // whose static HTML looks JavaScript-dependent, so
                            // the expensive render stays a fallback rather than
                            // the default path (see `render_js`).
                            let html_for_parse = match &renderer {
                                Some(renderer) if static_html_looks_js_dependent(&body_str) => {
                                    // The browser path doesn't go through
                                    // reqwest's SSRF resolver, so pre-check the
                                    // resolved addresses here before navigating
                                    // Chrome at an attacker-influenced URL.
                                    if render_target_is_blocked(
                                        &resp.final_url,
                                        config.allow_private_networks,
                                    )
                                    .await
                                    {
                                        warn!(url = %item.url, "skipping browser render: target resolves to a blocked (loopback/private/link-local) address");
                                        body_str
                                    } else {
                                        match renderer
                                            .render(&resp.final_url, config.render_settle)
                                            .await
                                        {
                                            Ok(rendered) => {
                                                fetched_via = FetchMethod::Browser;
                                                rendered.html
                                            }
                                            Err(e) => {
                                                warn!(url = %item.url, error = %e, "browser render failed; using static HTML");
                                                body_str
                                            }
                                        }
                                    }
                                }
                                _ => body_str,
                            };

                            let parsed = if recorder.is_some() {
                                let (parsed, text) =
                                    parse_html_with_text(&html_for_parse, &resp.final_url);
                                text_sha256 = Some(sha256_hex(text.as_bytes()));
                                if fetched_via == FetchMethod::Browser {
                                    rendered = Some(html_for_parse.clone());
                                }
                                parsed
                            } else {
                                parse_html(&html_for_parse, &resp.final_url)
                            };
                            let html = config.include_html.then_some(html_for_parse);
                            (parsed.metadata, parsed.links, html)
                        } else {
                            Default::default()
                        };

                        if item.depth == 0 {
                            if let Some(final_host) = resp.final_url.host_str() {
                                update_scope_host(&scope_host, final_host);
                            }
                        }

                        if item.depth < config.max_depth {
                            let effective_scope_host = read_scope_host(&scope_host);
                            for link in &links {
                                if config.same_domain
                                    && link.url.host_str() != Some(effective_scope_host.as_str())
                                {
                                    continue;
                                }
                                if frontier.try_push(
                                    link.url.clone(),
                                    item.depth + 1,
                                    Some(item.url.clone()),
                                ) {
                                    stats.discovered.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }

                        debug!(url = %item.url, status = resp.status, "fetched");

                        let page = Page {
                            url: item.url.clone(),
                            final_url: resp.final_url.clone(),
                            status_code: resp.status,
                            content_type: resp.content_type.clone(),
                            depth: item.depth,
                            metadata,
                            links,
                            body_bytes: resp.body.len() as u64,
                            fetched_via,
                            provenance: Provenance {
                                fetched_at_ms,
                                content_sha256,
                                robots: robots_check,
                                discovered_from: item.discovered_from.clone(),
                                crawler: snapshot::CRAWLER.to_string(),
                                crawl_id: Some(crawl_id),
                                revalidated_from: revalidated
                                    .as_ref()
                                    .and_then(|v| Uuid::parse_str(&v.run_id).ok()),
                            },
                            html,
                        };
                        if let Some(recorder) = &recorder {
                            let header = |name: &str, fallback: Option<&String>| {
                                resp.header(name).map(str::to_owned).or_else(|| fallback.cloned())
                            };
                            recorder
                                .record_fetched(FetchedPage {
                                    url: &item.url,
                                    depth: item.depth,
                                    discovered_from: item.discovered_from.as_ref(),
                                    final_url: &resp.final_url,
                                    status_code: resp.status,
                                    content_type: resp.content_type.clone(),
                                    fetched_via: match fetched_via {
                                        FetchMethod::Browser => "browser",
                                        _ => "http",
                                    },
                                    observed_at_ms: fetched_at_ms,
                                    body: resp.body.clone(),
                                    rendered,
                                    text_sha256,
                                    metadata_sha256: is_html
                                        .then(|| snapshot::metadata_sha256(&page.metadata)),
                                    etag: header(
                                        "etag",
                                        revalidated.as_ref().and_then(|v| v.etag.as_ref()),
                                    ),
                                    last_modified: header(
                                        "last-modified",
                                        revalidated.as_ref().and_then(|v| v.last_modified.as_ref()),
                                    ),
                                    revalidated: revalidated.as_ref(),
                                })
                                .await;
                        }
                        pages.lock().await.push(page);
                    }
                    Err(err) => {
                        warn!(url = %item.url, error = %err, "fetch failed");
                        // Release the slot reserved above: a failed fetch
                        // never became a real `urls_fetched` page, so it
                        // must not permanently consume budget that a later,
                        // successful fetch could have used.
                        if max_urls.is_some() {
                            stats.fetched.fetch_sub(1, Ordering::SeqCst);
                        }
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        if let Some(recorder) = &recorder {
                            recorder
                                .record_unfetched(
                                    &item.url,
                                    item.depth,
                                    item.discovered_from.as_ref(),
                                    Outcome::FetchError,
                                    Some(err.to_string()),
                                )
                                .await;
                        }
                        errors.lock().await.push(CrawlErrorRecord {
                            url: item.url.clone(),
                            message: err.to_string(),
                        });
                    }
                }

                frontier.complete(&item);
            }
        }));
    }

    let mut worker_panicked = false;
    for w in workers {
        worker_panicked |= w.await.is_err();
    }

    if let Some(recorder) = &recorder {
        let (status, truncated_by) = if worker_panicked || recorder.write_failed() {
            (RunStatus::Failed, None)
        } else if let Some(reason) = truncation.reason() {
            (RunStatus::Truncated, Some(reason))
        } else if resumed {
            (RunStatus::Truncated, Some("resumed"))
        } else {
            (RunStatus::Complete, None)
        };
        recorder.finish(status, truncated_by).await;
    }

    let duration = started_at.elapsed();
    let pages = Arc::try_unwrap(pages)
        .expect("all workers joined")
        .into_inner();
    let errors = Arc::try_unwrap(errors)
        .expect("all workers joined")
        .into_inner();

    Ok(CrawlResult {
        crawl_id,
        stats: CrawlStats {
            urls_discovered: stats.discovered.load(Ordering::Relaxed) + 1, // +1 for the seed
            urls_fetched: stats.fetched.load(Ordering::Relaxed),
            urls_skipped: stats.skipped.load(Ordering::Relaxed),
            errors: stats.errors.load(Ordering::Relaxed),
            bytes_downloaded: stats.bytes.load(Ordering::Relaxed),
            duration_ms: duration.as_millis() as u64,
        },
        pages,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_host_lock_recovers_from_poisoning_instead_of_panicking() {
        // Simulate a worker panicking while briefly holding the scope_host
        // write lock (e.g. some future bug elsewhere in the crawl loop).
        // Before the fix, `update_scope_host`/`read_scope_host` used
        // `.expect(...)`, so every other worker's next read or write would
        // itself panic on the poisoned `RwLock`, cascading one worker's
        // crash into the whole pool.
        let lock = Arc::new(RwLock::new("example.com".to_string()));

        let lock2 = lock.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = lock2.write().unwrap();
            panic!("simulated worker panic while holding the scope_host lock");
        })
        .join();
        assert!(panicked.is_err(), "the spawned thread should have panicked");

        // These must not panic even though the lock is now poisoned, and
        // must still behave correctly (read-back reflects the write).
        update_scope_host(&lock, "final.example.com");
        assert_eq!(read_scope_host(&lock), "final.example.com");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pages_carry_provenance() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const BODY: &str =
            "<html><head><title>t</title></head><body><a href=\"/b\">b</a></body></html>";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{BODY}",
                        BODY.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });

        let config = CrawlConfig {
            seeds: vec![url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()],
            max_depth: 1,
            respect_robots: false,
            allow_private_networks: true,
            max_urls: Some(2),
            per_host_rate: 1000.0,
            per_host_burst: 10,
            request_delay: std::time::Duration::ZERO,
            ..CrawlConfig::default()
        };
        let result = crawl(&config).await.unwrap();
        assert_eq!(result.pages.len(), 2);
        let seed = result.pages.iter().find(|p| p.depth == 0).unwrap();
        let child = result.pages.iter().find(|p| p.depth == 1).unwrap();
        let expected = hex::encode(Sha256::digest(BODY.as_bytes()));
        assert_eq!(seed.provenance.content_sha256, expected);
        assert_eq!(seed.provenance.robots, RobotsCheck::NotChecked);
        assert!(seed.provenance.discovered_from.is_none());
        assert_eq!(child.provenance.discovered_from.as_ref(), Some(&seed.url));
        assert!(seed.provenance.crawler.starts_with("mudfish/"));
        assert_eq!(seed.provenance.crawl_id, Some(result.crawl_id));
        assert!(seed.provenance.fetched_at_ms > 1_700_000_000_000);
    }
}
