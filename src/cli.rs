use crate::error::Result;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::build_script;
use crate::cache;
use crate::converter;
use crate::executor;
use crate::fetcher;
use crate::generator;
use crate::graph;
use crate::parser;
use crate::preflight;
use crate::profiler;
use crate::scaffold;

const DEFAULT_MAKEFILE: &str = "RMakefile";
const NINJA_FILE: &str = "build.ninja";
const VERSION: &str = "1.2.0";

const BUILD_FILE_CANDIDATES: [&str; 5] = [
    "RMakefile",
    "RMakeLists.txt",
    "RMake.toml",
    "rmakefile",
    "rmakelists.txt",
];

const GENERAL_HELP: &str = "\
RMake: a fast, CMake-inspired build tool for Rust.

Usage: rmake [COMMAND]

Commands:
  build        Parse the RMakefile, generate build.ninja and build with ninja
  check        Parse the RMakefile and run preflight checks without invoking ninja
  test         Build and run test targets declared with add_rust_test
  why-slow     Show the slowest steps recorded in .ninja_log
  graph        Print the target dependency graph (Mermaid or DOT)
  init         Scaffold a new RMake project
  clean-cache  Wipe the global library artifact cache (~/.rmake/cache by default)
  from-cargo   Convert a Cargo.toml project in the current directory into an RMakefile
  convert-build-rs  Convert a build.rs into declarative RMake directives
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
";

const BUILD_HELP: &str = "\
Parse the RMakefile, generate build.ninja and build with ninja

Preflight is skipped by default; ninja stops at the first compiler error.
Use --preflight to run the full parallel preflight pass first.

Usage: rmake build [OPTIONS]

Options:
  -f, --file <FILE>      [default: auto-discovered]
      --release          Build in release mode (optimized)
      --linker <LINKER>  Use the given linker for executables (e.g. mold or lld)
      --target <TARGET>  Compile for the given target triple (e.g. wasm32-unknown-unknown)
      --preflight        Run full preflight checks before invoking ninja
      --no-preflight     Skip preflight checks (default; kept for compatibility)
  -h, --help             Print help
";

const CHECK_HELP: &str = "\
Parse the RMakefile and run preflight checks without invoking ninja

Usage: rmake check [OPTIONS]

Options:
  -f, --file <FILE>      [default: auto-discovered]
      --release          Check using the release profile settings
      --linker <LINKER>  Use the given linker for executables (e.g. mold or lld)
      --target <TARGET>  Check for the given target triple (e.g. wasm32-unknown-unknown)
  -h, --help             Print help
";

const TEST_HELP: &str = "\
Build and run test targets declared with add_rust_test

Usage: rmake test [OPTIONS]

Options:
  -f, --file <FILE>      [default: auto-discovered]
      --release          Build tests with release profile settings
      --linker <LINKER>  Use the given linker for test binaries
      --target <TARGET>  Compile tests for the given target triple
      --filter <PATTERN> Run only tests matching PATTERN
      --no-run           Build test binaries without executing them
  -h, --help             Print help
";

const WHY_SLOW_HELP: &str = "\
Show the slowest steps recorded in .ninja_log

Usage: rmake why-slow

Options:
  -h, --help  Print help
";

const GRAPH_HELP: &str = "\
Print the target dependency graph as Mermaid or Graphviz DOT

Usage: rmake graph [OPTIONS]

Options:
  -f, --file <FILE>      [default: auto-discovered]
      --format <FORMAT>  Output format: mermaid (default) or dot
  -h, --help             Print help
";

const INIT_HELP: &str = "\
Scaffold a new RMake project

Usage: rmake init [OPTIONS] [DIRECTORY]

Options:
  -t, --template <TPL>  Template: rust-bin (default), rust-c, or wasm
  -h, --help            Print help
";

const FROM_CARGO_HELP: &str = "\
Convert a Cargo.toml project in the current directory into an RMakefile

Usage: rmake from-cargo [OPTIONS]

Options:
  -o, --output <OUTPUT>  [default: RMakefile]
      --force            Overwrite an existing output file
      --print            Print the generated RMakefile to stdout instead of writing it
      --convert-build-rs Convert build.rs into declarative RMake directives
      --target <TARGET>  Cross-compile target triple [default: host triple]
      --workspace        Convert every workspace member reachable from the root
  -h, --help             Print help

Without --target the host triple is used, so native workspaces build out of
the box. Features are unified across the resolve graph and [build-dependencies]
are compiled for the host and linked into the matching build scripts.
";

const CONVERT_BUILD_RS_HELP: &str = "\
Convert a build.rs into declarative RMake directives

Usage: rmake convert-build-rs [OPTIONS] [PATH]

Options:
  -o, --output <FILE>  Write or append the generated directives to FILE
      --target <TARGET> Target that should link the converted library
      --force           Overwrite FILE instead of appending
  -h, --help            Print help
";

#[derive(Debug)]
pub enum Commands {
    Build {
        file: Option<String>,
        release: bool,
        linker: Option<String>,
        target: Option<String>,
        skip_preflight: bool,
    },
    Check {
        file: Option<String>,
        release: bool,
        linker: Option<String>,
        target: Option<String>,
    },
    Test {
        file: Option<String>,
        release: bool,
        linker: Option<String>,
        target: Option<String>,
        filter: Option<String>,
        no_run: bool,
    },
    CleanCache,
    WhySlow,
    Graph {
        file: Option<String>,
        format: graph::GraphFormat,
    },
    Init {
        template: String,
        directory: Option<String>,
    },
    FromCargo {
        output: String,
        force: bool,
        print: bool,
        convert_build_rs: bool,
        target: Option<String>,
        workspace: bool,
    },
    ConvertBuildRs {
        path: String,
        output: Option<String>,
        target: Option<String>,
        force: bool,
    },
}

pub fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Some(command) => dispatch(command),
        None => dispatch(Commands::Build {
            file: None,
            release: false,
            linker: None,
            target: None,
            skip_preflight: false,
        }),
    }
}

fn dispatch(command: Commands) -> Result<()> {
    match command {
        Commands::Build {
            file,
            release,
            linker,
            target,
            skip_preflight,
        } => run_build(
            file.as_deref(),
            release,
            linker.as_deref(),
            target.as_deref(),
            skip_preflight,
        ),
        Commands::Check {
            file,
            release,
            linker,
            target,
        } => run_check(
            file.as_deref(),
            release,
            linker.as_deref(),
            target.as_deref(),
        ),
        Commands::Test {
            file,
            release,
            linker,
            target,
            filter,
            no_run,
        } => run_test(
            file.as_deref(),
            release,
            linker.as_deref(),
            target.as_deref(),
            filter.as_deref(),
            no_run,
        ),
        Commands::CleanCache => run_clean_cache(),
        Commands::WhySlow => run_why_slow(),
        Commands::Graph { file, format } => run_graph(file.as_deref(), format),
        Commands::Init {
            template,
            directory,
        } => run_init(&template, directory.as_deref()),
        Commands::FromCargo {
            output,
            force,
            print,
            convert_build_rs,
            target,
            workspace,
        } => run_from_cargo(
            &output,
            force,
            print,
            convert_build_rs,
            target.as_deref(),
            workspace,
        ),
        Commands::ConvertBuildRs {
            path,
            output,
            target,
            force,
        } => run_convert_build_rs(&path, output.as_deref(), target.as_deref(), force),
    }
}

