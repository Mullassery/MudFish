//! `mudfish snapshot`: read or purge a snapshot store.

use std::io::Write;

use mudfish_core::{normalize_url, NormalizationOptions};
use mudfish_snapshot::{Change, DiffOptions, RunDiff, RunRecord, SnapshotStore};
use url::Url;

use crate::cli::{DiffArgs, DiffFormat, SnapshotArgs, SnapshotCommand};

/// The key a page has in the store: the URL as the crawler normalizes it.
/// Input that does not parse as a URL is used as given.
pub fn page_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(parsed) => normalize_url(&parsed, &NormalizationOptions::default()).to_string(),
        Err(_) => url.to_owned(),
    }
}

fn open_existing(dir: &std::path::Path) -> anyhow::Result<SnapshotStore> {
    if !dir.join("snapshots.sqlite").is_file() {
        anyhow::bail!("{} is not a snapshot store", dir.display());
    }
    Ok(SnapshotStore::open(dir)?)
}

/// `mudfish diff`.
pub fn diff(args: &DiffArgs, out: &mut impl Write) -> anyhow::Result<()> {
    let store = open_existing(&args.store)?;
    let diff = store.diff(
        &args.before,
        &args.after,
        DiffOptions {
            include_unchanged: args.include_unchanged,
            skip_links: args.no_links,
        },
    )?;
    match args.output {
        DiffFormat::Json => writeln!(out, "{}", serde_json::to_string(&diff)?)?,
        DiffFormat::Summary => write_summary(&diff, out)?,
    }
    Ok(())
}

fn describe(run: &RunRecord) -> String {
    let status = serde_json::to_value(run.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    match &run.truncated_by {
        Some(reason) => format!("{} ({status}: {reason})", run.run_id),
        None => format!("{} ({status})", run.run_id),
    }
}

fn change_name(change: Change) -> String {
    serde_json::to_value(change)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn write_summary(diff: &RunDiff, out: &mut impl Write) -> anyhow::Result<()> {
    writeln!(out, "before  {}", describe(&diff.before))?;
    writeln!(out, "after   {}", describe(&diff.after))?;
    if !diff.both_complete {
        writeln!(
            out,
            "note: a run did not finish complete, so pages missing from it are \
             not_observed, not removed"
        )?;
    }
    writeln!(out)?;
    for (change, count) in &diff.summary {
        writeln!(out, "{:<18} {count}", change_name(*change))?;
    }
    if !diff.pages.is_empty() {
        writeln!(out)?;
    }
    for page in &diff.pages {
        let mut line = format!("{:<18} {}", change_name(page.change), page.url);
        let mut also = Vec::new();
        if page.change != Change::ContentChanged && page.content_changed {
            also.push("content".to_owned());
        }
        if page.change != Change::MetadataChanged && page.metadata_changed {
            also.push("metadata".to_owned());
        }
        if page.change != Change::Redirected && page.redirected {
            also.push("redirected".to_owned());
        }
        if let Some(links) = &page.links {
            if !links.added.is_empty() || !links.removed.is_empty() {
                also.push(format!(
                    "links +{} -{}",
                    links.added.len(),
                    links.removed.len()
                ));
            }
        }
        if let Some(status) = page.after.as_ref().and_then(|s| s.status_code) {
            if page.change != Change::Unchanged {
                also.push(format!("status {status}"));
            }
        }
        if !also.is_empty() {
            line.push_str(&format!("  [{}]", also.join(", ")));
        }
        writeln!(out, "{line}")?;
    }
    Ok(())
}

pub fn run(args: &SnapshotArgs, out: &mut impl Write) -> anyhow::Result<()> {
    let store = open_existing(&args.store)?;
    match &args.command {
        SnapshotCommand::Runs => {
            for run in store.runs()? {
                writeln!(out, "{}", serde_json::to_string(&run)?)?;
            }
        }
        SnapshotCommand::History { url } => {
            for snapshot in store.history(&page_key(url))? {
                writeln!(out, "{}", serde_json::to_string(&snapshot)?)?;
            }
        }
        SnapshotCommand::Purge { url } => {
            let report = store.purge_page(&page_key(url), now_ms())?;
            writeln!(out, "{}", serde_json::to_string(&report)?)?;
        }
    }
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
