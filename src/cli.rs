use anyhow::Result;
use clap::Parser;
use std::path::Path;
use std::process::Command;

use crate::cache;
use crate::executor;
use crate::generator;
use crate::parser;
use crate::preflight;

const DEFAULT_MAKEFILE: &str = "RMakefile";
const NINJA_FILE: &str = "build.ninja";

/// RMake: a fast, CMake-inspired build tool for Rust.
#[derive(Parser, Debug)]
#[command(name = "rmake", about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(clap::Subcommand, Debug)]
pub enum Commands {
    /// Parse the RMakefile, run preflight checks, generate build.ninja and build with ninja.
    Build {
        #[arg(short = 'f', long = "file", default_value = DEFAULT_MAKEFILE)]
        file: String,
        /// Build in release mode (optimized).
        #[arg(long = "release")]
        release: bool,
        /// Use the given linker for executables (e.g. mold or lld).
        #[arg(long = "linker")]
        linker: Option<String>,
    },
    /// Parse the RMakefile and run preflight checks without invoking ninja.
    Check {
        #[arg(short = 'f', long = "file", default_value = DEFAULT_MAKEFILE)]
        file: String,
        /// Check using the release profile settings.
        #[arg(long = "release")]
        release: bool,
        /// Use the given linker for executables (e.g. mold or lld).
        #[arg(long = "linker")]
        linker: Option<String>,
    },
    /// Wipe the global library artifact cache (~/.rmake/cache by default).
    CleanCache,
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Build {
        file: DEFAULT_MAKEFILE.to_string(),
        release: false,
        linker: None,
    }) {
        Commands::Build {
            file,
            release,
            linker,
        } => run_build(&file, release, linker.as_deref()),
        Commands::Check {
            file,
            release,
            linker,
        } => run_check(&file, release, linker.as_deref()),
        Commands::CleanCache => run_clean_cache(),
    }
}

/// Profile selected by the `--release` flag.
fn profile_flag(release: bool) -> &'static str {
    if release {
        "release"
    } else {
        "debug"
    }
}

/// Compile flags declared for a target via `target_compile_options`.
fn compile_options_for(target: &str, rmakefile: &parser::RMakefile) -> Vec<String> {
    rmakefile
        .compile_options
        .iter()
        .find(|options| options.target == target)
        .map(|options| options.flags.clone())
        .unwrap_or_default()
}

fn run_build(file: &str, release: bool, linker: Option<&str>) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile, release, linker)?;
    maybe_log_linker_autodetection(linker);

    let cache = cache::Cache::new()?;
    let edition = rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or("2021");
    let profile = profile_flag(release);

    // Restore any cached library artifacts before invoking ninja so an
    // unchanged library is not recompiled.
    for library in &rmakefile.libraries {
        let hash = cache::compile_hash(
            &library.name,
            edition,
            &library.sources,
            &compile_options_for(&library.name, &rmakefile),
            profile,
        );
        let output = format!("lib{}.rlib", library.name);
        cache.restore_library(&library.name, &hash, Path::new(&output))?;
    }

    let ninja = generator::generate(&rmakefile, release, linker)?;
    std::fs::write(NINJA_FILE, ninja)?;
    executor::execute(NINJA_FILE)?;

    // Store newly built library artifacts in the cache.
    for library in &rmakefile.libraries {
        let hash = cache::compile_hash(
            &library.name,
            edition,
            &library.sources,
            &compile_options_for(&library.name, &rmakefile),
            profile,
        );
        let built = format!("lib{}.rlib", library.name);
        cache.store_library(&library.name, &hash, Path::new(&built))?;
    }
    Ok(())
}

fn run_check(file: &str, release: bool, linker: Option<&str>) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile, release, linker)?;
    maybe_log_linker_autodetection(linker);
    Ok(())
}

fn run_clean_cache() -> Result<()> {
    let cache = cache::Cache::new()?;
    cache.clean()?;
    eprintln!("rmake: cleaned cache directory");
    Ok(())
}

/// Log that `mold` was auto-detected when no linker was explicitly selected.
fn maybe_log_linker_autodetection(linker: Option<&str>) {
    if linker.is_some() {
        return;
    }
    if Command::new("mold").arg("--version").status().is_ok() {
        eprintln!("rmake: mold detected in PATH; pass --linker mold to use it");
    }
}
