//! Native `build.rs` execution and Cargo directive emulation.
//!
//! Build scripts are compiled for the host with plain `rustc`, then executed
//! with the environment Cargo exposes to them. Their `cargo:` stdout directives
//! are translated into rustc flags, environment variables, and Ninja
//! dependencies for the target that declared them.

use crate::error::Result;
use crate::hash::sha256_hex;
use crate::parser::{BuildScript, RMakefile};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

const STATE_FILE: &str = ".rmake-build-script-state";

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
    /// Values from `cargo:KEY=VALUE`, exported to dependents of a `links`
    /// crate as `DEP_<LINKS>_<KEY>`.
    pub metadata: Vec<(String, String)>,
}

/// rustc's `--cfg` argument for a `cargo:rustc-cfg` value.
///
/// rustc requires a value to be a string literal, so `key=value` becomes
/// `key="value"`; bare keys such as `unix` pass through unchanged.
pub fn cfg_flag(cfg: &str) -> String {
    let Some((key, value)) = cfg.split_once('=') else {
        return cfg.to_string();
    };
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        return cfg.to_string();
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{key}=\"{escaped}\"")
}

impl BuildScriptOutput {
    /// Rustc flags contributed by this build script.
    pub fn rustc_flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        for cfg in &self.cfgs {
            let flag = cfg_flag(cfg);
            flags.push("--cfg".to_string());
            flags.push(if flag.contains('=') {
                format!("'{}'", flag.replace('\'', "'\\''"))
            } else {
                flag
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

/// Compile every `[build-dependencies]` crate for the host.
///
/// Cargo links `build.rs` against the package's build dependencies. RMake
/// compiles that closure into `host/lib<crate>.rlib` before any build script
/// runs, then hands the artifacts to `rustc --extern`. The paths match the ones
/// Ninja emits for host libraries, so a following `rmake build` reuses them
/// instead of compiling the same crates twice.
///
/// Returns crate name (underscored) -> artifact path, relative to the project
/// root.
/// Compile `[build-dependencies]` for the host and return their artifacts.
///
/// Build scripts link these crates with `--extern`, so every artifact must
/// exist before the script that needs it runs. A build dependency can itself
/// have a build script (`target-lexicon` generates code into `OUT_DIR`), which
/// is run on demand before the crate is compiled.
pub fn ensure_host_dependencies(
    rmakefile: &RMakefile,
    root: &Path,
    release: bool,
    host: &str,
    outputs: &mut Vec<BuildScriptOutput>,
    artifacts: &mut HashMap<String, String>,
    targets: &[String],
) -> Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let mut stack = Vec::new();
    for target in targets {
        compile_build_dependency(
            target,
            rmakefile,
            root,
            release,
            host,
            outputs,
            artifacts,
            &mut stack,
        )?;
    }
    Ok(())
}

fn compile_build_dependency(
    name: &str,
    rmakefile: &RMakefile,
    root: &Path,
    release: bool,
    host: &str,
    outputs: &mut Vec<BuildScriptOutput>,
    artifacts: &mut HashMap<String, String>,
    stack: &mut Vec<String>,
) -> Result<String> {
    if let Some(artifact) = artifacts.get(name) {
        return Ok(artifact.clone());
    }
    if stack.iter().any(|entry| entry == name) {
        bail!(
            "cyclic build-dependency graph: {} -> {name}",
            stack.join(" -> ")
        );
    }
    let library = rmakefile
        .libraries
        .iter()
        .find(|library| library.name == name)
        .ok_or_else(|| anyhow!("build dependency '{name}' has no add_rust_library target"))?;

    stack.push(name.to_string());
    let mut dependencies: Vec<String> = rmakefile
        .build_dependencies
        .iter()
        .filter(|entry| entry.target == name)
        .flat_map(|entry| entry.dependencies.iter().cloned())
        .chain(
            rmakefile
                .links
                .iter()
                .filter(|link| link.target == name)
                .flat_map(|link| link.dependencies.iter().cloned()),
        )
        .collect();
    dependencies.sort();
    dependencies.dedup();
    let mut externs: HashMap<String, String> = HashMap::new();
    for dependency in &dependencies {
        let artifact = compile_build_dependency(
            dependency,
            rmakefile,
            root,
            release,
            host,
            outputs,
            artifacts,
            stack,
        )?;
        externs.insert(extern_name(rmakefile, name, dependency), artifact);
    }

    if let Some(script) = rmakefile
        .build_scripts
        .iter()
        .find(|script| script.target == name)
    {
        if !outputs.iter().any(|output| output.target == name) {
            let features = target_features(rmakefile, name);
            let envs = target_envs(rmakefile, name);
            let links = target_links(rmakefile, name);
            let edition = Some(crate::generator::target_edition(
                rmakefile,
                name,
                default_edition(rmakefile),
            ));
            let dep_envs = dependency_metadata_envs(rmakefile, name, outputs);
            let output = run_one(
                script,
                root,
                release,
                host,
                host,
                &features,
                &envs,
                &dep_envs,
                links,
                &externs,
                edition,
            )?;
            outputs.push(output);
        }
    }

    let script_output = outputs.iter().find(|output| output.target == name);
    let artifact = compile_host_library(rmakefile, library, root, &externs, script_output)?;
    artifacts.insert(name.to_string(), artifact.clone());
    stack.pop();
    Ok(artifact)
}

/// Name a dependency is imported under: a `target_extern_alias` rename wins,
/// then the target's real crate name (`syn_2_0_105` is `syn`), then its id.
fn extern_name(rmakefile: &RMakefile, dependent: &str, dependency: &str) -> String {
    rmakefile
        .extern_aliases
        .iter()
        .find(|alias| alias.target == dependent && alias.dependency == dependency)
        .map(|alias| alias.alias.replace('-', "_"))
        .unwrap_or_else(|| crate::generator::internal_crate_name(rmakefile, dependency))
}

/// Environment Cargo exposes to `rustc` when compiling a package: the
/// target's declared `target_env` values plus the manifest directory and
/// package name, which `env!()` reads at compile time.
fn host_compile_envs(
    rmakefile: &RMakefile,
    library: &crate::parser::RustLibrary,
    root: &Path,
) -> Vec<(String, String)> {
    let mut envs = target_envs(rmakefile, &library.name);
    if !envs.iter().any(|(key, _)| key == "CARGO_MANIFEST_DIR") {
        if let Some(dir) = crate_dir(root, library) {
            envs.push((
                "CARGO_MANIFEST_DIR".to_string(),
                dir.display().to_string(),
            ));
        }
    }
    if !envs.iter().any(|(key, _)| key == "CARGO_PKG_NAME") {
        envs.push(("CARGO_PKG_NAME".to_string(), library.name.clone()));
    }
    envs
}

/// Directory Cargo would treat as the package root for a host library.
fn crate_dir(root: &Path, library: &crate::parser::RustLibrary) -> Option<PathBuf> {
    let source = root.join(library.sources.first()?);
    let start = source.parent()?;
    let manifest = start
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .find(|dir| dir.join("Cargo.toml").is_file());
    Some(manifest.unwrap_or(start).to_path_buf())
}

fn compile_host_library(
    rmakefile: &RMakefile,
    library: &crate::parser::RustLibrary,
    root: &Path,
    externs: &HashMap<String, String>,
    script: Option<&BuildScriptOutput>,
) -> Result<String> {
    let artifact = crate::generator::host_library_output(library);
    if let Some(parent) = root.join(&artifact).parent() {
        fs::create_dir_all(parent)?;
    }
    let stamp_path = root.join(&artifact).with_extension("flags");
    let edition = crate::generator::target_edition(
        rmakefile,
        &library.name,
        default_edition(rmakefile),
    );
    let features = target_features(rmakefile, &library.name);
    let mut flags: Vec<String> = vec![
        "--edition".into(),
        edition.into(),
    ];
    // `HOST_FLAGS` is a shell fragment for Ninja; rustc needs the split form.
    flags.extend(
        crate::generator::HOST_FLAGS
            .split_whitespace()
            .map(str::to_string),
    );
    flags.extend([
        "-C".into(),
        "codegen-units=1".into(),
        "--crate-type".into(),
        library.crate_type.clone(),
        "--crate-name".into(),
        crate::generator::internal_crate_name(rmakefile, &library.name),
        "--cap-lints".into(),
        "allow".into(),
    ]);
    // Two versions of one crate share a crate name, so without a disambiguator
    // rustc gives them the same StableCrateId and refuses to load both.
    flags.extend(
        crate::generator::metadata_flag(
            &library.name,
            &library.crate_type,
            Some("host-build-dep"),
            false,
            &features,
        )
        .split_whitespace()
        .map(str::to_string),
    );
    for feature in &features {
        flags.push("--cfg".into());
        flags.push(format!("feature=\"{feature}\""));
    }
    // The crate's own build script may have emitted cfgs and generated code in
    // `OUT_DIR` (`env!("OUT_DIR")` / `include!`), so both have to be visible.
    if let Some(script) = script {
        for cfg in &script.cfgs {
            flags.push("--cfg".into());
            flags.push(cfg_flag(cfg));
        }
    }
    if library.crate_type == "proc-macro" {
        flags.push("--extern".into());
        flags.push("proc_macro".into());
    }
    if !externs.is_empty() {
        flags.push("-L".into());
        flags.push("dependency=host".into());
        let mut names: Vec<&String> = externs.keys().collect();
        names.sort();
        for name in names {
            flags.push("--extern".into());
            flags.push(format!("{name}={}", externs[name]));
        }
    }
    if library.crate_type == "rlib" {
        flags.push("--emit".into());
        flags.push(format!(
            "metadata={},link",
            crate::generator::metadata_output(library, true)
        ));
    }
    let signature = flags.join(" ");

    // Dependency rlibs carry the crate hash of their own dependencies, so a
    // rebuilt dependency makes this artifact stale even when its own flags and
    // sources are untouched.
    let artifact_mtime = fs::metadata(root.join(&artifact))
        .and_then(|metadata| metadata.modified())
        .ok();
    let older_than_artifact = |path: &str| {
        fs::metadata(root.join(path))
            .and_then(|metadata| metadata.modified())
            .ok()
            .zip(artifact_mtime)
            .map(|(input, artifact)| input <= artifact)
            .unwrap_or(false)
    };
    let up_to_date = root.join(&artifact).is_file()
        && fs::read_to_string(&stamp_path).ok().as_deref() == Some(signature.as_str())
        && library
            .sources
            .iter()
            .all(|source| older_than_artifact(source))
        && externs.values().all(|dep| older_than_artifact(dep));
    if up_to_date {
        return Ok(artifact);
    }

    let mut command = Command::new("rustc");
    command.current_dir(root);
    for (name, value) in host_compile_envs(rmakefile, library, root) {
        command.env(name, value);
    }
    if let Some(script) = script {
        command.env(
            "OUT_DIR",
            crate::build_script::absolute_out_dir(&script.out_dir),
        );
        for (name, value) in &script.env {
            command.env(name, value);
        }
    }
    command.args(&flags);
    command.args(&library.sources);
    command.arg("-o").arg(&artifact);
    let output = command
        .output()
        .map_err(|error| anyhow!("failed to execute rustc for build dependency: {error}"))?;
    if !output.status.success() {
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        bail!(
            "failed to compile build dependency '{}':\n{}\ncommand: {argv}",
            library.name,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::write(&stamp_path, &signature)?;
    Ok(artifact)
}

/// Build-script targets in dependency order.
///
/// A `links` crate publishes metadata its dependents need (`openssl_sys` tells
/// `openssl` which API level to target), so its script must run first; the
/// RMakefile itself is not ordered.
fn build_script_order(rmakefile: &RMakefile) -> Vec<String> {
    let scripts: std::collections::HashSet<&str> = rmakefile
        .build_scripts
        .iter()
        .map(|script| script.target.as_str())
        .collect();
    let aliases: HashMap<(&str, &str), &str> = rmakefile
        .extern_aliases
        .iter()
        .map(|alias| {
            (
                (alias.target.as_str(), alias.alias.as_str()),
                alias.dependency.as_str(),
            )
        })
        .collect();
    let mut prerequisites: HashMap<&str, Vec<&str>> = HashMap::new();
    for link in &rmakefile.links {
        if !scripts.contains(link.target.as_str()) {
            continue;
        }
        let entry = prerequisites.entry(link.target.as_str()).or_default();
        for dependency in &link.dependencies {
            let resolved = aliases
                .get(&(link.target.as_str(), dependency.as_str()))
                .copied()
                .unwrap_or(dependency.as_str());
            if scripts.contains(resolved) && resolved != link.target {
                entry.push(resolved);
            }
        }
    }
    let mut order: Vec<String> = Vec::new();
    let mut done: std::collections::HashSet<&str> = std::collections::HashSet::new();
    while order.len() < rmakefile.build_scripts.len() {
        let mut progressed = false;
        for script in &rmakefile.build_scripts {
            if done.contains(script.target.as_str()) {
                continue;
            }
            let ready = prerequisites
                .get(script.target.as_str())
                .is_none_or(|deps| deps.iter().all(|dep| done.contains(dep)));
            if ready {
                done.insert(script.target.as_str());
                order.push(script.target.clone());
                progressed = true;
            }
        }
        if !progressed {
            // Cyclic links metadata: keep declaration order for the rest.
            for script in &rmakefile.build_scripts {
                if !done.contains(script.target.as_str()) {
                    done.insert(script.target.as_str());
                    order.push(script.target.clone());
                }
            }
        }
    }
    order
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
    let host_targets = host_targets(rmakefile);
    let mut host_artifacts: HashMap<String, String> = HashMap::new();
    let order = build_script_order(rmakefile);
    for name in &order {
        let script = rmakefile
            .build_scripts
            .iter()
            .find(|script| &script.target == name)
            .expect("order only names declared build scripts");
        let declared: Vec<String> = rmakefile
            .build_dependencies
            .iter()
            .filter(|entry| entry.target == script.target)
            .flat_map(|entry| entry.dependencies.iter().cloned())
            .collect();
        ensure_host_dependencies(
            rmakefile,
            root,
            release,
            &host,
            &mut outputs,
            &mut host_artifacts,
            &declared,
        )?;
        let build_deps: HashMap<String, String> = declared
            .iter()
            .filter_map(|dependency| {
                host_artifacts.get(dependency).map(|artifact| {
                    (
                        extern_name(rmakefile, &script.target, dependency),
                        artifact.clone(),
                    )
                })
            })
            .collect();
        // A dependency's own build script may already have run on demand.
        if outputs.iter().any(|output| output.target == script.target) {
            continue;
        }
        let features = target_features(rmakefile, &script.target);
        let envs = target_envs(rmakefile, &script.target);
        let links = target_links(rmakefile, &script.target);
        let script_triple = if host_targets.contains(&script.target) {
            host.as_str()
        } else {
            target_triple.as_str()
        };
        let dep_envs = dependency_metadata_envs(rmakefile, &script.target, &outputs);
        outputs.push(run_one(
            script,
            root,
            release,
            script_triple,
            &host,
            &features,
            &envs,
            &dep_envs,
            links,
            &build_deps,
            Some(crate::generator::target_edition(
                rmakefile,
                &script.target,
                default_edition(rmakefile),
            )),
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
    package_envs: &[(String, String)],
    dep_envs: &[(String, String)],
    links: Option<&str>,
    build_deps: &HashMap<String, String>,
    edition: Option<&str>,
) -> Result<BuildScriptOutput> {
    let source = root.join(&script.source);
    if !source.is_file() {
        bail!(
            "build script '{}' for target '{}' does not exist",
            source.display(),
            script.target
        );
    }
    // `CARGO_MANIFEST_DIR` is the crate root, which is not always the build
    // script's own directory (`rustversion` ships `build/build.rs`).
    let manifest_dir = package_envs
        .iter()
        .find(|(name, _)| name == "CARGO_MANIFEST_DIR")
        .map(|(_, value)| Path::new(value).to_path_buf())
        .filter(|path| path.is_dir())
        .or_else(|| source.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| root.to_path_buf());
    let manifest_dir = fs::canonicalize(&manifest_dir).unwrap_or(manifest_dir);

    let scripts_dir = root.join("build").join("build_scripts");
    let out_dir = root
        .join("build")
        .join("out_dirs")
        .join(sanitize_name(&script.target));
    fs::create_dir_all(&scripts_dir)?;
    fs::create_dir_all(&out_dir)?;
    let out_dir = fs::canonicalize(&out_dir).unwrap_or(out_dir);
    let state_path = out_dir.join(STATE_FILE);

    let previous = read_state(&state_path);
    let mut stamped_envs = package_envs.to_vec();
    stamped_envs.extend(dep_envs.iter().cloned());
    let stamp = build_script_stamp(
        &source,
        target_triple,
        release,
        features,
        &stamped_envs,
        previous.as_ref(),
    );
    if let Some(previous) = previous {
        if previous.stamp == stamp
            && previous
                .output
                .generated_files
                .iter()
                .all(|path| Path::new(path).is_file())
        {
            return Ok(previous.output);
        }
    }

    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)?;
    }
    fs::create_dir_all(&out_dir)?;
    let out_dir = fs::canonicalize(&out_dir).unwrap_or(out_dir);

    let binary = scripts_dir.join(format!("build_{}", sanitize_name(&script.target)));
    compile_build_script(
        &source,
        &binary,
        root,
        target_triple,
        &script.target,
        features,
        package_envs,
        build_deps,
        edition,
    )?;
    let output = run_build_script(
        &binary,
        &manifest_dir,
        &out_dir,
        release,
        target_triple,
        host_triple,
        &script.target,
        features,
        package_envs,
        dep_envs,
        links,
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
    write_state(
        &state_path,
        &BuildScriptState {
            stamp,
            output: parsed.clone(),
        },
    )?;
    Ok(parsed)
}

#[derive(Debug, Clone)]
struct BuildScriptState {
    stamp: String,
    output: BuildScriptOutput,
}

/// Resolve a possibly-relative build output directory against the project
/// working directory. Rustc resolves relative `OUT_DIR` values against the
/// source file, not the process CWD, so generated include paths must be
/// absolute.
pub fn absolute_out_dir(out_dir: &str) -> String {
    let path = Path::new(out_dir);
    if path.is_absolute() {
        return out_dir.to_string();
    }
    let base = std::env::current_dir().unwrap_or_default();
    fs::canonicalize(base.join(path))
        .unwrap_or_else(|_| base.join(path))
        .display()
        .to_string()
}

fn host_targets(rmakefile: &RMakefile) -> HashSet<String> {
    let mut links: HashMap<String, Vec<String>> = HashMap::new();
    for link in &rmakefile.links {
        links
            .entry(link.target.clone())
            .or_default()
            .extend(link.dependencies.iter().cloned());
    }
    crate::generator::collect_host_deps(rmakefile, &links)
}

fn target_envs(rmakefile: &RMakefile, target: &str) -> Vec<(String, String)> {
    rmakefile
        .target_envs
        .iter()
        .filter(|env| env.target == target)
        .map(|env| (env.name.clone(), env.value.clone()))
        .collect()
}

/// `DEP_<LINKS>_<KEY>` environment variables for a target's build script.
///
/// Cargo exports the metadata a `links` dependency's build script printed as
/// `cargo:KEY=VALUE`, which is how `openssl` learns which API level it talks
/// to (`DEP_OPENSSL_VERSION_NUMBER`).
fn dependency_metadata_envs(
    rmakefile: &RMakefile,
    target: &str,
    outputs: &[BuildScriptOutput],
) -> Vec<(String, String)> {
    let mut links_by_target: HashMap<&str, &str> = HashMap::new();
    for link in &rmakefile.target_links {
        links_by_target.insert(link.target.as_str(), link.links.as_str());
    }
    // `target_link_crates` names a dependency by the alias it is imported
    // under (`ffi` for `openssl_sys`), while `links` names are keyed by target.
    let aliases: HashMap<(&str, &str), &str> = rmakefile
        .extern_aliases
        .iter()
        .map(|alias| {
            (
                (alias.target.as_str(), alias.alias.as_str()),
                alias.dependency.as_str(),
            )
        })
        .collect();
    let mut envs = Vec::new();
    for link in &rmakefile.links {
        if link.target != target {
            continue;
        }
        for dependency in &link.dependencies {
            let resolved = aliases
                .get(&(link.target.as_str(), dependency.as_str()))
                .copied()
                .unwrap_or(dependency.as_str());
            let Some(links) = links_by_target.get(resolved) else {
                continue;
            };
            let Some(output) = outputs.iter().find(|output| output.target == resolved) else {
                continue;
            };
            for (key, value) in &output.metadata {
                envs.push((
                    format!("DEP_{}_{}", env_fragment(links), env_fragment(key)),
                    value.clone(),
                ));
            }
        }
    }
    envs.sort();
    envs.dedup();
    envs
}

fn env_fragment(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '-' | '.' | ' ' => '_',
            other => other.to_ascii_uppercase(),
        })
        .collect()
}

/// `package.links` value declared for a target, if any.
fn target_links<'a>(rmakefile: &'a RMakefile, target: &str) -> Option<&'a str> {
    rmakefile
        .target_links
        .iter()
        .find(|links| links.target == target)
        .map(|links| links.links.as_str())
}

/// `CARGO_CFG_*` variables for a target triple.
///
/// Cargo derives these from `rustc --print cfg`; synthesising them from the
/// triple's text loses `target_has_atomic`, which build scripts such as
/// `cfg_aliases` use to decide whether `portable-atomic` is needed.
fn target_cfg_env(triple: &str) -> Vec<(String, String)> {
    static CACHE: std::sync::Mutex<Option<HashMap<String, Vec<(String, String)>>>> =
        std::sync::Mutex::new(None);
    if let Ok(mut cache) = CACHE.lock() {
        let cache = cache.get_or_insert_with(HashMap::new);
        if let Some(cached) = cache.get(triple) {
            return cached.clone();
        }
    }
    let env = rustc_cfg_env(triple).unwrap_or_else(|| fallback_cfg_env(triple));
    if let Ok(mut cache) = CACHE.lock() {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(triple.to_string(), env.clone());
    }
    env
}

/// Parse `rustc --print cfg --target <triple>` into Cargo's `CARGO_CFG_*` names.
/// Repeated keys are comma-joined, bare cfgs map to an empty value.
fn rustc_cfg_env(triple: &str) -> Option<Vec<(String, String)>> {
    let output = Command::new("rustc")
        .args(["--print", "cfg", "--target", triple])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut values: Vec<(String, Vec<String>)> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key, Some(value.trim_matches('"').to_string())),
            None => (line, None),
        };
        let name = format!("CARGO_CFG_{}", key.to_uppercase());
        match values.iter_mut().find(|(name, _)| name == &format!("CARGO_CFG_{}", key.to_uppercase())) {
            Some((_, existing)) => existing.extend(value),
            None => values.push((name, value.into_iter().collect())),
        }
    }
    Some(
        values
            .into_iter()
            .map(|(name, values)| (name, values.join(",")))
            .collect(),
    )
}

