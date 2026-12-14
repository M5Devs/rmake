//! Native `build.rs` execution and Cargo directive emulation.
//!
//! Build scripts are compiled for the host with plain `rustc`, then executed
//! with the environment Cargo exposes to them. Their `cargo:` stdout directives
//! are translated into rustc flags, environment variables, and Ninja
//! dependencies for the target that declared them.

use crate::error::Result;
use crate::parser::{BuildScript, RMakefile};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Parsed output of one executed build script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildScriptOutput {
    pub target: String,
    pub source: String,
    pub out_dir: String,
    /// Values from `cargo:rustc-link-lib=...`, e.g. `static=foo`.
    pub link_libs: Vec<String>,
    /// Values from `cargo:rustc-link-search=...`, e.g. `native=/usr/lib`.
    pub link_search: Vec<String>,
    /// Values from `cargo:rustc-link-arg=...`.
    pub link_args: Vec<String>,
    /// Values from `cargo:rustc-cfg=...`.
    pub cfgs: Vec<String>,
    /// Values from `cargo:rustc-env=VAR=VALUE`.
    pub env: Vec<(String, String)>,
    /// Files from `cargo:rerun-if-changed=...`.
    pub rerun_if_changed: Vec<String>,
    /// Files generated in `OUT_DIR`, used as Ninja implicit dependencies.
    pub generated_files: Vec<String>,
    /// Messages from `cargo:warning=...`.
    pub warnings: Vec<String>,
}

impl BuildScriptOutput {
    /// Rustc flags contributed by this build script.
    pub fn rustc_flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        for cfg in &self.cfgs {
            flags.push("--cfg".to_string());
            flags.push(if cfg.contains('=') {
                format!("'{}'", cfg.replace('\'', "'\\''"))
            } else {
                cfg.clone()
            });
        }
        for search in &self.link_search {
            flags.push("-L".to_string());
            flags.push(search.clone());
        }
        for lib in &self.link_libs {
            flags.push("-l".to_string());
            flags.push(lib.clone());
        }
        for arg in &self.link_args {
            flags.push(format!("-C link-arg={arg}"));
        }
        flags
    }
}

/// Compile and execute every declared build script in the current directory.
pub fn execute_all(rmakefile: &mut RMakefile, release: bool, target: Option<&str>) -> Result<()> {
    let root = std::env::current_dir()?;
    execute_all_in(rmakefile, &root, release, target)
}

/// Compile and execute build scripts with `root` as the project directory.
///
/// `root` is explicit so tests can exercise the engine without changing the
/// process working directory.
pub fn execute_all_in(
    rmakefile: &mut RMakefile,
    root: &Path,
    release: bool,
    target: Option<&str>,
) -> Result<()> {
    let host = host_triple()?;
    let target_triple = target.unwrap_or(&host).to_string();
    let script_targets: std::collections::HashSet<&str> = rmakefile
        .build_scripts
        .iter()
        .map(|script| script.target.as_str())
        .collect();
    // Precomputed outputs emitted by the converter (for crates whose build
    // scripts were already run by Cargo) must survive a native build script
    // pass for other targets.
    let mut outputs: Vec<BuildScriptOutput> = rmakefile
        .build_script_outputs
        .drain(..)
        .filter(|output| !script_targets.contains(output.target.as_str()))
        .collect();
    for script in &rmakefile.build_scripts {
        let features = target_features(rmakefile, &script.target);
        outputs.push(run_one(
            script,
            root,
            release,
            &target_triple,
            &host,
            &features,
        )?);
    }
    rmakefile.build_script_outputs = outputs;
    Ok(())
}

/// Find the parsed output for `target`, if it has a build script.
pub fn output_for<'a>(
    rmakefile: &'a RMakefile,
    target: &str,
) -> Option<&'a BuildScriptOutput> {
    rmakefile
        .build_script_outputs
        .iter()
        .find(|output| output.target == target)
}

