use crate::error::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A parsed `project(<name> EDITION <edition>)` declaration.
#[derive(Debug, Clone)]
pub struct Project {
    #[allow(dead_code)]
    pub name: String,
    pub edition: String,
}

/// A single `target_build_script(<target> SOURCES <file>)` declaration.
///
/// The script is compiled for the host platform and executed before the
/// target's Rust sources are compiled. Its Cargo-style directives are applied
/// to that target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildScript {
    pub target: String,
    pub source: String,
}

/// A single `add_rust_executable(<name> SOURCES <files...>)` target.
#[derive(Debug, Clone)]
pub struct RustExecutable {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `add_rust_test(<name> SOURCES <files...>)` target.
///
/// Test targets are compiled with `rustc --test` and produce a standalone
/// test harness binary.
#[derive(Debug, Clone)]
pub struct RustTest {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `add_rust_library(<name> SOURCES <files...>)` target.
///
/// Libraries are compiled as `rlib` crate types by default, or as
/// `proc-macro` when `crate_type` is set accordingly.
#[derive(Debug, Clone)]
pub struct RustLibrary {
    pub name: String,
    pub sources: Vec<String>,
    pub crate_type: String,
}

/// A single `target_link_crates(<target> PRIVATE <dep1> <dep2> ...)` declaration.
#[derive(Debug, Clone, Default)]
pub struct LinkCrates {
    pub target: String,
    pub dependencies: Vec<String>,
}

/// A single `target_build_dependencies(<target> PRIVATE <dep1> <dep2> ...)`
/// declaration.
///
/// Cargo compiles a package's `build.rs` against that package's
/// `[build-dependencies]`. The listed crates are host artifacts: RMake builds
/// them for the host architecture and passes `--extern` to the build script.
#[derive(Debug, Clone, Default)]
pub struct BuildDependencies {
    pub target: String,
    pub dependencies: Vec<String>,
}

/// A single `target_compile_options(<target> PRIVATE <flags...>)` declaration.
///
/// Flags are stored per target and forwarded verbatim to the `rustc`
/// invocation for that target.
#[derive(Debug, Clone, Default)]
pub struct CompileOptions {
    pub target: String,
    pub flags: Vec<String>,
}

/// A single `set_target_linker(<target> <linker_name>)` declaration.
///
/// The linker is stored per target and applied to executable targets when
/// invoking `rustc`.
#[derive(Debug, Clone, Default)]
pub struct TargetLinker {
    pub target: String,
    pub linker: String,
}

/// A single `fetch_crate(<name> VERSION <version>)` declaration.
///
/// Fetches a crate from crates.io and makes it available as a library target
/// that other targets can link to via `target_link_crates`.
#[derive(Debug, Clone)]
pub struct FetchCrate {
    pub name: String,
    pub version: String,
}

/// A git reference requested by `fetch_git`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchReference {
    Tag(String),
    Branch(String),
    Rev(String),
}

/// A `fetch_git(<name> URL "<url>" [TAG|BRANCH|REV <ref>])` declaration.
#[derive(Debug, Clone)]
pub struct FetchGit {
    pub name: String,
    pub url: String,
    pub reference: Option<FetchReference>,
}

/// A `fetch_url(<name> URL "<url>" [SHA256 "<hash>"])` declaration.
#[derive(Debug, Clone)]
pub struct FetchUrl {
    pub name: String,
    pub url: String,
    pub sha256: Option<String>,
}

/// A `fetch_local(<name> PATH "<path>")` declaration.
#[derive(Debug, Clone)]
pub struct FetchLocal {
    pub name: String,
    pub path: String,
}

/// A single `target_crate_name(<target> <crate_name>)` declaration.
///
/// Lets a target use a unique RMake target name while keeping the Rust crate
/// name (and therefore the `--extern` key) expected by dependents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetCrateName {
    pub target: String,
    pub crate_name: String,
}

/// A single `target_edition(<target> EDITION <edition>)` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetEdition {
    pub target: String,
    pub edition: String,
}

/// A single `target_features(<target> PRIVATE <features...>)` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFeatures {
    pub target: String,
    pub features: Vec<String>,
}

/// A single `target_links_name(<target> <links>)` declaration.
///
/// Mirrors Cargo's `package.links`; the value is exported to the target's
/// build script as `CARGO_MANIFEST_LINKS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetLinks {
    pub target: String,
    pub links: String,
}

/// A single `target_env(<target> <NAME> <value>)` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetEnv {
    pub target: String,
    pub name: String,
    pub value: String,
}

/// A single `target_extern_alias(<target> <alias> <dependency>)` declaration.
///
/// Cargo permits renaming a dependency (`foo = { package = "bar" }`). The
/// dependency target is still `bar`, but the source refers to it as `foo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternAlias {
    pub target: String,
    pub alias: String,
    pub dependency: String,
}

/// A single `wasm_bindgen(<target> OUT_DIR <dir>)` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmBindgen {
    pub target: String,
    pub out_dir: String,
}

/// A single `add_c_library(<name> SOURCES <files...>)` declaration.
///
/// C libraries are compiled with `gcc` and archived into `lib<name>.a`.
#[derive(Debug, Clone)]
pub struct CLibrary {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `add_cpp_library(<name> SOURCES <files...>)` declaration.
///
/// C++ libraries are compiled with `g++` and archived into `lib<name>.a`.
#[derive(Debug, Clone)]
pub struct CppLibrary {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `target_include_directories(<target> PRIVATE <dirs...>)` declaration.
///
/// Include directories are stored per target and forwarded as `-I<dir>`
/// flags to the C/C++ compiler and as `-L`/`-l` linking hints to Rust.
#[derive(Debug, Clone, Default)]
pub struct IncludeDirectories {
    pub target: String,
    pub dirs: Vec<String>,
}

/// A single `target_link_system_libraries(<target> PRIVATE <libs...>)` declaration.
///
/// System libraries (e.g. `m`, `pthread`, `dl`) are stored per target and
/// forwarded as `-l<lib>` flags to the linker.
#[derive(Debug, Clone, Default)]
pub struct SystemLibraries {
    pub target: String,
    pub libs: Vec<String>,
}

/// A `find_system_library(...)` declaration.
///
/// The declaration is resolved at project-preparation time with `pkg-config`
/// or a filesystem fallback. Resolved include/link information is consumed by
/// the generator when a target links to this library name.
#[derive(Debug, Clone, Default)]
pub struct SystemLibrary {
    pub name: String,
    pub names: Vec<String>,
    pub pkg_config: Option<String>,
    pub headers: Vec<String>,
    pub required: bool,
    pub include_dirs: Vec<String>,
    pub link_dirs: Vec<String>,
    pub libs: Vec<String>,
    pub compile_flags: Vec<String>,
    pub link_args: Vec<String>,
    pub found: bool,
}

/// The top-level structure of an RMakefile.
#[derive(Debug, Clone, Default)]
pub struct RMakefile {
    pub project: Option<Project>,
    pub executables: Vec<RustExecutable>,
    pub libraries: Vec<RustLibrary>,
    pub tests: Vec<RustTest>,
    pub c_libraries: Vec<CLibrary>,
    pub cpp_libraries: Vec<CppLibrary>,
    pub links: Vec<LinkCrates>,
    pub build_dependencies: Vec<BuildDependencies>,
    pub compile_options: Vec<CompileOptions>,
    pub target_envs: Vec<TargetEnv>,
    pub target_links: Vec<TargetLinks>,
    pub target_linkers: Vec<TargetLinker>,
    pub fetches: Vec<FetchCrate>,
    pub fetch_gits: Vec<FetchGit>,
    pub fetch_urls: Vec<FetchUrl>,
    pub fetch_locals: Vec<FetchLocal>,
    pub include_dirs: Vec<IncludeDirectories>,
    pub system_libs: Vec<SystemLibraries>,
    pub system_libraries: Vec<SystemLibrary>,
    pub subdirectories: Vec<String>,
    pub build_scripts: Vec<BuildScript>,
    pub build_script_outputs: Vec<crate::build_script::BuildScriptOutput>,
    pub target_crate_names: Vec<TargetCrateName>,
    pub target_editions: Vec<TargetEdition>,
    pub target_features: Vec<TargetFeatures>,
    pub extern_aliases: Vec<ExternAlias>,
    pub wasm_bindgens: Vec<WasmBindgen>,
}

/// Host platform predicates understood by `if(...)` blocks.
#[derive(Clone, Copy)]
struct ConditionalHost {
    unix: bool,
    windows: bool,
    linux: bool,
    macos: bool,
}

impl ConditionalHost {
    fn current() -> Self {
        ConditionalHost {
            unix: cfg!(unix),
            windows: cfg!(windows),
            linux: cfg!(target_os = "linux"),
            macos: cfg!(target_os = "macos"),
        }
    }

    fn matches(&self, predicate: &str) -> Option<bool> {
        match predicate.trim().to_ascii_uppercase().as_str() {
            "UNIX" => Some(self.unix),
            "WIN32" | "WINDOWS" => Some(self.windows),
            "LINUX" => Some(self.linux),
            "MACOS" | "APPLE" => Some(self.macos),
            "TRUE" | "ON" | "YES" => Some(true),
            "FALSE" | "OFF" | "NO" => Some(false),
            _ => None,
        }
    }
}

fn evaluate_condition(
    expression: &str,
    host: &ConditionalHost,
    lineno: usize,
) -> Result<bool> {
    let trimmed = expression.trim();
    if let Some(inner) = trimmed.strip_prefix("NOT ") {
        return Ok(!evaluate_condition(inner, host, lineno)?);
    }
    host.matches(trimmed).ok_or_else(|| {
        anyhow!(
            "unknown if() condition '{}' at line {}",
            trimmed,
            lineno
        )
    })
}

/// Resolve `if(<predicate>)` / `else()` / `endif()` blocks for the host.
///
/// Filtered-out lines become empty lines so that line numbers in later
/// diagnostics still match the original file. Predicates are `UNIX`, `WIN32`,
/// `LINUX`, `MACOS`, `TRUE`, `FALSE`, or `NOT <predicate>`.
fn filter_conditionals(content: &str) -> Result<String> {
    struct Frame {
        parent_active: bool,
        taken: bool,
        active: bool,
    }

    let host = ConditionalHost::current();
    let mut output = String::with_capacity(content.len());
    let mut stack: Vec<Frame> = Vec::new();

    for (index, raw_line) in content.lines().enumerate() {
        let lineno = index + 1;
        let line = strip_comment(raw_line).trim();
        let active = stack.last().is_none_or(|frame| frame.active);

        if let Some(inner) = line
            .strip_prefix("if(")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let condition = active && evaluate_condition(inner, &host, lineno)?;
            stack.push(Frame {
                parent_active: active,
                taken: condition,
                active: condition,
            });
            output.push('\n');
            continue;
        }
        if line == "else()" {
            let Some(frame) = stack.last_mut() else {
                bail!("else() without if() at line {lineno}");
            };
            if frame.taken {
                frame.active = false;
            } else {
                frame.active = frame.parent_active;
                frame.taken = true;
            }
            output.push('\n');
            continue;
        }
        if line == "endif()" {
            if stack.pop().is_none() {
                bail!("endif() without if() at line {lineno}");
            }
            output.push('\n');
            continue;
        }
        if active {
            output.push_str(raw_line);
        }
        output.push('\n');
    }

