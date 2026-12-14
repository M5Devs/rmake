//! One-click migration from Cargo to RMake.
//!
//! Reads a `Cargo.toml`, detects the crate targets that RMake understands,
//! translates crates.io dependencies into `fetch_crate(...)` declarations, and
//! renders a ready-to-run `RMakefile`.

use crate::error::{Context, Result};
use crate::toml;
use std::fs;
use std::path::Path;

/// A dependency that can be expressed with `fetch_crate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// Name of the package on crates.io (may contain hyphens).
    pub package: String,
    /// Rust crate name used by `target_link_crates` (hyphens become underscores).
    pub crate_name: String,
    /// Version requirement exactly as written in `Cargo.toml`.
    pub version: String,
    /// Cargo features or flags that RMake cannot currently express.
    pub note: Option<String>,
}

/// The parts of a Cargo project that map onto an RMakefile.
#[derive(Debug, Clone, Default)]
pub struct CargoProject {
    /// Package name from `[package]`.
    pub package: String,
    /// Rust-compatible target name.
    pub crate_name: String,
    /// Rust edition, defaulting to 2021.
    pub edition: String,
    /// Whether `src/main.rs` exists.
    pub has_bin: bool,
    /// Whether `src/lib.rs` exists.
    pub has_lib: bool,
    /// Cargo package build script, if any.
    pub build_script: Option<String>,
    /// Whether `package.build = false` explicitly disabled build scripts.
    pub build_script_disabled: bool,
    /// Compatible crates.io dependencies, sorted by crate name.
    pub dependencies: Vec<Dependency>,
    /// Dependencies that cannot be represented directly, with the reason.
    pub skipped: Vec<String>,
}

/// Parse `Cargo.toml` contents into a [`CargoProject`].
///
/// Target detection (`src/main.rs`, `src/lib.rs`) is performed separately by
/// [`convert_dir`] because it needs the filesystem.
pub fn parse_cargo_toml(content: &str) -> Result<CargoProject> {
    let value: toml::Value = toml::from_str(content).context("failed to parse Cargo.toml")?;

    let package_table = value
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| anyhow!("Cargo.toml is missing a [package] table"))?;
    let package = package_table
        .get("name")
        .and_then(toml::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| anyhow!("[package] is missing a name"))?;

    let mut dependencies = Vec::new();
    let mut skipped = Vec::new();
    if let Some(table) = value.get("dependencies").and_then(toml::Value::as_table) {
        for (name, dependency) in table {
            match dependency_from(name, dependency) {
                Ok(dependency) => dependencies.push(dependency),
                Err(reason) => skipped.push(format!("{name}: {reason}")),
            }
        }
    }
    dependencies.sort_by(|left, right| {
        left.crate_name
            .cmp(&right.crate_name)
            .then_with(|| left.package.cmp(&right.package))
    });
    skipped.sort();

    Ok(CargoProject {
        package: package.to_string(),
        crate_name: package.replace('-', "_"),
        edition: edition_from(package_table.get("edition")),
        has_bin: false,
        has_lib: false,
        build_script: package_table
            .get("build")
            .and_then(toml::Value::as_str)
            .filter(|source| !source.trim().is_empty())
            .map(str::to_string),
        build_script_disabled: package_table.get("build").and_then(toml::Value::as_bool)
            == Some(false),
        dependencies,
        skipped,
    })
}

/// Read `Cargo.toml` from `dir`, detect targets, and render an RMakefile.
pub fn convert_dir(dir: &Path) -> Result<String> {
    convert_dir_with_options(dir, false)
}

/// Convert a Cargo project and optionally append declarative directives
/// generated from its `build.rs`.
pub fn convert_dir_with_options(dir: &Path, convert_build_rs: bool) -> Result<String> {
    let manifest = dir.join("Cargo.toml");
    let content = fs::read_to_string(&manifest)
        .with_context(|| format!("failed to read {}", manifest.display()))?;
    let mut project = parse_cargo_toml(&content)?;
    project.has_bin = dir.join("src/main.rs").is_file();
    project.has_lib = dir.join("src/lib.rs").is_file();
    if !project.has_bin && !project.has_lib {
        bail!("no src/main.rs or src/lib.rs found in {}", dir.display());
    }
    if project.build_script.is_none() && !project.build_script_disabled {
        let default_build = dir.join("build.rs");
        if default_build.is_file() {
            project.build_script = Some("build.rs".to_string());
        }
    }

    let mut converted = None;
    if convert_build_rs {
        if let Some(script) = project.build_script.clone() {
            match convert_build_rs_file(&dir.join(&script), Some(&project.crate_name)) {
                Ok(directives) => {
                    converted = Some(directives);
                    project.build_script = None;
                }
                Err(error) => {
                    eprintln!(
                        "rmake: warning: could not convert {}: {error}",
                        dir.join(script).display()
                    );
                }
            }
        } else {
            eprintln!("rmake: no build.rs found to convert");
        }
    }

    let mut output = render(&project);
    if let Some(directives) = converted {
        output.push('\n');
        output.push_str(&directives);
    }
    Ok(output)
}

