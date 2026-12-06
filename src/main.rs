#[macro_use]
mod error;
mod cache;
mod cli;
mod converter;
mod executor;
mod fetcher;
mod generator;
mod hash;
mod json;
mod parser;
mod preflight;
mod semver;
mod toml;

fn main() {
    if let Err(err) = cli::run() {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
