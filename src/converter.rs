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
    /// Local path for path dependencies.
    pub path: Option<String>,
    /// Features requested by the dependency edge.
    pub features: Vec<String>,
    /// Whether the dependency's default features are enabled.
    pub default_features: bool,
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
    /// `package.links`, exported to the build script as `CARGO_MANIFEST_LINKS`.
    pub links: Option<String>,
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
        links: package_table
            .get("links")
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        dependencies,
        skipped,
    })
}

/// Parse a workspace member while resolving `foo.workspace = true` fields and
/// `workspace = true` dependencies against the workspace root manifest.
pub fn parse_cargo_toml_with_workspace(
    content: &str,
    workspace_content: Option<&str>,
) -> Result<CargoProject> {
    let value: toml::Value = toml::from_str(content).context("failed to parse Cargo.toml")?;
    let workspace = workspace_content
        .map(toml::from_str)
        .transpose()
        .context("failed to parse workspace Cargo.toml")?;
    let package_table = value
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| anyhow!("Cargo.toml is missing a [package] table"))?;
    let package = package_table
        .get("name")
        .and_then(toml::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| anyhow!("[package] is missing a name"))?;
    let workspace_package = workspace
        .as_ref()
        .and_then(|workspace| workspace.get("workspace"))
        .and_then(|workspace| workspace.get("package"))
        .and_then(toml::Value::as_table);

    let edition = package_table
        .get("edition")
        .and_then(|value| inherited_value(value, workspace_package))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "2021".to_string());

    let mut dependencies = Vec::new();
    let mut skipped = Vec::new();
    if let Some(table) = value.get("dependencies").and_then(toml::Value::as_table) {
        for (name, dependency) in table {
            match dependency_from_workspace(name, dependency, workspace.as_ref()) {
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
        edition,
        has_bin: false,
        has_lib: false,
        build_script: package_table
            .get("build")
            .and_then(toml::Value::as_str)
            .filter(|source| !source.trim().is_empty())
            .map(str::to_string),
        build_script_disabled: package_table.get("build").and_then(toml::Value::as_bool)
            == Some(false),
        links: package_table
            .get("links")
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        dependencies,
        skipped,
    })
}

fn inherited_value<'a>(
    value: &'a toml::Value,
    workspace_package: Option<&'a toml::Table>,
) -> Option<&'a toml::Value> {
    if let toml::Value::Table(table) = value {
        if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
            return workspace_package?.get("edition");
        }
    }
    Some(value)
}

fn dependency_from_workspace(
    name: &str,
    value: &toml::Value,
    workspace: Option<&toml::Value>,
) -> std::result::Result<Dependency, String> {
    let resolved = if let toml::Value::Table(table) = value {
        if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
            let root = workspace
                .and_then(|workspace| workspace.get("workspace"))
                .and_then(|workspace| workspace.get("dependencies"))
                .and_then(toml::Value::as_table)
                .and_then(|dependencies| dependencies.get(name))
                .ok_or_else(|| "workspace dependency is not declared".to_string())?;
            merge_dependency(root, value)
        } else {
            value.clone()
        }
    } else {
        value.clone()
    };

    let crate_name = name.replace('-', "_");
    match resolved {
        toml::Value::String(version) => Ok(Dependency {
            package: name.to_string(),
            crate_name,
            version,
            note: None,
            path: None,
            features: Vec::new(),
            default_features: true,
        }),
        toml::Value::Table(table) => {
            if table.contains_key("git") {
                return Err("git dependency".to_string());
            }
            let package = table
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(name)
                .to_string();
            let path = table
                .get("path")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            let version = table
                .get("version")
                .and_then(toml::Value::as_str)
                .map(str::to_string)
                .or_else(|| path.as_ref().map(|_| "0.0.0".to_string()))
                .ok_or_else(|| "missing version".to_string())?;
            let features: Vec<String> = table
                .get("features")
                .and_then(toml::Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut notes = Vec::new();
            if let Some(path) = &path {
                notes.push(format!("path dependency: {path}"));
            }
            if package != name {
                notes.push(format!("renamed from `{name}`"));
            }
            if table.get("optional").and_then(toml::Value::as_bool) == Some(true) {
                notes.push("optional".to_string());
            }
            if table.get("default-features").and_then(toml::Value::as_bool) == Some(false) {
                notes.push("default-features=false".to_string());
            }
            Ok(Dependency {
                package,
                crate_name,
                version,
                note: if notes.is_empty() {
                    None
                } else {
                    Some(notes.join("; "))
                },
                path,
                features,
                default_features: table
                    .get("default-features")
                    .and_then(toml::Value::as_bool)
                    != Some(false),
            })
        }
        _ => Err("unsupported dependency value".to_string()),
    }
}

fn merge_dependency(root: &toml::Value, local: &toml::Value) -> toml::Value {
    match (root, local) {
        (toml::Value::Table(root_table), toml::Value::Table(local_table)) => {
            let mut merged = root_table.clone();
            for (key, value) in local_table {
                if key == "workspace" {
                    continue;
                }
                if key == "features" {
                    if let (Some(toml::Value::Array(root_features)), toml::Value::Array(extra)) =
                        (merged.get("features"), value)
                    {
                        let mut combined = root_features.clone();
                        combined.extend(extra.clone());
                        merged.insert("features".to_string(), toml::Value::Array(combined));
                        continue;
                    }
                }
                merged.insert(key.clone(), value.clone());
            }
            toml::Value::Table(merged)
        }
        (toml::Value::String(version), toml::Value::Table(local_table)) => {
            let mut merged = toml::Table::new();
            merged.insert("version".to_string(), toml::Value::String(version.clone()));
            for (key, value) in local_table {
                if key != "workspace" {
                    merged.insert(key.clone(), value.clone());
                }
            }
            toml::Value::Table(merged)
        }
        _ => root.clone(),
    }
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
    let workspace_manifest = find_workspace_manifest(dir);
    let workspace_content = workspace_manifest
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok());
    let mut project = if let Some(workspace_content) = workspace_content.as_deref() {
        parse_cargo_toml_with_workspace(&content, Some(workspace_content))?
    } else {
        parse_cargo_toml(&content)?
    };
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
    if let Some(links) = &project.links {
        if project.has_lib {
            output.push_str(&format!(
                "target_links_name({library_name} {})\n",
                links_token(links)
            ));
        }
        if project.has_bin {
            output.push_str(&format!(
                "target_links_name({} {})\n",
                project.crate_name,
                links_token(links)
            ));
        }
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
            path: None,
            features: Vec::new(),
            default_features: true,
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
                path: None,
                features: table
                    .get("features")
                    .and_then(toml::Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                default_features: table
                    .get("default-features")
                    .and_then(toml::Value::as_bool)
                    != Some(false),
            })
        }
        _ => Err("unsupported dependency value".to_string()),
    }
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Emit a `target_links_name` value, quoting it when it is not a bare token.
fn links_token(value: &str) -> String {
    if value.chars().any(char::is_whitespace) {
        quote_arg(value)
    } else {
        escape(value)
    }
}

/// Convert a Cargo workspace member using `cargo metadata` as the dependency
/// graph oracle.
///
/// The lockfile remains the source of truth for exact versions: every package
/// reported by Cargo is checked against `Cargo.lock`.  Cargo's metadata is used
/// only to obtain the resolved feature sets and the platform-filtered edges,
/// which are expensive to reproduce correctly for large workspaces such as
/// Ruffle.
fn find_workspace_manifest(dir: &Path) -> Option<std::path::PathBuf> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let manifest = candidate.join("Cargo.toml");
        if manifest.is_file() {
            if let Ok(content) = fs::read_to_string(&manifest) {
                if content.lines().any(|line| line.trim() == "[workspace]") {
                    return Some(manifest);
                }
            }
        }
        current = candidate.parent();
    }
    None
}

pub fn detect_workspace(dir: &Path) -> bool {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let manifest = candidate.join("Cargo.toml");
        if manifest.is_file() {
            if let Ok(content) = fs::read_to_string(&manifest) {
                if content.lines().any(|line| line.trim() == "[workspace]") {
                    return candidate.join("Cargo.lock").is_file();
                }
            }
        }
        current = candidate.parent();
    }
    false
}

/// Convert the Cargo workspace in `dir` into an RMakefile.
///
/// `target` selects the triple Cargo resolves for. `None` means the native
/// host, which is what `cargo build` does without `--target`.
pub fn convert_workspace_dir(dir: &Path, target: Option<&str>) -> Result<String> {
    // Resolve for the platform `cargo build` would use: the host triple when no
    // `--target` is given. Unfiltered `cargo metadata` reports every platform's
    // dependencies, which would drag `cfg(windows)` crates into a Linux build.
    let platform = target.map(str::to_string).or_else(host_triple);
    let metadata = run_cargo_metadata(dir, platform.as_deref())?;
    let lockfile = read_lockfile(dir)?;
    let tree = run_cargo_tree(dir, platform.as_deref());
    let graph = MetadataGraph::parse(&metadata, dir, tree.as_ref())?;
    if let Some(lockfile) = &lockfile {
        graph.verify_lockfile(lockfile)?;
    }
    graph.render(dir, target)
}