/// Render a project as an RMakefile.
pub fn render(project: &CargoProject) -> String {
    let mut output = String::new();
    output.push_str(&format!(
        "project({} EDITION {})\n",
        project.crate_name, project.edition
    ));
    if project.package != project.crate_name {
        output.push_str(&format!(
            "# Cargo package `{}` -> crate `{}`.\n",
            project.package, project.crate_name
        ));
    }

    if !project.dependencies.is_empty() {
        output.push_str("\n# Dependencies migrated from Cargo.toml.\n");
        for dependency in &project.dependencies {
            if dependency.package != dependency.crate_name {
                output.push_str(&format!(
                    "# package `{}` -> crate `{}`.\n",
                    dependency.package, dependency.crate_name
                ));
            }
            if let Some(note) = &dependency.note {
                output.push_str(&format!("# {}: {}.\n", dependency.crate_name, note));
            }
            output.push_str(&format!(
                "fetch_crate({} VERSION \"{}\")\n",
                dependency.package,
                escape(&dependency.version)
            ));
        }
    }

    if !project.skipped.is_empty() {
        output.push_str("\n# Skipped Cargo dependencies (not directly migratable):\n");
        for skipped in &project.skipped {
            output.push_str(&format!("# - {skipped}\n"));
        }
    }

    output.push('\n');
    let library_name = if project.has_bin && project.has_lib {
        format!("{}_lib", project.crate_name)
    } else {
        project.crate_name.clone()
    };

    if project.has_lib {
        output.push_str(&format!(
            "add_rust_library({library_name} SOURCES src/lib.rs)\n"
        ));
    }
    if project.has_bin {
        output.push_str(&format!(
            "add_rust_executable({} SOURCES src/main.rs)\n",
            project.crate_name
        ));
    }
    if let Some(build_script) = &project.build_script {
        output.push_str("\n# Cargo build script migrated to native RMake execution.\n");
        if project.has_lib {
            output.push_str(&format!(
                "target_build_script({library_name} SOURCES {})\n",
                build_script.replace('\\', "/")
            ));
        }
        if project.has_bin {
            output.push_str(&format!(
                "target_build_script({} SOURCES {})\n",
                project.crate_name,
                build_script.replace('\\', "/")
            ));
        }
    }

    let dependency_names: Vec<&str> = project
        .dependencies
        .iter()
        .map(|dependency| dependency.crate_name.as_str())
        .collect();
    if project.has_bin {
        let mut links = Vec::new();
        if project.has_lib {
            links.push(library_name.as_str());
        }
        links.extend(dependency_names.iter().copied());
        if !links.is_empty() {
            output.push_str(&format!(
                "target_link_crates({} PRIVATE {})\n",
                project.crate_name,
                links.join(" ")
            ));
        }
    }
    if project.has_lib && !dependency_names.is_empty() {
        output.push_str(&format!(
            "target_link_crates({} PRIVATE {})\n",
            library_name,
            dependency_names.join(" ")
        ));
    }

    output
}

