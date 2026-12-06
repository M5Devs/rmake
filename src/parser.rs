use crate::error::Result;
use std::collections::HashSet;

/// A parsed `project(<name> EDITION <edition>)` declaration.
#[derive(Debug, Clone)]
pub struct Project {
    #[allow(dead_code)]
    pub name: String,
    pub edition: String,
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
    pub compile_options: Vec<CompileOptions>,
    pub target_linkers: Vec<TargetLinker>,
    pub fetches: Vec<FetchCrate>,
    pub include_dirs: Vec<IncludeDirectories>,
    pub system_libs: Vec<SystemLibraries>,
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
/// - `target_include_directories(<target> PRIVATE <dirs...>)`
/// - `target_link_system_libraries(<target> PRIVATE <libs...>)`
///
/// Note: cross-reference validation (e.g. ensuring `target_link_crates`
/// targets exist) is NOT performed here. Call [`validate_references`]
/// after all targets (including fetched crates) have been registered.
pub fn parse(content: &str) -> Result<RMakefile> {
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
            unknown => bail!("unknown directive '{unknown}' at line {}", lineno + 1),
        }
    }
    Ok(makefile)
}

/// Read and parse a build file, routing TOML manifests through [`parse_toml`].
pub fn parse_file(path: &str) -> Result<RMakefile> {
    let content = std::fs::read_to_string(path)?;
    if path.to_ascii_lowercase().ends_with(".toml") {
        parse_toml(&content)
    } else {
        parse(&content)
    }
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
    let project = root
        .get("project")
        .and_then(crate::toml::Value::as_table)
        .ok_or_else(|| anyhow!("RMake.toml is missing a [project] table"))?;
    let project_name = project
        .get("name")
        .and_then(crate::toml::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| anyhow!("[project] is missing a name"))?
        .to_string();
    let edition = match project.get("edition") {
        Some(crate::toml::Value::String(edition)) if !edition.trim().is_empty() => edition.clone(),
        Some(crate::toml::Value::Integer(edition)) => edition.to_string(),
        _ => "2021".to_string(),
    };

    let mut makefile = RMakefile {
        project: Some(Project {
            name: project_name.clone(),
            edition,
        }),
        ..RMakefile::default()
    };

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
            makefile.tests.push(RustTest { name, sources });
        }
    }

    if makefile.executables.is_empty() && makefile.libraries.is_empty() && makefile.tests.is_empty()
    {
        bail!("RMake.toml defines no [[bin]], [[lib]], or [[test]] targets");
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
    match line.find('#') {
        Some(idx) => &line[..idx],
        None => line,
    }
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

/// Parse the arguments of a `target_compile_options(...)` directive.
fn parse_compile_options(args: &str, lineno: usize) -> Result<CompileOptions> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!("expected '<target> PRIVATE <flags...>' at line {lineno}");
    }
    let flags: Vec<String> = tokens[2..].iter().map(|token| token.to_string()).collect();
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

/// Strip one pair of matching single or double quotes from a token.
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