/// Cargo's own package-scoped resolution: the packages it would build for
/// `target` and the features it unifies for each of them.
///
/// `cargo metadata` resolves a whole workspace, so its per-node feature sets
/// can enable features a single-package build never turns on. The tree is the
/// authority for both the package set and the feature sets, which keeps the
/// generated RMakefile consistent with what `cargo build` would do.
#[derive(Debug, Default)]
struct CargoTree {
    active: std::collections::HashSet<String>,
    features: std::collections::HashMap<String, Vec<String>>,
}

impl CargoTree {
    /// Whether the tree mentions this package under any version.
    fn mentions(&self, name: &str) -> bool {
        self.active
            .iter()
            .any(|entry| entry.split(' ').next() == Some(name))
    }
}

fn run_cargo_tree(dir: &Path, target: Option<&str>) -> Option<CargoTree> {
    let mut command = std::process::Command::new("cargo");
    // Deduplicated output keeps every `feature "x"` line (each pair prints at
    // least once) while avoiding the exponential blow-up `--no-dedupe` causes
    // on large workspaces.
    // `--workspace` is required: a manifest that narrows `default-members`
    // makes plain `cargo tree` print only those members' subtrees, so a package
    // reachable solely from another member is absent from `active` and gets
    // rejected below. Ruffle (default-members = ["desktop"]) lost `rayon-core`
    // that way and every dependent of `rayon` failed to compile.
    command.args([
        "tree",
        "--workspace",
        "-e",
        "normal,build,features",
        "--prefix",
        "none",
        "--format",
        "{p}",
    ]);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    let output = command.current_dir(dir).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut tree = CargoTree::default();
    let mut features: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(index) = line.find(" feature \"") {
            let name = line[..index].split_whitespace().last().unwrap_or_default();
            let feature = line[index + " feature \"".len()..]
                .split('"')
                .next()
                .unwrap_or_default();
            if !name.is_empty() && !feature.is_empty() {
                features
                    .entry(name.to_string())
                    .or_default()
                    .insert(feature.to_string());
            }
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(name), Some(version)) = (parts.next(), parts.next()) else {
            continue;
        };
        tree.active
            .insert(format!("{name} {}", version.trim_start_matches('v')));
    }
    tree.features = features
        .into_iter()
        .map(|(name, features)| (name, features.into_iter().collect()))
        .collect();
    Some(tree)
}

/// Host triple reported by `rustc -vV`, used as the default resolve platform.
fn host_triple() -> Option<String> {
    let output = std::process::Command::new("rustc").arg("-vV").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty())
}


fn run_cargo_metadata(dir: &Path, target: Option<&str>) -> Result<String> {
    let mut command = std::process::Command::new("cargo");
    command
        .arg("metadata")
        .arg("--format-version")
        .arg("1");
    if let Some(target) = target {
        command.arg("--filter-platform").arg(target);
    }
    let output = command
        .current_dir(dir)
        .output()
        .with_context(|| "failed to run `cargo metadata`")?;
    if !output.status.success() {
        bail!(
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("cargo metadata emitted invalid UTF-8")
}

fn read_lockfile(dir: &Path) -> Result<Option<crate::lockfile::Lockfile>> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let path = candidate.join("Cargo.lock");
        if path.is_file() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            return Ok(Some(crate::lockfile::Lockfile::parse(&content)?));
        }
        current = candidate.parent();
    }
    Ok(None)
}

#[derive(Debug, Clone)]
struct MetaTarget {
    kind: Vec<String>,
    crate_types: Vec<String>,
    src_path: String,
}

#[derive(Debug, Clone)]
struct MetaPackage {
    id: String,
    name: String,
    version: String,
    edition: String,
    manifest_path: String,
    source: Option<String>,
    /// `package.links` from `cargo metadata`.
    links: Option<String>,
    targets: Vec<MetaTarget>,
    authors: Vec<String>,
    description: Option<String>,
    homepage: Option<String>,
    repository: Option<String>,
    license: Option<String>,
    license_file: Option<String>,
    rust_version: Option<String>,
    features: Vec<(String, Vec<String>)>,
    requests: Vec<MetaRequest>,
}

#[derive(Debug, Clone)]
struct MetaDep {
    name: String,
    pkg: String,
    kinds: Vec<Option<String>>,
    /// Set when the dependency is declared for every platform.
    unconditional: bool,
}

/// One entry of `packages[].dependencies`: the features a package *requests*
/// from a dependency. Cargo unions these across the whole resolve graph.
#[derive(Debug, Clone)]
struct MetaRequest {
    name: String,
    req: String,
    features: Vec<String>,
    uses_default_features: bool,
    kind: Option<String>,
}

#[derive(Debug, Clone)]
struct MetaNode {
    id: String,
    features: Vec<String>,
    deps: Vec<MetaDep>,
}

struct MetadataGraph {
    packages: Vec<MetaPackage>,
    nodes: Vec<MetaNode>,
    /// Primary root, used to name the generated `project(...)`.
    root: String,
    /// Every package the dependency closure is seeded from: the root package,
    /// or all workspace members when the root manifest declares only
    /// `[workspace]`.
    roots: Vec<String>,
    target_ids: std::collections::HashMap<String, String>,
    crate_names: std::collections::HashMap<String, String>,
    host_set: std::collections::HashSet<String>,
    build_scripts: std::collections::HashMap<String, String>,
    /// Graph-wide unified feature set per package id.
    unified_features: std::collections::HashMap<String, Vec<String>>,
    /// `[build-dependencies]` of each package id, as package ids.
    build_deps: std::collections::HashMap<String, Vec<String>>,
    /// `rustflags` from the project's `.cargo/config.toml`, applied to every
    /// rustc invocation (`web_sys_unstable_apis` is a `--cfg`, not a feature).
    cargo_rustflags: Vec<String>,
}

/// How a dependency entered the conversion closure.
enum Admission {
    /// Not part of this build; drop the edge.
    Rejected,
    /// Present as a package line in `cargo tree`.
    Tree,
    /// Only implied by a feature name of the parent; its own subtree is
    /// unelided and therefore admitted wholesale.
    Feature,
}

/// Decide whether a dependency belongs to the build.
///
/// Packages present in the deduplicated tree are admitted directly. A package
/// that only appears as a feature name of its parent is admitted too, because
/// `cargo tree` elides the subtree of a node it printed before that feature was
/// active (`wgpu-hal` -> `portable-atomic` -> `portable-atomic-util`).
fn admit(
    tree: Option<&CargoTree>,
    package_by_id: &std::collections::HashMap<&str, &MetaPackage>,
    parent: Option<&MetaPackage>,
    parent_features: &[String],
    dep: &MetaDep,
) -> Admission {
    let Some(tree) = tree else {
        return Admission::Tree;
    };
    // A dependency declared without a platform guard is compiled wherever its
    // parent is, so the tree's silence about it means nothing.
    if dep.unconditional {
        return Admission::Tree;
    }
    let dep_id = dep.pkg.as_str();
    let Some(dep) = package_by_id.get(dep_id) else {
        return Admission::Tree;
    };
    if tree
        .active
        .contains(&format!("{} {}", dep.name, dep.version))
    {
        return Admission::Tree;
    }
    // A name the tree never prints at all is an omission, not a decision: it
    // drops target-specific dependencies (`cc`'s `jobserver`, `pest`'s whole
    // subtree) that the metadata graph still activates.
    if !tree.mentions(&dep.name) {
        return Admission::Tree;
    }
    let hyphen = dep.name.as_str();
    let underscore = dep.name.replace('-', "_");
    let names_dep = |name: &str| name == hyphen || name == underscore;
    let named_by_feature = parent.is_some_and(|parent| {
        tree.features.get(&parent.name).is_some_and(|features| {
            features.iter().any(|feature| names_dep(feature))
        })
    });
    // `cargo tree` keys features by package name and misses what only the
    // workspace-wide resolution enables, so also follow the metadata graph:
    // an active feature that spells out this dependency activates it.
    let implied = parent.is_some_and(|parent| {
        parent_features.iter().any(|feature| {
            parent
                .features
                .iter()
                .find(|(name, _)| name == feature)
                .is_some_and(|(_, values)| {
                    values.iter().any(|value| {
                        let value = value.trim_start_matches("dep:");
                        names_dep(value.split('/').next().unwrap_or(value))
                    })
                })
        })
    });
    if named_by_feature || implied {
        Admission::Feature
    } else {
        Admission::Rejected
    }
}