    if !stack.is_empty() {
        bail!("unterminated if() block in RMakefile");
    }
    Ok(output)
}

/// Parse the full contents of an RMakefile into an [`RMakefile`].
///
/// Supported directives:
/// - `project(<name> EDITION <edition>)`
/// - `add_rust_executable(<target_name> SOURCES <files...>)`
/// - `add_rust_library(<target_name> SOURCES <files...>)`
/// - `add_rust_test(<target_name> SOURCES <files...>)`
/// - `add_rust_cdylib(<target_name> SOURCES <files...>)`
/// - `add_c_library(<target_name> SOURCES <files...>)`
/// - `add_cpp_library(<target_name> SOURCES <files...>)`
/// - `target_link_crates(<target> PRIVATE <dep1> <dep2> ...)`
/// - `target_compile_options(<target> PRIVATE <flags...>)`
/// - `set_target_linker(<target> <linker_name>)`
/// - `fetch_crate(<name> VERSION <version>)`
/// - `fetch_git(<name> URL "<url>" [TAG|BRANCH|REV <ref>])`
/// - `fetch_url(<name> URL "<url>" [SHA256 "<hash>"])`
/// - `fetch_local(<name> PATH "<path>")`
/// - `target_include_directories(<target> PRIVATE <dirs...>)`
/// - `target_link_system_libraries(<target> PRIVATE <libs...>)`
/// - `add_subdirectory(<dir>)`
/// - `target_build_script(<target> SOURCES <file>)`
/// - `find_system_library(<NAME> NAMES <names...> [PKG_CONFIG <pkg>] [HEADERS <headers...>] [REQUIRED])`
/// - `if(<predicate>)` / `else()` / `endif()`
///
/// Note: cross-reference validation (e.g. ensuring `target_link_crates`
/// targets exist) is NOT performed here. Call [`validate_references`]
/// after all targets (including fetched crates) have been registered.
pub fn parse(content: &str) -> Result<RMakefile> {
    let filtered = filter_conditionals(content)?;
    let content = filtered.as_str();
    let mut makefile = RMakefile::default();
    for (lineno, raw_line) in content.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let (directive, args) = split_directive(line, lineno + 1)?;
        match directive {
            "project" => {
                if makefile.project.is_some() {
                    bail!("duplicate project() at line {}", lineno + 1);
                }
                makefile.project = Some(parse_project(args, lineno + 1)?);
            }
            "add_rust_executable" => {
                makefile
                    .executables
                    .push(parse_executable(args, lineno + 1)?);
            }
            "add_rust_library" => {
                makefile.libraries.push(parse_library(args, lineno + 1)?);
            }
            "add_rust_test" => {
                makefile.tests.push(parse_test(args, lineno + 1)?);
            }
            "add_rust_cdylib" => {
                let mut library = parse_library(args, lineno + 1)?;
                library.crate_type = "cdylib".to_string();
                makefile.libraries.push(library);
            }
            "add_rust_proc_macro" => {
                let mut library = parse_library(args, lineno + 1)?;
                library.crate_type = "proc-macro".to_string();
                makefile.libraries.push(library);
            }
            "add_c_library" => {
                makefile
                    .c_libraries
                    .push(parse_c_library(args, lineno + 1)?);
            }
            "add_cpp_library" => {
                makefile
                    .cpp_libraries
                    .push(parse_cpp_library(args, lineno + 1)?);
            }
            "target_link_crates" => {
                makefile.links.push(parse_link_crates(args, lineno + 1)?);
            }
            "target_build_dependencies" => {
                makefile
                    .build_dependencies
                    .push(parse_build_dependencies(args, lineno + 1)?);
            }
            "target_compile_options" => {
                makefile
                    .compile_options
                    .push(parse_compile_options(args, lineno + 1)?);
            }
            "set_target_linker" => {
                makefile
                    .target_linkers
                    .push(parse_target_linker(args, lineno + 1)?);
            }
            "fetch_crate" => {
                makefile.fetches.push(parse_fetch_crate(args, lineno + 1)?);
            }
            "fetch_git" => {
                makefile
                    .fetch_gits
                    .push(parse_fetch_git(args, lineno + 1)?);
            }
            "fetch_url" => {
                makefile
                    .fetch_urls
                    .push(parse_fetch_url(args, lineno + 1)?);
            }
            "fetch_local" | "add_local_crate" => {
                makefile
                    .fetch_locals
                    .push(parse_fetch_local(args, lineno + 1)?);
            }
            "target_include_directories" => {
                makefile
                    .include_dirs
                    .push(parse_include_directories(args, lineno + 1)?);
            }
            "target_link_system_libraries" => {
                makefile
                    .system_libs
                    .push(parse_system_libraries(args, lineno + 1)?);
            }
            "add_subdirectory" => {
                makefile
                    .subdirectories
                    .push(parse_subdirectory(args, lineno + 1)?);
            }
            "target_build_script" => {
                makefile
                    .build_scripts
                    .push(parse_target_build_script(args, lineno + 1)?);
            }
            "find_system_library" => {
                makefile
                    .system_libraries
                    .push(parse_find_system_library(args, lineno + 1)?);
            }
            "target_crate_name" => {
                makefile
                    .target_crate_names
                    .push(parse_target_crate_name(args, lineno + 1)?);
            }
            "target_edition" => {
                makefile
                    .target_editions
                    .push(parse_target_edition(args, lineno + 1)?);
            }
            "target_env" => {
                makefile
                    .target_envs
                    .push(parse_target_env(args, lineno + 1)?);
            }
            "target_links_name" => {
                makefile
                    .target_links
                    .push(parse_target_links(args, lineno + 1)?);
            }
            "target_features" => {
                makefile
                    .target_features
                    .push(parse_target_features(args, lineno + 1)?);
            }
            "target_extern_alias" => {
                makefile
                    .extern_aliases
                    .push(parse_extern_alias(args, lineno + 1)?);
            }
            "wasm_bindgen" => {
                makefile
                    .wasm_bindgens
                    .push(parse_wasm_bindgen(args, lineno + 1)?);
            }
            "target_build_output" => {
                makefile
                    .build_script_outputs
                    .push(parse_target_build_output(args, lineno + 1)?);
            }
            unknown => bail!("unknown directive '{unknown}' at line {}", lineno + 1),
        }
    }
    Ok(makefile)
}

/// Read and parse a build file, routing TOML manifests through [`parse_toml`].
///
/// `add_subdirectory` declarations are followed recursively. Every target's
/// source/include paths are prefixed with its directory relative to the root
/// build file, so the merged [`RMakefile`] describes one global DAG.
pub fn parse_file(path: &str) -> Result<RMakefile> {
    let path = Path::new(path);
    let mut visited = HashSet::new();
    parse_file_recursive(path, Path::new(""), &mut visited)
}

/// Rebase already-parsed paths onto `base`, which is typically the directory
/// containing the root build file when RMake is invoked from elsewhere.
pub fn rebase_paths(makefile: &mut RMakefile, base: &Path) {
    prefix_paths(makefile, base);
}

const CHILD_BUILD_FILES: [&str; 5] = [
    "RMakefile",
    "RMakeLists.txt",
    "RMake.toml",
    "rmakefile",
    "rmakelists.txt",
];

fn parse_file_recursive(
    path: &Path,
    prefix: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Result<RMakefile> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| anyhow!("failed to read build file '{}': {error}", path.display()))?;
    if !visited.insert(canonical) {
        bail!("circular add_subdirectory detected at '{}'", path.display());
    }

    let content = std::fs::read_to_string(path)?;
    let mut makefile = if path
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".toml")
    {
        parse_toml(&content)?
    } else {
        parse(&content)?
    };
    prefix_paths(&mut makefile, prefix);

    let subdirectories = std::mem::take(&mut makefile.subdirectories);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for subdirectory in subdirectories {
        let child_dir = parent.join(&subdirectory);
        let child_file = discover_child_build_file(&child_dir)?;
        let child_prefix = if prefix.as_os_str().is_empty() {
            PathBuf::from(&subdirectory)
        } else {
            prefix.join(&subdirectory)
        };
        let child = parse_file_recursive(&child_file, &child_prefix, visited)?;
        merge_makefile(&mut makefile, child)?;
    }
    Ok(makefile)
}

