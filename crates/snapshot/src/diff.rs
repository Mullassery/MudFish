//! Comparing two runs of a snapshot store. The rules are specified in
//! `docs/SNAPSHOT_FORMAT.md` ("Comparing two runs").

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{Outcome, Result, RunRecord, RunStatus, SnapshotError, SnapshotRecord, SnapshotStore};

/// How a page differs between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    NewPage,
    NewlyObserved,
    NewUnavailable,
    Removed,
    Unlinked,
    NotObserved,
    Unavailable,
    Blocked,
    Recovered,
    StillUnavailable,
    ContentChanged,
    MetadataChanged,
    LinksChanged,
    Redirected,
    Unchanged,
}

/// A page's state in one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ok,
    Gone,
    Down,
    Blocked,
    Absent,
}

fn state(snapshot: Option<&SnapshotRecord>) -> State {
    let Some(snapshot) = snapshot else {
        return State::Absent;
    };
    match snapshot.outcome {
        Outcome::NotModified => State::Ok,
        Outcome::Fetched => match snapshot.status_code {
            Some(200..=299) => State::Ok,
            Some(404 | 410) => State::Gone,
            _ => State::Down,
        },
        Outcome::RobotsDisallowed => State::Blocked,
        Outcome::FetchError | Outcome::HostUnavailable => State::Down,
    }
}

/// Links that appeared or disappeared from a page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// One page's comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDiff {
    pub url: String,
    pub change: Change,
    /// Both snapshots `ok` and the content differs.
    pub content_changed: bool,
    /// Both snapshots `ok` and the title, description or canonical differs.
    pub metadata_changed: bool,
    /// Both snapshots `ok` and `final_url` differs.
    pub redirected: bool,
    /// Link changes when both bodies are stored and differ; `None` when not
    /// computed (bodies identical, not both `ok`, or purged).
    pub links: Option<LinkChanges>,
    pub before: Option<SnapshotRecord>,
    pub after: Option<SnapshotRecord>,
}

/// The comparison of two runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunDiff {
    pub before: RunRecord,
    pub after: RunRecord,
    /// Both runs `complete`. When false, pages missing from a run are
    /// `not_observed` rather than `unlinked`, and `new_page` becomes
    /// `newly_observed`.
    pub both_complete: bool,
    /// Pages per change, including `unchanged` even when those pages are
    /// left out of `pages`.
    pub summary: BTreeMap<Change, u64>,
    /// Every page that changed (and unchanged ones when asked), by URL.
    pub pages: Vec<PageDiff>,
}

/// Options for [`SnapshotStore::diff`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DiffOptions {
    /// Also list `unchanged` and `still_unavailable` pages.
    pub include_unchanged: bool,
    /// Skip parsing stored bodies for link changes.
    pub skip_links: bool,
}

impl SnapshotStore {
    /// Resolves a run reference: a full run id, a unique prefix of one, or
    /// `latest` / `previous` (the last and second-to-last runs started).
    pub fn resolve_run(&self, reference: &str) -> Result<RunRecord> {
        let runs = self.runs()?;
        let found: Vec<&RunRecord> = match reference {
            "latest" => runs.last().into_iter().collect(),
            "previous" => runs.iter().rev().nth(1).into_iter().collect(),
            "" => Vec::new(),
            prefix => {
                if let Some(exact) = runs.iter().find(|r| r.run_id == prefix) {
                    vec![exact]
                } else {
                    runs.iter()
                        .filter(|r| r.run_id.starts_with(prefix))
                        .collect()
                }
            }
        };
        match found.as_slice() {
            [run] => Ok((*run).clone()),
            [] => Err(SnapshotError::Format(format!(
                "no run matches `{reference}`"
            ))),
            _ => Err(SnapshotError::Format(format!(
                "`{reference}` matches {} runs; use more of the run id",
                found.len()
            ))),
        }
    }

