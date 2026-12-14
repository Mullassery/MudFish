//! `mudfish snapshot`: read or purge a snapshot store.

use std::io::Write;

use mudfish_core::{normalize_url, NormalizationOptions};
use mudfish_snapshot::SnapshotStore;
use url::Url;

use crate::cli::{SnapshotArgs, SnapshotCommand};

/// The key a page has in the store: the URL as the crawler normalizes it.
/// Input that does not parse as a URL is used as given.
pub fn page_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(parsed) => normalize_url(&parsed, &NormalizationOptions::default()).to_string(),
        Err(_) => url.to_owned(),
    }
}

pub fn run(args: &SnapshotArgs, out: &mut impl Write) -> anyhow::Result<()> {
    if !args.store.join("snapshots.sqlite").is_file() {
        anyhow::bail!("{} is not a snapshot store", args.store.display());
    }
    let store = SnapshotStore::open(&args.store)?;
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
