mod cache;
mod cli;
mod converter;
mod executor;
mod fetcher;
mod generator;
mod parser;
mod preflight;

use anyhow::Result;

fn main() -> Result<()> {
    if let Err(err) = cli::run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
    Ok(())
}