/// Triple-string fallback used when `rustc --print cfg` cannot be run.
fn fallback_cfg_env(triple: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = triple.split('-').collect();
    let arch = parts.first().copied().unwrap_or("");
    let vendor = parts.get(1).copied().unwrap_or("");
    let os = parts.get(2).copied().unwrap_or("");
    let env = parts.get(3).copied().unwrap_or("");
    let pointer_width = if arch.ends_with("64") {
        "64"
    } else if arch.ends_with("16") {
        "16"
    } else {
        "32"
    };
    let family = if arch.starts_with("wasm") {
        "wasm"
    } else if os == "windows" {
        "windows"
    } else {
        "unix"
    };
    let endian = if arch.starts_with("mips") || arch.starts_with("powerpc") {
        "big"
    } else {
        "little"
    };
    [
        ("CARGO_CFG_TARGET_ARCH", arch),
        ("CARGO_CFG_TARGET_VENDOR", vendor),
        ("CARGO_CFG_TARGET_OS", os),
        ("CARGO_CFG_TARGET_ENV", env),
        ("CARGO_CFG_TARGET_FAMILY", family),
        ("CARGO_CFG_TARGET_POINTER_WIDTH", pointer_width),
        ("CARGO_CFG_TARGET_ENDIAN", endian),
        ("CARGO_CFG_TARGET_FEATURES", ""),
        ("CARGO_CFG_SANITIZE", ""),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect()
}

fn build_script_stamp(
    source: &Path,
    target_triple: &str,
    release: bool,
    features: &[String],
    package_envs: &[(String, String)],
    previous: Option<&BuildScriptState>,
) -> String {
    let mut data = Vec::new();
    data.extend_from_slice(source.to_string_lossy().as_bytes());
    data.push(0);
    if let Ok(contents) = fs::read(source) {
        data.extend_from_slice(&contents);
    }
    data.push(0);
    data.extend_from_slice(target_triple.as_bytes());
    data.push(0);
    data.push(u8::from(release));
    let mut features: Vec<&str> = features.iter().map(String::as_str).collect();
    features.sort_unstable();
    for feature in features {
        data.extend_from_slice(feature.as_bytes());
        data.push(0);
    }
    let mut envs: Vec<(&str, &str)> = package_envs
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    envs.sort_unstable();
    for (name, value) in envs {
        data.extend_from_slice(name.as_bytes());
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        data.push(0);
    }
    if let Some(previous) = previous {
        for path in &previous.output.rerun_if_changed {
            data.extend_from_slice(path.as_bytes());
            data.push(0);
            match fs::metadata(path) {
                Ok(metadata) => {
                    data.push(0);
                    data.extend_from_slice(&metadata.len().to_le_bytes());
                    if let Ok(modified) = metadata.modified() {
                        if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
                            data.extend_from_slice(&duration.as_nanos().to_le_bytes());
                        }
                    }
                }
                Err(_) => data.push(1),
            }
            data.push(0);
        }
    }
    sha256_hex(&data)
}