fn run_one(
    script: &BuildScript,
    root: &Path,
    release: bool,
    target_triple: &str,
    host_triple: &str,
    features: &[String],
) -> Result<BuildScriptOutput> {
    let source = root.join(&script.source);
    if !source.is_file() {
        bail!(
            "build script '{}' for target '{}' does not exist",
            source.display(),
            script.target
        );
    }
    let manifest_dir = source
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.to_path_buf());
    let manifest_dir = fs::canonicalize(&manifest_dir).unwrap_or(manifest_dir);

    let scripts_dir = root.join("build").join("build_scripts");
    let out_dir = root
        .join("build")
        .join("out_dirs")
        .join(sanitize_name(&script.target));
    fs::create_dir_all(&scripts_dir)?;
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)?;
    }
    fs::create_dir_all(&out_dir)?;
    let out_dir = fs::canonicalize(&out_dir).unwrap_or(out_dir);

    let binary = scripts_dir.join(format!("build_{}", sanitize_name(&script.target)));
    compile_build_script(&source, &binary)?;
    let output = run_build_script(
        &binary,
        &manifest_dir,
        &out_dir,
        release,
        target_triple,
        host_triple,
        &script.target,
        features,
    )?;

    let mut parsed = BuildScriptOutput {
        target: script.target.clone(),
        source: source.display().to_string(),
        out_dir: out_dir.display().to_string(),
        ..BuildScriptOutput::default()
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        parse_cargo_directive(line, &manifest_dir, &mut parsed)?;
    }
    for warning in &parsed.warnings {
        eprintln!("rmake: warning: {warning}");
    }
    parsed.generated_files = list_files(&out_dir);
    Ok(parsed)
}

fn compile_build_script(source: &Path, binary: &Path) -> Result<()> {
    let output = Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg(source)
        .arg("-o")
        .arg(binary)
        .output()
        .map_err(|error| anyhow!("failed to execute rustc for build script: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "failed to compile build script '{}':\n{}",
            source.display(),
            stderr
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_build_script(
    binary: &Path,
    manifest_dir: &Path,
    out_dir: &Path,
    release: bool,
    target_triple: &str,
    host_triple: &str,
    target_name: &str,
    features: &[String],
) -> Result<std::process::Output> {
    let mut command = Command::new(binary);
    command
        .current_dir(manifest_dir)
        .env("TARGET", target_triple)
        .env("HOST", host_triple)
        .env("OUT_DIR", out_dir)
        .env("OPT_LEVEL", if release { "3" } else { "0" })
        .env("PROFILE", if release { "release" } else { "debug" })
        .env("DEBUG", if release { "false" } else { "true" })
        .env("CARGO_MANIFEST_DIR", manifest_dir)
        .env("CARGO_PKG_NAME", target_name)
        .env("CARGO_PKG_VERSION", "0.0.0")
        .env("NUM_JOBS", "1");
    for feature in features {
        let key = format!(
            "CARGO_FEATURE_{}",
            feature
                .replace('-', "_")
                .replace('.', "_")
                .to_ascii_uppercase()
        );
        command.env(key, "1");
    }

    let output = command
        .output()
        .map_err(|error| anyhow!("failed to execute build script '{}': {error}", binary.display()))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "build script for target '{target_name}' failed with {}:\n{stdout}{stderr}",
            output.status
        );
    }
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(output)
}

fn parse_cargo_directive(
    line: &str,
    manifest_dir: &Path,
    output: &mut BuildScriptOutput,
) -> Result<()> {
    let line = line.trim();
    let directive = line
        .strip_prefix("cargo::")
        .or_else(|| line.strip_prefix("cargo:"));
    let Some(directive) = directive else {
        return Ok(());
    };
    let (key, value) = match directive.split_once('=') {
        Some((key, value)) => (key.trim(), value.trim()),
        None => (directive.trim(), ""),
    };
    match key {
        "rustc-link-lib" if !value.is_empty() => {
            push_unique(&mut output.link_libs, value.to_string())
        }
        "rustc-link-search" if !value.is_empty() => {
            let value = resolve_link_search(value, manifest_dir);
            push_unique(&mut output.link_search, value);
        }
        "rustc-cfg" if !value.is_empty() => push_unique(&mut output.cfgs, value.to_string()),
        "rustc-link-arg" if !value.is_empty() => {
            push_unique(&mut output.link_args, value.to_string())
        }
        "rustc-env" => {
            let Some((name, value)) = value.split_once('=') else {
                bail!("malformed cargo:rustc-env directive: {line}");
            };
            if !name.trim().is_empty() {
                output
                    .env
                    .push((name.trim().to_string(), value.trim().to_string()));
            }
        }
        "warning" => {
            output.warnings.push(value.to_string());
        }
        "rerun-if-changed" if !value.is_empty() => {
            let path = Path::new(value);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                manifest_dir.join(path)
            };
            push_unique(&mut output.rerun_if_changed, path.display().to_string());
        }
        "rerun-if-env-changed" => {}
        _ => {}
    }
    Ok(())
}

