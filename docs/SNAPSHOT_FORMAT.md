# Snapshot store format (version 1)

A snapshot store records every crawl run MudFish makes against it, one row per
page observed in each run, and each distinct page body once. It is how a later
run, a diff, or another tool (QuillSift) answers "what did this page look like
then, and has it changed?" without fetching it again.

This document is the contract. Readers outside MudFish should depend on it,
not on MudFish's Rust types. Anything not described here may change.

## Layout

```
<store>/
  snapshots.sqlite          SQLite 3, WAL mode
  blobs/<aa>/<sha256>       page bodies, bytes exactly as received
```

`<sha256>` is the lowercase hex SHA-256 of the file's bytes; `<aa>` is its
first two characters. A blob is written once and never modified. Identical
bodies, from any page or run, share one file.

## Tables

### `meta`

| column | type | meaning |
|---|---|---|
| `key` | TEXT PK | `format_version` |
| `value` | TEXT | `1` |

### `runs` — one row per crawl

| column | type | meaning |
|---|---|---|
| `run_id` | TEXT PK | the crawl's `crawl_id` (UUID) |
| `seed_url` | TEXT | first seed |
| `started_at_ms` | INTEGER | Unix ms |
| `finished_at_ms` | INTEGER NULL | Unix ms; NULL while running or if the process died |
| `status` | TEXT | `running`, `complete`, `truncated`, `failed` |
| `truncated_by` | TEXT NULL | when `status = truncated`: `max_urls`, `max_duration`, or `resumed` (the crawl continued a persistent frontier, so pages an earlier process visited were not observed again) |
| `crawler` | TEXT | `mudfish/<version>` |
| `config_json` | TEXT | the scope settings that decide coverage: `max_depth`, `same_domain`, `respect_robots`, `max_urls`, `max_duration_ms` |

Coverage rules for readers:

- `complete`: every URL the crawl discovered within its scope was visited.
  A page in scope with no row in this run was not linked from anything
  visited.
- `truncated`: a budget stopped the crawl (or it resumed an earlier one). A
  page with no row in this run was **not observed**, which says nothing about
  whether it still exists. MudFish marks a run `max_urls` whenever the budget
  stopped a worker, even if nothing was left to visit: it errs toward "not
  observed".
- `running` with a NULL `finished_at_ms` after the process has exited, or
  `failed`: treat like `truncated`.

### `pages` — one row per page identity

| column | type | meaning |
|---|---|---|
| `url` | TEXT PK | the normalized URL MudFish queued (fragment, default port and tracking parameters removed). This is the page's identity across runs |
| `first_seen_run` | TEXT | run that first observed it |
| `first_seen_ms` | INTEGER | Unix ms |
| `purged_at_ms` | INTEGER NULL | set by a purge (see below) |

Redirects do not create new identities: they are recorded as `final_url` on
the snapshot.

### `snapshots` — one row per page per run

Primary key `(run_id, url)`.

| column | type | meaning |
|---|---|---|
| `run_id` | TEXT | → `runs.run_id` |
| `url` | TEXT | → `pages.url` |
| `observed_at_ms` | INTEGER | Unix ms |
| `outcome` | TEXT | see below |
| `depth` | INTEGER | link distance from the seed |
| `discovered_from` | TEXT NULL | page whose link led here |
| `final_url` | TEXT NULL | after redirects |
| `status_code` | INTEGER NULL | HTTP status; `304` for `not_modified` |
| `content_type` | TEXT NULL | |
| `fetched_via` | TEXT NULL | `http` or `browser` |
| `body_sha256` | TEXT NULL | raw body as received → blob |
| `rendered_sha256` | TEXT NULL | rendered DOM when the page went through Chrome → blob |
| `text_sha256` | TEXT NULL | SHA-256 of the page's normalized visible text (HTML only) |
| `metadata_sha256` | TEXT NULL | SHA-256 of `{"canonical","description","title"}` as compact JSON, sorted keys (HTML only) |
| `etag` | TEXT NULL | response `ETag` |
| `last_modified` | TEXT NULL | response `Last-Modified` |
| `revalidated_from_run` | TEXT NULL | for `not_modified`: the run whose body was confirmed |
| `error` | TEXT NULL | for `fetch_error` |

`outcome` values:

| outcome | meaning | hashes |
|---|---|---|
| `fetched` | a response arrived (any status, including 404 and 5xx) | of this response |
| `not_modified` | the server answered `304` to a revalidation; the body is the one stored for `revalidated_from_run` | copied from that snapshot |
| `fetch_error` | transport failure, timeout, size limit or SSRF block | NULL |
| `robots_disallowed` | robots.txt forbids it; not requested | NULL |
| `host_unavailable` | the host's circuit breaker was open; not requested | NULL |