fn discover_child_build_file(directory: &Path) -> Result<PathBuf> {
    for candidate in CHILD_BUILD_FILES {
        let path = directory.join(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!(
        "no build file found in subdirectory '{}' (looked for: {})",
        directory.display(),
        CHILD_BUILD_FILES.join(", ")
    )
}

fn prefix_paths(makefile: &mut RMakefile, prefix: &Path) {
    if prefix.as_os_str().is_empty() {
        return;
    }
    for executable in &mut makefile.executables {
        executable.sources = executable
            .sources
            .iter()
            .map(|source| join_prefix(prefix, source))
            .collect();
    }
    for library in &mut makefile.libraries {
        library.sources = library
            .sources
            .iter()
            .map(|source| join_prefix(prefix, source))
            .collect();
    }
    for test in &mut makefile.tests {
        test.sources = test
            .sources
            .iter()
            .map(|source| join_prefix(prefix, source))
            .collect();
    }
    for library in &mut makefile.c_libraries {
        library.sources = library
            .sources
            .iter()
            .map(|source| join_prefix(prefix, source))
            .collect();
    }
    for library in &mut makefile.cpp_libraries {
        library.sources = library
            .sources
            .iter()
            .map(|source| join_prefix(prefix, source))
            .collect();
    }
    for include in &mut makefile.include_dirs {
        include.dirs = include
            .dirs
            .iter()
            .map(|directory| join_prefix(prefix, directory))
            .collect();
    }
    for build_script in &mut makefile.build_scripts {
        build_script.source = join_prefix(prefix, &build_script.source);
    }
    for fetch in &mut makefile.fetch_locals {
        fetch.path = join_prefix(prefix, &fetch.path);
    }
}

fn join_prefix(prefix: &Path, path: &str) -> String {
    if Path::new(path).is_absolute() {
        return path.to_string();
    }
    let joined = prefix.join(path);
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        if component == std::path::Component::CurDir {
            continue;
        }
        normalized.push(component.as_os_str());
    }
    normalized.display().to_string()
}

fn merge_makefile(root: &mut RMakefile, child: RMakefile) -> Result<()> {
    let mut existing: HashSet<String> = target_names(root).into_iter().collect();
    for name in target_names(&child) {
        if !existing.insert(name.clone()) {
            bail!("duplicate target '{name}' across workspace directories");
        }
    }
    for library in &child.system_libraries {
        if root
            .system_libraries
            .iter()
            .any(|candidate| candidate.name == library.name)
        {
            bail!(
                "duplicate find_system_library declaration '{}'",
                library.name
            );
        }
    }

    if root.project.is_none() {
        root.project = child.project;
    }
    root.executables.extend(child.executables);
    root.libraries.extend(child.libraries);
    root.tests.extend(child.tests);
    root.c_libraries.extend(child.c_libraries);
    root.cpp_libraries.extend(child.cpp_libraries);
    root.links.extend(child.links);
    root.compile_options.extend(child.compile_options);
    root.target_envs.extend(child.target_envs);
    root.target_links.extend(child.target_links);
    root.target_linkers.extend(child.target_linkers);
    root.fetches.extend(child.fetches);
    root.fetch_gits.extend(child.fetch_gits);
    root.fetch_urls.extend(child.fetch_urls);
    root.fetch_locals.extend(child.fetch_locals);
    root.include_dirs.extend(child.include_dirs);
    root.system_libs.extend(child.system_libs);
    root.system_libraries.extend(child.system_libraries);
    root.subdirectories.extend(child.subdirectories);
    root.build_scripts.extend(child.build_scripts);
    Ok(())
}

fn target_names(makefile: &RMakefile) -> Vec<String> {
    makefile
        .executables
        .iter()
        .map(|target| target.name.clone())
        .chain(makefile.libraries.iter().map(|target| target.name.clone()))
        .chain(makefile.tests.iter().map(|target| target.name.clone()))
        .chain(
            makefile
                .c_libraries
                .iter()
                .map(|target| target.name.clone()),
        )
        .chain(
            makefile
                .cpp_libraries
                .iter()
                .map(|target| target.name.clone()),
        )
        .collect()
}

/// Parse an `RMake.toml` manifest into the same [`RMakefile`] model used by
/// the CMake-style parser.
///
/// Supported shape:
///
/// ```toml
/// [project]
/// name = "demo"
/// edition = "2021"
///
/// [[bin]]
/// name = "demo"
/// sources = ["src/main.rs"]
///
/// [[lib]]
/// name = "math"
/// sources = ["src/math.rs"]
///
/// [dependencies]
/// itoa = "1"
/// ```
pub fn parse_toml(content: &str) -> Result<RMakefile> {
    let value = crate::toml::from_str(content)
        .map_err(|error| anyhow!("failed to parse RMake.toml: {error}"))?;
    let root = value
        .as_table()
        .ok_or_else(|| anyhow!("RMake.toml must contain a table"))?;
    let project = root.get("project").and_then(crate::toml::Value::as_table);
    let workspace = root.get("workspace").and_then(crate::toml::Value::as_table);
    if project.is_none() && workspace.is_none() {
        bail!("RMake.toml is missing a [project] table");
    }
    let project_name = match project {
        Some(project) => project
            .get("name")
            .and_then(crate::toml::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| anyhow!("[project] is missing a name"))?
            .to_string(),
        None => "workspace".to_string(),
    };
    let edition = match project.and_then(|project| project.get("edition")) {
        Some(crate::toml::Value::String(edition)) if !edition.trim().is_empty() => edition.clone(),
        Some(crate::toml::Value::Integer(edition)) => edition.to_string(),
        _ => "2021".to_string(),
    };
    let project_build = project.and_then(|project| {
        project
            .get("build")
            .and_then(crate::toml::Value::as_str)
            .map(str::to_string)
    });

    let mut makefile = RMakefile {
        project: project.map(|_| Project {
            name: project_name.clone(),
            edition,
        }),
        ..RMakefile::default()
    };

    let project_features = feature_names(project.and_then(|project| project.get("features")))
        .or_else(|| feature_names(root.get("features")))
        .unwrap_or_default();

    if let Some(workspace) = workspace {
        if let Some(members) = sources_from(workspace.get("members")) {
            makefile.subdirectories.extend(members);
        }
    }

    if let Some(bins) = root.get("bin").and_then(crate::toml::Value::as_array) {
        for (index, bin) in bins.iter().enumerate() {
            let table = bin
                .as_table()
                .ok_or_else(|| anyhow!("[[bin]] entry {} must be a table", index + 1))?;
            let name = table
                .get("name")
                .and_then(crate::toml::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| project_name.replace('-', "_"));
            let sources = sources_from(table.get("sources"))
                .unwrap_or_else(|| vec!["src/main.rs".to_string()]);
            let build_script = build_script_source(table, project_build.as_deref());
            if let Some(source) = build_script {
                makefile.build_scripts.push(BuildScript {
                    target: name.clone(),
                    source,
                });
            }
            if let Some(features) = feature_names(table.get("features")) {
                makefile.target_features.push(TargetFeatures {
                    target: name.clone(),
                    features,
                });
            }
            if let Some(links) = table.get("links").and_then(crate::toml::Value::as_str) {
                makefile.target_links.push(TargetLinks {
                    target: name.clone(),
                    links: links.to_string(),
                });
            }
            makefile.executables.push(RustExecutable { name, sources });
        }
    }

    if let Some(libs) = root.get("lib").and_then(crate::toml::Value::as_array) {
        for (index, library) in libs.iter().enumerate() {
            let table = library
                .as_table()
                .ok_or_else(|| anyhow!("[[lib]] entry {} must be a table", index + 1))?;
            let name = table
                .get("name")
                .and_then(crate::toml::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}_lib", project_name.replace('-', "_")));
            let sources = sources_from(table.get("sources"))
                .unwrap_or_else(|| vec!["src/lib.rs".to_string()]);
            let crate_type = table
                .get("crate-type")
                .or_else(|| table.get("crate_type"))
                .and_then(crate::toml::Value::as_str)
                .unwrap_or("rlib")
                .to_string();
            let build_script = build_script_source(table, project_build.as_deref());
            if let Some(source) = build_script {
                makefile.build_scripts.push(BuildScript {
                    target: name.clone(),
                    source,
                });
            }
            if let Some(features) = feature_names(table.get("features")) {
                makefile.target_features.push(TargetFeatures {
                    target: name.clone(),
                    features,
                });
            }
            if let Some(links) = table.get("links").and_then(crate::toml::Value::as_str) {
                makefile.target_links.push(TargetLinks {
                    target: name.clone(),
                    links: links.to_string(),
                });
            }
            makefile.libraries.push(RustLibrary {
                name,
                sources,
                crate_type,
            });
        }
    }

    if let Some(tests) = root.get("test").and_then(crate::toml::Value::as_array) {
        for (index, test) in tests.iter().enumerate() {
            let table = test
                .as_table()
                .ok_or_else(|| anyhow!("[[test]] entry {} must be a table", index + 1))?;
            let name = table
                .get("name")
                .and_then(crate::toml::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}_test", project_name.replace('-', "_")));
            let sources = sources_from(table.get("sources"))
                .unwrap_or_else(|| vec![format!("tests/{name}.rs")]);
            let build_script = build_script_source(table, project_build.as_deref());
            if let Some(source) = build_script {
                makefile.build_scripts.push(BuildScript {
                    target: name.clone(),
                    source,
                });
            }
            if let Some(features) = feature_names(table.get("features")) {
                makefile.target_features.push(TargetFeatures {
                    target: name.clone(),
                    features,
                });
            }
            if let Some(links) = table.get("links").and_then(crate::toml::Value::as_str) {
                makefile.target_links.push(TargetLinks {
                    target: name.clone(),
                    links: links.to_string(),
                });
            }
            makefile.tests.push(RustTest { name, sources });
        }
    }

    if !project_features.is_empty() {
        let targets: Vec<String> = makefile
            .executables
            .iter()
            .map(|target| target.name.clone())
            .chain(makefile.libraries.iter().map(|target| target.name.clone()))
            .chain(makefile.tests.iter().map(|target| target.name.clone()))
            .collect();
        for target in targets {
            let configured = makefile
                .target_features
                .iter_mut()
                .find(|configured| configured.target == target);
            match configured {
                Some(configured) => {
                    for feature in &project_features {
                        if !configured.features.contains(feature) {
                            configured.features.push(feature.clone());
                        }
                    }
                }
                None => makefile.target_features.push(TargetFeatures {
                    target,
                    features: project_features.clone(),
                }),
            }
        }
    }

    if makefile.executables.is_empty()
        && makefile.libraries.is_empty()
        && makefile.tests.is_empty()
        && makefile.subdirectories.is_empty()
    {
        bail!("RMake.toml defines no [[bin]], [[lib]], [[test]], or workspace members");
    }

    let mut dependencies = Vec::new();
    if let Some(table) = root
        .get("dependencies")
        .and_then(crate::toml::Value::as_table)
    {
        for (name, value) in table {
            let version = dependency_version(name, value)?;
            makefile.fetches.push(FetchCrate {
                name: name.clone(),
                version,
            });
            dependencies.push(name.replace('-', "_"));
        }
    }

    if !dependencies.is_empty() {
        let targets: Vec<String> = makefile
            .executables
            .iter()
            .map(|executable| executable.name.clone())
            .chain(
                makefile
                    .libraries
                    .iter()
                    .map(|library| library.name.clone()),
            )
            .chain(makefile.tests.iter().map(|test| test.name.clone()))
            .collect();
        for target in targets {
            makefile.links.push(LinkCrates {
                target,
                dependencies: dependencies.clone(),
            });
        }
    }

    Ok(makefile)
}

fn feature_names(value: Option<&crate::toml::Value>) -> Option<Vec<String>> {
    let values = value?.as_array()?;
    let names: Vec<String> = values
        .iter()
        .filter_map(crate::toml::Value::as_str)
        .map(str::to_string)
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

fn sources_from(value: Option<&crate::toml::Value>) -> Option<Vec<String>> {
    match value {
        Some(crate::toml::Value::String(source)) => Some(vec![source.clone()]),
        Some(crate::toml::Value::Array(values)) => {
            let sources: Vec<String> = values
                .iter()
                .filter_map(crate::toml::Value::as_str)
                .map(str::to_string)
                .collect();
            if sources.is_empty() {
                None
            } else {
                Some(sources)
            }
        }
        _ => None,
    }
}

fn build_script_source(
    table: &crate::toml::Table,
    project_build: Option<&str>,
) -> Option<String> {
    table
        .get("build")
        .and_then(crate::toml::Value::as_str)
        .filter(|source| !source.trim().is_empty())
        .map(str::to_string)
        .or_else(|| project_build.map(str::to_string))
}

fn dependency_version(name: &str, value: &crate::toml::Value) -> Result<String> {
    match value {
        crate::toml::Value::String(version) if !version.trim().is_empty() => Ok(version.clone()),
        crate::toml::Value::Table(table) => table
            .get("version")
            .and_then(crate::toml::Value::as_str)
            .filter(|version| !version.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| anyhow!("dependency `{name}` in RMake.toml must specify a `version`")),
        _ => bail!(
            "dependency `{name}` in RMake.toml must be a version string or a table with `version`"
        ),
    }
}

/// Remove a trailing `#` comment from a line.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) if ch == '\\' => escaped = true,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return &line[..index],
            None => {}
        }
    }
    line
}

