use mudfish::cli::{CrawlArgs, OutputFormat};
use mudfish::crawl;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn args_for(url: String) -> CrawlArgs {
    CrawlArgs {
        url,
        depth: 2,
        concurrency: 10,
        per_host_concurrency: 4,
        allow_cross_domain: false,
        max_urls: 1_000,
        max_duration_secs: Some(20),
        timeout_secs: 5,
        request_delay_ms: 0,
        // Keep the fixture fast: these tests focus on crawl semantics, not
        // pacing; rate limiting has its own deterministic tests.
        per_host_rate: 0.0,
        per_host_burst: 1,
        max_retries: 2,
        retry_base_ms: 10,
        retry_max_ms: 50,
        max_response_bytes: 20 * 1024 * 1024,
        no_robots: false,
        // wiremock binds to 127.0.0.1, which the crawler's SSRF guard
        // blocks by design; these are trusted local test fixtures.
        allow_private_networks: true,
        render_js: false,
        render_settle_ms: 2000,
        proxy: Vec::new(),
        proxy_rotate_after: 50,
        chrome_path: None,
        frontier_state: None,
        include_html: false,
        snapshot_store: None,
        no_revalidate: false,
        output: OutputFormat::Json,
        out_file: None,
    }
}

// `ResponseTemplate::set_body_string` hard-codes Content-Type to
// text/plain (wiremock rebuilds the header from its internal `mime` field
// at response-build time, so `insert_header` alone can't override it) —
// which the crawler correctly refuses to parse as HTML. `set_body_raw` is
// wiremock's actual API for controlling the mime type.
fn html_response(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/html; charset=utf-8")
}

const HOME_PAGE: &str = r#"
    <html><head><title>Home</title></head>
    <body>
        <a href="/about">About</a>
        <a href="/contact">Contact</a>
        <a href="https://not-this-site.example/other">External</a>
    </body></html>
"#;

const ABOUT_PAGE: &str = r#"
    <html><head><title>About</title></head>
    <body><a href="/">Home</a><a href="/deep">Deep</a></body></html>
"#;

