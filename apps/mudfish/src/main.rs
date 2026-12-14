use clap::Parser;
use mudfish::{cli, crawl, snapshot};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("mudfish=info")),
        )
        .init();

    let cli = cli::Cli::parse();

    match cli.command {
        cli::Command::Crawl(args) => crawl::run(*args).await?,
        cli::Command::Snapshot(args) => snapshot::run(&args, &mut std::io::stdout().lock())?,
        cli::Command::Diff(args) => snapshot::diff(&args, &mut std::io::stdout().lock())?,
    }

    Ok(())
}