fn parse_args(args: &[String]) -> Result<Option<Commands>> {
    let Some(first) = args.first() else {
        return Ok(None);
    };
    match first.as_str() {
        "-h" | "--help" | "help" => {
            print!("{GENERAL_HELP}");
            std::process::exit(0);
        }
        "-V" | "--version" => {
            println!("rmake {VERSION}");
            std::process::exit(0);
        }
        "build" => parse_build(&args[1..]).map(Some),
        "check" => parse_check(&args[1..]).map(Some),
        "test" => parse_test_command(&args[1..]).map(Some),
        "why-slow" => parse_why_slow(&args[1..]).map(Some),
        "graph" => parse_graph(&args[1..]).map(Some),
        "init" => parse_init(&args[1..]).map(Some),
        "clean-cache" => parse_clean_cache(&args[1..]).map(Some),
        "from-cargo" => parse_from_cargo(&args[1..]).map(Some),
        "convert-build-rs" => parse_convert_build_rs(&args[1..]).map(Some),
        other if other.starts_with('-') => {
            bail!("unknown option '{other}'\n\n{GENERAL_HELP}")
        }
        other => bail!("unknown command '{other}'\n\n{GENERAL_HELP}"),
    }
}

fn parse_build(args: &[String]) -> Result<Commands> {
    let mut file = None;
    let mut release = false;
    let mut linker = None;
    let mut target = None;
    let mut skip_preflight = true;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-f" | "--file" => file = Some(take_value(args, &mut index, "--file")?),
            "--release" => release = true,
            "--linker" => linker = Some(take_value(args, &mut index, "--linker")?),
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "--preflight" => skip_preflight = false,
            "--no-preflight" => skip_preflight = true,
            "-h" | "--help" => {
                print!("{BUILD_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("-f=") => file = Some(argument["-f=".len()..].to_string()),
            _ if argument.starts_with("--file=") => {
                file = Some(argument["--file=".len()..].to_string())
            }
            _ if argument.starts_with("--linker=") => {
                linker = Some(argument["--linker=".len()..].to_string())
            }
            _ if argument.starts_with("--target=") => {
                target = Some(argument["--target=".len()..].to_string())
            }
            other => bail!("unknown option '{other}' for 'build'\n\n{BUILD_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::Build {
        file,
        release,
        linker,
        target,
        skip_preflight,
    })
}

fn parse_check(args: &[String]) -> Result<Commands> {
    let mut file = None;
    let mut release = false;
    let mut linker = None;
    let mut target = None;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-f" | "--file" => file = Some(take_value(args, &mut index, "--file")?),
            "--release" => release = true,
            "--linker" => linker = Some(take_value(args, &mut index, "--linker")?),
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "-h" | "--help" => {
                print!("{CHECK_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("-f=") => file = Some(argument["-f=".len()..].to_string()),
            _ if argument.starts_with("--file=") => {
                file = Some(argument["--file=".len()..].to_string())
            }
            _ if argument.starts_with("--linker=") => {
                linker = Some(argument["--linker=".len()..].to_string())
            }
            _ if argument.starts_with("--target=") => {
                target = Some(argument["--target=".len()..].to_string())
            }
            other => bail!("unknown option '{other}' for 'check'\n\n{CHECK_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::Check {
        file,
        release,
        linker,
        target,
    })
}

fn parse_test_command(args: &[String]) -> Result<Commands> {
    let mut file = None;
    let mut release = false;
    let mut linker = None;
    let mut target = None;
    let mut filter = None;
    let mut no_run = false;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-f" | "--file" => file = Some(take_value(args, &mut index, "--file")?),
            "--release" => release = true,
            "--linker" => linker = Some(take_value(args, &mut index, "--linker")?),
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "--filter" => filter = Some(take_value(args, &mut index, "--filter")?),
            "--no-run" => no_run = true,
            "-h" | "--help" => {
                print!("{TEST_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("-f=") => file = Some(argument["-f=".len()..].to_string()),
            _ if argument.starts_with("--file=") => {
                file = Some(argument["--file=".len()..].to_string())
            }
            _ if argument.starts_with("--linker=") => {
                linker = Some(argument["--linker=".len()..].to_string())
            }
            _ if argument.starts_with("--target=") => {
                target = Some(argument["--target=".len()..].to_string())
            }
            _ if argument.starts_with("--filter=") => {
                filter = Some(argument["--filter=".len()..].to_string())
            }
            other => bail!("unknown option '{other}' for 'test'\n\n{TEST_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::Test {
        file,
        release,
        linker,
        target,
        filter,
        no_run,
    })
}

fn parse_why_slow(args: &[String]) -> Result<Commands> {
    if let Some(argument) = args.first() {
        match argument.as_str() {
            "-h" | "--help" => {
                print!("{WHY_SLOW_HELP}");
                std::process::exit(0);
            }
            other => bail!("unexpected argument '{other}' for 'why-slow'"),
        }
    }
    Ok(Commands::WhySlow)
}

fn parse_graph(args: &[String]) -> Result<Commands> {
    let mut file = None;
    let mut format = graph::GraphFormat::Mermaid;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-f" | "--file" => file = Some(take_value(args, &mut index, "--file")?),
            "--format" => {
                let value = take_value(args, &mut index, "--format")?;
                format = graph::GraphFormat::parse(&value)?;
            }
            "-h" | "--help" => {
                print!("{GRAPH_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("-f=") => file = Some(argument["-f=".len()..].to_string()),
            _ if argument.starts_with("--file=") => {
                file = Some(argument["--file=".len()..].to_string())
            }
            _ if argument.starts_with("--format=") => {
                format = graph::GraphFormat::parse(&argument["--format=".len()..])?;
            }
            other => bail!("unknown option '{other}' for 'graph'\n\n{GRAPH_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::Graph { file, format })
}

fn parse_init(args: &[String]) -> Result<Commands> {
    let mut template = scaffold::DEFAULT_TEMPLATE.to_string();
    let mut directory = None;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-t" | "--template" => {
                template = take_value(args, &mut index, "--template")?;
            }
            "-h" | "--help" => {
                print!("{INIT_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("--template=") => {
                template = argument["--template=".len()..].to_string();
            }
            other if other.starts_with('-') => {
                bail!("unknown option '{other}' for 'init'\n\n{INIT_HELP}")
            }
            other => {
                if directory.is_some() {
                    bail!("unexpected extra directory argument '{other}' for 'init'");
                }
                directory = Some(other.to_string());
            }
        }
        index += 1;
    }
    Ok(Commands::Init {
        template,
        directory,
    })
}

fn parse_clean_cache(args: &[String]) -> Result<Commands> {
    if let Some(argument) = args.first() {
        match argument.as_str() {
            "-h" | "--help" => {
                print!("Wipe the global library artifact cache.\n\nUsage: rmake clean-cache\n");
                std::process::exit(0);
            }
            other => bail!("unexpected argument '{other}' for 'clean-cache'"),
        }
    }
    Ok(Commands::CleanCache)
}

fn parse_from_cargo(args: &[String]) -> Result<Commands> {
    let mut output = DEFAULT_MAKEFILE.to_string();
    let mut force = false;
    let mut print = false;
    let mut convert_build_rs = false;
    let mut target = None;
    let mut workspace = false;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-o" | "--output" => output = take_value(args, &mut index, "--output")?,
            "--force" => force = true,
            "--print" => print = true,
            "--convert-build-rs" => convert_build_rs = true,
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "--workspace" => workspace = true,
            "-h" | "--help" => {
                print!("{FROM_CARGO_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("--output=") => {
                output = argument["--output=".len()..].to_string()
            }
            _ if argument.starts_with("--target=") => {
                target = Some(argument["--target=".len()..].to_string())
            }
            other => bail!("unknown option '{other}' for 'from-cargo'\n\n{FROM_CARGO_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::FromCargo {
        output,
        force,
        print,
        convert_build_rs,
        target,
        workspace,
    })
}

fn parse_convert_build_rs(args: &[String]) -> Result<Commands> {
    let mut path = "build.rs".to_string();
    let mut output = None;
    let mut target = None;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-o" | "--output" => output = Some(take_value(args, &mut index, "--output")?),
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "--force" => force = true,
            "-h" | "--help" => {
                print!("{CONVERT_BUILD_RS_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("--output=") => {
                output = Some(argument["--output=".len()..].to_string())
            }
            _ if argument.starts_with("--target=") => {
                target = Some(argument["--target=".len()..].to_string())
            }
            other if other.starts_with('-') => {
                bail!("unknown option '{other}' for 'convert-build-rs'\n\n{CONVERT_BUILD_RS_HELP}")
            }
            other => {
                if path != "build.rs" {
                    bail!("unexpected extra path argument '{other}' for 'convert-build-rs'");
                }
                path = other.to_string();
            }
        }
        index += 1;
    }
    Ok(Commands::ConvertBuildRs {
        path,
        output,
        target,
        force,
    })
}

fn take_value(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| anyhow!("missing value for {flag}"))
}

fn resolve_build_file(explicit: Option<&str>) -> Result<String> {
    match explicit {
        Some(file) => Ok(file.to_string()),
        None => discover_build_file_in(Path::new(".")),
    }
}

fn discover_build_file_in(directory: &Path) -> Result<String> {
    for candidate in BUILD_FILE_CANDIDATES {
        if directory.join(candidate).is_file() {
            return Ok(candidate.to_string());
        }
    }
    bail!("No RMake build file found. (Looked for: RMakefile, RMakeLists.txt, RMake.toml)")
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
///
/// The directory is scanned with `getdents64` on Linux, so regular files and
/// subdirectories are classified from `d_type` without a `stat(2)` per entry.
fn discover_extern_libs() -> Vec<(String, PathBuf)> {
    let mut libs = Vec::new();
    for entry in crate::native::list_dir(".").unwrap_or_default() {
        let path = PathBuf::from(&entry.name);
        let is_file = match entry.kind {
            crate::native::EntryKind::File => true,
            crate::native::EntryKind::Directory => false,
            // Symlinks and filesystems without `d_type` need a follow-up stat.
            _ => path.is_file(),
        };
        if !is_file {
            continue;
        }
        if let Some(name) = path.file_stem().and_then(|n| n.to_str()) {
            if let Some(crate_name) = name.strip_prefix("lib") {
                let crate_name = crate_name.replace('-', "_");
                libs.push((crate_name, path));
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

fn prepare_project(file: Option<&str>) -> Result<parser::RMakefile> {
    let file = resolve_build_file(file)?;
    let mut rmakefile = parser::parse_file(&file)?;
    if let Some(parent) = Path::new(&file)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        parser::rebase_paths(&mut rmakefile, parent);
    }

    // Fetch any crates declared with fetch_crate() and register them as
    // library targets so they can be linked via target_link_crates.
    let fetcher = fetcher::Fetcher::new()?;
    for fetch in &rmakefile.fetches {
        let fetched = fetcher.fetch(&fetch.name, &fetch.version)?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }
    for fetch in &rmakefile.fetch_gits {
        let fetched = fetcher.fetch_git(&fetch.name, &fetch.url, fetch.reference.as_ref())?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }
    for fetch in &rmakefile.fetch_urls {
        let fetched = fetcher.fetch_url(&fetch.name, &fetch.url, fetch.sha256.as_deref())?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }
    for fetch in &rmakefile.fetch_locals {
        let fetched = fetcher.fetch_local(&fetch.name, Path::new(&fetch.path))?;
        register_fetched_crate(&mut rmakefile.libraries, fetched);
    }

    // Resolve find_system_library declarations before validation/generation.
    parser::resolve_system_libraries(&mut rmakefile)?;

    // Validate cross-references now that fetched crates are known targets.
    parser::validate_references(&rmakefile, &[])?;
    Ok(rmakefile)
}

fn edition_of(rmakefile: &parser::RMakefile) -> &str {
    rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or("2021")
}

fn cache_profile(release: bool, target: Option<&str>) -> String {
    format!(
        "{}-{}-{}",
        profile_flag(release),
        target.unwrap_or("native"),
        generator::turbo_cache_tag(release, target)
    )
}

/// A cache key plus how it was resolved. Metadata hits mean the source did
/// not change, so an existing artifact can be left untouched (preserving its
/// mtime for ninja's implicit dependency checks).
#[derive(Debug, Clone)]
struct LibraryCacheKey {
    name: String,
    hash: String,
    source: cache::CompileKeySource,
}

/// Resolve cache keys for every cacheable library in the project.
fn library_cache_keys(
    rmakefile: &parser::RMakefile,
    edition: &str,
    profile: &str,
) -> Result<Vec<LibraryCacheKey>> {
    let cache = cache::Cache::new()?;
    let mut keys = Vec::new();
    for library in rmakefile
        .libraries
        .iter()
        .filter(|lib| lib.crate_type != "cdylib")
    {
        let key = cache::resolve_compile_key(
            &cache,
            &library.name,
            edition,
            &library.sources,
            &compile_options_for(&library.name, rmakefile),
            profile,
        )?;
        keys.push(LibraryCacheKey {
            name: library.name.clone(),
            hash: key.hash,
            source: key.source,
        });
    }
    Ok(keys)
}

/// Restore cached rlibs before ninja runs so unchanged libraries are skipped.
/// A metadata hit with an existing artifact is left alone; copying it would
/// refresh its mtime and dirty every dependent.
///
/// Restores happen in topological order with strictly increasing timestamps.
/// For every dependency edge `A -> B`, `mtime(A) <= mtime(B)`, which is what
/// ninja's implicit dependency checks require.
fn restore_cached_libraries(rmakefile: &parser::RMakefile, keys: &[LibraryCacheKey]) -> Result<()> {
    let cache = cache::Cache::new()?;
    let base = SystemTime::now();
    for (sequence, index) in library_restore_order(rmakefile, keys)
        .into_iter()
        .enumerate()
    {
        let key = &keys[index];
        let output = format!("lib{}.rlib", key.name);
        if key.source == cache::CompileKeySource::Metadata && Path::new(&output).is_file() {
            continue;
        }
        let modified = cache::restore_timestamp(base, sequence);
        cache.restore_library_with_mtime(
            &key.name,
            &key.hash,
            Path::new(&output),
            modified,
        )?;
    }
    Ok(())
}

/// Return cache-key indices in dependency-first order.
///
/// Libraries not mentioned in any `target_link_crates` edge are emitted in
/// stable name order. Cycles (which RMake rejects elsewhere) are appended in
/// stable order so restoration still makes progress.
fn library_restore_order(
    rmakefile: &parser::RMakefile,
    keys: &[LibraryCacheKey],
) -> Vec<usize> {
    let index_by_name: HashMap<&str, usize> = keys
        .iter()
        .enumerate()
        .map(|(index, key)| (key.name.as_str(), index))
        .collect();
    let mut indegree = vec![0usize; keys.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); keys.len()];
    for link in &rmakefile.links {
        let Some(&target) = index_by_name.get(link.target.as_str()) else {
            continue;
        };
        for dependency in &link.dependencies {
            let Some(&dependency) = index_by_name.get(dependency.as_str()) else {
                continue;
            };
            if dependency == target {
                continue;
            }
            if !dependents[dependency].contains(&target) {
                dependents[dependency].push(target);
                indegree[target] += 1;
            }
        }
    }

    let mut ready: Vec<usize> = (0..keys.len()).filter(|&i| indegree[i] == 0).collect();
    ready.sort_by(|left, right| keys[*left].name.cmp(&keys[*right].name));
    let mut order = Vec::with_capacity(keys.len());
    while !ready.is_empty() {
        let index = ready.remove(0);
        order.push(index);
        for &dependent in &dependents[index] {
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                ready.push(dependent);
            }
        }
        ready.sort_by(|left, right| keys[*left].name.cmp(&keys[*right].name));
    }

    if order.len() != keys.len() {
        let mut remaining: Vec<usize> = (0..keys.len())
            .filter(|index| !order.contains(index))
            .collect();
        remaining.sort_by(|left, right| keys[*left].name.cmp(&keys[*right].name));
        order.extend(remaining);
    }
    order
}

/// Refresh output timestamps after ninja so a later incremental run does not
/// see a `.rmeta` older than a dependency `.rlib`. Ninja compares every output
/// against every input; rustc may write `.rmeta` before the dependency `.rlib`
/// it was linked against. Touching in dependency order preserves the same
/// invariant as cache restoration.
fn touch_build_outputs(
    rmakefile: &parser::RMakefile,
    keys: &[LibraryCacheKey],
    target: Option<&str>,
) {
    // Each output gets a 1 µs step so dependents sort after their inputs while
    // the timestamps stay within a millisecond of `now`; a coarser step would
    // push hundreds of artifacts into the future and mask an edit saved right
    // after a build. Filesystems with coarser timestamps simply record ties,
    // which ninja treats as up to date.
    let mut stamp = SystemTime::now();
    let mut advance = || {
        let current = stamp;
        stamp += Duration::from_micros(1);
        current
    };
    for index in library_restore_order(rmakefile, keys) {
        let Some(library) = rmakefile
            .libraries
            .iter()
            .find(|library| library.name == keys[index].name)
        else {
            continue;
        };
        for path in [
            library_artifact(library, target, false),
            library_artifact(library, target, true),
            PathBuf::from(generator::metadata_output(library, false)),
            PathBuf::from(generator::metadata_output(library, true)),
        ] {
            touch_path(&path, advance());
        }
    }
    for library in &rmakefile.libraries {
        if library.crate_type == "cdylib" {
            touch_path(&library_artifact(library, target, false), advance());
        }
    }
    // `wasm-bindgen` consumes the cdylib above, so refreshing the cdylib alone
    // would leave its outputs older than their input and re-run the step on
    // every build.
    for bindgen in &rmakefile.wasm_bindgens {
        let mut outputs: Vec<PathBuf> = fs::read_dir(&bindgen.out_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_file())
                    .collect()
            })
            .unwrap_or_default();
        outputs.sort();
        for path in outputs {
            touch_path(&path, advance());
        }
    }
    for executable in &rmakefile.executables {
        touch_path(Path::new(&executable.name), advance());
    }
    for test in &rmakefile.tests {
        touch_path(Path::new(&test.name), advance());
    }
}

fn touch_path(path: &Path, time: SystemTime) {
    if let Ok(file) = fs::OpenOptions::new().append(true).open(path) {
        let _ = file.set_modified(time);
    }
}

/// Store freshly built rlibs after ninja runs. Libraries that were not part of
/// this build are simply absent and are skipped.
fn store_cached_libraries(keys: &[LibraryCacheKey]) -> Result<()> {
    let cache = cache::Cache::new()?;
    for key in keys {
        let built = format!("lib{}.rlib", key.name);
        if Path::new(&built).is_file() {
            cache.store_library(&key.name, &key.hash, Path::new(&built))?;
        }
    }
    Ok(())
}

/// Targets that can be skipped during dirty-only preflight, plus the
/// already-built artifacts their dependents should use.
struct DirtyPlan {
    skip: HashSet<String>,
    clean_artifacts: HashMap<(String, bool), PathBuf>,
}

impl DirtyPlan {
    fn skips_everything(&self, rmakefile: &parser::RMakefile) -> bool {
        let total = rmakefile.libraries.len()
            + rmakefile.executables.len()
            + rmakefile.tests.len();
        total > 0 && self.skip.len() == total
    }
}

fn merge_link_deps(rmakefile: &parser::RMakefile) -> HashMap<String, Vec<String>> {
    let mut link_deps: HashMap<String, Vec<String>> = HashMap::new();
    for link in &rmakefile.links {
        link_deps
            .entry(link.target.clone())
            .or_default()
            .extend(link.dependencies.iter().cloned());
    }
    for deps in link_deps.values_mut() {
        deps.sort();
        deps.dedup();
    }
    link_deps
}

fn source_is_newer(sources: &[String], output: &Path) -> bool {
    let Ok(output_time) = fs::metadata(output).and_then(|metadata| metadata.modified()) else {
        return true;
    };
    sources.iter().any(|source| {
        fs::metadata(source)
            .and_then(|metadata| metadata.modified())
            .map(|modified| modified > output_time)
            .unwrap_or(true)
    })
}

fn library_artifact(
    library: &parser::RustLibrary,
    target: Option<&str>,
    host: bool,
) -> PathBuf {
    let prefix = if host { "host/" } else { "" };
    if library.crate_type == "cdylib" {
        if target.is_some_and(|triple| triple.starts_with("wasm32")) && !host {
            return PathBuf::from(format!("{}{}.wasm", prefix, library.name));
        }
        return PathBuf::from(format!(
            "{}lib{}.{}",
            prefix,
            library.name,
            generator::host_proc_macro_ext()
        ));
    }
    if library.crate_type == "proc-macro" {
        return PathBuf::from(format!(
            "{}lib{}.{}",
            prefix,
            library.name,
            generator::host_proc_macro_ext()
        ));
    }
    PathBuf::from(format!("{}lib{}.rlib", prefix, library.name))
}

/// Compute directly dirty targets from cache/artifact state, then add every
/// reverse dependent. Clean libraries are mapped to their existing artifacts
/// so preflight can type-check dirty crates without rebuilding the world.
fn dirty_plan(
    rmakefile: &parser::RMakefile,
    target: Option<&str>,
    keys: &[LibraryCacheKey],
) -> Result<DirtyPlan> {
    let cache = cache::Cache::new()?;
    let link_deps = merge_link_deps(rmakefile);
    let mut dirty = HashSet::new();

    for library in &rmakefile.libraries {
        let cached = keys.iter().any(|key| {
            key.name == library.name && cache.cache_path(&key.name, &key.hash).is_file()
        });
        let artifact = library_artifact(library, target, false);
        let host_artifact = library_artifact(library, target, true);
        if !cached || (!artifact.exists() && !host_artifact.exists()) {
            dirty.insert(library.name.clone());
        }
    }
    for executable in &rmakefile.executables {
        if source_is_newer(&executable.sources, Path::new(&executable.name)) {
            dirty.insert(executable.name.clone());
        }
    }
    for test in &rmakefile.tests {
        if source_is_newer(&test.sources, Path::new(&test.name)) {
            dirty.insert(test.name.clone());
        }
    }

    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (target_name, deps) in &link_deps {
        for dependency in deps {
            dependents
                .entry(dependency.as_str())
                .or_default()
                .push(target_name.as_str());
        }
    }
    let mut queue: VecDeque<String> = dirty.iter().cloned().collect();
    while let Some(name) = queue.pop_front() {
        if let Some(children) = dependents.get(name.as_str()) {
            for child in children {
                if dirty.insert((*child).to_string()) {
                    queue.push_back((*child).to_string());
                }
            }
        }
    }

    let declared: HashSet<String> = rmakefile
        .libraries
        .iter()
        .map(|library| library.name.clone())
        .chain(rmakefile.executables.iter().map(|target| target.name.clone()))
        .chain(rmakefile.tests.iter().map(|target| target.name.clone()))
        .collect();
    let skip: HashSet<String> = declared.difference(&dirty).cloned().collect();
    let host_set = generator::collect_host_deps(rmakefile, &link_deps);
    let target_set = generator::collect_target_deps(rmakefile, &link_deps, &host_set);
    let mut clean_artifacts = HashMap::new();
    for library in &rmakefile.libraries {
        if !skip.contains(&library.name) {
            continue;
        }
        let target_artifact = library_artifact(library, target, false);
        if target_artifact.is_file() {
            clean_artifacts.insert((library.name.clone(), false), target_artifact.clone());
        }
        if host_set.contains(&library.name) {
            let host_artifact = library_artifact(library, target, true);
            if host_artifact.is_file() {
                clean_artifacts.insert((library.name.clone(), true), host_artifact);
            }
        } else if !target_set.contains(&library.name) {
            clean_artifacts.insert((library.name.clone(), true), target_artifact);
        }
    }
    Ok(DirtyPlan {
        skip,
        clean_artifacts,
    })
}

fn run_build(
    file: Option<&str>,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
    skip_preflight: bool,
) -> Result<()> {
    let mut rmakefile = prepare_project(file)?;
    build_script::execute_all(&mut rmakefile, release, target)?;

    // Discover pre-built external crates (lib*.rlib) for --extern flags.
    // Declared targets are compiled by this RMakefile, so they must not be
    // picked up as pre-built externs (that would shadow the fresh artifact).
    let extern_libs = discover_extern_libs_excluding(&rmakefile);

    let edition = edition_of(&rmakefile);
    let profile = cache_profile(release, target);
    let keys = library_cache_keys(&rmakefile, edition, &profile)?;
    restore_cached_libraries(&rmakefile, &keys)?;

    if !skip_preflight {
        let plan = dirty_plan(&rmakefile, target, &keys)?;
        if !plan.skips_everything(&rmakefile) {
            preflight::preflight_filtered(
                &rmakefile,
                release,
                linker,
                target,
                &extern_libs,
                &[PathBuf::from(".")],
                false,
                &plan.skip,
                &plan.clean_artifacts,
            )?;
        }
    }
    maybe_log_linker_autodetection(linker);

    let ninja = generator::generate(&rmakefile, release, linker, target)?;
    std::fs::write(NINJA_FILE, ninja)?;
    executor::execute(NINJA_FILE)?;
    touch_build_outputs(&rmakefile, &keys, target);
    executor::restat(NINJA_FILE)?;
    store_cached_libraries(&keys)?;
    Ok(())
}

fn run_check(
    file: Option<&str>,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
) -> Result<()> {
    let mut rmakefile = prepare_project(file)?;
    build_script::execute_all(&mut rmakefile, release, target)?;

    // Discover pre-built external crates (lib*.rlib) for --extern flags.
    let extern_libs = discover_extern_libs_excluding(&rmakefile);

    preflight::preflight(
        &rmakefile,
        release,
        linker,
        target,
        &extern_libs,
        &[PathBuf::from(".")],
        false,
    )?;
    maybe_log_linker_autodetection(linker);
    Ok(())
}

fn run_test(
    file: Option<&str>,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
    filter: Option<&str>,
    no_run: bool,
) -> Result<()> {
    let mut rmakefile = prepare_project(file)?;
    build_script::execute_all(&mut rmakefile, release, target)?;
    if rmakefile.tests.is_empty() {
        bail!("no test targets defined in the build file");
    }

    let extern_libs = discover_extern_libs_excluding(&rmakefile);
    preflight::preflight(
        &rmakefile,
        release,
        linker,
        target,
        &extern_libs,
        &[PathBuf::from(".")],
        true,
    )?;
    maybe_log_linker_autodetection(linker);

    let edition = edition_of(&rmakefile);
    let profile = cache_profile(release, target);
    let keys = library_cache_keys(&rmakefile, edition, &profile)?;
    restore_cached_libraries(&rmakefile, &keys)?;

    let ninja = generator::generate(&rmakefile, release, linker, target)?;
    std::fs::write(NINJA_FILE, ninja)?;
    let test_names: Vec<String> = rmakefile
        .tests
        .iter()
        .map(|test| test.name.clone())
        .collect();
    executor::execute_targets(NINJA_FILE, &test_names)?;
    touch_build_outputs(&rmakefile, &keys, target);
    executor::restat(NINJA_FILE)?;
    store_cached_libraries(&keys)?;

    if no_run {
        eprintln!("rmake: built test binaries: {}", test_names.join(", "));
        return Ok(());
    }
    run_test_binaries(&rmakefile, filter)
}

fn run_test_binaries(rmakefile: &parser::RMakefile, filter: Option<&str>) -> Result<()> {
    for test in &rmakefile.tests {
        let mut binary = PathBuf::from(".");
        binary.push(&test.name);
        if !binary.exists() {
            let with_exe = binary.with_extension("exe");
            if with_exe.exists() {
                binary = with_exe;
            }
        }
        if !binary.exists() {
            bail!("test binary '{}' was not produced", binary.display());
        }

        let mut args: Vec<String> = Vec::new();
        if let Some(pattern) = filter {
            args.push(pattern.to_string());
        }
        let program = binary.to_string_lossy().into_owned();
        let code = crate::native::spawn(&program, &args, &[])
            .map_err(|error| anyhow!("failed to run test '{}': {error}", test.name))?;
        if code != 0 {
            std::process::exit(code);
        }
    }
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

fn run_why_slow() -> Result<()> {
    let log = Path::new(".ninja_log");
    if !log.is_file() {
        bail!("no .ninja_log found; run `rmake build` first");
    }
    let entries = profiler::read_ninja_log(log)?;
    print!("{}", profiler::render(&entries));
    Ok(())
}

fn run_graph(file: Option<&str>, format: graph::GraphFormat) -> Result<()> {
    let rmakefile = prepare_project(file)?;
    print!("{}", graph::render(&rmakefile, format));
    Ok(())
}

fn run_init(template: &str, directory: Option<&str>) -> Result<()> {
    scaffold::init(template, Path::new(directory.unwrap_or(".")))
}

fn run_clean_cache() -> Result<()> {
    let cache = cache::Cache::new()?;
    cache.clean()?;
    eprintln!("rmake: cleaned cache directory");
    Ok(())
}

fn run_from_cargo(
    output: &str,
    force: bool,
    print: bool,
    convert_build_rs: bool,
    target: Option<&str>,
    workspace: bool,
) -> Result<()> {
    let current_dir = std::env::current_dir()?;
    let content = if workspace || converter::detect_workspace(&current_dir) {
        converter::convert_workspace_dir(&current_dir, target)?
    } else if convert_build_rs {
        converter::convert_dir_with_options(&current_dir, true)?
    } else {
        converter::convert_dir(&current_dir)?
    };
    if print {
        print!("{content}");
    } else {
        converter::write_rmakefile(Path::new(output), &content, force)?;
        eprintln!("rmake: wrote {output}");
    }
    Ok(())
}

fn run_convert_build_rs(
    path: &str,
    output: Option<&str>,
    target: Option<&str>,
    force: bool,
) -> Result<()> {
    let directives = converter::convert_build_rs_file(Path::new(path), target)?;
    match output {
        Some(output) => {
            converter::write_or_append(Path::new(output), &directives, force)?;
            eprintln!(
                "rmake: wrote build.rs directives to {output}; build.rs can safely be retired after verification"
            );
        }
        None => print!("{directives}"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn orders_cached_restores_dependencies_first() {
        let makefile = parser::RMakefile {
            links: vec![
                parser::LinkCrates {
                    target: "app".into(),
                    dependencies: vec!["middle".into()],
                },
                parser::LinkCrates {
                    target: "middle".into(),
                    dependencies: vec!["base".into()],
                },
            ],
            ..parser::RMakefile::default()
        };
        let keys = vec![
            LibraryCacheKey {
                name: "app".into(),
                hash: "a".into(),
                source: cache::CompileKeySource::Metadata,
            },
            LibraryCacheKey {
                name: "middle".into(),
                hash: "b".into(),
                source: cache::CompileKeySource::Metadata,
            },
            LibraryCacheKey {
                name: "base".into(),
                hash: "c".into(),
                source: cache::CompileKeySource::Metadata,
            },
        ];
        let names: Vec<&str> = library_restore_order(&makefile, &keys)
            .into_iter()
            .map(|index| keys[index].name.as_str())
            .collect();
        assert_eq!(names, vec!["base", "middle", "app"]);
    }

    #[test]
    fn defaults_to_build_without_arguments() {
        assert!(parse_args(&[]).unwrap().is_none());
    }

    #[test]
    fn parses_build_options() {
        let parsed = parse_args(&args(&[
            "build",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
            "-f",
            "Build.file",
        ]))
        .unwrap()
        .unwrap();
        match parsed {
            Commands::Build {
                file,
                release,
                linker,
                target,
                skip_preflight,
            } => {
                assert_eq!(file.as_deref(), Some("Build.file"));
                assert!(release);
                assert!(linker.is_none());
                assert_eq!(target.as_deref(), Some("wasm32-unknown-unknown"));
                assert!(skip_preflight, "build skips preflight by default");
            }
            _ => panic!("expected build"),
        }
    }

    #[test]
    fn parses_inline_flag_values() {
        let parsed = parse_args(&args(&[
            "check",
            "--file=Custom",
            "--linker=mold",
            "--target=x86_64-unknown-linux-gnu",
        ]))
        .unwrap()
        .unwrap();
        match parsed {
            Commands::Check {
                file,
                linker,
                target,
                ..
            } => {
                assert_eq!(file.as_deref(), Some("Custom"));
                assert_eq!(linker.as_deref(), Some("mold"));
                assert_eq!(target.as_deref(), Some("x86_64-unknown-linux-gnu"));
            }
            _ => panic!("expected check"),
        }
    }

    #[test]
    fn parses_test_options() {
        let parsed = parse_args(&args(&[
            "test",
            "--release",
            "--filter",
            "math",
            "--no-run",
            "-f",
            "Custom",
        ]))
        .unwrap()
        .unwrap();
        match parsed {
            Commands::Test {
                file,
                release,
                filter,
                no_run,
                ..
            } => {
                assert_eq!(file.as_deref(), Some("Custom"));
                assert!(release);
                assert_eq!(filter.as_deref(), Some("math"));
                assert!(no_run);
            }
            _ => panic!("expected test"),
        }
    }

    #[test]
    fn parses_short_file_equals() {
        let parsed = parse_args(&args(&["build", "-f=Build.file"]))
            .unwrap()
            .unwrap();
        match parsed {
            Commands::Build { file, .. } => assert_eq!(file.as_deref(), Some("Build.file")),
            _ => panic!("expected build"),
        }
    }

    #[test]
    fn parses_from_cargo_options() {
        let parsed = parse_args(&args(&[
            "from-cargo",
            "--output",
            "RMakefile.gen",
            "--force",
            "--print",
        ]))
        .unwrap()
        .unwrap();
        match parsed {
            Commands::FromCargo {
                output,
                force,
                print,
                convert_build_rs,
                ..
            } => {
                assert_eq!(output, "RMakefile.gen");
                assert!(force);
                assert!(print);
                assert!(!convert_build_rs);
            }
            _ => panic!("expected from-cargo"),
        }
    }

    #[test]
    fn parses_convert_build_rs_options() {
        let parsed = parse_args(&args(&[
            "convert-build-rs",
            "custom.rs",
            "--target",
            "app",
            "--output=RMakefile",
            "--force",
        ]))
        .unwrap()
        .unwrap();
        match parsed {
            Commands::ConvertBuildRs {
                path,
                output,
                target,
                force,
            } => {
                assert_eq!(path, "custom.rs");
                assert_eq!(output.as_deref(), Some("RMakefile"));
                assert_eq!(target.as_deref(), Some("app"));
                assert!(force);
            }
            _ => panic!("expected convert-build-rs"),
        }
    }

    #[test]
    fn parses_from_cargo_convert_build_rs_flag() {
        let parsed = parse_args(&args(&["from-cargo", "--convert-build-rs"]))
            .unwrap()
            .unwrap();
        match parsed {
            Commands::FromCargo {
                convert_build_rs, ..
            } => assert!(convert_build_rs),
            _ => panic!("expected from-cargo"),
        }
    }

    #[test]
    fn parses_clean_cache() {
        assert!(matches!(
            parse_args(&args(&["clean-cache"])).unwrap().unwrap(),
            Commands::CleanCache
        ));
    }

    #[test]
    fn rejects_unknown_commands_and_options() {
        assert!(parse_args(&args(&["bogus"])).is_err());
        assert!(parse_args(&args(&["build", "--bogus"])).is_err());
        assert!(parse_args(&args(&["build", "--file"])).is_err());
        assert!(parse_args(&args(&["test", "--bogus"])).is_err());
        assert!(parse_args(&args(&["test", "--filter"])).is_err());
        assert!(parse_args(&args(&["from-cargo", "--output"])).is_err());
    }

    #[test]
    fn parses_graph_options() {
        let parsed = parse_args(&args(&["graph", "--format", "dot", "-f", "Build.file"]))
            .unwrap()
            .unwrap();
        match parsed {
            Commands::Graph { file, format } => {
                assert_eq!(file.as_deref(), Some("Build.file"));
                assert_eq!(format, graph::GraphFormat::Dot);
            }
            _ => panic!("expected graph"),
        }
    }

    #[test]
    fn parses_init_options() {
        let parsed = parse_args(&args(&["init", "--template", "wasm", "demo"]))
            .unwrap()
            .unwrap();
        match parsed {
            Commands::Init {
                template,
                directory,
            } => {
                assert_eq!(template, "wasm");
                assert_eq!(directory.as_deref(), Some("demo"));
            }
            _ => panic!("expected init"),
        }
    }

    #[test]
    fn parses_why_slow() {
        assert!(matches!(
            parse_args(&args(&["why-slow"])).unwrap().unwrap(),
            Commands::WhySlow
        ));
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rmake-cli-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rmake_binary() -> PathBuf {
        let current = std::env::current_exe().unwrap();
        let dir = current.parent().unwrap();
        let name = if cfg!(windows) { "rmake.exe" } else { "rmake" };
        let candidate = dir.join(name);
        assert!(
            candidate.is_file(),
            "expected {} to exist; run ./bootstrap.sh --test",
            candidate.display()
        );
        candidate
    }

    fn run_rmake_build(directory: &Path) -> std::process::Output {
        Command::new(rmake_binary())
            .arg("build")
            .current_dir(directory)
            .env("RMAKE_CACHE_DIR", directory.join("cache"))
            .output()
            .unwrap()
    }

    fn run_rmake(directory: &Path, arguments: &[&str]) -> std::process::Output {
        Command::new(rmake_binary())
            .args(arguments)
            .current_dir(directory)
            .env("RMAKE_CACHE_DIR", directory.join("cache"))
            .output()
            .unwrap()
    }

    fn run_rmake_test(directory: &Path, extra_args: &[&str]) -> std::process::Output {
        Command::new(rmake_binary())
            .arg("test")
            .args(extra_args)
            .current_dir(directory)
            .env("RMAKE_CACHE_DIR", directory.join("cache"))
            .output()
            .unwrap()
    }

    fn assert_binary_exists(directory: &Path, name: &str) {
        let candidates = [directory.join(name), directory.join(format!("{name}.exe"))];
        assert!(
            candidates.iter().any(|path| path.is_file()),
            "missing {name} binary in {}",
            directory.display()
        );
    }

    #[test]
    fn builds_project_with_fetch_local_crate() {
        let dir = test_dir("fetch-local");
        let local = dir.join("local_math");
        std::fs::create_dir_all(local.join("src")).unwrap();
        std::fs::write(
            local.join("Cargo.toml"),
            "[package]\nname = \"local-math\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            local.join("src").join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();

        let app = dir.join("app");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(
            app.join("src").join("main.rs"),
            "fn main() { println!(\"{}\", local_math::add(2, 3)); }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("RMakefile"),
            "project(app EDITION 2021)\n\
fetch_local(local_math PATH \"../local_math\")\n\
add_rust_executable(app SOURCES src/main.rs)\n\
target_link_crates(app PRIVATE local_math)\n",
        )
        .unwrap();

        let output = run_rmake_build(&app);
        assert!(
            output.status.success(),
            "build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_binary_exists(&app, "app");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_build_files_in_priority_order() {
        let dir = test_dir("discover-priority");
        // `rmakefile` is intentionally omitted: macOS and Windows filesystems
        // are case-insensitive, so it would alias `RMakefile` and win early.
        for name in ["rmakelists.txt", "RMake.toml", "RMakeLists.txt"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        assert_eq!(discover_build_file_in(&dir).unwrap(), "RMakeLists.txt");
        std::fs::write(dir.join("RMakefile"), "").unwrap();
        assert_eq!(discover_build_file_in(&dir).unwrap(), "RMakefile");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_lowercase_aliases() {
        let case_insensitive = cfg!(any(target_os = "macos", windows));
        for (name, uppercase) in [
            ("rmakefile", "RMakefile"),
            ("rmakelists.txt", "RMakeLists.txt"),
        ] {
            let dir = test_dir(&format!("discover-lower-{name}"));
            std::fs::write(dir.join(name), "").unwrap();
            let expected = if case_insensitive { uppercase } else { name };
            assert_eq!(discover_build_file_in(&dir).unwrap(), expected);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn discovery_reports_the_expected_names() {
        let dir = test_dir("discover-empty");
        let error = discover_build_file_in(&dir).unwrap_err().to_string();
        assert!(error.contains(
            "No RMake build file found. (Looked for: RMakefile, RMakeLists.txt, RMake.toml)"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_project_with_only_rmakelists_txt() {
        let dir = test_dir("only-rmakelists");
        std::fs::write(
            dir.join("RMakeLists.txt"),
            "project(auto_lists EDITION 2021)\nadd_rust_executable(auto_lists SOURCES src/main.rs)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = run_rmake_build(&dir);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_binary_exists(&dir, "auto_lists");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_project_with_only_rmake_toml() {
        let dir = test_dir("only-rmake-toml");
        std::fs::write(
            dir.join("RMake.toml"),
            "[project]\nname = \"auto_toml\"\nedition = \"2021\"\n\n[[bin]]\nname = \"auto_toml\"\nsources = [\"src/main.rs\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = run_rmake_build(&dir);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_binary_exists(&dir, "auto_toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_missing_build_file() {
        let dir = test_dir("no-build-file");
        let output = run_rmake_build(&dir);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(
                "No RMake build file found. (Looked for: RMakefile, RMakeLists.txt, RMake.toml)"
            ),
            "stderr: {stderr}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runs_rust_test_targets() {
        let dir = test_dir("rust-tests");
        std::fs::write(
            dir.join("RMakefile"),
            "project(test_demo EDITION 2021)\nadd_rust_library(math_lib SOURCES src/math.rs)\nadd_rust_test(math_tests SOURCES tests/math.rs)\ntarget_link_crates(math_tests PRIVATE math_lib)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(
            dir.join("src/math.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("tests/math.rs"),
            "use math_lib::add;\n#[test]\nfn adds_numbers() { assert_eq!(add(2, 3), 5); }\n#[test]\nfn adds_negative_numbers() { assert_eq!(add(-2, -3), -5); }\n",
        )
        .unwrap();

        let no_run = run_rmake_test(&dir, &["--no-run"]);
        assert!(
            no_run.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&no_run.stderr)
        );
        assert_binary_exists(&dir, "math_tests");
        assert!(!String::from_utf8_lossy(&no_run.stdout).contains("running"));

        let filtered = run_rmake_test(&dir, &["--filter", "adds_numbers"]);
        let stdout = String::from_utf8_lossy(&filtered.stdout);
        assert!(
            filtered.status.success(),
            "stderr: {}\nstdout: {stdout}",
            String::from_utf8_lossy(&filtered.stderr)
        );
        assert!(stdout.contains("1 passed"), "stdout: {stdout}");
        assert!(stdout.contains("1 filtered out"), "stdout: {stdout}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_changes_recompile_c_sources() {
        if Command::new("gcc").arg("--version").output().is_err() {
            return;
        }
        let dir = test_dir("c-header-depfile");
        std::fs::write(
            dir.join("RMakefile"),
            "project(c_header_demo EDITION 2021)\nadd_c_library(c_math SOURCES c_src/math_utils.c)\ntarget_include_directories(c_math PRIVATE include)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("c_src")).unwrap();
        std::fs::create_dir_all(dir.join("include")).unwrap();
        std::fs::write(
            dir.join("c_src/math_utils.c"),
            "#include \"value.h\"\nint math_value(void) { return VALUE; }\n",
        )
        .unwrap();
        std::fs::write(dir.join("include/value.h"), "#define VALUE 1\n").unwrap();

        let first = run_rmake_build(&dir);
        assert!(
            first.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&first.stderr)
        );
        assert!(String::from_utf8_lossy(&first.stdout).contains("CC c_src/math_utils.o"));

        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(dir.join("include/value.h"), "#define VALUE 2\n").unwrap();

        let second = run_rmake_build(&dir);
        let stdout = String::from_utf8_lossy(&second.stdout);
        assert!(
            second.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&second.stderr)
        );
        assert!(stdout.contains("CC c_src/math_utils.o"), "stdout: {stdout}");
        assert!(stdout.contains("AR libc_math.a"), "stdout: {stdout}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn propagates_failing_test_exit_code() {
        let dir = test_dir("failing-test");
        std::fs::write(
            dir.join("RMakefile"),
            "project(failing_demo EDITION 2021)\nadd_rust_test(failing_tests SOURCES tests/fail.rs)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(
            dir.join("tests/fail.rs"),
            "#[test]\nfn fails() { assert!(false); }\n",
        )
        .unwrap();

        let output = run_rmake_test(&dir, &[]);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8_lossy(&output.stdout).contains("FAILED"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_creates_rust_c_project() {
        let dir = test_dir("init-rust-c");
        let target = dir.join("scaffolded");
        let output = run_rmake(
            &dir,
            &["init", "--template", "rust-c", target.to_str().unwrap()],
        );
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(target.join("RMakefile").is_file());
        assert!(target.join("c_src/math_utils.c").is_file());
        assert!(target.join("include/math_utils.h").is_file());
        assert!(target.join("src/main.rs").is_file());
        assert!(target.join(".gitignore").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn graph_prints_mermaid_for_nested_workspace() {
        let dir = test_dir("graph-workspace");
        std::fs::write(
            dir.join("RMakefile"),
            "project(graph_demo EDITION 2021)\nadd_subdirectory(core)\nadd_rust_executable(app SOURCES src/main.rs)\ntarget_link_crates(app PRIVATE corelib)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("core/src")).unwrap();
        std::fs::write(
            dir.join("core/RMakefile"),
            "add_rust_library(corelib SOURCES src/lib.rs)\n",
        )
        .unwrap();

        let output = run_rmake(&dir, &["graph"]);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.starts_with("flowchart TD"));
        assert!(stdout.contains("app --> corelib"), "stdout: {stdout}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn why_slow_reads_ninja_log() {
        let dir = test_dir("why-slow");
        std::fs::write(
            dir.join(".ninja_log"),
            "# ninja log v5\n0\t150\t0\tlibslow.rlib\thash\n0\t50\t0\tfast.o\thash\n",
        )
        .unwrap();

        let output = run_rmake(&dir, &["why-slow"]);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("Build profile: 2 steps"),
            "stdout: {stdout}"
        );
        let slow = stdout.find("libslow.rlib").unwrap();
        let fast = stdout.find("fast.o").unwrap();
        assert!(slow < fast, "stdout: {stdout}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_nested_workspace() {
        let dir = test_dir("nested-workspace-build");
        std::fs::write(
            dir.join("RMakefile"),
            "project(workspace_demo EDITION 2021)\nadd_subdirectory(core)\nadd_rust_executable(workspace_demo SOURCES src/main.rs)\ntarget_link_crates(workspace_demo PRIVATE corelib)\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("core/src")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("core/RMakefile"),
            "add_rust_library(corelib SOURCES src/lib.rs)\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("core/src/lib.rs"),
            "pub fn answer() -> i32 { 42 }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/main.rs"),
            "fn main() { println!(\"{}\", corelib::answer()); }\n",
        )
        .unwrap();

        let output = run_rmake_build(&dir);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_binary_exists(&dir, "workspace_demo");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