fn read_state(path: &Path) -> Option<BuildScriptState> {
    let content = fs::read_to_string(path).ok()?;
    let mut lines = content.lines();
    let stamp = lines.next()?.strip_prefix("stamp\t")?.to_string();
    let mut output = BuildScriptOutput::default();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        match parts.next()? {
            "target" => output.target = unescape(parts.next()?),
            "source" => output.source = unescape(parts.next()?),
            "out_dir" => output.out_dir = unescape(parts.next()?),
            "link_lib" => output.link_libs.push(unescape(parts.next()?)),
            "link_search" => output.link_search.push(unescape(parts.next()?)),
            "link_arg" => output.link_args.push(unescape(parts.next()?)),
            "cfg" => output.cfgs.push(unescape(parts.next()?)),
            "env" => {
                let name = unescape(parts.next()?);
                let value = unescape(parts.next()?);
                output.env.push((name, value));
            }
            "rerun" => output.rerun_if_changed.push(unescape(parts.next()?)),
            "generated" => output.generated_files.push(unescape(parts.next()?)),
            "warning" => output.warnings.push(unescape(parts.next()?)),
            "metadata" => {
                let name = unescape(parts.next()?);
                let value = unescape(parts.next()?);
                output.metadata.push((name, value));
            }
            _ => {}
        }
    }
    Some(BuildScriptState { stamp, output })
}

