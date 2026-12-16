#[macro_use]
mod error;
mod cache;
mod build_script;
mod cli;
mod converter;
mod executor;
mod fetcher;
mod generator;
mod graph;
mod hash;
mod json;
mod lockfile;
mod native;
mod parser;
mod preflight;
mod profiler;
mod resources;
mod scaffold;
mod scheduler;
mod semver;
mod toml;

fn main() {
    if let Err(err) = cli::run() {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