/// Convert a `build.rs` into declarative RMake directives.
///
/// The converter is intentionally a static pattern matcher: it recognizes the
/// common `cc::Build` builder chain and `cargo:` `println!` directives without
/// executing the build script.
pub fn convert_build_rs_file(path: &Path, target: Option<&str>) -> Result<String> {
    let source = fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let source = strip_rust_comments(&source);

    let mut c_sources = Vec::new();
    c_sources.extend(call_string_arguments(&source, ".file"));
    c_sources.extend(call_string_arguments(&source, ".files"));
    let mut include_dirs = Vec::new();
    include_dirs.extend(call_string_arguments(&source, ".include"));
    include_dirs.extend(call_string_arguments(&source, ".includes"));
    let library_names = call_string_arguments(&source, ".compile");
    let library_name = library_names
        .first()
        .cloned()
        .unwrap_or_else(|| "build_script".to_string());

    let mut link_libs = Vec::new();
    let mut link_search = Vec::new();
    for literal in string_literals(&source) {
        let Some(directive) = literal
            .strip_prefix("cargo::")
            .or_else(|| literal.strip_prefix("cargo:"))
        else {
            continue;
        };
        if let Some(value) = directive.strip_prefix("rustc-link-lib=") {
            push_unique(&mut link_libs, value.to_string());
        } else if let Some(value) = directive.strip_prefix("rustc-link-search=") {
            push_unique(&mut link_search, value.to_string());
        }
    }

    dedup(&mut c_sources);
    dedup(&mut include_dirs);
    dedup(&mut link_libs);
    dedup(&mut link_search);

    if c_sources.is_empty() {
        bail!(
            "no .file(...) or .files([...]) C/C++ sources found in {}",
            path.display()
        );
    }

    let cpp = source.contains(".cpp(true)")
        || c_sources.iter().any(|source| {
            matches!(
                Path::new(source)
                    .extension()
                    .and_then(|extension| extension.to_str()),
                Some("cpp" | "cc" | "cxx" | "c++" | "hpp" | "hxx")
            )
        });
    let directive = if cpp { "add_cpp_library" } else { "add_c_library" };
    let target = target
        .map(str::to_string)
        .or_else(default_target_name)
        .unwrap_or_else(|| "app".to_string());

    let mut output = String::new();
    output.push_str("# Generated from build.rs by rmake convert-build-rs.\n");
    output.push_str(&format!(
        "{directive}({library_name} SOURCES {})\n",
        c_sources.join(" ")
    ));
    if !include_dirs.is_empty() {
        output.push_str(&format!(
            "target_include_directories({library_name} PRIVATE {})\n",
            include_dirs.join(" ")
        ));
    }
    output.push_str(&format!(
        "target_link_crates({target} PRIVATE {library_name})\n"
    ));
    if !link_libs.is_empty() {
        let names: Vec<String> = link_libs
            .iter()
            .map(|library| strip_link_kind(library).to_string())
            .collect();
        output.push_str(&format!(
            "target_link_system_libraries({target} PRIVATE {})\n",
            names.join(" ")
        ));
    }
    if !link_search.is_empty() {
        output.push_str("# cargo:rustc-link-search paths: ");
        output.push_str(&link_search.join(", "));
        output.push('\n');
    }
    Ok(output)
}

/// Write generated directives to a new file, or append them to an existing
/// RMakefile unless `force` is set.
pub fn write_or_append(path: &Path, content: &str, force: bool) -> Result<()> {
    if path.exists() && !force {
        let mut existing = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push('\n');
        existing.push_str(content);
        fs::write(path, existing)
            .with_context(|| format!("failed to write {}", path.display()))?;
    } else {
        fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))?;
    }
    Ok(())
}

fn default_target_name() -> Option<String> {
    let makefile = crate::parser::parse_file("RMakefile").ok()?;
    makefile
        .executables
        .first()
        .map(|target| target.name.clone())
        .or_else(|| {
            makefile
                .libraries
                .first()
                .map(|target| target.name.clone())
        })
        .or_else(|| makefile.tests.first().map(|target| target.name.clone()))
}

fn strip_rust_comments(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut output = String::with_capacity(source.len());
    let mut index = 0;
    let mut in_string = false;
    while index < chars.len() {
        let character = chars[index];
        if in_string {
            output.push(character);
            if character == '\\' && index + 1 < chars.len() {
                index += 1;
                output.push(chars[index]);
            } else if character == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if character == '"' {
            in_string = true;
            output.push('"');
            index += 1;
        } else if character == '/' && index + 1 < chars.len() && chars[index + 1] == '/' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
        } else if character == '/' && index + 1 < chars.len() && chars[index + 1] == '*' {
            index += 2;
            while index + 1 < chars.len()
                && !(chars[index] == '*' && chars[index + 1] == '/')
            {
                index += 1;
            }
            index = (index + 2).min(chars.len());
        } else {
            output.push(character);
            index += 1;
        }
    }
    output
}

fn call_string_arguments(source: &str, call: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut search_from = 0;
    while let Some(offset) = source[search_from..].find(call) {
        let call_end = search_from + offset + call.len();
        if source[call_end..].starts_with('(') {
            if let Some(end) = matching_paren(source, call_end) {
                arguments.extend(string_literals(&source[call_end + 1..end]));
                search_from = end + 1;
                continue;
            }
        }
        search_from = call_end;
    }
    arguments
}

