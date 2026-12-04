use anyhow::Result;
use clap::Parser;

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
    },
    /// Parse the RMakefile and run preflight checks without invoking ninja.
    Check {
        #[arg(short = 'f', long = "file", default_value = DEFAULT_MAKEFILE)]
        file: String,
        /// Check using the release profile settings.
        #[arg(long = "release")]
        release: bool,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Build {
        file: DEFAULT_MAKEFILE.to_string(),
        release: false,
    }) {
        Commands::Build { file, release } => run_build(&file, release),
        Commands::Check { file, release } => run_check(&file, release),
    }
}

fn run_build(file: &str, release: bool) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile, release)?;
    let ninja = generator::generate(&rmakefile, release)?;
    std::fs::write(NINJA_FILE, ninja)?;
    executor::execute(NINJA_FILE)
}

fn run_check(file: &str, release: bool) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile, release)?;
    Ok(())
}