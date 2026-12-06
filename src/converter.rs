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
        dependencies,
        skipped,
    })
}

/// Read `Cargo.toml` from `dir`, detect targets, and render an RMakefile.
pub fn convert_dir(dir: &Path) -> Result<String> {
    let manifest = dir.join("Cargo.toml");
    let content = fs::read_to_string(&manifest)
        .with_context(|| format!("failed to read {}", manifest.display()))?;
    let mut project = parse_cargo_toml(&content)?;
    project.has_bin = dir.join("src/main.rs").is_file();
    project.has_lib = dir.join("src/lib.rs").is_file();
    if !project.has_bin && !project.has_lib {
        bail!("no src/main.rs or src/lib.rs found in {}", dir.display());
    }
    Ok(render(&project))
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