/// Split `NAME ( args )` into the directive name and the argument string.
fn split_directive(line: &str, lineno: usize) -> Result<(&str, &str)> {
    let open = line
        .find('(')
        .ok_or_else(|| anyhow!("expected '(' in directive at line {lineno}"))?;
    let close = line
        .rfind(')')
        .ok_or_else(|| anyhow!("expected ')' in directive at line {lineno}"))?;
    if close < open {
        bail!("malformed directive at line {lineno}");
    }
    let name = line[..open].trim();
    let args = line[open + 1..close].trim();
    Ok((name, args))
}

/// Parse the arguments of a `project(...)` directive.
fn parse_project(args: &str, lineno: usize) -> Result<Project> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "EDITION" {
        bail!("expected 'project(<name> EDITION <edition>)' at line {lineno}");
    }
    Ok(Project {
        name: tokens[0].to_string(),
        edition: tokens[2].to_string(),
    })
}

/// Parse the arguments of an `add_rust_executable(...)` directive.
fn parse_executable(args: &str, lineno: usize) -> Result<RustExecutable> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow!("expected SOURCES in add_rust_executable at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!(
            "no sources listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(RustExecutable {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of an `add_rust_test(...)` directive.
fn parse_test(args: &str, lineno: usize) -> Result<RustTest> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow!("expected SOURCES in add_rust_test at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!(
            "no sources listed for test '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(RustTest {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of an `add_rust_library(...)` directive.
fn parse_library(args: &str, lineno: usize) -> Result<RustLibrary> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow!("expected SOURCES in add_rust_library at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!(
            "no sources listed for library '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(RustLibrary {
        name: tokens[0].to_string(),
        sources,
        crate_type: "rlib".to_string(),
    })
}

/// Parse the arguments of a `target_link_crates(...)` directive.
fn parse_link_crates(args: &str, lineno: usize) -> Result<LinkCrates> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <dep1> <dep2> ...' at line {lineno}");
    }
    let dependencies: Vec<String> = tokens[2..].iter().map(|token| token.to_string()).collect();
    if dependencies.is_empty() {
        bail!(
            "no dependencies listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(LinkCrates {
        target: tokens[0].to_string(),
        dependencies,
    })
}

fn parse_build_dependencies(args: &str, lineno: usize) -> Result<BuildDependencies> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <dep1> <dep2> ...' at line {lineno}");
    }
    Ok(BuildDependencies {
        target: tokens[0].to_string(),
        dependencies: tokens[2..].iter().map(|token| token.to_string()).collect(),
    })
}

fn parse_target_links(args: &str, lineno: usize) -> Result<TargetLinks> {
    let tokens = split_quoted(args);
    if tokens.len() != 2 {
        bail!("expected '<target> <links>' at line {lineno}");
    }
    Ok(TargetLinks {
        target: unquote(&tokens[0]).to_string(),
        links: unquote(&tokens[1]).to_string(),
    })
}

fn parse_target_env(args: &str, lineno: usize) -> Result<TargetEnv> {
    let tokens = split_quoted(args);
    if tokens.len() != 3 {
        bail!("expected '<target> <NAME> <value>' at line {lineno}");
    }
    Ok(TargetEnv {
        target: tokens[0].clone(),
        name: tokens[1].clone(),
        value: tokens[2].clone(),
    })
}

/// Parse the arguments of a `target_compile_options(...)` directive.
fn parse_compile_options(args: &str, lineno: usize) -> Result<CompileOptions> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <flags...>' at line {lineno}");
    }
    let flags: Vec<String> = tokens[2..].iter().map(|token| unquote(token).to_string()).collect();
    if flags.is_empty() {
        bail!(
            "no compile flags listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(CompileOptions {
        target: tokens[0].to_string(),
        flags,
    })
}

/// Parse the arguments of a `set_target_linker(...)` directive.
fn parse_target_linker(args: &str, lineno: usize) -> Result<TargetLinker> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 2 {
        bail!("expected '<target> <linker_name>' at line {lineno}");
    }
    Ok(TargetLinker {
        target: tokens[0].to_string(),
        linker: tokens[1].to_string(),
    })
}

/// Parse the arguments of a `fetch_crate(...)` directive.
fn parse_fetch_crate(args: &str, lineno: usize) -> Result<FetchCrate> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "VERSION" {
        bail!("expected '<name> VERSION <version>' at line {lineno}");
    }
    let version = unquote(tokens[2]);
    if version.is_empty() {
        bail!("empty version for crate '{}' at line {lineno}", tokens[0]);
    }
    Ok(FetchCrate {
        name: unquote(tokens[0]).to_string(),
        version: version.to_string(),
    })
}

/// Parse the arguments of a `fetch_git(...)` directive.
fn parse_fetch_git(args: &str, lineno: usize) -> Result<FetchGit> {
    let tokens = split_quoted(args);
    if tokens.len() < 3 || tokens[1] != "URL" {
        bail!("expected '<name> URL \"<url>\" [TAG|BRANCH|REV <ref>]' at line {lineno}");
    }
    let name = unquote(&tokens[0]).to_string();
    let url = unquote(&tokens[2]).to_string();
    if name.is_empty() || url.is_empty() {
        bail!("fetch_git requires a non-empty name and URL at line {lineno}");
    }
    let mut reference = None;
    let mut index = 3;
    while index < tokens.len() {
        let kind = tokens[index].as_str();
        let value = tokens.get(index + 1).map(|token| unquote(token)).unwrap_or("");
        if value.is_empty() {
            bail!("fetch_git {kind} requires a value at line {lineno}");
        }
        if reference.is_some() {
            bail!("fetch_git accepts only one of TAG, BRANCH, or REV at line {lineno}");
        }
        reference = Some(match kind {
            "TAG" => FetchReference::Tag(value.to_string()),
            "BRANCH" => FetchReference::Branch(value.to_string()),
            "REV" => FetchReference::Rev(value.to_string()),
            other => bail!("unknown fetch_git option '{other}' at line {lineno}"),
        });
        index += 2;
    }
    Ok(FetchGit {
        name,
        url,
        reference,
    })
}

/// Parse the arguments of a `fetch_url(...)` directive.
fn parse_fetch_url(args: &str, lineno: usize) -> Result<FetchUrl> {
    let tokens = split_quoted(args);
    if tokens.len() < 3 || tokens[1] != "URL" {
        bail!("expected '<name> URL \"<url>\" [SHA256 \"<hash>\"]' at line {lineno}");
    }
    let name = unquote(&tokens[0]).to_string();
    let url = unquote(&tokens[2]).to_string();
    if name.is_empty() || url.is_empty() {
        bail!("fetch_url requires a non-empty name and URL at line {lineno}");
    }
    let mut sha256 = None;
    let mut index = 3;
    while index < tokens.len() {
        match tokens[index].as_str() {
            "SHA256" => {
                let value = tokens.get(index + 1).map(|token| unquote(token)).unwrap_or("");
                if value.is_empty() {
                    bail!("fetch_url SHA256 requires a value at line {lineno}");
                }
                sha256 = Some(value.to_ascii_lowercase());
                index += 2;
            }
            other => bail!("unknown fetch_url option '{other}' at line {lineno}"),
        }
    }
    Ok(FetchUrl { name, url, sha256 })
}

/// Parse the arguments of a `fetch_local(...)` / `add_local_crate(...)` directive.
fn parse_fetch_local(args: &str, lineno: usize) -> Result<FetchLocal> {
    let tokens = split_quoted(args);
    if tokens.len() != 3 || tokens[1] != "PATH" {
        bail!("expected '<name> PATH \"<path>\"' at line {lineno}");
    }
    let name = unquote(&tokens[0]).to_string();
    let path = unquote(&tokens[2]).to_string();
    if name.is_empty() || path.is_empty() {
        bail!("fetch_local requires a non-empty name and path at line {lineno}");
    }
    Ok(FetchLocal { name, path })
}

/// Strip one pair of matching single or double quotes from a token.
/// Split directive arguments on whitespace while preserving quoted values.
fn split_quoted(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote = None;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            current.push(ch);
            started = true;
            escaped = false;
            continue;
        }
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) if ch == '\\' => escaped = true,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                started = true;
            }
            None if ch.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started {
        tokens.push(current);
    }
    tokens
}

fn unquote(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &token[1..token.len() - 1];
        }
    }
    token
}

/// Parse the arguments of an `add_c_library(...)` directive.
fn parse_c_library(args: &str, lineno: usize) -> Result<CLibrary> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow!("expected SOURCES in add_c_library at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!(
            "no sources listed for C library '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(CLibrary {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of an `add_cpp_library(...)` directive.
fn parse_cpp_library(args: &str, lineno: usize) -> Result<CppLibrary> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow!("expected SOURCES in add_cpp_library at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!(
            "no sources listed for C++ library '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(CppLibrary {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of a `target_include_directories(...)` directive.
fn parse_include_directories(args: &str, lineno: usize) -> Result<IncludeDirectories> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <dirs...>' at line {lineno}");
    }
    let dirs: Vec<String> = tokens[2..].iter().map(|token| token.to_string()).collect();
    if dirs.is_empty() {
        bail!(
            "no include directories listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(IncludeDirectories {
        target: tokens[0].to_string(),
        dirs,
    })
}