fn matching_paren(source: &str, open: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut index = open;
    let mut in_string = false;
    while index < bytes.len() {
        let character = bytes[index];
        if in_string {
            if character == b'\\' {
                index += 2;
                continue;
            }
            if character == b'"' {
                in_string = false;
            }
        } else if character == b'"' {
            in_string = true;
        } else if character == b'(' {
            depth += 1;
        } else if character == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

fn string_literals(source: &str) -> Vec<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut literals = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '"' {
            index += 1;
            continue;
        }
        index += 1;
        let mut literal = String::new();
        while index < chars.len() {
            match chars[index] {
                '\\' if index + 1 < chars.len() => {
                    index += 1;
                    match chars[index] {
                        'n' => literal.push('\n'),
                        't' => literal.push('\t'),
                        'r' => literal.push('\r'),
                        '\\' => literal.push('\\'),
                        '"' => literal.push('"'),
                        other => literal.push(other),
                    }
                }
                '"' => {
                    index += 1;
                    break;
                }
                other => literal.push(other),
            }
            index += 1;
        }
        literals.push(literal);
    }
    literals
}

fn strip_link_kind(library: &str) -> &str {
    library
        .split_once('=')
        .map(|(_, name)| name)
        .unwrap_or(library)
}

fn dedup(values: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    values.retain(|value| seen.insert(value.clone()));
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// Write the rendered RMakefile, refusing to clobber an existing file unless
/// `force` is set.
pub fn write_rmakefile(path: &Path, content: &str, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "{} already exists; pass --force to overwrite it",
            path.display()
        );
    }
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

fn edition_from(value: Option<&toml::Value>) -> String {
    match value {
        Some(toml::Value::String(edition)) if !edition.trim().is_empty() => {
            edition.trim().to_string()
        }
        Some(toml::Value::Integer(edition)) => edition.to_string(),
        _ => "2021".to_string(),
    }
}

