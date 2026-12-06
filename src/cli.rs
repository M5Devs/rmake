use crate::error::Result;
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
const VERSION: &str = "0.2.0";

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
  build        Parse the RMakefile, run preflight checks, generate build.ninja and build with ninja
  check        Parse the RMakefile and run preflight checks without invoking ninja
  clean-cache  Wipe the global library artifact cache (~/.rmake/cache by default)
  from-cargo   Convert a Cargo.toml project in the current directory into an RMakefile
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
";

const BUILD_HELP: &str = "\
Parse the RMakefile, run preflight checks, generate build.ninja and build with ninja

Usage: rmake build [OPTIONS]

Options:
  -f, --file <FILE>      [default: auto-discovered]
      --release          Build in release mode (optimized)
      --linker <LINKER>  Use the given linker for executables (e.g. mold or lld)
      --target <TARGET>  Compile for the given target triple (e.g. wasm32-unknown-unknown)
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

const FROM_CARGO_HELP: &str = "\
Convert a Cargo.toml project in the current directory into an RMakefile

Usage: rmake from-cargo [OPTIONS]

Options:
  -o, --output <OUTPUT>  [default: RMakefile]
      --force            Overwrite an existing output file
      --print            Print the generated RMakefile to stdout instead of writing it
  -h, --help             Print help
";

#[derive(Debug)]
pub enum Commands {
    Build {
        file: Option<String>,
        release: bool,
        linker: Option<String>,
        target: Option<String>,
    },
    Check {
        file: Option<String>,
        release: bool,
        linker: Option<String>,
        target: Option<String>,
    },
    CleanCache,
    FromCargo {
        output: String,
        force: bool,
        print: bool,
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
        } => run_build(
            file.as_deref(),
            release,
            linker.as_deref(),
            target.as_deref(),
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
        Commands::CleanCache => run_clean_cache(),
        Commands::FromCargo {
            output,
            force,
            print,
        } => run_from_cargo(&output, force, print),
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
        "clean-cache" => parse_clean_cache(&args[1..]).map(Some),
        "from-cargo" => parse_from_cargo(&args[1..]).map(Some),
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
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-f" | "--file" => file = Some(take_value(args, &mut index, "--file")?),
            "--release" => release = true,
            "--linker" => linker = Some(take_value(args, &mut index, "--linker")?),
            "--target" => target = Some(take_value(args, &mut index, "--target")?),
            "-h" | "--help" => {
                print!("{BUILD_HELP}");
                std::process::exit(0);
            }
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
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "-o" | "--output" => output = take_value(args, &mut index, "--output")?,
            "--force" => force = true,
            "--print" => print = true,
            "-h" | "--help" => {
                print!("{FROM_CARGO_HELP}");
                std::process::exit(0);
            }
            _ if argument.starts_with("--output=") => {
                output = argument["--output=".len()..].to_string()
            }
            other => bail!("unknown option '{other}' for 'from-cargo'\n\n{FROM_CARGO_HELP}"),
        }
        index += 1;
    }
    Ok(Commands::FromCargo {
        output,
        force,
        print,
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

fn run_build(
    file: Option<&str>,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
) -> Result<()> {
    let file = resolve_build_file(file)?;
    let mut rmakefile = parser::parse_file(&file)?;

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

fn run_check(
    file: Option<&str>,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
) -> Result<()> {
    let file = resolve_build_file(file)?;
    let mut rmakefile = parser::parse_file(&file)?;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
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
            } => {
                assert_eq!(file.as_deref(), Some("Build.file"));
                assert!(release);
                assert!(linker.is_none());
                assert_eq!(target.as_deref(), Some("wasm32-unknown-unknown"));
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
            } => {
                assert_eq!(output, "RMakefile.gen");
                assert!(force);
                assert!(print);
            }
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
        assert!(parse_args(&args(&["from-cargo", "--output"])).is_err());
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

    fn assert_binary_exists(directory: &Path, name: &str) {
        let candidates = [directory.join(name), directory.join(format!("{name}.exe"))];
        assert!(
            candidates.iter().any(|path| path.is_file()),
            "missing {name} binary in {}",
            directory.display()
        );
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
}