fn resolve_link_search(value: &str, manifest_dir: &Path) -> String {
    if let Some((kind, path)) = value.split_once('=') {
        if path.is_empty() || Path::new(path).is_absolute() {
            value.to_string()
        } else {
            format!("{kind}={}", manifest_dir.join(path).display())
        }
    } else if value.is_empty() || Path::new(value).is_absolute() {
        value.to_string()
    } else {
        manifest_dir.join(value).display().to_string()
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn list_files(directory: &Path) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(list_files(&path));
            } else if path.is_file() {
                files.push(path.display().to_string());
            }
        }
    }
    files.sort();
    files
}

fn target_features(rmakefile: &RMakefile, target: &str) -> Vec<String> {
    let mut features = active_features();
    if let Some(configured) = rmakefile
        .target_features
        .iter()
        .find(|configured| configured.target == target)
    {
        for feature in &configured.features {
            if !features.iter().any(|existing| existing == feature) {
                features.push(feature.clone());
            }
        }
    }
    features
}

fn active_features() -> Vec<String> {
    let mut features = Vec::new();
    for key in ["RMAKE_FEATURES", "CARGO_FEATURES"] {
        if let Ok(value) = std::env::var(key) {
            for feature in value.split([',', ' ', ';']) {
                let feature = feature.trim();
                if !feature.is_empty() && !features.iter().any(|existing| existing == feature) {
                    features.push(feature.to_string());
                }
            }
        }
    }
    features
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn host_triple() -> Result<String> {
    let output = Command::new("rustc")
        .arg("-vV")
        .output()
        .map_err(|error| anyhow!("failed to execute rustc -vV: {error}"))?;
    if !output.status.success() {
        bail!("rustc -vV failed with {}", output.status);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("rustc -vV did not report a host triple"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rmake-build-script-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_cargo_directives() {
        let mut output = BuildScriptOutput::default();
        let manifest = Path::new("/tmp/project");
        parse_cargo_directive("cargo:rustc-link-lib=static=foo", manifest, &mut output).unwrap();
        parse_cargo_directive(
            "cargo:rustc-link-search=native=/usr/local/lib",
            manifest,
            &mut output,
        )
        .unwrap();
        parse_cargo_directive("cargo:rustc-cfg=has_generated", manifest, &mut output).unwrap();
        parse_cargo_directive("cargo::rustc-cfg=modern_prefix", manifest, &mut output).unwrap();
        parse_cargo_directive(
            "cargo::rustc-link-search=native=libs",
            manifest,
            &mut output,
        )
        .unwrap();
        parse_cargo_directive("cargo:rustc-env=FOO=bar", manifest, &mut output).unwrap();
        parse_cargo_directive("cargo:warning=careful", manifest, &mut output).unwrap();
        parse_cargo_directive("cargo:rerun-if-changed=build.rs", manifest, &mut output).unwrap();
        assert_eq!(output.link_libs, vec!["static=foo"]);
        assert_eq!(
            output.link_search,
            vec![
                "native=/usr/local/lib",
                &format!("native={}", manifest.join("libs").display())
            ]
        );
        assert_eq!(output.cfgs, vec!["has_generated", "modern_prefix"]);
        assert_eq!(output.env, vec![("FOO".to_string(), "bar".to_string())]);
        assert_eq!(output.warnings, vec!["careful"]);
        assert_eq!(
            output.rerun_if_changed,
            vec![manifest.join("build.rs").display().to_string()]
        );
    }

    #[test]
    fn executes_build_script_and_collects_generated_code() {
        let dir = temp_dir("execute");
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             let out = std::env::var(\"OUT_DIR\").unwrap();\n\
             std::fs::write(std::path::Path::new(&out).join(\"generated.rs\"),\n\
                 \"pub fn message() -> &'static str { \\\"Hello from build.rs!\\\" }\\n\").unwrap();\n\
             println!(\"cargo:rustc-cfg=has_generated\");\n\
             println!(\"cargo:rerun-if-changed=build.rs\");\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        let output = &makefile.build_script_outputs[0];
        assert_eq!(output.cfgs, vec!["has_generated"]);
        assert_eq!(output.target, "demo");
        let generated = Path::new(&output.out_dir).join("generated.rs");
        assert!(generated.is_file());
        assert!(fs::read_to_string(generated)
            .unwrap()
            .contains("Hello from build.rs!"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_missing_build_script() {
        let dir = temp_dir("missing");
        let mut makefile = RMakefile::default();
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "missing.rs".to_string(),
        });
        assert!(execute_all_in(&mut makefile, &dir, false, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