fn dependency_from(name: &str, value: &toml::Value) -> std::result::Result<Dependency, String> {
    let crate_name = name.replace('-', "_");
    match value {
        toml::Value::String(version) => Ok(Dependency {
            package: name.to_string(),
            crate_name,
            version: version.clone(),
            note: None,
        }),
        toml::Value::Table(table) => {
            if table.contains_key("path") {
                return Err("path dependency".to_string());
            }
            if table.contains_key("git") {
                return Err("git dependency".to_string());
            }
            if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                return Err("workspace dependency".to_string());
            }
            if let Some(package) = table.get("package").and_then(toml::Value::as_str) {
                if package != name {
                    return Err(format!("renamed to package `{package}`"));
                }
            }
            let version = table
                .get("version")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| "missing version".to_string())?;

            let mut notes = Vec::new();
            if table.get("optional").and_then(toml::Value::as_bool) == Some(true) {
                notes.push("optional".to_string());
            }
            if table.get("default-features").and_then(toml::Value::as_bool) == Some(false) {
                notes.push("default-features=false".to_string());
            }
            if let Some(features) = table.get("features").and_then(toml::Value::as_array) {
                let names: Vec<&str> = features.iter().filter_map(toml::Value::as_str).collect();
                if !names.is_empty() {
                    notes.push(format!("features: {}", names.join(", ")));
                }
            }

            Ok(Dependency {
                package: name.to_string(),
                crate_name,
                version: version.to_string(),
                note: if notes.is_empty() {
                    None
                } else {
                    Some(notes.join("; "))
                },
            })
        }
        _ => Err("unsupported dependency value".to_string()),
    }
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_project(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rmake-converter-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        dir
    }

    #[test]
    fn parses_package_metadata() {
        let manifest = "\
[package]
name = \"demo\"
version = \"0.1.0\"
edition = \"2021\"
";
        let project = parse_cargo_toml(manifest).unwrap();
        assert_eq!(project.package, "demo");
        assert_eq!(project.crate_name, "demo");
        assert_eq!(project.edition, "2021");
        assert!(project.dependencies.is_empty());
    }

    #[test]
    fn defaults_edition_to_2021() {
        let project = parse_cargo_toml("[package]\nname = \"demo\"\n").unwrap();
        assert_eq!(project.edition, "2021");
    }

    #[test]
    fn accepts_integer_edition() {
        let project = parse_cargo_toml("[package]\nname = \"demo\"\nedition = 2024\n").unwrap();
        assert_eq!(project.edition, "2024");
    }

    #[test]
    fn workspace_edition_falls_back_to_2021() {
        let project =
            parse_cargo_toml("[package]\nname = \"demo\"\nedition.workspace = true\n").unwrap();
        assert_eq!(project.edition, "2021");
    }

    #[test]
    fn parses_string_and_table_dependencies() {
        let manifest = "\
[package]
name = \"demo\"

[dependencies]
serde_json = \"1.0\"
serde = { version = \"1.0\", features = [\"derive\"] }
anyhow = \"1\"
";
        let project = parse_cargo_toml(manifest).unwrap();
        let names: Vec<&str> = project
            .dependencies
            .iter()
            .map(|dependency| dependency.crate_name.as_str())
            .collect();
        assert_eq!(names, vec!["anyhow", "serde", "serde_json"]);
        let serde = project
            .dependencies
            .iter()
            .find(|dependency| dependency.crate_name == "serde")
            .unwrap();
        assert_eq!(serde.version, "1.0");
        assert_eq!(serde.note.as_deref(), Some("features: derive"));
    }

    #[test]
    fn skips_path_git_workspace_and_renamed_dependencies() {
        let manifest = "\
[package]
name = \"demo\"

[dependencies]
local = { path = \"../local\" }
remote = { git = \"https://example.com/remote.git\" }
shared = { workspace = true }
alias = { package = \"real-name\", version = \"1\" }
noversion = { features = [\"x\"] }
";
        let project = parse_cargo_toml(manifest).unwrap();
        assert!(project.dependencies.is_empty());
        assert_eq!(project.skipped.len(), 5);
        assert!(project
            .skipped
            .iter()
            .any(|line| line.contains("path dependency")));
        assert!(project
            .skipped
            .iter()
            .any(|line| line.contains("git dependency")));
        assert!(project
            .skipped
            .iter()
            .any(|line| line.contains("workspace dependency")));
        assert!(project.skipped.iter().any(|line| line.contains("renamed")));
        assert!(project
            .skipped
            .iter()
            .any(|line| line.contains("missing version")));
    }

    #[test]
    fn renders_executable_rmakefile() {
        let dir = temp_project("exe");
        fs::write(
            dir.join("Cargo.toml"),
            "\
[package]
name = \"demo\"
edition = \"2021\"

[dependencies]
serde = \"1.0\"
anyhow = \"1\"
",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = convert_dir(&dir).unwrap();
        let expected = "\
project(demo EDITION 2021)

# Dependencies migrated from Cargo.toml.
fetch_crate(anyhow VERSION \"1\")
fetch_crate(serde VERSION \"1.0\")

add_rust_executable(demo SOURCES src/main.rs)
target_link_crates(demo PRIVATE anyhow serde)
";
        assert_eq!(output, expected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_library_rmakefile() {
        let dir = temp_project("lib");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"math\"\nedition = \"2021\"\n\n[dependencies]\nanyhow = \"1\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();

        let output = convert_dir(&dir).unwrap();
        assert!(output.contains("add_rust_library(math SOURCES src/lib.rs)\n"));
        assert!(output.contains("target_link_crates(math PRIVATE anyhow)\n"));
        assert!(!output.contains("add_rust_executable"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_both_targets_with_suffixed_library() {
        let dir = temp_project("both");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nedition = \"2021\"\n\n[dependencies]\nanyhow = \"1\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn helper() {}\n").unwrap();

        let output = convert_dir(&dir).unwrap();
        assert!(output.contains("add_rust_library(demo_lib SOURCES src/lib.rs)\n"));
        assert!(output.contains("add_rust_executable(demo SOURCES src/main.rs)\n"));
        assert!(output.contains("target_link_crates(demo PRIVATE demo_lib anyhow)\n"));
        assert!(output.contains("target_link_crates(demo_lib PRIVATE anyhow)\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hyphenated_names_are_mapped_to_crate_names() {
        let dir = temp_project("hyphen");
        fs::write(
            dir.join("Cargo.toml"),
            "\
[package]
name = \"my-app\"
edition = \"2021\"

[dependencies]
serde-json = \"1.0\"
",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = convert_dir(&dir).unwrap();
        assert!(output.starts_with("project(my_app EDITION 2021)\n"));
        assert!(output.contains("# Cargo package `my-app` -> crate `my_app`.\n"));
        assert!(output.contains("# package `serde-json` -> crate `serde_json`.\n"));
        assert!(output.contains("fetch_crate(serde-json VERSION \"1.0\")\n"));
        assert!(output.contains("target_link_crates(my_app PRIVATE serde_json)\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_target_files_fail() {
        let dir = temp_project("empty");
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let error = convert_dir(&dir).unwrap_err().to_string();
        assert!(error.contains("no src/main.rs or src/lib.rs"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_refuses_to_overwrite_without_force() {
        let dir = temp_project("write");
        let output = dir.join("RMakefile");
        fs::write(&output, "existing\n").unwrap();
        assert!(write_rmakefile(&output, "new\n", false).is_err());
        assert_eq!(fs::read_to_string(&output).unwrap(), "existing\n");
        write_rmakefile(&output, "new\n", true).unwrap();
        assert_eq!(fs::read_to_string(&output).unwrap(), "new\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_package_build_script_and_build_rs_file() {
        let dir = temp_project("build-script");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nbuild = \"custom_build.rs\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("custom_build.rs"), "fn main() {}\n").unwrap();
        let output = convert_dir(&dir).unwrap();
        assert!(output.contains("target_build_script(demo SOURCES custom_build.rs)\n"));
        assert!(!output.contains("target_build_script(demo SOURCES build.rs)\n"));
        let _ = fs::remove_dir_all(&dir);

        let dir = temp_project("default-build-script");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();
        let output = convert_dir(&dir).unwrap();
        assert!(output.contains("target_build_script(demo SOURCES build.rs)\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_cargo_convert_flag_replaces_build_script() {
        let dir = temp_project("from-cargo-convert");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nbuild = \"build.rs\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() { cc::Build::new().file(\"foo.c\").compile(\"foo\"); }\n",
        )
        .unwrap();
        let output = convert_dir_with_options(&dir, true).unwrap();
        assert!(output.contains("add_c_library(foo SOURCES foo.c)\n"));
        assert!(!output.contains("target_build_script"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn converts_cc_build_chain_to_declarative_directives() {
        let dir = temp_project("cc-convert");
        let build_rs = dir.join("build.rs");
        fs::write(
            &build_rs,
            "fn main() {\n             cc::Build::new()\n                 .file(\"c_src/foo.c\")\n                 .include(\"include\")\n                 .compile(\"foo\");\n             println!(\"cargo:rustc-link-lib=static=bar\");\n             println!(\"cargo:rustc-link-search=native=/opt/bar/lib\");\n             }\n",
        )
        .unwrap();
        let output = convert_build_rs_file(&build_rs, Some("demo")).unwrap();
        assert!(output.contains("add_c_library(foo SOURCES c_src/foo.c)\n"));
        assert!(output.contains("target_include_directories(foo PRIVATE include)\n"));
        assert!(output.contains("target_link_crates(demo PRIVATE foo)\n"));
        assert!(output.contains("target_link_system_libraries(demo PRIVATE bar)\n"));
        assert!(output.contains("/opt/bar/lib"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_cpp_sources_and_files_arrays() {
        let dir = temp_project("cpp-convert");
        let build_rs = dir.join("build.rs");
        fs::write(
            &build_rs,
            "fn main() {\n             cc::Build::new()\n                 .files([\"src/a.cpp\", \"src/b.cpp\"])\n                 .includes([\"include\", \"vendor/include\"])\n                 .compile(\"native\");\n             }\n",
        )
        .unwrap();
        let output = convert_build_rs_file(&build_rs, Some("demo")).unwrap();
        assert!(output.contains("add_cpp_library(native SOURCES src/a.cpp src/b.cpp)\n"));
        assert!(output.contains(
            "target_include_directories(native PRIVATE include vendor/include)\n"
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_rs_conversion_ignores_commented_patterns() {
        let dir = temp_project("comment-convert");
        let build_rs = dir.join("build.rs");
        fs::write(
            &build_rs,
            "fn main() {\n             // .file(\"ignored.c\")\n             cc::Build::new().file(\"kept.c\").compile(\"kept\");\n             }\n",
        )
        .unwrap();
        let output = convert_build_rs_file(&build_rs, Some("demo")).unwrap();
        assert!(output.contains("kept.c"));
        assert!(!output.contains("ignored.c"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_skipped_dependency_comments() {
        let dir = temp_project("skipped");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\n\n[dependencies]\nlocal = { path = \"../local\" }\n",
        )
        .unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = convert_dir(&dir).unwrap();
        assert!(output.contains("# Skipped Cargo dependencies"));
        assert!(output.contains("# - local: path dependency"));
        assert!(!output.contains("target_link_crates"));
        let _ = fs::remove_dir_all(&dir);
    }
}
