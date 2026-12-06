use anyhow::Result;
use clap::Parser;
use std::path::Path;
use std::process::Command;

use crate::cache;
use crate::converter;
use crate::executor;
use crate::fetcher;
use crate::generator;
use crate::parser;
use crate::preflight;
use std::path::PathBuf;

const DEFAULT_MAKEFILE: &str = "RMakefile";
const NINJA_FILE: &str = "build.ninja";

/// RMake: a fast, CMake-inspired build tool for Rust.
#[derive(Parser, Debug)]
#[command(name = "rmake", about = "RMake: a fast, CMake-inspired build tool for Rust.", long_about = None)]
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
        /// Compile for the given target triple (e.g. wasm32-unknown-unknown).
        #[arg(long = "target")]
        target: Option<String>,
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
        /// Check for the given target triple (e.g. wasm32-unknown-unknown).
        #[arg(long = "target")]
        target: Option<String>,
    },
    /// Wipe the global library artifact cache (~/.rmake/cache by default).
    CleanCache,
    /// Convert a Cargo.toml project in the current directory into an RMakefile.
    FromCargo {
        /// Path of the RMakefile to write.
        #[arg(short = 'o', long = "output", default_value = DEFAULT_MAKEFILE)]
        output: String,
        /// Overwrite an existing output file.
        #[arg(long = "force")]
        force: bool,
        /// Print the generated RMakefile to stdout instead of writing it.
        #[arg(long = "print")]
        print: bool,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Build {
        file: DEFAULT_MAKEFILE.to_string(),
        release: false,
        linker: None,
        target: None,
    }) {
        Commands::Build {
            file,
            release,
            linker,
            target,
        } => run_build(&file, release, linker.as_deref(), target.as_deref()),
        Commands::Check {
            file,
            release,
            linker,
            target,
        } => run_check(&file, release, linker.as_deref(), target.as_deref()),
        Commands::CleanCache => run_clean_cache(),
        Commands::FromCargo {
            output,
            force,
            print,
        } => run_from_cargo(&output, force, print),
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

/// Discover pre-built external crates from `lib*.rlib` files in the current
/// directory. Returns a list of (crate_name, path) pairs.
fn discover_extern_libs() -> Vec<(String, PathBuf)> {
    let mut libs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(".") {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_stem().and_then(|n| n.to_str()) {
                    if let Some(crate_name) = name.strip_prefix("lib") {
                        let crate_name = crate_name.replace('-', "_");
                        libs.push((crate_name, path));
                    }
                }
            }
        }
    }
    libs
}

/// Add a fetched crate to the library targets and report what was resolved.
fn register_fetched_crate(
    libraries: &mut Vec<parser::RustLibrary>,
    fetched: fetcher::FetchedCrate,
) {
    eprintln!(
        "rmake: fetched {} {} (crate {}, edition {})",
        fetched.name, fetched.version, fetched.crate_name, fetched.edition
    );
    libraries.push(parser::RustLibrary {
        name: fetched.crate_name,
        sources: vec![fetched.lib_path.to_string_lossy().to_string()],
        crate_type: if fetched.is_proc_macro {
            "proc-macro".to_string()
        } else {
            "rlib".to_string()
        },
    });
}

fn run_build(file: &str, release: bool, linker: Option<&str>, target: Option<&str>) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let mut rmakefile = parser::parse(&content)?;

    // Fetch any crates declared with fetch_crate() and register them as
    // library targets so they can be linked via target_link_crates.
    let fetcher = fetcher::Fetcher::new()?;
    for fetch in &rmakefile.fetches {
        let fetched = fetcher.fetch(&fetch.name, &fetch.version)?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }

    // Validate cross-references now that fetched crates are known targets.
    parser::validate_references(&rmakefile, &[])?;

    // Discover pre-built external crates (lib*.rlib) for --extern flags.
    // Declared targets are compiled by this RMakefile, so they must not be
    // picked up as pre-built externs (that would shadow the fresh artifact).
    let extern_libs = discover_extern_libs_excluding(&rmakefile);

    preflight::preflight(
        &rmakefile,
        release,
        linker,
        target,
        &extern_libs,
        &[PathBuf::from(".")],
    )?;
    maybe_log_linker_autodetection(linker);

    let cache = cache::Cache::new()?;
    let edition = rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or("2021");
    let profile = format!("{}-{}", profile_flag(release), target.unwrap_or("native"));

    // Restore any cached library artifacts before invoking ninja so an
    // unchanged library is not recompiled. cdylib outputs are not rlibs, so
    // they are never cached.
    for library in rmakefile
        .libraries
        .iter()
        .filter(|lib| lib.crate_type != "cdylib")
    {
        let hash = cache::compile_hash(
            &library.name,
            edition,
            &library.sources,
            &compile_options_for(&library.name, &rmakefile),
            &profile,
        );
        let output = format!("lib{}.rlib", library.name);
        cache.restore_library(&library.name, &hash, Path::new(&output))?;
    }

    let ninja = generator::generate(&rmakefile, release, linker, target)?;
    std::fs::write(NINJA_FILE, ninja)?;
    executor::execute(NINJA_FILE)?;

    // Store newly built library artifacts in the cache.
    for library in rmakefile
        .libraries
        .iter()
        .filter(|lib| lib.crate_type != "cdylib")
    {
        let hash = cache::compile_hash(
            &library.name,
            edition,
            &library.sources,
            &compile_options_for(&library.name, &rmakefile),
            &profile,
        );
        let built = format!("lib{}.rlib", library.name);
        cache.store_library(&library.name, &hash, Path::new(&built))?;
    }
    Ok(())
}

fn run_check(file: &str, release: bool, linker: Option<&str>, target: Option<&str>) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let mut rmakefile = parser::parse(&content)?;

    // Fetch crates so references to them resolve during preflight.
    let fetcher = fetcher::Fetcher::new()?;
    for fetch in &rmakefile.fetches {
        let fetched = fetcher.fetch(&fetch.name, &fetch.version)?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }
    parser::validate_references(&rmakefile, &[])?;

    // Discover pre-built external crates (lib*.rlib) for --extern flags.
    let extern_libs = discover_extern_libs_excluding(&rmakefile);

    preflight::preflight(
        &rmakefile,
        release,
        linker,
        target,
        &extern_libs,
        &[PathBuf::from(".")],
    )?;
    maybe_log_linker_autodetection(linker);
    Ok(())
}

/// Pre-built external crates, excluding names declared as targets in the
/// RMakefile (those are rebuilt by this project).
fn discover_extern_libs_excluding(rmakefile: &parser::RMakefile) -> Vec<(String, PathBuf)> {
    let declared: std::collections::HashSet<&str> = rmakefile
        .libraries
        .iter()
        .map(|library| library.name.as_str())
        .collect();
    discover_extern_libs()
        .into_iter()
        .filter(|(name, _)| !declared.contains(name.as_str()))
        .collect()
}

fn run_clean_cache() -> Result<()> {
    let cache = cache::Cache::new()?;
    cache.clean()?;
    eprintln!("rmake: cleaned cache directory");
    Ok(())
}

fn run_from_cargo(output: &str, force: bool, print: bool) -> Result<()> {
    let current_dir = std::env::current_dir()?;
    let content = converter::convert_dir(&current_dir)?;
    if print {
        print!("{content}");
    } else {
        converter::write_rmakefile(Path::new(output), &content, force)?;
        eprintln!("rmake: wrote {output}");
    }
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