/// Parse the arguments of a `target_link_system_libraries(...)` directive.
fn parse_system_libraries(args: &str, lineno: usize) -> Result<SystemLibraries> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <libs...>' at line {lineno}");
    }
    let libs: Vec<String> = tokens[2..].iter().map(|token| token.to_string()).collect();
    if libs.is_empty() {
        bail!(
            "no system libraries listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(SystemLibraries {
        target: tokens[0].to_string(),
        libs,
    })
}

fn parse_subdirectory(args: &str, lineno: usize) -> Result<String> {
    let directory = unquote(args.trim());
    if directory.is_empty() {
        bail!("expected add_subdirectory(<dir>) at line {lineno}");
    }
    Ok(directory.to_string())
}

/// Parse the arguments of a `target_build_script(...)` directive.
fn parse_target_build_script(args: &str, lineno: usize) -> Result<BuildScript> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "SOURCES" {
        bail!("expected '<target> SOURCES <file>' at line {lineno}");
    }
    let target = unquote(tokens[0]);
    let source = unquote(tokens[2]);
    if target.is_empty() || source.is_empty() {
        bail!("target_build_script requires a target and source at line {lineno}");
    }
    Ok(BuildScript {
        target: target.to_string(),
        source: source.to_string(),
    })
}

fn parse_target_crate_name(args: &str, lineno: usize) -> Result<TargetCrateName> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 2 {
        bail!("expected '<target> <crate_name>' at line {lineno}");
    }
    Ok(TargetCrateName {
        target: unquote(tokens[0]).to_string(),
        crate_name: unquote(tokens[1]).to_string(),
    })
}

fn parse_target_edition(args: &str, lineno: usize) -> Result<TargetEdition> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "EDITION" {
        bail!("expected '<target> EDITION <edition>' at line {lineno}");
    }
    Ok(TargetEdition {
        target: unquote(tokens[0]).to_string(),
        edition: unquote(tokens[2]).to_string(),
    })
}

fn parse_target_features(args: &str, lineno: usize) -> Result<TargetFeatures> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <features...>' at line {lineno}");
    }
    let features = tokens[2..]
        .iter()
        .map(|token| unquote(token).to_string())
        .collect();
    Ok(TargetFeatures {
        target: unquote(tokens[0]).to_string(),
        features,
    })
}

fn parse_extern_alias(args: &str, lineno: usize) -> Result<ExternAlias> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 {
        bail!("expected '<target> <alias> <dependency>' at line {lineno}");
    }
    Ok(ExternAlias {
        target: unquote(tokens[0]).to_string(),
        alias: unquote(tokens[1]).to_string(),
        dependency: unquote(tokens[2]).to_string(),
    })
}

fn parse_wasm_bindgen(args: &str, lineno: usize) -> Result<WasmBindgen> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "OUT_DIR" {
        bail!("expected '<target> OUT_DIR <dir>' at line {lineno}");
    }
    Ok(WasmBindgen {
        target: unquote(tokens[0]).to_string(),
        out_dir: unquote(tokens[2]).to_string(),
    })
}

fn parse_target_build_output(
    args: &str,
    lineno: usize,
) -> Result<crate::build_script::BuildScriptOutput> {
    let tokens = split_quoted(args);
    let Some(target) = tokens.first() else {
        bail!("expected target_build_output(<target> ...) at line {lineno}");
    };
    let mut output = crate::build_script::BuildScriptOutput {
        target: unquote(target).to_string(),
        ..crate::build_script::BuildScriptOutput::default()
    };
    let mut index = 1;
    while index < tokens.len() {
        match tokens[index].as_str() {
            "OUT_DIR" => {
                index += 1;
                let Some(value) = tokens.get(index) else {
                    bail!("OUT_DIR requires a path at line {lineno}");
                };
                output.out_dir = unquote(value).to_string();
            }
            "ENV" => {
                if index + 2 >= tokens.len() {
                    bail!("ENV requires a name and value at line {lineno}");
                }
                output.env.push((
                    unquote(&tokens[index + 1]).to_string(),
                    unquote(&tokens[index + 2]).to_string(),
                ));
                index += 2;
            }
            "CFG" => {
                index += 1;
                let Some(value) = tokens.get(index) else {
                    bail!("CFG requires a value at line {lineno}");
                };
                output.cfgs.push(unquote(value).to_string());
            }
            "LINK_ARG" => {
                index += 1;
                let Some(value) = tokens.get(index) else {
                    bail!("LINK_ARG requires a value at line {lineno}");
                };
                output.link_args.push(unquote(value).to_string());
            }
            "LINK_LIB" => {
                index += 1;
                let Some(value) = tokens.get(index) else {
                    bail!("LINK_LIB requires a value at line {lineno}");
                };
                output.link_libs.push(unquote(value).to_string());
            }
            "LINK_SEARCH" => {
                index += 1;
                let Some(value) = tokens.get(index) else {
                    bail!("LINK_SEARCH requires a path at line {lineno}");
                };
                output.link_search.push(unquote(value).to_string());
            }
            other => bail!("unknown target_build_output field '{other}' at line {lineno}"),
        }
        index += 1;
    }
    Ok(output)
}

fn parse_find_system_library(args: &str, lineno: usize) -> Result<SystemLibrary> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let Some(name) = tokens.first() else {
        bail!("expected find_system_library(<NAME> NAMES <names...>) at line {lineno}");
    };
    let mut library = SystemLibrary {
        name: unquote(name).to_string(),
        ..SystemLibrary::default()
    };
    if library.name.is_empty() {
        bail!("empty system library name at line {lineno}");
    }

    let mut index = 1;
    while index < tokens.len() {
        match tokens[index] {
            "NAMES" => {
                index += 1;
                while index < tokens.len() && !is_system_library_keyword(tokens[index]) {
                    library.names.push(unquote(tokens[index]).to_string());
                    index += 1;
                }
            }
            "PKG_CONFIG" => {
                index += 1;
                let Some(package) = tokens.get(index) else {
                    bail!("PKG_CONFIG requires a package name at line {lineno}");
                };
                library.pkg_config = Some(unquote(package).to_string());
                index += 1;
            }
            "HEADERS" => {
                index += 1;
                while index < tokens.len() && !is_system_library_keyword(tokens[index]) {
                    library.headers.push(unquote(tokens[index]).to_string());
                    index += 1;
                }
            }
            "REQUIRED" => {
                library.required = true;
                index += 1;
            }
            other => bail!(
                "unknown find_system_library option '{}' at line {lineno}",
                other
            ),
        }
    }

    if library.names.is_empty() {
        bail!(
            "find_system_library '{}' requires NAMES at line {lineno}",
            library.name
        );
    }
    Ok(library)
}

fn is_system_library_keyword(token: &str) -> bool {
    matches!(token, "NAMES" | "PKG_CONFIG" | "HEADERS" | "REQUIRED")
}

/// Resolve every `find_system_library` declaration.
///
/// Resolution uses `pkg-config` first and then scans standard include/library
/// directories. Required-but-missing libraries are reported later by
/// [`ensure_required_system_libraries`], which runs as part of preflight.
pub fn resolve_system_libraries(makefile: &mut RMakefile) -> Result<()> {
    for library in &mut makefile.system_libraries {
        resolve_system_library(library);
    }
    Ok(())
}

fn resolve_system_library(library: &mut SystemLibrary) {
    library.include_dirs.clear();
    library.link_dirs.clear();
    library.libs.clear();
    library.compile_flags.clear();
    library.link_args.clear();
    library.found = false;

    if let Some(package) = library.pkg_config.clone() {
        if resolve_with_pkg_config(library, &package) {
            return;
        }
    }
    resolve_from_filesystem(library);
}

fn resolve_with_pkg_config(library: &mut SystemLibrary, package: &str) -> bool {
    let output = match Command::new("pkg-config")
        .arg("--cflags")
        .arg("--libs")
        .arg(package)
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let tokens: Vec<&str> = stdout.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }

    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        if token == "-I" || token == "-L" || token == "-l" {
            let Some(value) = tokens.get(index + 1) else {
                break;
            };
            match token {
                "-I" => library.include_dirs.push((*value).to_string()),
                "-L" => library.link_dirs.push((*value).to_string()),
                "-l" => library.libs.push((*value).to_string()),
                _ => {}
            }
            index += 2;
            continue;
        }
        if let Some(value) = token.strip_prefix("-I") {
            library.include_dirs.push(value.to_string());
        } else if let Some(value) = token.strip_prefix("-L") {
            library.link_dirs.push(value.to_string());
        } else if let Some(value) = token.strip_prefix("-l") {
            library.libs.push(value.to_string());
        } else if token.starts_with("-Wl,") || token == "-pthread" {
            library.link_args.push(token.to_string());
            library.compile_flags.push(token.to_string());
        } else {
            library.compile_flags.push(token.to_string());
        }
        index += 1;
    }

    dedup(&mut library.include_dirs);
    dedup(&mut library.link_dirs);
    dedup(&mut library.libs);
    dedup(&mut library.compile_flags);
    dedup(&mut library.link_args);
    library.found = !library.libs.is_empty() || !library.link_args.is_empty();
    library.found
}

fn resolve_from_filesystem(library: &mut SystemLibrary) {
    let names = if library.names.is_empty() {
        vec![library.name.clone()]
    } else {
        library.names.clone()
    };
    let include_dirs = standard_include_dirs();
    let lib_dirs = standard_library_dirs();

    let mut found_include_dirs = Vec::new();
    for header in &library.headers {
        let Some(directory) = include_dirs
            .iter()
            .find(|directory| directory.join(header).is_file())
        else {
            return;
        };
        found_include_dirs.push(directory.display().to_string());
    }

    let mut found_libs = Vec::new();
    let mut found_link_dirs = Vec::new();
    for name in &names {
        if let Some((directory, link_name)) = find_library_file(&lib_dirs, name) {
            found_libs.push(link_name);
            found_link_dirs.push(directory.display().to_string());
        }
    }
    if found_libs.is_empty() {
        return;
    }

    dedup(&mut found_include_dirs);
    dedup(&mut found_link_dirs);
    dedup(&mut found_libs);
    library.include_dirs = found_include_dirs;
    library.link_dirs = found_link_dirs;
    library.libs = found_libs;
    library.found = true;
}

