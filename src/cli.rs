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
    },
    /// Parse the RMakefile and run preflight checks without invoking ninja.
    Check {
        #[arg(short = 'f', long = "file", default_value = DEFAULT_MAKEFILE)]
        file: String,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Build {
        file: DEFAULT_MAKEFILE.to_string(),
    }) {
        Commands::Build { file } => run_build(&file),
        Commands::Check { file } => run_check(&file),
    }
}

fn run_build(file: &str) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile)?;
    let ninja = generator::generate(&rmakefile)?;
    std::fs::write(NINJA_FILE, ninja)?;
    executor::execute(NINJA_FILE)
}

fn run_check(file: &str) -> Result<()> {
    let content = std::fs::read_to_string(file)?;
    let rmakefile = parser::parse(&content)?;
    preflight::preflight(&rmakefile)?;
    Ok(())
}