# MudFish

A Rust-native web crawling and intelligence engine — deterministic crawling first, browser rendering only when required, AI reasoning only when useful.

<!-- badges:start -->
[![PyPI Version](https://img.shields.io/pypi/v/mudfish?logo=pypi&logoColor=white)](https://pypi.org/project/mudfish/)
[![PyPI Downloads](https://img.shields.io/pypi/dm/mudfish?label=downloads%2Fmonth&logo=pypi&logoColor=white)](https://pypistats.org/packages/mudfish)
[![Python Versions](https://img.shields.io/badge/python-3.9%2B-blue?logo=python&logoColor=white)](https://pypi.org/project/mudfish/)
[![License](https://img.shields.io/github/license/Mullassery/MudFish)](https://github.com/Mullassery/MudFish/blob/main/LICENSE)

[![CI](https://github.com/Mullassery/MudFish/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Mullassery/MudFish/actions/workflows/ci.yml)

[![GitHub Stars](https://img.shields.io/github/stars/Mullassery/MudFish?style=social)](https://github.com/Mullassery/MudFish/stargazers)
[![GitHub Forks](https://img.shields.io/github/forks/Mullassery/MudFish?style=social)](https://github.com/Mullassery/MudFish/forks)
[![Last Commit](https://img.shields.io/github/last-commit/Mullassery/MudFish)](https://github.com/Mullassery/MudFish/commits/main)
[![Open Issues](https://img.shields.io/github/issues/Mullassery/MudFish)](https://github.com/Mullassery/MudFish/issues)
<!-- badges:end -->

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

## What is tested

**Well**: automated tests run the real code, including failures, against the real database or service it needs. **Partly**: only some paths are tested, or a local stand-in replaces the outside service. **No**: no automated test runs it. Try anything not marked **Well** with your own setup before you rely on it.

| Area | Tested | How | Not tested |
|---|---|---|---|
| Fetching, robots.txt, speed limits, retries | **Well** | Rust tests with local servers | No known gap |
| Blocked addresses | **Well** | Rust tests, checked after the name is looked up | When JavaScript is on, the browser is not protected in the same way |
| Links, addresses, order of pages | **Well** | Rust tests | No known gap |
| Python package | **Well** | 14 tests | No known gap |
| Large crawls | **No** | No test | Thousands of pages |
| Pages that need JavaScript | **No** | One small test | Real sites |

Last checked: 2026-12-23.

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
      --output <summary|json|jsonl>        Output format [default: summary]
      --out-file <PATH>                    Write to a file instead of stdout
```

### Python

`mudfish.crawl()` takes the same options as keyword arguments (`depth`, `concurrency`, `per_host_concurrency`, `same_domain`, `max_urls`, `max_duration_secs`, `timeout_secs`, `request_delay_ms`, `per_host_rate`, `per_host_burst`, `max_retries`, `retry_base_ms`, `retry_max_ms`, `max_response_bytes`, `respect_robots`, `allow_private_networks`, `render_js`, `render_settle_ms`). It blocks until the crawl finishes (or a budget is hit) and returns a typed `CrawlResult`; the GIL is released while it runs. `mudfish.crawl_async()` (plus the reusable `mudfish.Crawler`) is the `asyncio`-friendly surface over the same engine. Full object reference and limitations: `crates/python/README.md`.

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