fn find_library_file(directories: &[PathBuf], name: &str) -> Option<(PathBuf, String)> {
    let candidates = [
        format!("lib{name}.so"),
        format!("lib{name}.dylib"),
        format!("lib{name}.a"),
        format!("{name}.lib"),
    ];
    for directory in directories {
        for candidate in &candidates {
            if directory.join(candidate).is_file() {
                return Some((directory.clone(), name.to_string()));
            }
        }
    }
    None
}

fn standard_include_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/local/include"),
        PathBuf::from("/usr/include"),
        PathBuf::from("/opt/homebrew/include"),
        PathBuf::from("/opt/local/include"),
        PathBuf::from("/usr/include/x86_64-linux-gnu"),
        PathBuf::from("/usr/include/aarch64-linux-gnu"),
    ];
    add_env_paths(&mut dirs, "CPATH");
    dedup_paths(&mut dirs);
    dirs
}

fn standard_library_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/usr/local/lib64"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/usr/lib64"),
        PathBuf::from("/opt/homebrew/lib"),
        PathBuf::from("/opt/local/lib"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu"),
        PathBuf::from("/usr/lib/aarch64-linux-gnu"),
        PathBuf::from("/lib"),
        PathBuf::from("/lib64"),
    ];
    add_env_paths(&mut dirs, "LIBRARY_PATH");
    dedup_paths(&mut dirs);
    dirs
}

fn add_env_paths(paths: &mut Vec<PathBuf>, variable: &str) {
    if let Ok(value) = std::env::var(variable) {
        paths.extend(std::env::split_paths(&value));
    }
}

fn dedup(values: &mut Vec<String>) {
    values.sort();
    values.dedup();
}

fn dedup_paths(paths: &mut Vec<PathBuf>) {
    paths.sort();
    paths.dedup();
}

/// Fail with an actionable diagnostic when a `REQUIRED` system library was
/// not resolved.
pub fn ensure_required_system_libraries(makefile: &RMakefile) -> Result<()> {
    for library in &makefile.system_libraries {
        if !library.required || library.found {
            continue;
        }
        let names = library.names.join(", ");
        let pkg = library
            .pkg_config
            .as_deref()
            .map(|package| format!("pkg-config '{package}'"))
            .unwrap_or_else(|| "pkg-config (not requested)".to_string());
        bail!(
            "required system library '{}' was not found.\n\
             Looked for names: {names}\n\
             Tried: {pkg}\n\
             Installation hints:\n\
             \x20 Debian/Ubuntu: sudo apt install lib{}-dev\n\
             \x20 macOS:         brew install {}\n\
             \x20 Fedora:        sudo dnf install {}-devel",
            library.name,
            library.name,
            library.name,
            library.name
        );
    }
    Ok(())
}

/// Ensure every link target and dependency refers to a declared target.
///
/// `extra_targets` are additional valid target names (e.g. fetched crates or
/// pre-built external crates) that are not yet in the makefile's declared
/// lists. Dependencies in `target_link_crates` may reference external crates
/// that are not declared as targets (e.g. pre-built `.rlib` files); only the
/// link `target` itself must be a declared target.
pub fn validate_references(makefile: &RMakefile, extra_targets: &[&str]) -> Result<()> {
    let targets: HashSet<&str> = makefile
        .executables
        .iter()
        .map(|e| e.name.as_str())
        .chain(makefile.libraries.iter().map(|l| l.name.as_str()))
        .chain(makefile.tests.iter().map(|t| t.name.as_str()))
        .chain(makefile.c_libraries.iter().map(|l| l.name.as_str()))
        .chain(makefile.cpp_libraries.iter().map(|l| l.name.as_str()))
        .chain(makefile.fetches.iter().map(|f| f.name.as_str()))
        .chain(extra_targets.iter().copied())
        .collect();
    for link in &makefile.links {
        if !targets.contains(link.target.as_str()) {
            bail!(
                "target_link_crates references unknown target '{}'",
                link.target
            );
        }
        // Dependencies may be external crates (pre-built .rlib files) that
        // are not declared as targets; they are resolved by --extern flags.
    }
    for options in &makefile.compile_options {
        if !targets.contains(options.target.as_str()) {
            bail!(
                "target_compile_options references unknown target '{}'",
                options.target
            );
        }
    }
    for linker in &makefile.target_linkers {
        if !targets.contains(linker.target.as_str()) {
            bail!(
                "set_target_linker references unknown target '{}'",
                linker.target
            );
        }
    }
    for inc in &makefile.include_dirs {
        if !targets.contains(inc.target.as_str()) {
            bail!(
                "target_include_directories references unknown target '{}'",
                inc.target
            );
        }
    }
    for sys in &makefile.system_libs {
        if !targets.contains(sys.target.as_str()) {
            bail!(
                "target_link_system_libraries references unknown target '{}'",
                sys.target
            );
        }
    }
    let mut build_targets: HashSet<&str> = HashSet::new();
    for build_script in &makefile.build_scripts {
        if !targets.contains(build_script.target.as_str()) {
            bail!(
                "target_build_script references unknown target '{}'",
                build_script.target
            );
        }
        if !build_targets.insert(build_script.target.as_str()) {
            bail!(
                "duplicate target_build_script declaration for target '{}'",
                build_script.target
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_empty_quoted_env_values() {
        // Cargo exports `CARGO_PKG_VERSION_PRE` even when it is empty, and
        // build scripts `unwrap()` it, so `""` must survive parsing.
        let content = "\
project(demo EDITION 2021)
target_env(demo CARGO_PKG_VERSION_PRE \"\")
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.target_envs.len(), 1);
        assert_eq!(makefile.target_envs[0].name, "CARGO_PKG_VERSION_PRE");
        assert_eq!(makefile.target_envs[0].value, "");
    }

    #[test]
    fn parse_hello_makefile() {
        let content = "\
project(hello EDITION 2021)
add_rust_executable(hello SOURCES src/main.rs)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.project.as_ref().unwrap().name, "hello");
        assert_eq!(makefile.project.as_ref().unwrap().edition, "2021");
        assert_eq!(makefile.executables.len(), 1);
        assert_eq!(makefile.executables[0].name, "hello");
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
    }

    #[test]
    fn parse_comments_and_blank_lines() {
        let content = "\
# a comment
project(hello EDITION 2021)

add_rust_executable(hello SOURCES src/main.rs) # inline comment
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
    }

    #[test]
    fn parse_target_links_name() {
        let content = "\
project(demo EDITION 2021)
add_rust_library(demo SOURCES src/lib.rs)
target_links_name(demo test_manifest_links)
";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.target_links,
            vec![TargetLinks {
                target: "demo".to_string(),
                links: "test_manifest_links".to_string(),
            }]
        );
    }

    #[test]
    fn parse_toml_links() {
        let content = "\
[project]
name = \"demo\"
edition = \"2021\"

[[lib]]
name = \"demo\"
sources = [\"src/lib.rs\"]
links = \"test_manifest_links\"
";
        let makefile = parse_toml(content).unwrap();
        assert_eq!(makefile.libraries[0].name, "demo");
        assert_eq!(
            makefile.target_links,
            vec![TargetLinks {
                target: "demo".to_string(),
                links: "test_manifest_links".to_string(),
            }]
        );
    }

    #[test]
    fn parse_multiple_sources() {
        let content =
            "project(hello EDITION 2021)\nadd_rust_executable(hello SOURCES a.rs b.rs c.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.executables[0].sources,
            vec!["a.rs", "b.rs", "c.rs"]
        );
    }

    #[test]
    fn parse_unknown_directive_fails() {
        assert!(parse("custom_thing()\n").is_err());
    }

    #[test]
    fn parse_missing_edition_fails() {
        assert!(parse("project(hello 2021)\n").is_err());
    }

    #[test]
    fn parse_library() {
        let content =
            "project(calc EDITION 2021)\nadd_rust_library(math_lib SOURCES src/math.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.libraries.len(), 1);
        assert_eq!(makefile.libraries[0].name, "math_lib");
        assert_eq!(makefile.libraries[0].sources, vec!["src/math.rs"]);
    }

    #[test]
    fn parse_library_multiple_sources() {
        let content = "add_rust_library(lib_a SOURCES a.rs b.rs c.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.libraries[0].sources, vec!["a.rs", "b.rs", "c.rs"]);
    }

    #[test]
    fn parse_library_no_sources_fails() {
        assert!(parse("add_rust_library(lib_a SOURCES)\n").is_err());
    }

    #[test]
    fn parse_test_target() {
        let content =
            "project(calc EDITION 2021)\nadd_rust_test(math_tests SOURCES tests/math.rs tests/more.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.tests.len(), 1);
        assert_eq!(makefile.tests[0].name, "math_tests");
        assert_eq!(
            makefile.tests[0].sources,
            vec!["tests/math.rs", "tests/more.rs"]
        );
    }

    #[test]
    fn parse_test_target_no_sources_fails() {
        assert!(parse("add_rust_test(math_tests SOURCES)\n").is_err());
        assert!(parse("add_rust_test(math_tests)\n").is_err());
    }

    #[test]
    fn parse_test_target_can_be_link_target() {
        let content = "\
add_rust_library(math_lib SOURCES src/math.rs)
add_rust_test(math_tests SOURCES tests/math.rs)
target_link_crates(math_tests PRIVATE math_lib)
";
        let makefile = parse(content).unwrap();
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_build_dependencies() {
        let content = "\
add_rust_library(slotmap SOURCES src/lib.rs)
target_build_script(slotmap SOURCES build.rs)
target_build_dependencies(slotmap PRIVATE version_check)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.build_dependencies.len(), 1);
        assert_eq!(makefile.build_dependencies[0].target, "slotmap");
        assert_eq!(
            makefile.build_dependencies[0].dependencies,
            vec!["version_check".to_string()]
        );
    }

    #[test]
    fn parse_link_crates() {
        let content = "\
add_rust_library(math_lib SOURCES src/math.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE math_lib)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links.len(), 1);
        assert_eq!(makefile.links[0].target, "calc");
        assert_eq!(makefile.links[0].dependencies, vec!["math_lib"]);
    }

    #[test]
    fn parse_link_crates_multiple_deps() {
        let content = "\
add_rust_library(a SOURCES a.rs)
add_rust_library(b SOURCES b.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE a b)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links[0].dependencies, vec!["a", "b"]);
    }

    #[test]
    fn parse_link_crates_multiple_lines_merge() {
        let content = "\
add_rust_library(a SOURCES a.rs)
add_rust_library(b SOURCES b.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE a)
target_link_crates(calc PRIVATE b)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links.len(), 2);
    }

    #[test]
    fn parse_link_crates_missing_private_fails() {
        assert!(parse("target_link_crates(calc math_lib)\n").is_err());
    }

    #[test]
    fn parse_link_crates_no_deps_fails() {
        assert!(parse("target_link_crates(calc PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_link_crates_unknown_target_fails() {
        let makefile = parse("target_link_crates(missing PRIVATE math_lib)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn parse_link_crates_unknown_dep_ok() {
        // Unknown deps are allowed (may be external pre-built crates).
        let content = "\
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE math_lib)
";
        let makefile = parse(content).unwrap();
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_link_crates_unknown_target_still_fails() {
        // Unknown link target still fails.
        let makefile = parse("target_link_crates(missing PRIVATE math_lib)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn parse_compile_options() {
        let content = "\
add_rust_library(my_utils SOURCES src/my_utils.rs)
target_compile_options(my_utils PRIVATE -A dead_code)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.compile_options.len(), 1);
        assert_eq!(makefile.compile_options[0].target, "my_utils");
        assert_eq!(
            makefile.compile_options[0].flags,
            vec!["-A".to_string(), "dead_code".to_string()]
        );
    }

    #[test]
    fn parse_compile_options_various_flags() {
        let content = "\
add_rust_library(my_utils SOURCES src/my_utils.rs)
target_compile_options(my_utils PRIVATE -A dead_code -D warnings -W unused --cfg feature)
";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.compile_options[0].flags,
            vec![
                "-A".to_string(),
                "dead_code".to_string(),
                "-D".to_string(),
                "warnings".to_string(),
                "-W".to_string(),
                "unused".to_string(),
                "--cfg".to_string(),
                "feature".to_string(),
            ]
        );
    }

    #[test]
    fn parse_compile_options_on_executable() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
target_compile_options(app PRIVATE -C opt-level=3)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.compile_options[0].target, "app");
        assert_eq!(
            makefile.compile_options[0].flags,
            vec!["-C".to_string(), "opt-level=3".to_string()]
        );
    }

    #[test]
    fn parse_compile_options_missing_private_fails() {
        assert!(parse("target_compile_options(calc -A dead_code)\n").is_err());
    }

    #[test]
    fn parse_compile_options_no_flags_fails() {
        assert!(parse("target_compile_options(calc PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_compile_options_unknown_target_fails() {
        let makefile = parse("target_compile_options(missing PRIVATE -A dead_code)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn conditional_blocks_select_host_platform() {
        let content = "\
project(demo EDITION 2021)
add_rust_executable(app SOURCES src/main.rs)
if(UNIX)
add_c_library(native SOURCES c_src/native.c)
target_link_crates(app PRIVATE native)
endif()
";
        let makefile = parse(content).unwrap();
        let expected = usize::from(cfg!(unix));
        assert_eq!(makefile.c_libraries.len(), expected);
        assert_eq!(makefile.links.len(), expected);
    }

    #[test]
    fn conditional_else_and_not_predicate() {
        let content = "\
if(WIN32)
add_rust_executable(win SOURCES w.rs)
else()
add_rust_executable(posix SOURCES p.rs)
endif()
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.executables.len(), 1);
        let expected = if cfg!(windows) { "win" } else { "posix" };
        assert_eq!(makefile.executables[0].name, expected);

        let makefile = parse("if(NOT UNIX)\nadd_rust_executable(win SOURCES w.rs)\nendif()\n")
            .unwrap();
        assert_eq!(makefile.executables.len(), usize::from(!cfg!(unix)));
    }

    #[test]
    fn conditional_blocks_nest() {
        let content = "\
if(TRUE)
if(FALSE)
add_rust_executable(dropped SOURCES dropped.rs)
else()
add_rust_executable(kept SOURCES kept.rs)
endif()
endif()
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.executables.len(), 1);
        assert_eq!(makefile.executables[0].name, "kept");
    }

    #[test]
    fn conditional_errors_are_reported() {
        assert!(parse("if(UNIX)\nadd_rust_executable(a SOURCES a.rs)\n").is_err());
        assert!(parse("endif()\n").is_err());
        assert!(parse("else()\n").is_err());
        assert!(parse("if(PLAN9)\nendif()\n").is_err());
    }

    #[test]
    fn conditional_blocks_preserve_line_numbers() {
        let error = parse("if(TRUE)\n\nbogus_directive()\nendif()\n").unwrap_err();
        assert!(error.to_string().contains("line 3"), "{error}");
    }

    #[test]
    fn parse_set_target_linker() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
set_target_linker(app mold)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.target_linkers.len(), 1);
        assert_eq!(makefile.target_linkers[0].target, "app");
        assert_eq!(makefile.target_linkers[0].linker, "mold");
    }

    #[test]
    fn parse_set_target_linker_lld() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