    /// Compares run `before` with run `after` (see [`Self::resolve_run`]
    /// for the accepted references).
    pub fn diff(&self, before: &str, after: &str, options: DiffOptions) -> Result<RunDiff> {
        let before_run = self.resolve_run(before)?;
        let after_run = self.resolve_run(after)?;
        let index = |run: &RunRecord| -> Result<BTreeMap<String, SnapshotRecord>> {
            Ok(self
                .snapshots(&run.run_id)?
                .into_iter()
                .map(|s| (s.url.clone(), s))
                .collect())
        };
        let mut old = index(&before_run)?;
        let mut new = index(&after_run)?;
        let urls: BTreeSet<String> = old.keys().chain(new.keys()).cloned().collect();
        let before_complete = before_run.status == RunStatus::Complete;
        let after_complete = after_run.status == RunStatus::Complete;

        let mut summary = BTreeMap::new();
        let mut pages = Vec::new();
        for url in urls {
            let a = old.remove(&url);
            let b = new.remove(&url);
            let mut page = PageDiff {
                url,
                change: Change::Unchanged,
                content_changed: false,
                metadata_changed: false,
                redirected: false,
                links: None,
                before: None,
                after: None,
            };
            page.change = match (state(a.as_ref()), state(b.as_ref())) {
                (State::Absent, State::Ok) if before_complete => Change::NewPage,
                (State::Absent, State::Ok) => Change::NewlyObserved,
                (State::Absent, _) => Change::NewUnavailable,
                (_, State::Absent) if after_complete => Change::Unlinked,
                (_, State::Absent) => Change::NotObserved,
                (State::Gone, State::Gone) => Change::StillUnavailable,
                (_, State::Gone) => Change::Removed,
                (State::Ok, State::Down) => Change::Unavailable,
                (State::Ok, State::Blocked) => Change::Blocked,
                (_, State::Ok) if state(a.as_ref()) != State::Ok => Change::Recovered,
                (State::Ok, State::Ok) => {
                    let (a, b) = (a.as_ref().expect("ok"), b.as_ref().expect("ok"));
                    self.compare_ok(&mut page, a, b, options)?
                }
                _ => Change::StillUnavailable,
            };
            *summary.entry(page.change).or_insert(0) += 1;
            let quiet = matches!(page.change, Change::Unchanged | Change::StillUnavailable);
            if options.include_unchanged || !quiet {
                page.before = a;
                page.after = b;
                pages.push(page);
            }
        }
        Ok(RunDiff {
            before: before_run,
            after: after_run,
            both_complete: before_complete && after_complete,
            summary,
            pages,
        })
    }

    fn compare_ok(
        &self,
        page: &mut PageDiff,
        a: &SnapshotRecord,
        b: &SnapshotRecord,
        options: DiffOptions,
    ) -> Result<Change> {
        page.content_changed = match (&a.text_sha256, &b.text_sha256) {
            (Some(x), Some(y)) => x != y,
            _ => a.body_sha256 != b.body_sha256,
        };
        page.metadata_changed = a.metadata_sha256 != b.metadata_sha256;
        page.redirected = a.final_url != b.final_url;
        let parsed_a = a.rendered_sha256.as_ref().or(a.body_sha256.as_ref());
        let parsed_b = b.rendered_sha256.as_ref().or(b.body_sha256.as_ref());
        let html = |s: &SnapshotRecord| {
            s.content_type
                .as_deref()
                .is_some_and(|ct| ct.contains("text/html"))
        };
        if !options.skip_links && parsed_a != parsed_b && html(a) && html(b) {
            page.links = match (self.links_of(a)?, self.links_of(b)?) {
                (Some(x), Some(y)) => Some(LinkChanges {
                    added: y.difference(&x).cloned().collect(),
                    removed: x.difference(&y).cloned().collect(),
                }),
                _ => None,
            };
        }
        let links_changed = page
            .links
            .as_ref()
            .is_some_and(|l| !l.added.is_empty() || !l.removed.is_empty());
        Ok(if page.content_changed {
            Change::ContentChanged
        } else if page.metadata_changed {
            Change::MetadataChanged
        } else if links_changed {
            Change::LinksChanged
        } else if page.redirected {
            Change::Redirected
        } else {
            Change::Unchanged
        })
    }