fn write_state(path: &Path, state: &BuildScriptState) -> Result<()> {
    let mut content = format!("stamp\t{}\n", escape(&state.stamp));
    push_state_field(&mut content, "target", &state.output.target);
    push_state_field(&mut content, "source", &state.output.source);
    push_state_field(&mut content, "out_dir", &state.output.out_dir);
    for value in &state.output.link_libs {
        push_state_field(&mut content, "link_lib", value);
    }
    for value in &state.output.link_search {
        push_state_field(&mut content, "link_search", value);
    }
    for value in &state.output.link_args {
        push_state_field(&mut content, "link_arg", value);
    }
    for value in &state.output.cfgs {
        push_state_field(&mut content, "cfg", value);
    }
    for (name, value) in &state.output.env {
        content.push_str("env\t");
        content.push_str(&escape(name));
        content.push('\t');
        content.push_str(&escape(value));
        content.push('\n');
    }
    for value in &state.output.rerun_if_changed {
        push_state_field(&mut content, "rerun", value);
    }
    for value in &state.output.generated_files {
        push_state_field(&mut content, "generated", value);
    }
    for value in &state.output.warnings {
        push_state_field(&mut content, "warning", value);
    }
    for (name, value) in &state.output.metadata {
        content.push_str("metadata\t");
        content.push_str(&escape(name));
        content.push('\t');
        content.push_str(&escape(value));
        content.push('\n');
    }
    fs::write(path, content)?;
    Ok(())
}