#[tokio::test]
async fn follows_same_domain_links_up_to_depth() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(HOME_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/about"))
        .respond_with(html_response(ABOUT_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/contact"))
        .respond_with(html_response("<html><body>contact</body></html>"))
        .mount(&server)
        .await;
    // /deep is at depth 2 from home (home -> about -> deep) and should NOT
    // be fetched when --depth 1.
    Mock::given(method("GET"))
        .and(path("/deep"))
        .respond_with(html_response("<html><body>too deep</body></html>"))
        .mount(&server)
        .await;

    let mut args = args_for(server.uri());
    args.depth = 1;
    let result = crawl::execute(&args).await.unwrap();

    let urls: Vec<String> = result
        .pages
        .iter()
        .map(|p| p.url.path().to_string())
        .collect();
    assert!(urls.contains(&"/".to_string()));
    assert!(urls.contains(&"/about".to_string()));
    assert!(urls.contains(&"/contact".to_string()));
    assert!(
        !urls.contains(&"/deep".to_string()),
        "depth limit should have excluded /deep, got {urls:?}"
    );
    assert!(
        !result
            .pages
            .iter()
            .any(|p| p.url.host_str() == Some("not-this-site.example")),
        "same-domain filtering should have excluded the external link"
    );
    assert_eq!(result.stats.urls_fetched, 3);
    assert_eq!(result.stats.errors, 0);
}

#[tokio::test]
async fn same_domain_scoping_follows_seed_redirect() {
    // Regression test: the seed itself redirects (standing in for a
    // www -> apex redirect). Links on the destination page must still be
    // treated as same-domain relative to where the seed actually landed,
    // not the literal URL typed in — this was a real bug caught by manual
    // testing against rust-lang.org (www.rust-lang.org redirects to the
    // apex domain, which silently zeroed out every discovered link).
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/old-home"))
        .respond_with(
            ResponseTemplate::new(301).insert_header("Location", format!("{}/", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(HOME_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/about"))
        .respond_with(html_response(ABOUT_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/contact"))
        .respond_with(html_response("<html><body>contact</body></html>"))
        .mount(&server)
        .await;

    let mut args = args_for(format!("{}/old-home", server.uri()));
    args.depth = 1;
    let result = crawl::execute(&args).await.unwrap();

    assert_eq!(
        result.stats.urls_fetched,
        3,
        "expected the redirected home page and its two same-site links to be fetched, got pages: {:?}",
        result
            .pages
            .iter()
            .map(|p| p.url.to_string())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn dedups_links_reachable_by_multiple_paths() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(HOME_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/about"))
        .respond_with(html_response(ABOUT_PAGE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/contact"))
        .respond_with(html_response("<html><body>contact</body></html>"))
        .mount(&server)
        .await;

    let mut args = args_for(server.uri());
    args.depth = 1;
    let result = crawl::execute(&args).await.unwrap();

    // "/" is linked from both the seed's own normalization and /about's
    // "Home" link; it must only be fetched once.
    let home_fetches = result.pages.iter().filter(|p| p.url.path() == "/").count();
    assert_eq!(home_fetches, 1);
}

#[tokio::test]
async fn max_urls_is_a_hard_cap_under_concurrency() {
    // Regression test: with `concurrency` workers racing a load-then-branch
    // check on `stats.fetched` against `max_urls`, all of them could observe
    // the count still under budget and proceed before any incremented it,
    // overshooting the "hard limit" (real-world repro: --max-urls 5
    // --concurrency 10 against a fan-out site fetched 14 pages instead of
    // 5). The fix reserves each fetch slot atomically via
    // compare_exchange_weak before the fetch is made, so at most `max_urls`
    // fetches can ever succeed regardless of how many workers race the gate.
    let server = MockServer::start().await;

    let n = 20;
    let links: String = (0..n)
        .map(|i| format!(r#"<a href="/page{i}">page{i}</a>"#))
        .collect();
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(&format!("<html><body>{links}</body></html>")))
        .mount(&server)
        .await;
    for i in 0..n {
        Mock::given(method("GET"))
            .and(path(format!("/page{i}")))
            .respond_with(html_response("<html><body>leaf</body></html>"))
            .mount(&server)
            .await;
    }

    let mut args = args_for(server.uri());
    args.depth = 1;
    args.concurrency = 10;
    args.per_host_concurrency = 10;
    args.max_urls = 5;
    let result = crawl::execute(&args).await.unwrap();

    assert_eq!(
        result.stats.urls_fetched,
        5,
        "max_urls=5 must cap urls_fetched at exactly 5 even with 10 workers \
         racing a 21-page fan-out, got {} pages: {:?}",
        result.stats.urls_fetched,
        result
            .pages
            .iter()
            .map(|p| p.url.path().to_string())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn include_html_returns_the_parsed_html_for_html_pages_only() {
    let server = MockServer::start().await;
    let home = r#"<html><head><title>Home</title></head>
        <body><a href="/notes.txt">Notes</a></body></html>"#;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(home))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/notes.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("plain text"))
        .mount(&server)
        .await;

    let mut args = args_for(format!("{}/", server.uri()));
    args.include_html = true;
    let result = crawl::execute(&args).await.unwrap();

    let seed = result.pages.iter().find(|p| p.depth == 0).unwrap();
    assert_eq!(seed.html.as_deref(), Some(home));
    let notes = result
        .pages
        .iter()
        .find(|p| p.url.path() == "/notes.txt")
        .unwrap();
    assert!(notes.html.is_none(), "non-HTML responses carry no html");
    let json = serde_json::to_value(seed).unwrap();
    assert_eq!(json["html"].as_str(), Some(home));
}

#[tokio::test]
async fn html_is_omitted_by_default() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(HOME_PAGE))
        .mount(&server)
        .await;

    let result = crawl::execute(&args_for(format!("{}/", server.uri())))
        .await
        .unwrap();
    let seed = result.pages.iter().find(|p| p.depth == 0).unwrap();
    assert!(seed.html.is_none());
    let json = serde_json::to_value(seed).unwrap();
    assert!(json.get("html").is_none(), "no html key unless requested");
}

// ---- Snapshot store -------------------------------------------------------

use mudfish_snapshot::{Outcome, RunStatus, SnapshotRecord, SnapshotStore};

fn temp_store_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "mudfish-snapshots-{}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn by_path<'a>(snapshots: &'a [SnapshotRecord], wanted: &str) -> &'a SnapshotRecord {
    snapshots
        .iter()
        .find(|s| url::Url::parse(&s.url).unwrap().path() == wanted)
        .unwrap_or_else(|| panic!("no snapshot for {wanted}: {snapshots:#?}"))
}

const SNAP_HOME: &str = r#"<html><head><title>Home</title></head><body>
    <a href="/about">About</a> <a href="/news">News</a> <a href="/gone">Gone</a>
    <a href="/private">Private</a></body></html>"#;

async fn mount_site(server: &MockServer, about: &str, news_nonce: &str, gone_status: u16) {
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /private\n"),
        )
        .mount(server)
        .await;
    // The home page supports revalidation: a request carrying its ETag gets 304.
    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("if-none-match", "\"home-v1\""))
        .respond_with(ResponseTemplate::new(304).insert_header("etag", "\"home-v1\""))
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(SNAP_HOME).insert_header("etag", "\"home-v1\""))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/about"))
        .respond_with(html_response(&format!(
            "<html><head><title>About</title></head><body><p>{about}</p></body></html>"
        )))
        .mount(server)
        .await;
    // Same visible text every time; only an attribute (a per-request nonce) differs.
    Mock::given(method("GET"))
        .and(path("/news"))
        .respond_with(html_response(&format!(
            r#"<html><body><div data-nonce="{news_nonce}"><p>Steady news</p></div></body></html>"#
        )))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gone"))
        .respond_with(ResponseTemplate::new(gone_status).set_body_raw(
            b"<html><body><p>Here for now</p></body></html>".to_vec(),
            "text/html",
        ))
        .mount(server)
        .await;
}

#[tokio::test]
async fn snapshot_store_records_runs_and_revalidates_unchanged_pages() {
    let server = MockServer::start().await;
    let store_dir = temp_store_dir();
    mount_site(&server, "Version one", "n1", 200).await;

    let mut args = args_for(format!("{}/", server.uri()));
    args.snapshot_store = Some(store_dir.clone());
    let first = crawl::execute(&args).await.unwrap();

    server.reset().await;
    mount_site(&server, "Version two", "n2", 404).await;
    let second = crawl::execute(&args).await.unwrap();

    let store = SnapshotStore::open(&store_dir).unwrap();
    let runs = store.runs().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].run_id, first.crawl_id.to_string());
    assert_eq!(runs[1].run_id, second.crawl_id.to_string());
    assert!(runs
        .iter()
        .all(|r| r.status == RunStatus::Complete && r.finished_at_ms.is_some()));
    let config: serde_json::Value = serde_json::from_str(&runs[0].config_json).unwrap();
    assert_eq!(config["max_depth"], 2);

    let one = store.snapshots(&runs[0].run_id).unwrap();
    let two = store.snapshots(&runs[1].run_id).unwrap();

    // Home: 304 on the second run, body reused, links still followed.
    let home1 = by_path(&one, "/");
    let home2 = by_path(&two, "/");
    assert_eq!(home1.outcome, Outcome::Fetched);
    assert_eq!(home1.etag.as_deref(), Some("\"home-v1\""));
    assert_eq!(home2.outcome, Outcome::NotModified);
    assert_eq!(home2.status_code, Some(304));
    assert_eq!(
        home2.revalidated_from_run.as_deref(),
        Some(runs[0].run_id.as_str())
    );
    assert_eq!(home2.body_sha256, home1.body_sha256);
    assert_eq!(home2.text_sha256, home1.text_sha256);
    assert_eq!(
        home2.content_type, home1.content_type,
        "content type carried from the stored response"
    );
    let home_page = second.pages.iter().find(|p| p.depth == 0).unwrap();
    assert_eq!(home_page.status_code, 304);
    assert_eq!(home_page.provenance.revalidated_from, Some(first.crawl_id));
    assert_eq!(
        home_page.provenance.content_sha256,
        home1.body_sha256.clone().unwrap()
    );
    assert_eq!(home_page.metadata.title.as_deref(), Some("Home"));
    assert!(second.stats.bytes_downloaded < first.stats.bytes_downloaded);
    let home_body = store
        .read_blob(home1.body_sha256.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(home_body, SNAP_HOME.as_bytes());

    // About: the visible text changed.
    let (about1, about2) = (by_path(&one, "/about"), by_path(&two, "/about"));
    assert_ne!(about1.text_sha256, about2.text_sha256);
    assert_eq!(
        about1.metadata_sha256, about2.metadata_sha256,
        "title unchanged"
    );
    assert_eq!(about2.depth, 1);
    assert!(about2.discovered_from.as_deref().unwrap().ends_with('/'));

    // News: raw bytes differ on every fetch, the content does not.
    let (news1, news2) = (by_path(&one, "/news"), by_path(&two, "/news"));
    assert_ne!(news1.body_sha256, news2.body_sha256);
    assert_eq!(news1.text_sha256, news2.text_sha256);

    // Gone: still fetched, now with a 404 that a diff can act on.
    assert_eq!(by_path(&two, "/gone").status_code, Some(404));
    assert_eq!(by_path(&two, "/gone").outcome, Outcome::Fetched);

    // Private: robots.txt forbids it; recorded, never requested.
    let private = by_path(&two, "/private");
    assert_eq!(private.outcome, Outcome::RobotsDisallowed);
    assert!(private.body_sha256.is_none());
    let requests = server.received_requests().await.unwrap();
    assert!(requests.iter().all(|r| r.url.path() != "/private"));

    let _ = std::fs::remove_dir_all(store_dir);
}

#[tokio::test]
async fn snapshot_runs_record_truncation_and_fetch_errors() {
    let server = MockServer::start().await;
    // Same host, closed port: in scope, but the connection is refused.
    let home = r#"<html><body><a href="http://127.0.0.1:9/down">Down</a>
        <a href="/a">A</a></body></html>"#;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(home))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(html_response("<p>a</p>"))
        .mount(&server)
        .await;
    let store_dir = temp_store_dir();

    let mut args = args_for(format!("{}/", server.uri()));
    args.snapshot_store = Some(store_dir.clone());
    args.no_robots = true;
    args.max_retries = 0;
    args.concurrency = 1;
    crawl::execute(&args).await.unwrap();

    args.max_urls = 1;
    crawl::execute(&args).await.unwrap();

    let store = SnapshotStore::open(&store_dir).unwrap();
    let runs = store.runs().unwrap();
    assert_eq!(runs[0].status, RunStatus::Complete);
    let down = by_path(&store.snapshots(&runs[0].run_id).unwrap(), "/down").clone();
    assert_eq!(down.outcome, Outcome::FetchError);
    assert!(down.error.is_some());
    assert_eq!(runs[1].status, RunStatus::Truncated);
    assert_eq!(runs[1].truncated_by.as_deref(), Some("max_urls"));
    assert_eq!(store.snapshots(&runs[1].run_id).unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(store_dir);
}

#[tokio::test]
async fn purged_pages_are_not_stored_or_revalidated_again() {
    let server = MockServer::start().await;
    let store_dir = temp_store_dir();
    mount_site(&server, "Personal details", "n1", 200).await;
    let mut args = args_for(format!("{}/", server.uri()));
    args.snapshot_store = Some(store_dir.clone());
    args.depth = 0;
    crawl::execute(&args).await.unwrap();

    let seed = format!("{}/", server.uri());
    let mut out = Vec::new();
    mudfish::snapshot::run(
        &mudfish::cli::SnapshotArgs {
            store: store_dir.clone(),
            command: mudfish::cli::SnapshotCommand::Purge { url: seed.clone() },
        },
        &mut out,
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["blobs_deleted"], 1);

    server.reset().await;
    mount_site(&server, "Personal details", "n1", 200).await;
    crawl::execute(&args).await.unwrap();

    // No conditional request: the stored body is gone.
    let requests = server.received_requests().await.unwrap();
    let home = requests.iter().find(|r| r.url.path() == "/").unwrap();
    assert!(!home.headers.contains_key("if-none-match"));

    let store = SnapshotStore::open(&store_dir).unwrap();
    let history = store.history(&mudfish::snapshot::page_key(&seed)).unwrap();
    assert_eq!(history.len(), 2, "tombstone and the new observation");
    assert!(
        history.iter().all(|s| s.body_sha256.is_some()),
        "hashes are kept"
    );
    for snapshot in &history {
        assert_eq!(
            store
                .read_blob(snapshot.body_sha256.as_deref().unwrap())
                .unwrap(),
            None
        );
    }

    let _ = std::fs::remove_dir_all(store_dir);
}

#[tokio::test]
async fn diff_reports_what_changed_between_two_crawls() {
    let server = MockServer::start().await;
    let store_dir = temp_store_dir();
    mount_site(&server, "Version one", "n1", 200).await;
    let mut args = args_for(format!("{}/", server.uri()));
    args.snapshot_store = Some(store_dir.clone());
    crawl::execute(&args).await.unwrap();

    // Second crawl: /about text changes, /news only changes markup, /gone
    // now 404s, and home is revalidated (304).
    server.reset().await;
    mount_site(&server, "Version two", "n2", 404).await;
    crawl::execute(&args).await.unwrap();

    let diff_args = |output| mudfish::cli::DiffArgs {
        store: store_dir.clone(),
        before: "previous".into(),
        after: "latest".into(),
        include_unchanged: false,
        no_links: false,
        output,
    };
    let mut out = Vec::new();
    mudfish::snapshot::diff(&diff_args(mudfish::cli::DiffFormat::Json), &mut out).unwrap();
    let diff: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(diff["both_complete"], true);
    let change = |p: &str| {
        diff["pages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|page| page["url"].as_str().unwrap().ends_with(p))
            .map(|page| page["change"].as_str().unwrap().to_owned())
            .unwrap_or_else(|| "unlisted".into())
    };
    assert_eq!(change("/about"), "content_changed");
    assert_eq!(change("/gone"), "removed");
    assert_eq!(
        change("/news"),
        "unlisted",
        "markup-only churn is unchanged"
    );
    assert_eq!(
        change("/private"),
        "unlisted",
        "still blocked is not a change"
    );
    assert_eq!(diff["summary"]["unchanged"], 2, "home (304) and news");
    assert_eq!(diff["summary"]["still_unavailable"], 1, "private");

    let mut text = Vec::new();
    mudfish::snapshot::diff(&diff_args(mudfish::cli::DiffFormat::Summary), &mut text).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains("content_changed    1"), "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("removed") && l.ends_with("[status 404]")),
        "{text}"
    );
    assert!(!text.contains("note:"), "both runs complete");

    let _ = std::fs::remove_dir_all(store_dir);
}

#[tokio::test]
async fn diff_after_a_truncated_crawl_does_not_report_removals() {
    let server = MockServer::start().await;
    let store_dir = temp_store_dir();
    mount_site(&server, "Same", "n1", 200).await;
    let mut args = args_for(format!("{}/", server.uri()));
    args.snapshot_store = Some(store_dir.clone());
    args.concurrency = 1;
    crawl::execute(&args).await.unwrap();
    args.max_urls = 1;
    crawl::execute(&args).await.unwrap();

    let store = mudfish_snapshot::SnapshotStore::open(&store_dir).unwrap();
    let diff = store
        .diff(
            "previous",
            "latest",
            mudfish_snapshot::DiffOptions::default(),
        )
        .unwrap();
    assert!(!diff.both_complete);
    assert!(!diff
        .summary
        .contains_key(&mudfish_snapshot::Change::Removed));
    assert!(!diff
        .summary
        .contains_key(&mudfish_snapshot::Change::Unlinked));
    assert_eq!(diff.summary[&mudfish_snapshot::Change::NotObserved], 4);

    let mut text = Vec::new();
    mudfish::snapshot::diff(
        &mudfish::cli::DiffArgs {
            store: store_dir.clone(),
            before: "previous".into(),
            after: "latest".into(),
            include_unchanged: false,
            no_links: false,
            output: mudfish::cli::DiffFormat::Summary,
        },
        &mut text,
    )
    .unwrap();
    assert!(String::from_utf8(text)
        .unwrap()
        .contains("note: a run did not finish complete"));

    let _ = std::fs::remove_dir_all(store_dir);
}