set_target_linker(app lld)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.target_linkers[0].linker, "lld");
    }

    #[test]
    fn parse_set_target_linker_unknown_target_fails() {
        let makefile = parse("set_target_linker(missing mold)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn parse_set_target_linker_wrong_arg_count_fails() {
        assert!(parse("set_target_linker(app)\n").is_err());
        assert!(parse("set_target_linker(app mold extra)\n").is_err());
    }

    #[test]
    fn parse_fetch_crate() {
        let content = "fetch_crate(itoa VERSION 1.0.9)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetches.len(), 1);
        assert_eq!(makefile.fetches[0].name, "itoa");
        assert_eq!(makefile.fetches[0].version, "1.0.9");
    }

    #[test]
    fn parse_fetch_crate_quoted_version() {
        let content = "fetch_crate(itoa VERSION \"1.0.9\")\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetches[0].version, "1.0.9");
    }

    #[test]
    fn parse_fetch_crate_single_quoted_version() {
        let content = "fetch_crate(itoa VERSION '1.0.9')\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetches[0].version, "1.0.9");
    }

    #[test]
    fn parse_fetch_crate_missing_version_fails() {
        assert!(parse("fetch_crate(itoa 1.0.9)\n").is_err());
    }

    #[test]
    fn parse_fetch_crate_wrong_arg_count_fails() {
        assert!(parse("fetch_crate(itoa)\n").is_err());
        assert!(parse("fetch_crate(itoa VERSION)\n").is_err());
        assert!(parse("fetch_crate(itoa VERSION 1.0.9 extra)\n").is_err());
    }

    #[test]
    fn parse_fetch_crate_can_be_link_target() {
        let content = "\
fetch_crate(itoa VERSION 1.0.9)
add_rust_executable(app SOURCES src/main.rs)
target_link_crates(app PRIVATE itoa)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetches.len(), 1);
        assert_eq!(makefile.links[0].dependencies, vec!["itoa"]);
        // Validation passes because fetched crates count as valid targets.
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_fetch_crate_unknown_link_dep_ok() {
        // Unknown deps are allowed (may be external pre-built crates).
        let content = "\
fetch_crate(itoa VERSION 1.0.9)
add_rust_executable(app SOURCES src/main.rs)
target_link_crates(app PRIVATE nonexistent)
";
        let makefile = parse(content).unwrap();
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_fetch_git_with_reference() {
        let content = "\
fetch_git(serde URL \"https://github.com/serde-rs/serde.git\" TAG v1.0.0)
fetch_git(other URL \"https://example.com/other.git\" BRANCH main)
fetch_git(pinned URL \"https://example.com/pinned.git\" REV abc123)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetch_gits.len(), 3);
        assert_eq!(makefile.fetch_gits[0].name, "serde");
        assert_eq!(
            makefile.fetch_gits[0].url,
            "https://github.com/serde-rs/serde.git"
        );
        assert_eq!(
            makefile.fetch_gits[0].reference,
            Some(FetchReference::Tag("v1.0.0".into()))
        );
        assert_eq!(
            makefile.fetch_gits[1].reference,
            Some(FetchReference::Branch("main".into()))
        );
        assert_eq!(
            makefile.fetch_gits[2].reference,
            Some(FetchReference::Rev("abc123".into()))
        );
    }

    #[test]
    fn parse_fetch_url_with_sha256() {
        let content =
            "fetch_url(demo URL \"https://example.com/demo.tar.gz\" SHA256 \"ABCDEF\")\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetch_urls.len(), 1);
        assert_eq!(makefile.fetch_urls[0].name, "demo");
        assert_eq!(makefile.fetch_urls[0].sha256.as_deref(), Some("abcdef"));
    }

    #[test]
    fn parse_fetch_local_and_alias() {
        let content = "\
fetch_local(local_crate PATH \"../local_crate\")
add_local_crate(other PATH '/tmp/other')
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.fetch_locals.len(), 2);
        assert_eq!(makefile.fetch_locals[0].path, "../local_crate");
        assert_eq!(makefile.fetch_locals[1].path, "/tmp/other");
    }

    #[test]
    fn parse_fetch_git_rejects_two_references() {
        let content =
            "fetch_git(demo URL \"https://example.com/demo.git\" TAG v1 BRANCH main)\n";
        assert!(parse(content).is_err());
    }

    #[test]
    fn parse_c_library() {
        let content = "add_c_library(c_math SOURCES c_src/math_utils.c)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.c_libraries.len(), 1);
        assert_eq!(makefile.c_libraries[0].name, "c_math");
        assert_eq!(makefile.c_libraries[0].sources, vec!["c_src/math_utils.c"]);
    }

    #[test]
    fn parse_c_library_multiple_sources() {
        let content = "add_c_library(c_math SOURCES a.c b.c c.c)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.c_libraries[0].sources, vec!["a.c", "b.c", "c.c"]);
    }

    #[test]
    fn parse_c_library_no_sources_fails() {
        assert!(parse("add_c_library(c_math SOURCES)\n").is_err());
    }

    #[test]
    fn parse_cpp_library() {
        let content = "add_cpp_library(cpp_math SOURCES cpp_src/math_utils.cpp)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.cpp_libraries.len(), 1);
        assert_eq!(makefile.cpp_libraries[0].name, "cpp_math");
        assert_eq!(
            makefile.cpp_libraries[0].sources,
            vec!["cpp_src/math_utils.cpp"]
        );
    }

    #[test]
    fn parse_cpp_library_no_sources_fails() {
        assert!(parse("add_cpp_library(cpp_math SOURCES)\n").is_err());
    }

    #[test]
    fn parse_include_directories() {
        let content = "\
add_c_library(c_math SOURCES c_src/math_utils.c)
target_include_directories(c_math PRIVATE include)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.include_dirs.len(), 1);
        assert_eq!(makefile.include_dirs[0].target, "c_math");
        assert_eq!(makefile.include_dirs[0].dirs, vec!["include"]);
    }

    #[test]
    fn parse_include_directories_multiple() {
        let content = "\
add_c_library(c_math SOURCES c_src/math_utils.c)
target_include_directories(c_math PRIVATE include src/third_party)
";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.include_dirs[0].dirs,
            vec!["include", "src/third_party"]
        );
    }

    #[test]
    fn parse_include_directories_no_dirs_fails() {
        assert!(parse("target_include_directories(c_math PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_include_directories_unknown_target_fails() {
        let makefile = parse("target_include_directories(missing PRIVATE include)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn parse_system_libraries() {
        let content = "\
add_rust_executable(demo SOURCES src/main.rs)
target_link_system_libraries(demo PRIVATE m pthread dl)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.system_libs.len(), 1);
        assert_eq!(makefile.system_libs[0].target, "demo");
        assert_eq!(makefile.system_libs[0].libs, vec!["m", "pthread", "dl"]);
    }

    #[test]
    fn parse_system_libraries_no_libs_fails() {
        assert!(parse("target_link_system_libraries(demo PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_system_libraries_unknown_target_fails() {
        let makefile = parse("target_link_system_libraries(missing PRIVATE m)\n").unwrap();
        assert!(validate_references(&makefile, &[]).is_err());
    }

    #[test]
    fn parse_c_library_can_be_link_target() {
        let content = "\
add_c_library(c_math SOURCES c_src/math_utils.c)
add_rust_executable(demo SOURCES src/main.rs)
target_link_crates(demo PRIVATE c_math)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.c_libraries.len(), 1);
        assert_eq!(makefile.links[0].dependencies, vec!["c_math"]);
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_target_build_script() {
        let content = "\
add_rust_library(demo SOURCES src/lib.rs)
target_build_script(demo SOURCES build.rs)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.build_scripts.len(), 1);
        assert_eq!(
            makefile.build_scripts[0],
            BuildScript {
                target: "demo".into(),
                source: "build.rs".into(),
            }
        );
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_target_build_script_rejects_unknown_target() {
        let makefile = parse("target_build_script(missing SOURCES build.rs)\n").unwrap();
        let error = validate_references(&makefile, &[]).unwrap_err();
        assert!(error.to_string().contains("unknown target 'missing'"));
    }

    #[test]
    fn parse_target_build_script_rejects_duplicates() {
        let content = "\
add_rust_executable(demo SOURCES src/main.rs)
target_build_script(demo SOURCES build.rs)
target_build_script(demo SOURCES other.rs)
";
        let makefile = parse(content).unwrap();
        let error = validate_references(&makefile, &[]).unwrap_err();
        assert!(error.to_string().contains("duplicate target_build_script"));
    }

    #[test]
    fn parse_toml_manifest_build_script_on_project_and_targets() {
        let content = "\
[project]
name = \"demo\"
build = \"build.rs\"

[[bin]]
name = \"app\"

[[lib]]
name = \"math\"
build = \"lib_build.rs\"
";
        let makefile = parse_toml(content).unwrap();
        assert_eq!(makefile.build_scripts.len(), 2);
        assert!(makefile.build_scripts.iter().any(|script| {
            script.target == "app" && script.source == "build.rs"
        }));
        assert!(makefile.build_scripts.iter().any(|script| {
            script.target == "math" && script.source == "lib_build.rs"
        }));
    }

    #[test]
    fn parse_toml_manifest_maps_project_targets_and_dependencies() {
        let content = "\
[project]
name = \"demo\"
edition = \"2021\"

[[bin]]
name = \"app\"
sources = [\"src/main.rs\"]

[[lib]]
name = \"math\"
sources = [\"src/math.rs\"]
crate-type = \"rlib\"

[dependencies]
itoa = \"1\"
anyhow = { version = \"1\" }
";
        let makefile = parse_toml(content).unwrap();
        let project = makefile.project.as_ref().unwrap();
        assert_eq!(project.name, "demo");
        assert_eq!(project.edition, "2021");
        assert_eq!(makefile.executables.len(), 1);
        assert_eq!(makefile.executables[0].name, "app");
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
        assert_eq!(makefile.libraries.len(), 1);
        assert_eq!(makefile.libraries[0].name, "math");
        assert_eq!(makefile.libraries[0].crate_type, "rlib");
        assert_eq!(makefile.fetches.len(), 2);
        assert_eq!(makefile.links.len(), 2);
        assert_eq!(makefile.links[0].dependencies.len(), 2);
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_toml_manifest_maps_test_targets_and_dependencies() {
        let content = "\
[project]
name = \"demo\"

[[test]]
name = \"math_tests\"
sources = [\"tests/math.rs\"]

[dependencies]
itoa = \"1\"
";
        let makefile = parse_toml(content).unwrap();
        assert_eq!(makefile.tests.len(), 1);
        assert_eq!(makefile.tests[0].name, "math_tests");
        assert_eq!(makefile.tests[0].sources, vec!["tests/math.rs"]);
        assert_eq!(makefile.links.len(), 1);
        assert_eq!(makefile.links[0].target, "math_tests");
        assert_eq!(makefile.links[0].dependencies, vec!["itoa"]);
        assert!(validate_references(&makefile, &[]).is_ok());
    }

    #[test]
    fn parse_toml_manifest_defaults_test_name_and_source() {
        let content = "\
[project]
name = \"demo\"

[[test]]
";
        let makefile = parse_toml(content).unwrap();
        assert_eq!(makefile.tests[0].name, "demo_test");
        assert_eq!(makefile.tests[0].sources, vec!["tests/demo_test.rs"]);
    }

    #[test]
    fn parse_toml_manifest_defaults_target_names_and_sources() {
        let content = "\
[project]
name = \"demo\"

[[bin]]

[[lib]]
";
        let makefile = parse_toml(content).unwrap();
        assert_eq!(makefile.executables[0].name, "demo");
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
        assert_eq!(makefile.libraries[0].name, "demo_lib");
        assert_eq!(makefile.libraries[0].sources, vec!["src/lib.rs"]);
    }

    #[test]
    fn parse_toml_manifest_requires_project_table() {
        let error = parse_toml("[[bin]]\nname = \"app\"\n").unwrap_err();
        assert!(error.to_string().contains("missing a [project] table"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rmake-parser-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_add_subdirectory_and_workspace_members() {
        let makefile = parse("add_subdirectory(core)\nadd_subdirectory(plugins)\n").unwrap();
        assert_eq!(makefile.subdirectories, vec!["core", "plugins"]);

        let toml = parse_toml("[workspace]\nmembers = [\"core\", \"plugins\"]\n").unwrap();
        assert_eq!(toml.subdirectories, vec!["core", "plugins"]);
        assert!(toml.project.is_none());
    }

    #[test]
    fn parse_file_merges_nested_workspace_and_prefixes_sources() {
        let root = temp_dir("nested-workspace");
        std::fs::create_dir_all(root.join("core/src")).unwrap();
        std::fs::create_dir_all(root.join("core/nested/src")).unwrap();
        std::fs::write(
            root.join("RMakefile"),
            "project(ws EDITION 2021)\n\
             add_subdirectory(core)\n\
             add_rust_executable(app SOURCES src/main.rs)\n\
             target_link_crates(app PRIVATE corelib)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("core/RMakefile"),
            "add_subdirectory(nested)\n\
             add_rust_library(corelib SOURCES src/lib.rs)\n\
             target_include_directories(corelib PRIVATE include)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("core/nested/RMakefile"),
            "add_rust_library(nestedlib SOURCES src/lib.rs)\n",
        )
        .unwrap();

        let makefile = parse_file(root.join("RMakefile").to_str().unwrap()).unwrap();
        assert_eq!(makefile.executables[0].name, "app");
        assert_eq!(makefile.libraries.len(), 2);
        let corelib = makefile
            .libraries
            .iter()
            .find(|library| library.name == "corelib")
            .unwrap();
        assert_eq!(
            Path::new(&corelib.sources[0]),
            Path::new("core").join("src").join("lib.rs")
        );
        assert_eq!(
            Path::new(&makefile.include_dirs[0].dirs[0]),
            Path::new("core").join("include")
        );
        let nested = makefile
            .libraries
            .iter()
            .find(|library| library.name == "nestedlib")
            .unwrap();
        assert_eq!(
            Path::new(&nested.sources[0]),
            Path::new("core").join("nested").join("src").join("lib.rs")
        );
        assert!(validate_references(&makefile, &[]).is_ok());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_file_rejects_duplicate_targets_across_directories() {
        let root = temp_dir("duplicate-workspace");
        std::fs::create_dir_all(root.join("core/src")).unwrap();
        std::fs::write(
            root.join("RMakefile"),
            "add_subdirectory(core)\nadd_rust_library(corelib SOURCES src/lib.rs)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("core/RMakefile"),
            "add_rust_library(corelib SOURCES src/lib.rs)\n",
        )
        .unwrap();

        let error = parse_file(root.join("RMakefile").to_str().unwrap()).unwrap_err();
        assert!(error.to_string().contains("duplicate target"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_find_system_library_options() {
        let content =
            "find_system_library(z NAMES z zlib PKG_CONFIG zlib HEADERS zlib.h REQUIRED)\n";
        let makefile = parse(content).unwrap();
        let library = &makefile.system_libraries[0];
        assert_eq!(library.name, "z");
        assert_eq!(library.names, vec!["z", "zlib"]);
        assert_eq!(library.pkg_config.as_deref(), Some("zlib"));
        assert_eq!(library.headers, vec!["zlib.h"]);
        assert!(library.required);
    }

    #[test]
    fn parse_find_system_library_requires_names() {
        assert!(parse("find_system_library(z PKG_CONFIG zlib)\n").is_err());
        assert!(parse("find_system_library(z NAMES)\n").is_err());
        assert!(parse("find_system_library(z BOGUS x NAMES z)\n").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resolves_system_library_with_filesystem_fallback() {
        let mut makefile =
            parse("find_system_library(m NAMES m HEADERS math.h REQUIRED)\n").unwrap();
        resolve_system_libraries(&mut makefile).unwrap();
        let library = &makefile.system_libraries[0];
        assert!(library.found);
        assert!(library.libs.iter().any(|lib| lib == "m"));
        assert!(!library.include_dirs.is_empty());
        assert!(ensure_required_system_libraries(&makefile).is_ok());
    }

    #[test]
    fn missing_required_system_library_has_install_hints() {
        let makefile =
            parse("find_system_library(nope NAMES definitely_missing_rmake_lib REQUIRED)\n")
                .unwrap();
        let error = ensure_required_system_libraries(&makefile).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("required system library 'nope'"));
        assert!(message.contains("Installation hints"));
        assert!(message.contains("apt install"));
    }
}
