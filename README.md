# MudFish

A Rust-native web crawling and intelligence engine — deterministic crawling first, browser rendering only when required, AI reasoning only when useful.

[![CI](../MudFish/actions/workflows/ci.yml/badge.svg)](../MudFish/actions/workflows/ci.yml)
[![License: Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)
[![mudfish on PyPI](https://img.shields.io/pypi/v/mudfish.svg?label=mudfish)](https://pypi.org/project/mudfish/)

## What it is

MudFish is a fast, safety-conscious asynchronous web crawler built in Rust and exposed through both a CLI and native Python bindings (via PyO3 — no subprocess or server hop). Its core principle: run entirely without a browser or an LLM by default; browser rendering (headless Chrome) is an opt-in escalation path for JavaScript-dependent pages. The engine supports bounded budgets, post-resolution SSRF protection, robots.txt and per-host politeness, URL normalization, and streaming response-cap enforcement. It is Phase 1 of a larger crawling/intelligence platform — the current scope is a production-quality HTTP crawler plus opt-in rendering, not the full vision.

## Features / Highlights

- **Bounded, budget-safe crawling** — hard caps on URLs fetched, wall-clock duration, and per-response bytes, enforced atomically under concurrency.
- **SSRF protection where it counts** — a custom DNS resolver filters resolved addresses (loopback/private/link-local/metadata) *after* resolution, defeating DNS-rebinding that a hostname blocklist can't catch.
- **Polite by default** — robots.txt honored with Google-documented 2xx/4xx/5xx handling and cached TTL, a per-host token bucket (2 req/s sustained, burst 2 by default), minimum request spacing, and a per-host concurrency cap.
- **Modern HTTP** — gzip/brotli/deflate/zstd, HTTP/2, redirects, retries with jittered exponential backoff, `Retry-After` support (delta-seconds or HTTP-date), and body caps enforced by streaming.
- **Correct URL handling** — fragment/default-port stripping, tracking-parameter removal (`utm_*`, `gclid`, …), duplicate-slash collapsing, and same-domain scoping that follows the seed's *resolved* host through redirects.
- **Pluggable frontier priority** — depth-based BFS-like scheduling by default (not FIFO), URL-dedup via normalized fingerprinting, and a correctness-tested termination protocol (drain, hard stop, and race-free shutdown).
- **Optional browser rendering** — `--render-js` re-renders JS-dependent pages in a real headless Chrome and parses the post-JS DOM (off by default; needs Chrome on the host).
- **Native Python surface** — `mudfish.crawl()` (blocking, GIL released) and `crawl_async()`/`Crawler` over the same Rust engine, returning typed `CrawlResult`/`Page`/`CrawlStats` objects that remain dict-readable.

## Who it's for / Use cases

- **Quick site audits** — `mudfish crawl <url> --depth 3 --output json` returns every reachable page's status, title, and outbound links for broken/orphaned-link checks.
- **Structured data collection in Python** — crawl into a dict/crawl result straight from a notebook or pipeline, ready for pandas, a database insert, or RAG ingestion.
- **Safe crawling of untrusted URLs** — link-preview and content-moderation pipelines can hand it arbitrary user-supplied URLs without SSRF risk against internal networks.
- **Budget-bound crawl jobs** — hard `--max-urls`/`--max-duration-secs`/`--max-response-bytes` so nothing runs away with CPU, bandwidth, or your bill.

## What it is not

- **Not a browser-first scraper.** JS rendering is opt-in and off by default; it has not been benchmarked and requires a Chrome/Chromium binary on the host.
- **Not the full platform yet.** Structured/AI extraction, website graphs, distributed crawling, and MCP/agent tooling are **not implemented** (that's later-phase work — the roadmap deliberately refuses to build them before the HTTP core is solid).
- **Selector-based extraction** — `mudfish.extract_fields(html, {"title": "h1", "price": ".price"})` returns trimmed matches per field. This is extraction, not a full schema/LLM pipeline.
- **Session support is manual.** `default_headers` can carry `Cookie`/`Authorization`, and the HTTP fetcher now persists `Set-Cookie` values across requests in one crawler instance. There is no login-form automation, CSRF handling, or cookie import/export; HTTP/3 is compiled in but untested.
- **Not load-tested at scale.** Large-crawl memory/CPU behavior (thousands of pages) has not been profiled.
- **Early-stage and single-maintainer.** Phase 1 only; not "production-ready" in the sense of at-scale operation, load testing, or independent security review. Distribution is from the maintainer's machine (single-platform wheels — check PyPI for platform coverage; others build from source).

## Project status

`mudfish` 0.2.3 on PyPI, Rust workspace `0.1.3` (git tag `rust-v0.1.3` for downstream consumers). Phase 1 (HTTP crawler + opt-in browser rendering) is built and verified by 100+ Rust tests plus 4 Python-binding tests, and manually validated against live sites (example.com, rust-lang.org). In a head-to-head benchmark against Scrapy 2.13.4 on the same live site it was ~1.3x faster at equal scope. See [docs/internal/ROADMAP_HONEST.md](docs/internal/ROADMAP_HONEST.md) for the full honest breakdown of built/verified/broken.

## Installation

**Python** (fastest way to try it):

```bash
pip install mudfish
```

**Rust CLI** (requires a recent stable Rust toolchain):

```bash
git clone ../MudFish
cd MudFish
cargo build --release
./target/release/mudfish crawl https://example.com --depth 2 --output json
```

## Resumable crawls

Long crawls can survive process restarts with a SQLite-backed frontier:

```bash
mudfish crawl https://example.com --frontier-state ~/.mudfish/example.sqlite
```

Queued URLs and the seen-set are persisted. If the process dies while a URL is
in flight, that lease is requeued on the next run instead of being lost or
silently skipped. Without `--frontier-state` the frontier remains in memory.

## Quick start

```python
import mudfish

result = mudfish.crawl("https://example.com", depth=2, concurrency=30)
print(result.stats.urls_fetched, result.stats.duration_secs)
for page in result:                       # CrawlResult is iterable over its pages
    print(page.status_code, page.url, page.title)
```

Or from the CLI:

```bash
mudfish crawl https://example.com --depth 2 --concurrency 30 --output json > crawl.json
```

Either way you get the same result shape: a crawl ID, every page fetched (status, title, meta description, canonical URL, outbound links), any errors, and aggregate stats (URLs discovered/fetched/skipped, bytes, duration).

## Usage

### CLI

```bash
mudfish crawl <URL> [OPTIONS]

Options:
      --depth <DEPTH>                      Max link-following depth [default: 3]
      --concurrency <N>                    Max requests in flight, whole crawl [default: 50]
      --per-host-concurrency <N>           Max requests in flight per host [default: 4]
      --allow-cross-domain                 Follow links off the seed's domain
      --max-urls <N>                       Stop after fetching this many URLs [default: 10000]
      --max-duration-secs <SECS>           Hard wall-clock budget for the crawl
      --timeout-secs <SECS>                Per-request timeout [default: 30]
      --request-delay-ms <MS>              Min delay between requests to the same host
      --per-host-rate <RPS>                Sustained requests/sec per host, 0 disables [default: 2]
      --per-host-burst <N>                 Per-host token-bucket burst [default: 2]
      --max-retries <N>                    Retries after 429/5xx/transport errors [default: 2]
      --retry-base-ms <MS>                 First retry delay; doubles with jitter [default: 500]
      --retry-max-ms <MS>                  Exponential backoff ceiling [default: 30000]
      --max-response-bytes <BYTES>         Per-response size cap [default: 20MB]
      --no-robots                          Ignore robots.txt (only for infra you own)
      --allow-private-networks             Permit loopback/private targets (internal use only)
      --render-js                          Re-render JS-dependent pages in headless Chrome (needs Chrome; slow)
      --render-settle-ms <MS>              Settle time before capturing a rendered page [default: 2000]
      --include-html                       Add each HTML page's parsed HTML to json/jsonl output as `html`
      --output <summary|json|jsonl>        Output format [default: summary]
      --out-file <PATH>                    Write to a file instead of stdout
```

### Python

`mudfish.crawl()` takes the same options as keyword arguments (`depth`, `concurrency`, `per_host_concurrency`, `same_domain`, `max_urls`, `max_duration_secs`, `timeout_secs`, `request_delay_ms`, `per_host_rate`, `per_host_burst`, `max_retries`, `retry_base_ms`, `retry_max_ms`, `max_response_bytes`, `respect_robots`, `allow_private_networks`, `render_js`, `render_settle_ms`). It blocks until the crawl finishes (or a budget is hit) and returns a typed `CrawlResult`; the GIL is released while it runs. `mudfish.crawl_async()` (plus the reusable `mudfish.Crawler`) is the `asyncio`-friendly surface over the same engine. Full object reference and limitations: `crates/python/README.md`.

## Handing pages to an extractor

Set `include_html=True` (CLI: `--include-html`) and each HTML page carries
`html`: exactly what MudFish parsed. That is the rendered DOM when `render_js`
rendered the page, otherwise the response body. An extractor can then work
from the same bytes, with no second fetch:

```python
import mudfish
import quillsift

result = mudfish.crawl("https://example.com", depth=2, max_urls=50, include_html=True)
for page in result:
    if page.html is None:      # not an HTML response
        continue
    doc = quillsift.parse_html(page.html, base_url=page.final_url, format="json")
    print(page.final_url, doc["metadata"]["title"], len(doc["text"]))
```

Compared with crawling and then calling `quillsift.fetch` on each URL, this
downloads every page once, keeps JavaScript-rendered content, stays under
MudFish's robots.txt and politeness rules, and keeps the extracted text tied to
the page's `provenance`. For pages fetched over plain HTTP, `html` is the body
decoded as UTF-8, so its SHA-256 matches `provenance.content_sha256` unless the
body was not valid UTF-8.

`include_html` is off by default because the result holds every page in
memory: up to `max_urls` × `max_response_bytes`, and a rendered DOM is not
capped by `max_response_bytes`. Keep `max_urls` bounded when you turn it on.

## Snapshots: recording crawls over time

Point repeated crawls at the same snapshot store and MudFish keeps a history
you can compare later:

```bash
mudfish crawl https://example.com --depth 2 --snapshot-store ./snaps
# ...a week later...
mudfish crawl https://example.com --depth 2 --snapshot-store ./snaps
mudfish snapshot --store ./snaps runs
mudfish snapshot --store ./snaps history https://example.com/pricing
```

```python
mudfish.crawl("https://example.com", depth=2, snapshot_store="./snaps")
mudfish.snapshot_runs("./snaps")                 # one dict per crawl
mudfish.snapshot_history("./snaps", "https://example.com/pricing")
```

The store is a directory holding a SQLite database and the page bodies.

- **Each crawl is a run** with its coverage: `complete`, or `truncated` with
  the budget that stopped it (`max_urls`, `max_duration`). A page missing from
  a truncated run was not observed; that is not evidence it was removed.
- **Each page reached is a snapshot**: its outcome (`fetched`, `not_modified`,
  `fetch_error`, `robots_disallowed`, `host_unavailable`), status, redirect
  target, `ETag`/`Last-Modified`, and hashes.
- **Use `text_sha256` to tell whether content changed.** It hashes the page's
  normalized visible text, so a new timestamp, nonce or ad slot in the markup
  does not count as a change; `body_sha256` hashes the exact bytes, which differ
  on almost every fetch. `metadata_sha256` covers the title, description and
  canonical URL.
- **Bodies are stored once per SHA-256**, so pages that did not change cost
  nothing to keep.
- **Unchanged pages are not downloaded again.** MudFish sends the stored
  `ETag`/`Last-Modified`. A server that answers `304 Not Modified` gets
  recorded as `not_modified`, and the stored body is parsed for links as usual. The
  crawl's `Page` then has `status_code` 304 and `provenance.revalidated_from`
  naming the earlier crawl. Turn this off with `--no-revalidate` /
  `revalidate=False`.

To remove a page's content, for example when a person asks for their data to
be erased, purge it:

```bash
mudfish snapshot --store ./snaps purge https://example.com/team/jane
```

(Python: `mudfish.purge_snapshots("./snaps", url)`.) This deletes its stored
bodies and keeps the history rows and hashes, so the record of when it was
seen stays consistent. Later crawls still record the page but never store its
content again. Purging cannot be undone.

### Comparing two crawls

`mudfish diff` compares two runs, by default the last two:

```console
$ mudfish diff --store ./snaps
before  ad99bad5-... (complete)
after   efb53327-... (complete)

new_page           1
removed            1
content_changed    2

content_changed    https://example.com/  [links +1 -0, status 200]
content_changed    https://example.com/pricing  [status 200]
removed            https://example.com/old-offer  [status 404]
new_page           https://example.com/new-product  [status 200]
```

```python
changes = mudfish.diff("./snaps")                      # previous vs latest
changes = mudfish.diff("./snaps", "ad99bad5", "latest", include_unchanged=True)
for page in changes["pages"]:
    print(page["change"], page["url"], page["links"])
```

Runs are named by id, a unique prefix of one, `previous` or `latest`.
`--output json` (and the Python dict) include both snapshots of every page
listed. Each page gets one change:

| Change | Meaning |
| --- | --- |
| `content_changed` | The visible text differs (the bytes, for non-HTML) |
| `metadata_changed` | Same text; title, description or canonical differs |
| `links_changed` | Same text and metadata; links were added or removed |
| `redirected` | Otherwise the same, but it now ends at a different URL |
| `new_page` / `newly_observed` | Seen for the first time; `newly_observed` when the earlier run was incomplete, so it may have existed already |
| `removed` | Now answers 404 or 410 |
| `unavailable` / `blocked` | Worked before; now errors (5xx, timeout, ...) / robots.txt forbids it |
| `recovered` | Was unavailable, gone or blocked; works again |
| `unlinked` | Not reached this time although the crawl finished: nothing visited links to it any more. It may still exist |
| `not_observed` | Not reached because the later crawl was cut short. Says nothing about the page |
| `new_unavailable`, `still_unavailable`, `unchanged` | Self-explanatory; the last two are only listed with `--include-unchanged` |

Every flag that applies is reported too (`content_changed`, `metadata_changed`,
`redirected`, and added and removed `links`), not only the main change.

**A missing page is never reported as removed.** Only a 404 or 410 says a page
is gone. If either crawl stopped early (`max_urls`, `max_duration`), the
summary says so and missing pages are `not_observed`.

The format is specified in [docs/SNAPSHOT_FORMAT.md](docs/SNAPSHOT_FORMAT.md),
including the exact comparison rules; other tools should read the store
through that document.

## Provenance

Every crawled page carries a `provenance` block, so content extracted from it
(for example by QuillSift) can be traced to the exact fetch:

| Field | Meaning |
| --- | --- |
| `fetched_at_ms` | When the response arrived (Unix milliseconds) |
| `content_sha256` | SHA-256 of the body as received, before any browser render |
| `robots` | `allowed` when robots.txt was checked, `not_checked` when `respect_robots` is off |
| `discovered_from` | The page whose link led here; empty for the seed |
| `crawler`, `crawl_id` | `mudfish/<version>` and the crawl's id |
| `revalidated_from` | With a snapshot store: the crawl whose stored body a `304` reused; absent otherwise |

Public pages can still contain personal data. Provenance lets you find and remove
what was extracted from a page when a person asks. It does not decide whether
collecting that page was lawful.

## Using MudFish from another repository

MudFish is consumed two ways. Both are supported and exercised by a real
downstream user (`PyTagManager`).

**Python** — depend on the wheel and call the same engine the CLI uses:

```bash
pip install mudfish
```

```python
import mudfish
result = mudfish.crawl("https://example.com", depth=1, max_urls=50)
```

**Rust** — depend on the workspace crates by tag (not by raw commit SHA), so
upgrades are deliberate and revertible. The crates are not on crates.io; pin
the tag that matches the workspace version:

```toml
mudfish-core     = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
mudfish-frontier = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
mudfish-fetch    = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
mudfish-parser   = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
mudfish-engine   = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
mudfish-browser  = { git = "https://github.com/Mullassery/MudFish", tag = "rust-v0.1.3" }
```

Tag naming: `vX.Y.Z` tags track the **Python** package; `rust-vX.Y.Z` tags
track the **Rust workspace** (they version independently). Pin `rust-v*` for
crate dependencies.

Note on upgrades: `rust-v0.1.3` changed `BrowserRenderer::launch` to take a
`chrome_path: Option<&Path>` argument (bundled-Chrome support). Callers moving
from ≤0.1.2 must pass `launch(None)` to keep using host Chrome.

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) — workspace layout and the reasoning behind the key design decisions (frontier termination, SSRF resolver, same-domain scoping)
- [crates/python/README.md](crates/python/README.md) — full Python API reference, object table, and limitations
- [docs/internal/ROADMAP_HONEST.md](docs/internal/ROADMAP_HONEST.md) — status buckets, what's verified, what's known-broken or missing
- [CONTRIBUTING.md](CONTRIBUTING.md) — build/test setup and what a good PR looks like
- [SECURITY.md](SECURITY.md) — security posture and how to report a vulnerability

## Known issues and deferred work

**Blocked / failed:**
- Distributed crawling; browser-path SSRF parity.

**Rejected / deferred:**
- Distributed crawling now.

Full shipped/blocked/rejected detail: [`docs/internal/QUEUE_STATUS.md`](docs/internal/QUEUE_STATUS.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see [SECURITY.md](SECURITY.md) — please don't file those as public issues. Behavior changes are tracked in [CHANGELOG.md](CHANGELOG.md).

## Related projects

- [PrismNote](../prismnote) — Jupyter-compatible data-science notebook; a natural destination for crawl results headed into pandas or RAG
- [PyReverseETL](../PyReverseETL) — quality-validated data activation with audit trail and lineage, for moving collected data where it's needed
- [PyStreamMCP](../PyStreamMCP) — intelligence layer for AI agents: query planning, context discovery, cost optimization
- [PyAPICheck](../PyAPICheck) — transparent API security discovery with real-traffic cross-referencing, a sibling security/observation tool
- [PyCustomerHub](../PyCustomerHub) — open-source, event-driven Customer Data & Engagement Platform (Rust + TypeScript)

[Browse all projects →](../Mullassery-profile)

## License

Apache-2.0. See [LICENSE](LICENSE).