fn push_state_field(content: &mut String, key: &str, value: &str) {
    content.push_str(key);
    content.push('\t');
    content.push_str(&escape(value));
    content.push('\n');
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

fn unescape(value: &str) -> String {
    let mut result = String::new();
    let mut chars = value.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('\\') => result.push('\\'),
            Some(other) => {
                result.push('\\');
                result.push(other);
            }
            None => result.push('\\'),
        }
    }
    result
}

fn compile_build_script(
    source: &Path,
    binary: &Path,
    root: &Path,
    target_triple: &str,
    target_name: &str,
    features: &[String],
    package_envs: &[(String, String)],
    build_deps: &HashMap<String, String>,
    edition: Option<&str>,
) -> Result<()> {
    let mut command = Command::new("rustc");
    command
        .current_dir(root)
        .arg("--edition")
        .arg(edition.unwrap_or("2021"))
        .arg(source)
        .arg("-o")
        .arg(binary)
        .arg("--cap-lints")
        .arg("allow")
        .env("CARGO_PKG_NAME", target_name);
    if !build_deps.is_empty() {
        command.arg("-L").arg("dependency=host");
        let mut names: Vec<&String> = build_deps.keys().collect();
        names.sort();
        for name in names {
            command
                .arg("--extern")
                .arg(format!("{name}={}", build_deps[name]));
        }
    }
    for feature in features {
        command.arg("--cfg").arg(format!("feature=\"{feature}\""));
    }
    for (name, value) in target_cfg_env(target_triple) {
        command.env(name, value);
    }
    for (name, value) in package_envs {
        command.env(name, value);
    }
    let output = command
        .output()
        .map_err(|error| anyhow!("failed to execute rustc for build script: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        bail!(
            "failed to compile build script '{}':\n{stderr}\ncommand: {argv}",
            source.display()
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
    package_envs: &[(String, String)],
    dep_envs: &[(String, String)],
    links: Option<&str>,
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
        .env("RUSTC", "rustc")
        .env("NUM_JOBS", "1");
    if let Some(links) = links {
        command.env("CARGO_MANIFEST_LINKS", links);
    }
    for (name, value) in target_cfg_env(target_triple) {
        command.env(name, value);
    }
    for (name, value) in dep_envs {
        command.env(name, value);
    }
    for (name, value) in package_envs {
        command.env(name, value);
    }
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
        "rustc-flags" | "rustc-check-cfg" | "rustc-cdylib-link-arg" | "metadata" => {}
        key if key.starts_with("rustc-link-arg-") => {}
        _ if !value.is_empty() => output
            .metadata
            .push((key.to_string(), value.to_string())),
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

/// Edition used for targets without a `target_edition` override.
fn default_edition(rmakefile: &RMakefile) -> &str {
    rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or("2021")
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
    fn records_links_metadata_for_dependents() {
        let mut output = BuildScriptOutput::default();
        let manifest = Path::new("/tmp/project");
        parse_cargo_directive("cargo:version_number=0x30200000", manifest, &mut output).unwrap();
        parse_cargo_directive("cargo:rustc-check-cfg=cfg(ossl300)", manifest, &mut output).unwrap();
        parse_cargo_directive("cargo:rerun-if-env-changed=OPENSSL_DIR", manifest, &mut output)
            .unwrap();
        assert_eq!(
            output.metadata,
            vec![("version_number".to_string(), "0x30200000".to_string())]
        );
        assert_eq!(env_fragment("version_number"), "VERSION_NUMBER");
        assert_eq!(env_fragment("openssl-src.ver"), "OPENSSL_SRC_VER");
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
    fn compiles_build_dependencies_and_links_them_into_the_script() {
        let dir = temp_dir("build-deps");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub fn greeting() -> &'static str { \"hi from dep\" }\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             println!(\"cargo:rustc-cfg=dep_value={}\", helper_dep::greeting());\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "helper_dep".to_string(),
            sources: vec!["src/lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["helper_dep".to_string()],
            });
        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        let output = &makefile.build_script_outputs[0];
        assert_eq!(output.cfgs, vec!["dep_value=hi from dep"]);
        assert!(dir.join("host/libhelper_dep.rlib").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compiles_build_dependency_with_manifest_dir_env() {
        let dir = temp_dir("build-dep-manifest-dir");
        fs::create_dir_all(dir.join("tools/asc/src")).unwrap();
        fs::create_dir_all(dir.join("tools/asc/data")).unwrap();
        fs::write(
            dir.join("tools/asc/Cargo.toml"),
            "[package]\nname = \"asc\"\n",
        )
        .unwrap();
        fs::write(dir.join("tools/asc/data/greeting.txt"), "hi from asc").unwrap();
        fs::write(
            dir.join("tools/asc/src/lib.rs"),
            "pub const GREETING: &str = include_str!(concat!(\n\
                 env!(\"CARGO_MANIFEST_DIR\"),\n\
                 \"/data/greeting.txt\"\n\
             ));\n\
             pub const PACKAGE: &str = env!(\"CARGO_PKG_NAME\");\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             println!(\"cargo:rustc-cfg=asc_greeting={}\", asc::GREETING);\n\
             println!(\"cargo:rustc-cfg=asc_package={}\", asc::PACKAGE);\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "asc".to_string(),
            sources: vec!["tools/asc/src/lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["asc".to_string()],
            });
        // A declared `target_env` wins over the derived package directory.
        makefile.target_envs.push(crate::parser::TargetEnv {
            target: "asc".to_string(),
            name: "CARGO_PKG_NAME".to_string(),
            value: "declared_pkg".to_string(),
        });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        let output = &makefile.build_script_outputs[0];
        assert_eq!(
            output.cfgs,
            vec!["asc_greeting=hi from asc", "asc_package=declared_pkg"]
        );
        assert!(dir.join("host/libasc.rlib").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn quotes_cfg_values_for_rustc() {
        let output = BuildScriptOutput {
            cfgs: vec![
                "has_generated".to_string(),
                "foo=bar".to_string(),
                "spaced=a b".to_string(),
                "quoted=\"already\"".to_string(),
            ],
            ..BuildScriptOutput::default()
        };
        assert_eq!(
            output.rustc_flags(),
            vec![
                "--cfg".to_string(),
                "has_generated".to_string(),
                "--cfg".to_string(),
                "'foo=\"bar\"'".to_string(),
                "--cfg".to_string(),
                "'spaced=\"a b\"'".to_string(),
                "--cfg".to_string(),
                "'quoted=\"already\"'".to_string(),
            ]
        );
    }

    #[test]
    fn links_transitive_host_dependencies() {
        let dir = temp_dir("transitive-host-deps");
        fs::create_dir_all(dir.join("helper/src")).unwrap();
        fs::create_dir_all(dir.join("tool/src")).unwrap();
        fs::write(
            dir.join("helper/src/lib.rs"),
            "pub fn helper() -> &'static str { \"helped\" }\n",
        )
        .unwrap();
        fs::write(
            dir.join("tool/src/lib.rs"),
            "pub fn tool() -> String { format!(\"tool: {}\", host_helper_lib::helper()) }\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             assert_eq!(host_tool::tool(), \"tool: helped\");\n\
             println!(\"cargo:rustc-cfg=tool_ok\");\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "host_helper_lib".to_string(),
            sources: vec!["helper/src/lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "host_tool".to_string(),
            sources: vec!["tool/src/lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.links.push(crate::parser::LinkCrates {
            target: "host_tool".to_string(),
            dependencies: vec!["host_helper_lib".to_string()],
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["host_tool".to_string()],
            });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(makefile.build_script_outputs[0].cfgs, vec!["tool_ok"]);
        assert!(dir.join("host/libhost_helper_lib.rlib").is_file());
        assert!(dir.join("host/libhost_tool.rlib").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_version_suffixed_host_dependency_under_its_crate_name() {
        let dir = temp_dir("versioned-host-dep");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/dup.rs"), "pub fn two() -> u32 { 2 }\n").unwrap();
        fs::write(
            dir.join("src/tool.rs"),
            "pub fn tool() -> u32 { dup::two() }\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             assert_eq!(tool::tool(), 2);\n\
             println!(\"cargo:rustc-cfg=tool_ok\");\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "dup_2_0_0".to_string(),
            sources: vec!["src/dup.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile
            .target_crate_names
            .push(crate::parser::TargetCrateName {
                target: "dup_2_0_0".to_string(),
                crate_name: "dup".to_string(),
            });
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "tool".to_string(),
            sources: vec!["src/tool.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.links.push(crate::parser::LinkCrates {
            target: "tool".to_string(),
            dependencies: vec!["dup_2_0_0".to_string()],
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["tool".to_string()],
            });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(makefile.build_script_outputs[0].cfgs, vec!["tool_ok"]);
        assert!(dir.join("host/libdup_2_0_0.rlib").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn honours_extern_alias_for_host_dependencies() {
        let dir = temp_dir("host-dep-alias");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/dup.rs"), "pub fn one() -> u32 { 1 }\n").unwrap();
        fs::write(
            dir.join("src/tool.rs"),
            "pub fn tool() -> u32 { renamed::one() }\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             assert_eq!(tool::tool(), 1);\n\
             println!(\"cargo:rustc-cfg=tool_ok\");\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "dup_1_0_0".to_string(),
            sources: vec!["src/dup.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "tool".to_string(),
            sources: vec!["src/tool.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.links.push(crate::parser::LinkCrates {
            target: "tool".to_string(),
            dependencies: vec!["dup_1_0_0".to_string()],
        });
        makefile.extern_aliases.push(crate::parser::ExternAlias {
            target: "tool".to_string(),
            alias: "renamed".to_string(),
            dependency: "dup_1_0_0".to_string(),
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["tool".to_string()],
            });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(makefile.build_script_outputs[0].cfgs, vec!["tool_ok"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalizes_hyphenated_extern_names() {
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "my-sub-lib".to_string(),
            sources: vec!["src/my-sub-lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        assert_eq!(extern_name(&makefile, "tool", "my-sub-lib"), "my_sub_lib");
        // rustc only finds `lib<ident>.rlib` on a search path, so the artifact
        // name must be hyphen-free too.
        assert_eq!(
            crate::generator::host_library_output(&makefile.libraries[0]),
            "host/libmy_sub_lib.rlib"
        );
        makefile.extern_aliases.push(crate::parser::ExternAlias {
            target: "tool".to_string(),
            alias: "my-alias".to_string(),
            dependency: "my-sub-lib".to_string(),
        });
        assert_eq!(extern_name(&makefile, "tool", "my-sub-lib"), "my_alias");
    }

    #[test]
    fn links_hyphenated_host_dependency() {
        let dir = temp_dir("hyphenated-host-dep");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/my-sub-lib.rs"), "pub fn sub() -> u32 { 7 }\n").unwrap();
        fs::write(
            dir.join("src/tool.rs"),
            "pub fn tool() -> u32 { my_sub_lib::sub() }\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             assert_eq!(tool::tool(), 7);\n\
             println!(\"cargo:rustc-cfg=tool_ok\");\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "my-sub-lib".to_string(),
            sources: vec!["src/my-sub-lib.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.libraries.push(crate::parser::RustLibrary {
            name: "tool".to_string(),
            sources: vec!["src/tool.rs".to_string()],
            crate_type: "rlib".to_string(),
        });
        makefile.links.push(crate::parser::LinkCrates {
            target: "tool".to_string(),
            dependencies: vec!["my-sub-lib".to_string()],
        });
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["tool".to_string()],
            });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(makefile.build_script_outputs[0].cfgs, vec!["tool_ok"]);
        assert!(dir.join("host/libmy_sub_lib.rlib").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_cyclic_build_dependencies() {
        let dir = temp_dir("build-dep-cycle");
        fs::create_dir_all(dir.join("src")).unwrap();
        for name in ["a", "b"] {
            fs::write(dir.join(format!("src/{name}.rs")), "pub fn f() {}\n").unwrap();
        }
        let mut makefile = RMakefile::default();
        for name in ["a", "b"] {
            makefile.libraries.push(crate::parser::RustLibrary {
                name: name.to_string(),
                sources: vec![format!("src/{name}.rs")],
                crate_type: "rlib".to_string(),
            });
        }
        for (target, dependency) in [("a", "b"), ("b", "a")] {
            makefile.links.push(crate::parser::LinkCrates {
                target: target.to_string(),
                dependencies: vec![dependency.to_string()],
            });
        }
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "demo".to_string(),
                dependencies: vec!["a".to_string()],
            });
        let error = execute_all_in(&mut makefile, &dir, false, None).unwrap_err();
        assert!(error.to_string().contains("cyclic build-dependency graph"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_unchanged_build_script_and_reruns_after_source_change() {
        let dir = temp_dir("incremental");
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             let manifest = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n\
             let path = std::path::Path::new(&manifest).join(\"runs.txt\");\n\
             let count = std::fs::read_to_string(&path).unwrap_or_default().lines().count() + 1;\n\
             std::fs::write(path, format!(\"{}\\n\", count)).unwrap();\n\
             let out = std::env::var(\"OUT_DIR\").unwrap();\n\
             std::fs::write(std::path::Path::new(&out).join(\"generated.rs\"), \"\").unwrap();\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(fs::read_to_string(dir.join("runs.txt")).unwrap(), "1\n");
        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(fs::read_to_string(dir.join("runs.txt")).unwrap(), "1\n");
        fs::write(
            dir.join("build.rs"),
            format!(
                "{}\n// changed\n",
                fs::read_to_string(dir.join("build.rs")).unwrap()
            ),
        )
        .unwrap();
        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        assert_eq!(fs::read_to_string(dir.join("runs.txt")).unwrap(), "2\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passes_cargo_manifest_links_to_build_script() {
        let dir = temp_dir("manifest-links");
        fs::write(
            dir.join("build.rs"),
            "fn main() {\n\
             assert_eq!(\n\
                 std::env::var(\"CARGO_MANIFEST_LINKS\").unwrap(),\n\
                 \"test_manifest_links\"\n\
             );\n\
             let out = std::env::var(\"OUT_DIR\").unwrap();\n\
             std::fs::write(std::path::Path::new(&out).join(\"generated.rs\"), \"\").unwrap();\n\
             }\n",
        )
        .unwrap();
        let mut makefile = RMakefile::default();
        makefile.build_scripts.push(BuildScript {
            target: "demo".to_string(),
            source: "build.rs".to_string(),
        });
        makefile.target_links.push(crate::parser::TargetLinks {
            target: "demo".to_string(),
            links: "test_manifest_links".to_string(),
        });

        execute_all_in(&mut makefile, &dir, false, None).unwrap();
        let output = output_for(&makefile, "demo").expect("build script output");
        let generated = std::path::Path::new(&output.out_dir).join("generated.rs");
        assert!(generated.is_file(), "build script output missing: {generated:?}");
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