fn effective_features(
    package: &MetaPackage,
    base: &[String],
    dep_names: &std::collections::HashSet<&str>,
) -> Vec<String> {
    base.iter()
        .filter(|feature| {
            let Some((_, values)) = package.features.iter().find(|(name, _)| name == *feature)
            else {
                return true;
            };
            let required: Vec<&str> = values
                .iter()
                .filter_map(|value| value.strip_prefix("dep:"))
                .collect();
            // `any_zlib`/`any_c_zlib` are the backend selectors flate2 uses in
            // `cfg`s; a feature list that keeps `zlib-rs` but drops `any_zlib`
            // compiles both the pure-Rust and the miniz backends and fails with
            // ambiguous glob imports.
            if matches!(feature.as_str(), "any_zlib" | "any_c_zlib") {
                let pure_rust = base
                    .iter()
                    .any(|name| name == "zlib-rs" || name == "zlib_rs");
                if pure_rust {
                    return true;
                }
                return ["libz-sys", "cloudflare-zlib-sys", "libz-ng-sys"].iter().any(|dep| {
                    dep_names.iter().any(|name| name == dep || *name == dep.replace('-', "_"))
                });
            }
            // A feature that also enables another feature is real even when its
            // optional dependencies belong to another platform: `arboard`'s
            // `image-data` turns on `image`, and only its `objc2-*` half is
            // macOS-only.
            let enables_feature = values
                .iter()
                .any(|value| !value.starts_with("dep:") && !value.contains('/'));
            if enables_feature || required.is_empty() {
                return true;
            }
            required.iter().any(|dep| {
                let underscore = dep.replace('-', "_");
                let hyphen = dep.replace('_', "-");
                dep_names.iter().any(|name| *name == *dep || *name == underscore || *name == hyphen)
            })
        })
        .cloned()
        .collect()
}

/// Feature sets for each package in `closure`, as `cargo tree` resolved them.
///
/// The tree lists the features each transitive edge activates, so the union
/// over every occurrence is exactly the set Cargo compiles with. Three gaps are
/// filled from the manifests:
///
/// * the root package has no incoming edge, so it keeps its default features
///   (what `cargo build` enables without `--features`);
/// * `cargo tree` does not render the root's own edges, so the root's requests
///   on its direct dependencies are applied explicitly;
/// * `dep/feature` entries (`std = ["serde_core/std"]`) activate features on
///   other crates, which is resolved to a fixed point below.
fn tree_features(
    closure: &std::collections::HashSet<String>,
    package_by_id: &std::collections::HashMap<&str, &MetaPackage>,
    tree: &CargoTree,
    roots: &std::collections::HashSet<&str>,
    node_by_id: &std::collections::HashMap<&str, &MetaNode>,
) -> std::collections::HashMap<String, Vec<String>> {
    let mut unified: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        std::collections::HashMap::new();
    // `cargo tree` prints features per package *name*, so two versions of one
    // crate would otherwise share a feature set. Their resolved features are
    // only trustworthy when the name is unique; the metadata graph knows them
    // per package id either way.
    let mut name_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for id in closure {
        if let Some(package) = package_by_id.get(id.as_str()) {
            *name_counts.entry(package.name.as_str()).or_default() += 1;
        }
    }
    for id in closure {
        let Some(package) = package_by_id.get(id.as_str()) else {
            continue;
        };
        let mut features: std::collections::BTreeSet<String> = node_by_id
            .get(id.as_str())
            .map(|node| node.features.iter().cloned().collect())
            .unwrap_or_default();
        if name_counts.get(package.name.as_str()) == Some(&1) {
            if let Some(tree_features) = tree.features.get(&package.name) {
                features.extend(tree_features.iter().cloned());
            }
        }
        if roots.contains(id.as_str()) {
            features.insert("default".to_string());
        }
        unified.insert(id.clone(), features);
    }
    // A direct dependency declared with default features enabled gets its
    // `default` feature; the tree never renders the root's own edges.
    let mut by_name: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for id in closure {
        if let Some(package) = package_by_id.get(id.as_str()) {
            by_name.entry(package.name.as_str()).or_insert(id.as_str());
        }
    }
    for root in roots {
        let Some(root_package) = package_by_id.get(root) else {
            continue;
        };
        for request in &root_package.requests {
            if request.kind.as_deref() == Some("dev") {
                continue;
            }
            let Some(id) = resolve_dependency(&by_name, &request.name) else {
                continue;
            };
            if let Some(entry) = unified.get_mut(id) {
                entry.extend(request.features.iter().cloned());
                if request.uses_default_features {
                    entry.insert("default".to_string());
                }
            }
        }
    }
    resolve_feature_graph(&mut unified, package_by_id, closure, node_by_id);
    unified
        .into_iter()
        .map(|(id, features)| (id, features.into_iter().collect()))
        .collect()
}