    /// The normalized link set of a stored page, `None` if its body is gone.
    fn links_of(&self, snapshot: &SnapshotRecord) -> Result<Option<BTreeSet<String>>> {
        let Some(sha) = snapshot
            .rendered_sha256
            .as_ref()
            .or(snapshot.body_sha256.as_ref())
        else {
            return Ok(None);
        };
        let Some(body) = self.read_blob(sha)? else {
            return Ok(None);
        };
        let base = snapshot.final_url.as_deref().unwrap_or(&snapshot.url);
        let Ok(base) = Url::parse(base) else {
            return Ok(None);
        };
        let html = String::from_utf8_lossy(&body);
        let options = mudfish_core::NormalizationOptions::default();
        Ok(Some(
            mudfish_parser::parse_html(&html, &base)
                .links
                .into_iter()
                .map(|link| mudfish_core::normalize_url(&link.url, &options).to_string())
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256_hex;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn store() -> (std::path::PathBuf, SnapshotStore) {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mudfish-diff-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = SnapshotStore::open(&dir).unwrap();
        (dir, store)
    }

    fn run(store: &SnapshotStore, id: &str, at: u64, status: RunStatus) {
        store
            .begin_run(id, "https://e.com/", at, "t", "{}")
            .unwrap();
        store.finish_run(id, status, None, at + 1).unwrap();
    }

    /// An HTML page stored with its body, text and metadata hashes.
    fn page(
        store: &SnapshotStore,
        run: &str,
        path: &str,
        status: u16,
        text: &str,
        title: &str,
        links: &[&str],
    ) {
        let anchors: String = links
            .iter()
            .map(|l| format!(r#"<a href="{l}">x</a>"#))
            .collect();
        let body = format!("<title>{title}</title><p>{text}</p>{anchors}");
        let url = format!("https://e.com{path}");
        let mut r = SnapshotRecord::new(run, &url, 1, Outcome::Fetched, 1);
        r.status_code = Some(status);
        r.final_url = Some(url.clone());
        r.content_type = Some("text/html".into());
        r.body_sha256 = Some(store.put_blob(body.as_bytes(), 1).unwrap());
        r.text_sha256 = Some(sha256_hex(text.as_bytes()));
        r.metadata_sha256 = Some(sha256_hex(title.as_bytes()));
        store.record(&r).unwrap();
    }

    fn other(store: &SnapshotStore, run: &str, path: &str, outcome: Outcome) {
        let r = SnapshotRecord::new(run, &format!("https://e.com{path}"), 1, outcome, 1);
        store.record(&r).unwrap();
    }

    fn change_of(diff: &RunDiff, path: &str) -> Change {
        diff.pages
            .iter()
            .find(|p| p.url.ends_with(path))
            .map(|p| p.change)
            .unwrap_or_else(|| panic!("{path} not listed"))
    }

    #[test]
    fn classifies_every_transition_in_complete_runs() {
        let (dir, s) = store();
        run(&s, "r1", 1, RunStatus::Complete);
        run(&s, "r2", 2, RunStatus::Complete);
        for (path, text) in [
            ("/same", "a"),
            ("/text", "a"),
            ("/title", "a"),
            ("/links", "a"),
            ("/dropped", "a"),
            ("/to404", "a"),
            ("/to500", "a"),
            ("/torobots", "a"),
        ] {
            page(&s, "r1", path, 200, text, "T", &["/x"]);
        }
        page(&s, "r1", "/back", 503, "", "", &[]);
        page(&s, "r1", "/dead", 404, "", "", &[]);
        other(&s, "r1", "/err", Outcome::FetchError);

        page(&s, "r2", "/same", 200, "a", "T", &["/x"]);
        page(&s, "r2", "/text", 200, "b", "T", &["/x"]);
        page(&s, "r2", "/title", 200, "a", "T2", &["/x"]);
        page(&s, "r2", "/links", 200, "a", "T", &["/x", "/y"]);
        page(&s, "r2", "/to404", 410, "", "", &[]);
        page(&s, "r2", "/to500", 500, "", "", &[]);
        other(&s, "r2", "/torobots", Outcome::RobotsDisallowed);
        page(&s, "r2", "/back", 200, "a", "T", &[]);
        page(&s, "r2", "/dead", 404, "", "", &[]);
        other(&s, "r2", "/err", Outcome::HostUnavailable);
        page(&s, "r2", "/fresh", 200, "a", "T", &[]);
        other(&s, "r2", "/freshbroken", Outcome::FetchError);

        let d = s.diff("r1", "r2", DiffOptions::default()).unwrap();
        assert!(d.both_complete);
        let all = s
            .diff(
                "r1",
                "r2",
                DiffOptions {
                    include_unchanged: true,
                    ..Default::default()
                },
            )
            .unwrap();
        for (path, want) in [
            ("/same", Change::Unchanged),
            ("/text", Change::ContentChanged),
            ("/title", Change::MetadataChanged),
            ("/links", Change::LinksChanged),
            ("/dropped", Change::Unlinked),
            ("/to404", Change::Removed),
            ("/to500", Change::Unavailable),
            ("/torobots", Change::Blocked),
            ("/back", Change::Recovered),
            ("/dead", Change::StillUnavailable),
            ("/err", Change::StillUnavailable),
            ("/fresh", Change::NewPage),
            ("/freshbroken", Change::NewUnavailable),
        ] {
            assert_eq!(change_of(&all, path), want, "{path}");
        }
        let links = d.pages.iter().find(|p| p.url.ends_with("/links")).unwrap();
        assert_eq!(
            links.links,
            Some(LinkChanges {
                added: vec!["https://e.com/y".into()],
                removed: vec![]
            })
        );
        assert!(links.before.is_some() && links.after.is_some());
        assert_eq!(d.summary[&Change::Unchanged], 1);
        assert_eq!(d.summary[&Change::StillUnavailable], 2);
        assert_eq!(d.summary.values().sum::<u64>(), 13);
        assert_eq!(d.pages.len(), 10, "quiet pages left out by default");

        assert_eq!(all.pages.len(), 13);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn incomplete_runs_never_claim_removal_or_newness() {
        let (dir, s) = store();
        run(&s, "r1", 1, RunStatus::Truncated);
        run(&s, "r2", 2, RunStatus::Truncated);
        page(&s, "r1", "/old", 200, "a", "T", &[]);
        page(&s, "r2", "/new", 200, "a", "T", &[]);
        let d = s
            .diff("previous", "latest", DiffOptions::default())
            .unwrap();
        assert!(!d.both_complete);
        assert_eq!(change_of(&d, "/old"), Change::NotObserved);
        assert_eq!(change_of(&d, "/new"), Change::NewlyObserved);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn markup_only_changes_and_redirects() {
        let (dir, s) = store();
        run(&s, "r1", 1, RunStatus::Complete);
        run(&s, "r2", 2, RunStatus::Complete);
        page(&s, "r1", "/p", 200, "a", "T", &["/x"]);
        // Different bytes (link order), same text, title and link set.
        let body = r#"<title>T</title><a href="/x">x</a><p>a</p>"#;
        let mut r = SnapshotRecord::new("r2", "https://e.com/p", 2, Outcome::Fetched, 1);
        r.status_code = Some(200);
        r.final_url = Some("https://e.com/p/".into());
        r.content_type = Some("text/html".into());
        r.body_sha256 = Some(s.put_blob(body.as_bytes(), 2).unwrap());
        r.text_sha256 = Some(sha256_hex(b"a"));
        r.metadata_sha256 = Some(sha256_hex(b"T"));
        s.record(&r).unwrap();
        let d = s.diff("r1", "r2", DiffOptions::default()).unwrap();
        let p = &d.pages[0];
        assert_eq!(p.change, Change::Redirected);
        assert!(!p.content_changed && !p.metadata_changed && p.redirected);
        assert_eq!(p.links, Some(LinkChanges::default()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn purged_bodies_leave_links_unknown_and_runs_resolve_by_prefix() {
        let (dir, s) = store();
        run(&s, "aaa111", 1, RunStatus::Complete);
        run(&s, "aab222", 2, RunStatus::Complete);
        page(&s, "aaa111", "/p", 200, "a", "T", &["/x"]);
        page(&s, "aab222", "/p", 200, "b", "T", &["/y"]);
        s.purge_page("https://e.com/p", 3).unwrap();
        let d = s.diff("aaa", "aab", DiffOptions::default()).unwrap();
        assert_eq!(d.pages[0].change, Change::ContentChanged);
        assert_eq!(d.pages[0].links, None);
        assert!(s.resolve_run("aa").is_err(), "ambiguous prefix");
        assert!(s.resolve_run("zzz").is_err());
        assert!(s.resolve_run("").is_err());
        assert_eq!(s.resolve_run("latest").unwrap().run_id, "aab222");
        assert_eq!(s.resolve_run("previous").unwrap().run_id, "aaa111");
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["summary"]["content_changed"], 1);
        assert_eq!(json["pages"][0]["change"], "content_changed");
        let _ = std::fs::remove_dir_all(dir);
    }
}