Which hash answers which question:

- **"Is the content different?"** Compare `text_sha256`. Raw bodies change on
  almost every fetch (timestamps, tokens, ads), so `body_sha256` is an exact
  fingerprint, not a change signal.
- **"Did the title, description or canonical change?"** Compare
  `metadata_sha256`.
- **"Give me the exact bytes."** Read the blob for `body_sha256` (or
  `rendered_sha256` for what was actually parsed after rendering).

Normalized visible text is computed from the HTML MudFish parsed (the
rendered DOM when rendered), parsed with an HTML5 parser:

1. Start at `<body>` (the document root when there is none).
2. Walk its children in document order. Append each text node as is. For each
   element, skip it entirely if it is `script`, `style`, `noscript`,
   `template`, `svg`, `canvas` or `iframe`; otherwise append one space, then
   walk its children. Comments and other nodes contribute nothing.
3. Split the result on Unicode whitespace and join the pieces with single
   spaces (which also trims it).

Then `text_sha256` is the SHA-256 of that string's UTF-8 bytes. Step 2 means
`a<b>b</b>` becomes `a b`; the text is a change signal, not display text.

### `blobs`

| column | type | meaning |
|---|---|---|
| `sha256` | TEXT PK | blob file name |
| `size` | INTEGER | bytes |
| `stored_at_ms` | INTEGER | Unix ms |
| `purged_at_ms` | INTEGER NULL | file deleted by a purge |

## Revalidation

When a store is attached, MudFish sends `If-None-Match` / `If-Modified-Since`
with the `etag` / `last_modified` of the page's latest 200 snapshot whose body
is still stored. A `304` is recorded as `not_modified` and the stored body is
parsed for links, so the crawl continues exactly as if the page had been
downloaded. The crawl's `Page` for it has `status_code` 304 and
`provenance.revalidated_from` set to the run whose body it reuses. If that
body is no longer stored, MudFish downloads the page normally. Disable with
`revalidate = false`.

## Purging a page

Immutable history must still allow removing a page's content, for example
when someone asks for their personal data to be erased. A purge of a URL:

1. sets `pages.purged_at_ms`;
2. deletes every blob referenced by that page's snapshots that no other
   unpurged page references, and sets `blobs.purged_at_ms`;
3. keeps the snapshot rows and their hashes as a tombstone.

Later runs still record snapshots for a purged URL (so history stays
consistent), but never store its body again and never revalidate it. To stop
crawling it, exclude it from the crawl's scope.

## Comparing two runs

`mudfish diff` (Python `mudfish.diff`) compares a run **before** with a run
**after** and classifies every page that either run recorded. The rules below
use only the tables above, so another reader can reproduce them.

Each page's snapshot in a run puts it in one state:

| state | snapshot |
|---|---|
| `ok` | `outcome` is `not_modified`, or `fetched` with status 200–299 |
| `gone` | `fetched` with status 404 or 410 |
| `down` | `fetch_error`, `host_unavailable`, or `fetched` with any other status |
| `blocked` | `robots_disallowed` |
| `absent` | no snapshot in that run |

The change is decided by the pair of states:

| before → after | change |
|---|---|
| `absent` → `ok` | `new_page` if the before run is `complete`, else `newly_observed` |
| `absent` → `gone`/`down`/`blocked` | `new_unavailable` |
| any → `absent` | `unlinked` if the after run is `complete` (nothing visited links to it any more; it may still exist), else `not_observed` |
| `ok`/`down`/`blocked` → `gone` | `removed` |
| `ok` → `down` | `unavailable` |
| `ok` → `blocked` | `blocked` |
| `gone`/`down`/`blocked` → `ok` | `recovered` |
| other non-`ok` → non-`ok` | `still_unavailable` |
| `ok` → `ok` | the first that applies: `content_changed`, `metadata_changed`, `links_changed`, `redirected`, `unchanged` |

For `ok` → `ok`:

- **content** compares `text_sha256` when both snapshots have it, otherwise
  `body_sha256` (non-HTML responses);
- **metadata** compares `metadata_sha256`;
- **links** compares the sets of links parsed from each stored body (the
  rendered DOM when there is one), normalized like the crawler normalizes
  URLs. Only computed when the bodies differ; unknown when either body was
  purged;
- **redirected** compares `final_url`.

Every flag that applies is reported, not only the first. A run that did not
finish `complete` cannot prove a page is gone, which is why missing pages are
`not_observed` and never `removed`: only a 404 or 410 says that.

## Compatibility

Readers should check `meta.format_version`. Additive changes (new nullable
columns, new `outcome` values) keep version 1; readers must ignore unknown
columns and treat unknown outcomes as "not observed".