/// Run feature resolution to a fixed point over the closure.
///
/// Two rules interact: a feature implies other features of the same crate
/// (`derive = ["serde_derive"]`), and it can enable features of a dependency
/// (`std = ["serde_core/std"]`). Applying both until nothing changes yields
/// the same cfg set Cargo passes to rustc.
fn resolve_feature_graph(
    unified: &mut std::collections::HashMap<String, std::collections::BTreeSet<String>>,
    package_by_id: &std::collections::HashMap<&str, &MetaPackage>,
    closure: &std::collections::HashSet<String>,
    node_by_id: &std::collections::HashMap<&str, &MetaNode>,
) {
    let mut by_name: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for id in closure {
        if let Some(package) = package_by_id.get(id.as_str()) {
            by_name.entry(package.name.as_str()).or_insert(id.as_str());
        }
    }
    loop {
        let mut changed = false;
        let snapshot: Vec<(String, std::collections::BTreeSet<String>)> = unified
            .iter()
            .map(|(id, features)| (id.clone(), features.clone()))
            .collect();
        for (id, features) in &snapshot {
            let Some(package) = package_by_id.get(id.as_str()) else {
                continue;
            };
            for feature in features {
                let Some((_, values)) = package.features.iter().find(|(name, _)| name == feature)
                else {
                    continue;
                };
                for value in values {
                    let Some((dependency, feature)) = value.split_once('/') else {
                        continue;
                    };
                    let dependency = dependency.trim_end_matches('?');
                    // The node's own edges name the exact package version this
                    // feature refers to; a name lookup picks the wrong one when
                    // two versions of the dependency are in the graph.
                    let by_edge = node_by_id.get(id.as_str()).and_then(|node| {
                        node.deps
                            .iter()
                            .find(|dep| {
                                dep.name.replace('-', "_") == dependency.replace('-', "_")
                            })
                            .map(|dep| dep.pkg.as_str())
                            .filter(|pkg| closure.contains(*pkg))
                    });
                    let Some(dependency_id) =
                        by_edge.or_else(|| resolve_dependency(&by_name, dependency))
                    else {
                        continue;
                    };
                    if let Some(entry) = unified.get_mut(dependency_id) {
                        if entry.insert(feature.to_string()) {
                            changed = true;
                        }
                    }
                }
            }
        }
        for (id, features) in unified.iter_mut() {
            let Some(package) = package_by_id.get(id.as_str()) else {
                continue;
            };
            let before = features.len();
            expand_implied_features(package, features);
            if features.len() != before {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Map a dependency name to the package id it resolves to in `by_name`.
fn resolve_dependency<'a>(
    by_name: &std::collections::HashMap<&'a str, &'a str>,
    dependency: &str,
) -> Option<&'a str> {
    let underscored = dependency.replace('-', "_");
    let hyphenated = dependency.replace('_', "-");
    by_name
        .get(dependency)
        .or_else(|| by_name.get(underscored.as_str()))
        .or_else(|| by_name.get(hyphenated.as_str()))
        .copied()
}

/// Union the feature sets of every package across the whole resolve graph.
///
/// Cargo unifies features: if *any* dependent enables `serde/derive`, the one
/// `serde` rlib that gets compiled has `derive` enabled. `cargo metadata`
/// already reports that union per node, and the features each dependent
/// *requests* are unioned in as well so a stale or filtered resolve graph
/// cannot drop a feature. Implied features (`derive = ["serde_derive"]`) are
/// expanded transitively; `dep:` and `dep/feature` entries only activate
/// dependencies, so they are left to `effective_features`.
fn unify_features(
    closure: &std::collections::HashSet<String>,
    package_by_id: &std::collections::HashMap<&str, &MetaPackage>,
    node_by_id: &std::collections::HashMap<&str, &MetaNode>,
) -> std::collections::HashMap<String, Vec<String>> {
    let mut unified: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        std::collections::HashMap::new();
    for id in closure {
        let mut features: std::collections::BTreeSet<String> = node_by_id
            .get(id.as_str())
            .map(|node| node.features.iter().cloned().collect())
            .unwrap_or_default();
        let Some(package) = package_by_id.get(id.as_str()) else {
            unified.insert(id.clone(), features);
            continue;
        };
        for dependent in closure {
            let Some(dependent_package) = package_by_id.get(dependent.as_str()) else {
                continue;
            };
            for request in &dependent_package.requests {
                if request.kind.as_deref() == Some("dev") || request.name != package.name {
                    continue;
                }
                let matches_version = crate::semver::VersionReq::parse(&request.req)
                    .ok()
                    .zip(crate::semver::Version::parse(&package.version).ok())
                    .map(|(req, version)| req.matches(&version))
                    .unwrap_or(true);
                if !matches_version {
                    continue;
                }
                features.extend(request.features.iter().cloned());
            }
        }
        unified.insert(id.clone(), features);
    }
    resolve_feature_graph(&mut unified, package_by_id, closure, node_by_id);
    unified
        .into_iter()
        .map(|(id, features)| (id, features.into_iter().collect()))
        .collect()
}

/// Add the features implied by an enabled feature (`a = ["b"]` enables `b`).
fn expand_implied_features(
    package: &MetaPackage,
    features: &mut std::collections::BTreeSet<String>,
) {
    loop {
        let mut added = false;
        for feature in features.clone() {
            let Some((_, values)) = package.features.iter().find(|(name, _)| *name == feature)
            else {
                continue;
            };
            for value in values {
                if value.starts_with("dep:") || value.contains('/') {
                    continue;
                }
                if features.insert(value.clone()) {
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }
}

impl MetadataGraph {
    fn parse(
        metadata: &str,
        dir: &Path,
        tree: Option<&CargoTree>,
    ) -> Result<Self> {
        let value = crate::json::parse(metadata).context("failed to parse cargo metadata JSON")?;
        let packages: Vec<MetaPackage> = value
            .get("packages")
            .and_then(crate::json::Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(parse_package)
            .collect();
        let nodes: Vec<MetaNode> = value
            .get("resolve")
            .and_then(|resolve| resolve.get("nodes"))
            .and_then(crate::json::Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(parse_node)
            .collect();
        let root_manifest = fs::canonicalize(dir.join("Cargo.toml")).ok();
        let root_package = root_manifest.as_ref().and_then(|root_manifest| {
            packages.iter().find(|package| {
                fs::canonicalize(&package.manifest_path)
                    .ok()
                    .as_ref()
                    == Some(root_manifest)
            })
        });
        let roots: Vec<String> = match root_package {
            // The root manifest is itself a package: seed from it alone.
            Some(package) => vec![package.id.clone()],
            // A pure `[workspace]` manifest has no package of its own, so every
            // member is a root. Picking one arbitrarily silently dropped the rest.
            None => {
                let declared: Vec<String> = value
                    .get("workspace_members")
                    .and_then(crate::json::Value::as_array)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|member| member.as_str().map(str::to_string))
                    .collect();
                let members: Vec<String> = declared
                    .iter()
                    .filter(|member| packages.iter().any(|package| &package.id == *member))
                    .cloned()
                    .collect();
                if members.len() != declared.len() {
                    bail!(
                        "cannot resolve {} of {} workspace members from cargo metadata",
                        declared.len() - members.len(),
                        declared.len()
                    );
                }
                if members.is_empty() {
                    bail!(
                        "cannot determine workspace members; found {} candidate root packages",
                        packages.len()
                    );
                }
                // `workspace_default_members` is what `cargo build` selects at
                // the workspace root; it names the project and seeds first.
                let defaults: Vec<String> = value
                    .get("workspace_default_members")
                    .and_then(crate::json::Value::as_array)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|member| member.as_str().map(str::to_string))
                    .collect();
                let mut ordered: Vec<String> = defaults
                    .iter()
                    .filter(|member| members.contains(member))
                    .cloned()
                    .collect();
                let remaining: Vec<String> = members
                    .into_iter()
                    .filter(|member| !ordered.contains(member))
                    .collect();
                ordered.extend(remaining);
                ordered
            }
        };
        let root = roots[0].clone();
        let root_set: std::collections::HashSet<&str> =
            roots.iter().map(String::as_str).collect();

        let node_by_id: std::collections::HashMap<&str, &MetaNode> =
            nodes.iter().map(|node| (node.id.as_str(), node)).collect();
        let package_by_id: std::collections::HashMap<&str, &MetaPackage> =
            packages.iter().map(|package| (package.id.as_str(), package)).collect();

        let script_ids: std::collections::HashSet<&str> = packages
            .iter()
            .filter(|package| {
                package
                    .targets
                    .iter()
                    .any(|target| target.kind.iter().any(|kind| kind == "custom-build"))
            })
            .map(|package| package.id.as_str())
            .collect();

        let mut closure = std::collections::HashSet::new();
        let mut stack: Vec<String> = roots.clone();
        // Membership is decided by the deduplicated `cargo tree`, which is the only
        // package-scoped view Cargo offers (the workspace-wide `cargo metadata`
        // resolve also carries members this build never touches). Deduplication
        // elides the children of a repeated node, so a dependency activated by a
        // later feature occurrence (`wgpu-hal` -> `portable-atomic`) has no package
        // line; an optional dependency named by one of the parent's active
        // features is admitted explicitly.
        let mut unelided: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some(id) = stack.pop() {
            if !closure.insert(id.clone()) {
                continue;
            }
            let Some(node) = node_by_id.get(id.as_str()) else {
                continue;
            };
            let has_build_script = script_ids.contains(id.as_str());
            let expand_all = unelided.contains(&id);
            for dep in &node.deps {
                let wanted = dep.kinds.iter().any(|kind| {
                    kind.is_none() || (has_build_script && kind.as_deref() == Some("build"))
                });
                if !wanted {
                    continue;
                }
                if !root_set.contains(id.as_str()) && !expand_all {
                    match admit(
                        tree,
                        &package_by_id,
                        package_by_id.get(id.as_str()).copied(),
                        &node.features,
                        dep,
                    ) {
                        Admission::Rejected => continue,
                        Admission::Feature => {
                            unelided.insert(dep.pkg.clone());
                        }
                        Admission::Tree => {}
                    }
                }
                stack.push(dep.pkg.clone());
            }
        }

        let mut counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for id in &closure {
            if let Some(package) = package_by_id.get(id.as_str()) {
                *counts.entry(package.name.replace('-', "_")).or_default() += 1;
            }
        }
        let mut target_ids = std::collections::HashMap::new();
        let mut crate_names = std::collections::HashMap::new();
        for id in &closure {
            let Some(package) = package_by_id.get(id.as_str()) else {
                continue;
            };
            let crate_name = package.name.replace('-', "_");
            let target_id = if counts.get(&crate_name).copied().unwrap_or(0) > 1 {
                format!("{crate_name}_{}", sanitize_version(&package.version))
            } else {
                crate_name.clone()
            };
            target_ids.insert(id.clone(), target_id);
            crate_names.insert(id.clone(), crate_name);
        }

        let mut host_set = std::collections::HashSet::new();
        let mut host_stack: Vec<String> = closure
            .iter()
            .filter(|id| {
                package_by_id
                    .get(id.as_str())
                    .is_some_and(|package| package.has_proc_macro())
            })
            .cloned()
            .collect();
        while let Some(id) = host_stack.pop() {
            if !host_set.insert(id.clone()) {
                continue;
            }
            if let Some(node) = node_by_id.get(id.as_str()) {
                for dep in &node.deps {
                    if dep.kinds.iter().any(|kind| kind.is_none()) {
                        host_stack.push(dep.pkg.clone());
                    }
                }
            }
        }

        let mut build_scripts = std::collections::HashMap::new();
        for id in &closure {
            let Some(package) = package_by_id.get(id.as_str()) else {
                continue;
            };
            if let Some(script) = package
                .targets
                .iter()
                .find(|target| target.kind.iter().any(|kind| kind == "custom-build"))
            {
                build_scripts.insert(id.clone(), script.src_path.clone());
            }
        }

        let mut build_deps: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for id in &closure {
            let Some(node) = node_by_id.get(id.as_str()) else {
                continue;
            };
            let mut deps: Vec<String> = node
                .deps
                .iter()
                .filter(|dep| {
                    script_ids.contains(id.as_str())
                        && dep.kinds.iter().flatten().any(|kind| kind == "build")
                        && closure.contains(&dep.pkg)
                        && target_ids.contains_key(&dep.pkg)
                })
                .map(|dep| dep.pkg.clone())
                .collect();
            deps.sort();
            deps.dedup();
            if !deps.is_empty() {
                build_deps.insert(id.clone(), deps);
            }
        }

        let unified_features = match tree {
            Some(tree) => {
                tree_features(&closure, &package_by_id, tree, &root_set, &node_by_id)
            }
            None => unify_features(&closure, &package_by_id, &node_by_id),
        };

        Ok(MetadataGraph {
            packages: packages
                .into_iter()
                .filter(|package| closure.contains(&package.id))
                .collect(),
            nodes,
            root,
            roots,
            target_ids,
            crate_names,
            host_set,
            build_scripts,
            unified_features,
            build_deps,
            cargo_rustflags: cargo_config_rustflags(dir),
        })
    }

    fn verify_lockfile(&self, lockfile: &crate::lockfile::Lockfile) -> Result<()> {
        for package in &self.packages {
            if package.source.is_none() {
                continue;
            }
            if lockfile.get(&package.name, &package.version).is_none()
                && lockfile
                    .resolve(&package.name, &format!("={}", package.version))
                    .is_none()
            {
                bail!(
                    "package `{}` {} resolved by Cargo is missing from Cargo.lock",
                    package.name,
                    package.version
                );
            }
        }
        Ok(())
    }

    fn render(&self, dir: &Path, target: Option<&str>) -> Result<String> {
        let is_wasm = target.is_some_and(|triple| triple.starts_with("wasm32"));
        let root_package = self
            .packages
            .iter()
            .find(|package| package.id == self.root)
            .ok_or_else(|| anyhow!("root package is missing from metadata"))?;
        let root_crate = self
            .crate_names
            .get(&self.root)
            .cloned()
            .unwrap_or_else(|| root_package.name.replace('-', "_"));
        let mut output = String::new();
        output.push_str(&format!(
            "project({root_crate} EDITION {})\n",
            root_package.edition
        ));
        output.push_str(&format!(
            "# Generated from Cargo metadata; versions pinned by Cargo.lock.\n"
        ));

        let node_by_id: std::collections::HashMap<&str, &MetaNode> =
            self.nodes.iter().map(|node| (node.id.as_str(), node)).collect();

        let mut packages: Vec<&MetaPackage> = self.packages.iter().collect();
        packages.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.version.cmp(&right.version))
        });

        for package in &packages {
            let Some(library_id) = self.target_ids.get(&package.id) else {
                continue;
            };
            let is_member = self.roots.contains(&package.id);
            if let Some(meta_target) = package.library_target() {
                let source = relative_path(dir, Path::new(&meta_target.src_path));
                self.render_crate(
                    &mut output,
                    dir,
                    package,
                    library_id,
                    &source,
                    Some(meta_target),
                    None,
                    &node_by_id,
                    is_wasm,
                );
                output.push('\n');
            }
            if !is_member {
                continue;
            }
            let has_library = package.library_target().is_some();
            for bin in package.binary_targets() {
                let stem = Path::new(&bin.src_path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("main");
                let bin_id = match (has_library, stem) {
                    (false, "main") => library_id.clone(),
                    (true, "main") => format!("{library_id}_bin"),
                    _ => format!("{library_id}_{stem}"),
                };
                let source = relative_path(dir, Path::new(&bin.src_path));
                self.render_crate(
                    &mut output,
                    dir,
                    package,
                    &bin_id,
                    &source,
                    None,
                    has_library.then_some(library_id.as_str()),
                    &node_by_id,
                    is_wasm,
                );
                output.push('\n');
            }
        }

        if root_package.has_cdylib() && is_wasm {
            output.push_str(&format!("wasm_bindgen({root_crate} OUT_DIR wasm)\n"));
        }

        Ok(output)
    }

    /// Emit one crate target: a library-family target (`library` is the
    /// metadata target) or an executable for a workspace member's binary.
    fn render_crate(
        &self,
        output: &mut String,
        dir: &Path,
        package: &MetaPackage,
        target_id: &str,
        source: &str,
        library: Option<&MetaTarget>,
        self_lib: Option<&str>,
        node_by_id: &std::collections::HashMap<&str, &MetaNode>,
        is_wasm: bool,
    ) {
        let crate_name = self
            .crate_names
            .get(&package.id)
            .cloned()
            .unwrap_or_else(|| package.name.replace('-', "_"));
            match library {
        Some(meta_target) => {
            let is_cdylib = meta_target
                .crate_types
                .iter()
                .any(|crate_type| crate_type == "cdylib")
                && (self.roots.contains(&package.id)
                    || !meta_target
                        .crate_types
                        .iter()
                        .any(|crate_type| crate_type == "rlib"));
            if is_cdylib {
                output.push_str(&format!("add_rust_cdylib({target_id} SOURCES {source})\n"));
            } else if meta_target
                .crate_types
                .iter()
                .any(|crate_type| crate_type == "proc-macro")
            {
                output.push_str(&format!(
                    "add_rust_proc_macro({target_id} SOURCES {source})\n"
                ));
            } else {
                output.push_str(&format!("add_rust_library({target_id} SOURCES {source})\n"));
            }
        }
        None => output.push_str(&format!(
            "add_rust_executable({target_id} SOURCES {source})\n"
        )),
    }
    if target_id != &crate_name {
            output.push_str(&format!(
                "target_crate_name({target_id} {crate_name})\n"
            ));
        }
        output.push_str(&format!(
            "target_edition({target_id} EDITION {})\n",
            package.edition
        ));
        output.push_str(&render_package_env(target_id, package));
        let mut options: Vec<&str> = Vec::new();
        if package.source.is_some() {
            options.push("--cap-lints");
            options.push("allow");
        }
        options.extend(self.cargo_rustflags.iter().map(String::as_str));
        if !options.is_empty() {
            output.push_str(&format!(
                "target_compile_options({target_id} PRIVATE {})\n",
                options.join(" ")
            ));
        }
        let mut own_links: Vec<&str> = self_lib.into_iter().collect();
    if let Some(node) = node_by_id.get(package.id.as_str()) {
            let dep_names: std::collections::HashSet<&str> = node
                .deps
                .iter()
                .filter(|dep| {
                    dep.kinds.iter().any(|kind| kind.is_none())
                        && self.target_ids.contains_key(&dep.pkg)
                })
                .map(|dep| dep.name.as_str())
                .collect();
            let base_features = self
                .unified_features
                .get(&package.id)
                .cloned()
                .unwrap_or_else(|| node.features.clone());
            let features = effective_features(package, &base_features, &dep_names);
            if !features.is_empty() {
                output.push_str(&format!(
                    "target_features({target_id} PRIVATE {})\n",
                    features.join(" ")
                ));
            }
            let mut deps = own_links.drain(..).map(str::to_string).collect::<Vec<_>>();
            for dep in &node.deps {
                if !dep.kinds.iter().any(|kind| kind.is_none()) {
                    continue;
                }
                let Some(dep_target) = self.target_ids.get(&dep.pkg) else {
                    continue;
                };
                deps.push(dep_target.clone());
                let dep_crate = self
                    .crate_names
                    .get(&dep.pkg)
                    .cloned()
                    .unwrap_or_else(|| dep.name.clone());
                if dep.name != dep_crate {
                    output.push_str(&format!(
                        "target_extern_alias({target_id} {} {dep_target})\n",
                        dep.name
                    ));
                }
            }
            deps.sort();
            deps.dedup();
            if !deps.is_empty() {
                output.push_str(&format!(
                    "target_link_crates({target_id} PRIVATE {})\n",
                    deps.join(" ")
                ));
            }
        }
        if is_wasm {
            output.push_str(&format!(
                "target_compile_options({target_id} PRIVATE --cfg=web_sys_unstable_apis)\n"
            ));
            if !self.host_set.contains(&package.id) {
                output.push_str(&format!(
                    "target_compile_options({target_id} PRIVATE -C target-cpu=mvp)\n"
                ));
            }
        }

        if let Some(links) = &package.links {
            output.push_str(&format!(
                "target_links_name({target_id} {})\n",
                links_token(links)
            ));
        }
        if let Some(script) = self.build_scripts.get(&package.id) {
            let relative_script = relative_path(dir, Path::new(script));
            output.push_str(&format!(
                "target_build_script({target_id} SOURCES {relative_script})\n"
            ));
            if let Some(deps) = self.build_deps.get(&package.id) {
                let dep_targets: Vec<&str> = deps
                    .iter()
                    .filter_map(|id| self.target_ids.get(id))
                    .map(String::as_str)
                    .collect();
                if !dep_targets.is_empty() {
                    output.push_str(&format!(
                        "target_build_dependencies({target_id} PRIVATE {})\n",
                        dep_targets.join(" ")
                    ));
                    // Build dependencies get renamed too (`rustversion-compat =
                    // { package = "rustversion" }`), and the build script refers
                    // to the alias, not to the crate name.
                    let build_edges: Vec<&MetaDep> = node_by_id
                        .get(package.id.as_str())
                        .map(|node| {
                            node.deps
                                .iter()
                                .filter(|dep| {
                                    dep.kinds.iter().any(|kind| kind.as_deref() == Some("build"))
                                        && deps.contains(&dep.pkg)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    for dep in build_edges {
                        let Some(dep_target) = self.target_ids.get(&dep.pkg) else {
                            continue;
                        };
                        let dep_crate = self
                            .crate_names
                            .get(&dep.pkg)
                            .cloned()
                            .unwrap_or_else(|| dep.name.clone());
                        if dep.name != dep_crate {
                            output.push_str(&format!(
                                "target_extern_alias({target_id} {} {dep_target})\n",
                                dep.name
                            ));
                        }
                    }
                }
            }
        }
    }

}

fn parse_package(value: &crate::json::Value) -> Option<MetaPackage> {
    let targets = value
        .get("targets")?
        .as_array()?
        .iter()
        .filter_map(|target| {
            Some(MetaTarget {
                kind: string_array(target.get("kind")),
                crate_types: string_array(target.get("crate_types")),
                src_path: target.get("src_path")?.as_str()?.to_string(),
            })
        })
        .collect();
    Some(MetaPackage {
        id: value.get("id")?.as_str()?.to_string(),
        name: value.get("name")?.as_str()?.to_string(),
        version: value.get("version")?.as_str()?.to_string(),
        edition: value
            .get("edition")
            .and_then(crate::json::Value::as_str)
            .unwrap_or("2021")
            .to_string(),
        manifest_path: value.get("manifest_path")?.as_str()?.to_string(),
        source: value
            .get("source")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        links: value
            .get("links")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        authors: string_array(value.get("authors")),
        description: value
            .get("description")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        homepage: value
            .get("homepage")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        repository: value
            .get("repository")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        license: value
            .get("license")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        license_file: value
            .get("license_file")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        rust_version: value
            .get("rust_version")
            .and_then(crate::json::Value::as_str)
            .map(str::to_string),
        features: value
            .get("features")
            .and_then(crate::json::Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(name, values)| {
                        (
                            name.clone(),
                            values
                                .as_array()
                                .map(|items| {
                                    items
                                        .iter()
                                        .filter_map(|item| item.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        requests: value
            .get("dependencies")
            .and_then(crate::json::Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(MetaRequest {
                            name: entry.get("name")?.as_str()?.to_string(),
                            req: entry
                                .get("req")
                                .and_then(crate::json::Value::as_str)
                                .unwrap_or("*")
                                .to_string(),
                            features: string_array(entry.get("features")),
                            uses_default_features: entry
                                .get("uses_default_features")
                                .and_then(crate::json::Value::as_bool)
                                .unwrap_or(true),
                            kind: entry
                                .get("kind")
                                .and_then(crate::json::Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        targets,
    })
}

fn parse_node(value: &crate::json::Value) -> Option<MetaNode> {
    Some(MetaNode {
        id: value.get("id")?.as_str()?.to_string(),
        features: string_array(value.get("features")),
        deps: value
            .get("deps")?
            .as_array()?
            .iter()
            .filter_map(|dep| {
                let kinds = dep
                    .get("dep_kinds")
                    .and_then(crate::json::Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .map(|entry| {
                                entry
                                    .get("kind")
                                    .and_then(crate::json::Value::as_str)
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_else(|| vec![None]);
                let unconditional = dep
                    .get("dep_kinds")
                    .and_then(crate::json::Value::as_array)
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry
                                .get("target")
                                .and_then(crate::json::Value::as_str)
                                .is_none()
                        })
                    });
                Some(MetaDep {
                    name: dep.get("name")?.as_str()?.to_string(),
                    pkg: dep.get("pkg")?.as_str()?.to_string(),
                    kinds,
                    unconditional,
                })
            })
            .collect(),
    })
}

fn string_array(value: Option<&crate::json::Value>) -> Vec<String> {
    value
        .and_then(crate::json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(crate::json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl MetaPackage {
    fn library_target(&self) -> Option<&MetaTarget> {
        self.targets.iter().find(|target| {
            target
                .crate_types
                .iter()
                .any(|crate_type| matches!(crate_type.as_str(), "lib" | "rlib" | "cdylib" | "proc-macro"))
        })
    }



    fn binary_targets(&self) -> impl Iterator<Item = &MetaTarget> {
        self.targets
            .iter()
            .filter(|target| target.kind.iter().any(|kind| kind == "bin"))
    }

    fn has_proc_macro(&self) -> bool {
        self.targets.iter().any(|target| {
            target
                .crate_types
                .iter()
                .any(|crate_type| crate_type == "proc-macro")
        })
    }

    fn has_cdylib(&self) -> bool {
        self.targets.iter().any(|target| {
            target
                .crate_types
                .iter()
                .any(|crate_type| crate_type == "cdylib")
        })
    }
}

fn quote_arg(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// `rustflags` a project sets in `.cargo/config.toml`.
///
/// Ruffle needs `--cfg=web_sys_unstable_apis` from `[target.'cfg(all())']` for
/// its WebCodecs bindings; Cargo reads the file, and so must the converter.
fn cargo_config_rustflags(dir: &Path) -> Vec<String> {
    let mut flags: Vec<String> = Vec::new();
    let mut current = Some(dir);
    while let Some(directory) = current {
        let config = directory.join(".cargo").join("config.toml");
        let legacy = directory.join(".cargo").join("config");
        let path = if config.is_file() {
            Some(config)
        } else if legacy.is_file() {
            Some(legacy)
        } else {
            None
        };
        if let Some(path) = path {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(value) = crate::toml::from_str(&content) {
                    collect_rustflags(&value, &mut flags);
                }
            }
            break;
        }
        current = directory.parent();
    }
    flags.dedup();
    flags
}

fn collect_rustflags(config: &crate::toml::Value, flags: &mut Vec<String>) {
    let mut push = |value: &crate::toml::Value| match value {
        crate::toml::Value::String(text) => {
            flags.extend(text.split_whitespace().map(str::to_string));
        }
        crate::toml::Value::Array(items) => {
            flags.extend(
                items
                    .iter()
                    .filter_map(crate::toml::Value::as_str)
                    .map(str::to_string),
            );
        }
        _ => {}
    };
    if let Some(build) = config.get("build") {
        if let Some(rustflags) = build.get("rustflags") {
            push(rustflags);
        }
    }
    if let Some(targets) = config.get("target") {
        if let Some(table) = targets.as_table() {
            for (name, entry) in table {
                // `cfg(all())` and the host triple both apply everywhere here.
                if name.starts_with("cfg(") || name == &host_triple_or_default() {
                    if let Some(rustflags) = entry.get("rustflags") {
                        push(rustflags);
                    }
                }
            }
        }
    }
}

fn host_triple_or_default() -> String {
    let output = std::process::Command::new("rustc")
        .arg("-vV")
        .output()
        .ok();
    output
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
        })
        .unwrap_or_default()
}

fn render_package_env(target: &str, package: &MetaPackage) -> String {
    let core = package.version.split('+').next().unwrap_or(&package.version);
    let (core, pre) = core.split_once('-').unwrap_or((core, ""));
    let mut parts = core.split('.');
    let major = parts.next().unwrap_or("");
    let minor = parts.next().unwrap_or("");
    let patch = parts.next().unwrap_or("");
    let manifest_dir = Path::new(&package.manifest_path)
        .parent()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let values = [
        ("CARGO_PKG_NAME", package.name.clone()),
        ("CARGO_PKG_VERSION", package.version.clone()),
        ("CARGO_PKG_VERSION_MAJOR", major.to_string()),
        ("CARGO_PKG_VERSION_MINOR", minor.to_string()),
        ("CARGO_PKG_VERSION_PATCH", patch.to_string()),
        ("CARGO_PKG_VERSION_PRE", pre.to_string()),
        ("CARGO_PKG_AUTHORS", package.authors.join(":")),
        ("CARGO_PKG_DESCRIPTION", package.description.clone().unwrap_or_default()),
        ("CARGO_PKG_HOMEPAGE", package.homepage.clone().unwrap_or_default()),
        ("CARGO_PKG_REPOSITORY", package.repository.clone().unwrap_or_default()),
        ("CARGO_PKG_LICENSE", package.license.clone().unwrap_or_default()),
        ("CARGO_PKG_LICENSE_FILE", package.license_file.clone().unwrap_or_default()),
        ("CARGO_PKG_RUST_VERSION", package.rust_version.clone().unwrap_or_default()),
        ("CARGO_MANIFEST_DIR", manifest_dir),
    ];
    let mut output = String::new();
    for (name, value) in values {
        // Cargo always exports these, and build scripts `unwrap()` them, so an
        // empty value still has to be present (`CARGO_PKG_VERSION_PRE`).
        if value.is_empty() && !name.starts_with("CARGO_PKG_") {
            continue;
        }
        output.push_str(&format!(
            "target_env({target} {name} {})\n",
            quote_arg(&value)
        ));
    }
    output
}

fn sanitize_version(version: &str) -> String {
    version
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}

fn relative_path(from: &Path, to: &Path) -> String {
    let from = fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    let to = fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    let from_components: Vec<_> = from.components().collect();
    let to_components: Vec<_> = to.components().collect();
    let common = from_components
        .iter()
        .zip(to_components.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut result = std::path::PathBuf::new();
    for _ in common..from_components.len() {
        result.push("..");
    }
    for component in &to_components[common..] {
        result.push(component.as_os_str());
    }
    result.display().to_string()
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

    fn meta_package(name: &str, features: &[(&str, &[&str])]) -> MetaPackage {
        MetaPackage {
            id: format!("path+file:///tmp/{name}#{name}@0.1.0"),
            name: name.to_string(),
            version: "0.1.0".to_string(),
            source: None,
            links: None,
            manifest_path: format!("/tmp/{name}/Cargo.toml"),
            authors: vec![],
            description: None,
            homepage: None,
            repository: None,
            license: None,
            license_file: None,
            rust_version: None,
            edition: "2021".to_string(),
            features: features
                .iter()
                .map(|(name, values)| {
                    (
                        name.to_string(),
                        values.iter().map(|value| value.to_string()).collect(),
                    )
                })
                .collect(),
            requests: vec![],
            targets: vec![MetaTarget {
                kind: vec!["lib".to_string()],
                crate_types: vec!["lib".to_string()],
                src_path: format!("/tmp/{name}/src/lib.rs"),
            }],
        }
    }

    #[test]
    fn resolves_dependency_feature_activations() {
        // `serde` enables `serde_core/std` through its own `std` feature.
        let serde = meta_package(
            "serde",
            &[("std", &["serde_core/std"]), ("alloc", &["serde_core/alloc"])],
        );
        let serde_core = meta_package("serde_core", &[("std", &[]), ("alloc", &[])]);
        let closure: std::collections::HashSet<String> =
            [serde.id.clone(), serde_core.id.clone()].into_iter().collect();
        let package_by_id: std::collections::HashMap<&str, &MetaPackage> =
            [(&*serde.id, &serde), (&*serde_core.id, &serde_core)]
                .into_iter()
                .collect();
        let mut unified = std::collections::HashMap::new();
        unified.insert(
            serde.id.clone(),
            ["std".to_string()].into_iter().collect(),
        );
        unified.insert(serde_core.id.clone(), Default::default());
        resolve_feature_graph(
            &mut unified,
            &package_by_id,
            &closure,
            &std::collections::HashMap::new(),
        );
        let core = unified.get(&serde_core.id).unwrap();
        assert!(core.contains("std"));
        assert!(!core.contains("alloc"));
    }

    #[test]
    fn expands_implied_features_transitively() {
        // `derive` implies `serde_derive`, which is itself a feature.
        let serde = meta_package(
            "serde",
            &[
                ("derive", &["serde_derive"]),
                ("serde_derive", &["dep:serde_derive"]),
            ],
        );
        let mut features = ["derive".to_string()].into_iter().collect();
        expand_implied_features(&serde, &mut features);
        assert!(features.contains("serde_derive"));
        assert!(!features.contains("dep:serde_derive"));
    }

    #[test]
    fn drops_features_whose_optional_dependency_is_absent() {
        let serde = meta_package("serde", &[("serde_derive", &["dep:serde_derive"])]);
        let dep_names: std::collections::HashSet<&str> = Default::default();
        let features = effective_features(
            &serde,
            &["serde_derive".to_string(), "alloc".to_string()],
            &dep_names,
        );
        assert_eq!(features, vec!["alloc".to_string()]);
        let present: std::collections::HashSet<&str> = ["serde_derive"].into_iter().collect();
        let features = effective_features(
            &serde,
            &["serde_derive".to_string()],
            &present,
        );
        assert_eq!(features, vec!["serde_derive".to_string()]);
    }

    #[test]
    fn keeps_any_zlib_for_the_pure_rust_backend() {
        let flate2 = meta_package(
            "flate2",
            &[
                ("any_zlib", &["any_impl"]),
                ("any_impl", &[]),
                ("miniz_oxide", &["any_impl", "dep:miniz_oxide"]),
                ("zlib-rs", &["any_zlib", "dep:zlib-rs"]),
            ],
        );
        let deps: std::collections::HashSet<&str> = ["miniz_oxide", "zlib_rs"].into_iter().collect();
        let features = effective_features(
            &flate2,
            &[
                "any_impl".to_string(),
                "any_zlib".to_string(),
                "miniz_oxide".to_string(),
                "zlib-rs".to_string(),
            ],
            &deps,
        );
        assert!(features.contains(&"any_zlib".to_string()), "{features:?}");
        // Without a pure-Rust backend the selector still tracks the C crates.
        let features = effective_features(
            &flate2,
            &["any_zlib".to_string(), "miniz_oxide".to_string()],
            &deps,
        );
        assert!(!features.contains(&"any_zlib".to_string()), "{features:?}");
    }

    #[test]
    fn tree_features_fills_in_the_roots_direct_requests() {
        // `cargo tree` never renders the root's own edges, so the requests the
        // root declares on a direct dependency have to be applied here.
        let mut root = meta_package("app", &[("default", &[])]);
        root.requests.push(MetaRequest {
            name: "dep".to_string(),
            req: "^0.1".to_string(),
            features: vec!["extra".to_string()],
            uses_default_features: false,
            kind: None,
        });
        let dep = meta_package("dep", &[("extra", &["helper"]), ("helper", &[])]);
        let closure: std::collections::HashSet<String> =
            [root.id.clone(), dep.id.clone()].into_iter().collect();
        let package_by_id: std::collections::HashMap<&str, &MetaPackage> =
            [(&*root.id, &root), (&*dep.id, &dep)]
                .into_iter()
                .collect();
        let tree = CargoTree::default();
        let roots: std::collections::HashSet<&str> = [root.id.as_str()].into_iter().collect();
        let unified = tree_features(
            &closure,
            &package_by_id,
            &tree,
            &roots,
            &std::collections::HashMap::new(),
        );
        let features = unified.get(&dep.id).unwrap();
        assert!(features.contains(&"extra".to_string()));
        assert!(features.contains(&"helper".to_string()));
        assert!(!features.contains(&"default".to_string()));
        let root_features = unified.get(&root.id).unwrap();
        assert!(root_features.contains(&"default".to_string()));
    }

    #[test]
    fn tree_features_do_not_leak_between_versions_of_one_crate() {
        let mut old = meta_package("dep", &[]);
        old.id = "path+file:///tmp/dep#dep@0.1.0".to_string();
        old.version = "0.1.0".to_string();
        let mut new = meta_package("dep", &[]);
        new.id = "path+file:///tmp/dep#dep@0.2.0".to_string();
        new.version = "0.2.0".to_string();

        let mut tree = CargoTree::default();
        tree.features
            .insert("dep".to_string(), vec!["suggestions".to_string()]);
        let node = MetaNode {
            id: new.id.clone(),
            features: vec!["suggestions".to_string()],
            deps: vec![],
        };

        let closure: std::collections::HashSet<String> =
            [old.id.clone(), new.id.clone()].into_iter().collect();
        let package_by_id: std::collections::HashMap<&str, &MetaPackage> =
            [(&*old.id, &old), (&*new.id, &new)].into_iter().collect();
        let node_by_id: std::collections::HashMap<&str, &MetaNode> =
            [(&*new.id, &node)].into_iter().collect();
        let unified = tree_features(
            &closure,
            &package_by_id,
            &tree,
            &std::collections::HashSet::new(),
            &node_by_id,
        );
        assert!(unified[&new.id].contains(&"suggestions".to_string()));
        assert!(!unified[&old.id].contains(&"suggestions".to_string()));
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
    fn renders_package_links_from_manifest() {
        let dir = temp_project("links");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nedition = \"2021\"\nlinks = \"test_manifest_links\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let output = convert_dir(&dir).unwrap();
        assert!(
            output.contains("target_links_name(demo_lib test_manifest_links)\n"),
            "{output}"
        );
        assert!(
            output.contains("target_links_name(demo test_manifest_links)\n"),
            "{output}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_package_links_from_metadata() {
        let dir = temp_project("metadata-links");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nlinks = \"test_manifest_links\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        let root = dir.display();
        let metadata = format!(
            r#"{{"packages": [{{"id": "path+file://{root}#0.1.0", "name": "demo",
                "version": "0.1.0", "edition": "2021", "links": "test_manifest_links",
                "manifest_path": "{manifest}",
                "targets": [{{"kind": ["lib"], "crate_types": ["lib"],
                             "src_path": "{src}"}}]}}],
                "resolve": {{"nodes": [{{"id": "path+file://{root}#0.1.0",
                                        "features": [], "deps": []}}]}}}}"#,
            root = root,
            manifest = dir.join("Cargo.toml").display(),
            src = dir.join("src/lib.rs").display(),
        );
        let graph = MetadataGraph::parse(&metadata, &dir, None).unwrap();
        let output = graph.render(&dir, None).unwrap();
        assert!(
            output.contains("target_links_name(demo test_manifest_links)\n"),
            "{output}"
        );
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
    fn resolves_workspace_inheritance_and_path_dependencies() {
        let workspace = r#"
[workspace]
members = ["member"]

[workspace.package]
edition = "2024"

[workspace.dependencies]
serde = { version = "1.0", features = ["derive"] }
"#;
        let member = r#"
[package]
name = "member"
edition.workspace = true

[dependencies]
serde.workspace = true
local = { path = "../local" }
"#;
        let project = parse_cargo_toml_with_workspace(member, Some(workspace)).unwrap();
        assert_eq!(project.edition, "2024");
        let serde = project
            .dependencies
            .iter()
            .find(|dependency| dependency.package == "serde")
            .unwrap();
        assert_eq!(serde.version, "1.0");
        assert_eq!(serde.features, vec!["derive".to_string()]);
        let local = project
            .dependencies
            .iter()
            .find(|dependency| dependency.package == "local")
            .unwrap();
        assert_eq!(local.path.as_deref(), Some("../local"));
        assert_eq!(local.version, "0.0.0");
        assert!(project.skipped.is_empty());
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

    /// Build a cargo-metadata `packages` entry for a local member.
    fn fixture_package(dir: &Path, relative: &str, name: &str, bin: bool) -> String {
        let root = dir.join(relative);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        )
        .unwrap();
        let source_file = if bin { "main.rs" } else { "lib.rs" };
        fs::write(root.join("src").join(source_file), "").unwrap();
        let kind = if bin { "bin" } else { "lib" };
        format!(
            r#"{{"id": "path+file://{root}#0.1.0", "name": "{name}", "version": "0.1.0",
                "edition": "2021", "manifest_path": "{manifest}",
                "targets": [{{"kind": ["{kind}"], "crate_types": ["{kind}"],
                             "src_path": "{src}"}}]}}"#,
            root = root.display(),
            manifest = root.join("Cargo.toml").display(),
            src = root.join("src").join(source_file).display(),
        )
    }

    #[test]
    fn pure_workspace_manifest_converts_every_member() {
        let dir = temp_project("pure-workspace");
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\", \"apps/gamma\"]\n",
        )
        .unwrap();
        let alpha = fixture_package(&dir, "crates/alpha", "alpha", false);
        let beta = fixture_package(&dir, "crates/beta", "beta", false);
        let gamma = fixture_package(&dir, "apps/gamma", "gamma", true);
        let members = ["alpha", "beta", "gamma"]
            .iter()
            .map(|name| {
                let relative = if *name == "gamma" {
                    format!("apps/{name}")
                } else {
                    format!("crates/{name}")
                };
                format!(
                    r#""path+file://{}#0.1.0""#,
                    dir.join(relative).display()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let metadata = format!(
            r#"{{"packages": [{alpha}, {beta}, {gamma}],
                 "workspace_members": [{members}],
                 "resolve": {{"nodes": [
                    {{"id": "path+file://{}#0.1.0", "features": [], "deps": []}},
                    {{"id": "path+file://{}#0.1.0", "features": [], "deps": []}},
                    {{"id": "path+file://{}#0.1.0", "features": [], "deps": []}}]}}}}"#,
            dir.join("crates/alpha").display(),
            dir.join("crates/beta").display(),
            dir.join("apps/gamma").display(),
        );

        let graph = MetadataGraph::parse(&metadata, &dir, None).unwrap();
        assert_eq!(graph.roots.len(), 3);
        let output = graph.render(&dir, None).unwrap();
        assert!(output.contains("add_rust_library(alpha SOURCES"));
        assert!(output.contains("add_rust_library(beta SOURCES"));
        assert!(output.contains("add_rust_executable(gamma SOURCES"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emits_extern_alias_for_renamed_build_dependencies() {
        if std::process::Command::new("cargo")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = temp_project("renamed-build-dep");
        fs::create_dir_all(dir.join("rv/src")).unwrap();
        fs::write(
            dir.join("rv/Cargo.toml"),
            "[package]\nname = \"rv\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("rv/src/lib.rs"), "pub fn rv() {}\n").unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             \n[build-dependencies]\nrustversion_compat = { path = \"rv\", package = \"rv\" }\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn app() {}\n").unwrap();
        fs::write(dir.join("build.rs"), "fn main() {}\n").unwrap();

        let output = convert_workspace_dir(&dir, None).unwrap();
        assert!(
            output.contains("target_build_dependencies(app PRIVATE rv)"),
            "{output}"
        );
        assert!(
            output.contains("target_extern_alias(app rustversion_compat rv)"),
            "{output}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_covers_members_outside_default_members() {
        if std::process::Command::new("cargo")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = temp_project("default-members-tree");
        // `vendor` is excluded from the workspace: a path dependency living
        // under the workspace root becomes a member, and members are roots that
        // skip the admission check, which would hide the bug.
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"app\", \"tool\"]\n\
             default-members = [\"app\"]\nexclude = [\"vendor\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("app/src")).unwrap();
        fs::write(
            dir.join("app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("app/src/main.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(dir.join("tool/src")).unwrap();
        fs::write(
            dir.join("tool/Cargo.toml"),
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             \n[dependencies]\nextra = { path = \"../vendor/extra\" }\n",
        )
        .unwrap();
        fs::write(
            dir.join("tool/src/lib.rs"),
            "pub fn tool() -> u32 { extra::extra() }\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("vendor/extra/src")).unwrap();
        fs::write(
            dir.join("vendor/extra/Cargo.toml"),
            "[package]\nname = \"extra\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             \n[dependencies]\ndeep = { path = \"../deep\" }\n",
        )
        .unwrap();
        fs::write(
            dir.join("vendor/extra/src/lib.rs"),
            "pub fn extra() -> u32 { deep::deep() }\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("vendor/deep/src")).unwrap();
        fs::write(
            dir.join("vendor/deep/Cargo.toml"),
            "[package]\nname = \"deep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("vendor/deep/src/lib.rs"), "pub fn deep() -> u32 { 3 }\n").unwrap();

        let output = convert_workspace_dir(&dir, None).unwrap();
        assert!(output.contains("add_rust_library(tool SOURCES"), "{output}");
        assert!(output.contains("add_rust_library(extra SOURCES"), "{output}");
        assert!(output.contains("add_rust_library(deep SOURCES"), "{output}");
        assert!(
            output.contains("target_link_crates(tool PRIVATE extra)"),
            "{output}"
        );
        assert!(
            output.contains("target_link_crates(extra PRIVATE deep)"),
            "{output}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_without_members_is_an_error() {
        let dir = temp_project("workspace-no-members");
        fs::write(dir.join("Cargo.toml"), "[workspace]\n").unwrap();
        let alpha = fixture_package(&dir, "crates/alpha", "alpha", false);
        let metadata = format!(
            r#"{{"packages": [{alpha}], "resolve": {{"nodes": []}}}}"#
        );

        let error = match MetadataGraph::parse(&metadata, &dir, None) {
            Ok(_) => panic!("a workspace without members must not convert"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("cannot determine workspace members"),
            "unexpected error: {error}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_manifest_root_still_converts_only_its_own_closure() {
        let dir = temp_project("package-root");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = [\"crates/other\"]\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.rs"), "").unwrap();
        let other = fixture_package(&dir, "crates/other", "other", false);
        let metadata = format!(
            r#"{{"packages": [
                    {{"id": "path+file://{root}#0.1.0", "name": "app", "version": "0.1.0",
                      "edition": "2021", "manifest_path": "{manifest}",
                      "targets": [{{"kind": ["bin"], "crate_types": ["bin"],
                                   "src_path": "{src}"}}]}},
                    {other}],
                 "workspace_members": ["path+file://{root}#0.1.0",
                                       "path+file://{other_root}#0.1.0"],
                 "resolve": {{"nodes": [
                    {{"id": "path+file://{root}#0.1.0", "features": [], "deps": []}},
                    {{"id": "path+file://{other_root}#0.1.0", "features": [], "deps": []}}]}}}}"#,
            root = dir.display(),
            manifest = dir.join("Cargo.toml").display(),
            src = dir.join("src/main.rs").display(),
            other_root = dir.join("crates/other").display(),
        );

        let graph = MetadataGraph::parse(&metadata, &dir, None).unwrap();
        assert_eq!(graph.roots, vec!["path+file://".to_string() + &dir.display().to_string() + "#0.1.0"]);
        let output = graph.render(&dir, None).unwrap();
        assert!(output.contains("add_rust_executable(app SOURCES"));
        assert!(!output.contains("add_rust_library(other"));
        let _ = fs::remove_dir_all(&dir);
    }
}
