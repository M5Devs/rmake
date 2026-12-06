use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::parser;

const DEFAULT_EDITION: &str = "2021";

/// Rustc flags for the debug profile.
const DEBUG_FLAGS: &str = "-C opt-level=0 -C debuginfo=2";

/// Rustc flags for the release profile.
const RELEASE_FLAGS: &str = "-C opt-level=3 -C debuginfo=0";

/// The kind of a compilation target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Library,
    Executable,
}

/// Run `rustc --emit=metadata` on every target to catch syntax and type
/// errors instantly, before invoking ninja.
///
/// Targets are compiled in dependency order (libraries before the executables
/// that link them) so that `--extern` references resolve against freshly built
/// crate metadata. Metadata is emitted into a short-lived temporary directory.
///
/// `linker` is an optional CLI-supplied linker name, applied alongside any
/// per-target linker from `set_target_linker`.
/// `extern_libs` are pre-built external crates (name, path) made available
/// via `--extern` flags during metadata checks.
pub fn preflight(
    rmakefile: &parser::RMakefile,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
    extern_libs: &[(String, std::path::PathBuf)],
    extra_lib_dirs: &[std::path::PathBuf],
) -> Result<()> {
    let edition = rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION);
    let profile_flags = if release { RELEASE_FLAGS } else { DEBUG_FLAGS };

    let tmp_dir = std::env::temp_dir().join(format!("rmake-preflight-{}", std::process::id()));
    fs::create_dir_all(&tmp_dir)?;

    // Collect every target (libraries and executables).
    let mut targets: Vec<(String, TargetKind, Vec<String>, String)> = Vec::new();
    let mut name_to_idx: HashMap<&str, usize> = HashMap::new();
    for lib in &rmakefile.libraries {
        let idx = targets.len();
        name_to_idx.insert(lib.name.as_str(), idx);
        targets.push((
            lib.name.clone(),
            TargetKind::Library,
            lib.sources.clone(),
            lib.crate_type.clone(),
        ));
    }
    for exe in &rmakefile.executables {
        let idx = targets.len();
        name_to_idx.insert(exe.name.as_str(), idx);
        targets.push((
            exe.name.clone(),
            TargetKind::Executable,
            exe.sources.clone(),
            String::new(),
        ));
    }

    // Merge link dependencies per target.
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

    // Dependency graph: edge dep -> target (dep must be compiled first).
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut indegree: Vec<usize> = vec![0; targets.len()];
    for link in &rmakefile.links {
        let t_idx = *name_to_idx
            .get(link.target.as_str())
            .expect("validated by parser");
        let mut seen = HashSet::new();
        for dep in &link.dependencies {
            // External crates (pre-built .rlib files) are not in name_to_idx;
            // they don't need to be built first, so skip them here.
            let Some(&d_idx) = name_to_idx.get(dep.as_str()) else {
                continue;
            };
            if seen.insert(d_idx) {
                dependents.entry(d_idx).or_default().push(t_idx);
                indegree[t_idx] += 1;
            }
        }
    }

    // Topological sort (Kahn's algorithm).
    let mut queue: VecDeque<usize> = (0..targets.len()).filter(|&i| indegree[i] == 0).collect();
    let mut order = Vec::with_capacity(targets.len());
    while let Some(idx) = queue.pop_front() {
        order.push(idx);
        if let Some(dependents_list) = dependents.get(&idx) {
            for &dep_idx in dependents_list {
                indegree[dep_idx] -= 1;
                if indegree[dep_idx] == 0 {
                    queue.push_back(dep_idx);
                }
            }
        }
    }
    if order.len() != targets.len() {
        bail!("circular dependency detected among targets");
    }

    let result = (|| -> Result<()> {
        for &idx in &order {
            let (name, kind, sources, crate_type) = &targets[idx];
            let deps = link_deps.get(name).cloned().unwrap_or_default();
            let mut extern_args: Vec<String> = Vec::new();
            for dep in &deps {
                // Resolve --extern for declared library targets (metadata path)
                // or external crates (rlib path from extern_libs).
                if let Some(&d_idx) = name_to_idx.get(dep.as_str()) {
                    let dep_kind = targets[d_idx].1;
                    extern_args.push(format!(
                        "{}={}",
                        dep,
                        metadata_path(&tmp_dir, dep, dep_kind).display()
                    ));
                } else if extern_libs.iter().any(|(n, _)| n == dep) {
                    extern_args.push(dep.clone());
                }
            }
            // Add --extern flags for all external libs (even if not in deps,
            // the target source may import them directly).
            for (crate_name, _) in extern_libs {
                if !extern_args.iter().any(|arg| arg == crate_name) {
                    extern_args.push(crate_name.clone());
                }
            }
            let compile_options = rmakefile
                .compile_options
                .iter()
                .find(|options| options.target == name.as_str())
                .map(|options| options.flags.as_slice())
                .unwrap_or(&[]);
            let target_linker = rmakefile
                .target_linkers
                .iter()
                .find(|linker| linker.target == name.as_str())
                .map(|linker| linker.linker.as_str())
                .or(linker);
            run_metadata_check(
                edition,
                profile_flags,
                sources,
                *kind,
                name,
                crate_type,
                &extern_args,
                compile_options,
                target_linker,
                target,
                &tmp_dir,
                extra_lib_dirs,
            )?;
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

/// Filesystem path where a target's metadata is emitted during preflight.
fn metadata_path(out_dir: &Path, name: &str, kind: TargetKind) -> PathBuf {
    match kind {
        TargetKind::Library => out_dir.join(format!("lib{}.rmeta", name)),
        TargetKind::Executable => out_dir.join(name),
    }
}

/// Compile a single target's sources to metadata only.
fn run_metadata_check(
    edition: &str,
    profile_flags: &str,
    sources: &[String],
    kind: TargetKind,
    crate_name: &str,
    crate_type: &str,
    extern_args: &[String],
    compile_options: &[String],
    linker: Option<&str>,
    target: Option<&str>,
    out_dir: &Path,
    extra_lib_dirs: &[PathBuf],
) -> Result<()> {
    for source in sources {
        if !Path::new(source).exists() {
            bail!("source file '{source}' does not exist");
        }
    }

    let mut command = Command::new("rustc");
    command.arg("--edition").arg(edition);
    if let Some(triple) = target {
        command.arg("--target").arg(triple);
    }
    for flag in profile_flags.split_whitespace() {
        command.arg(flag);
    }
    command.arg("--emit=metadata").arg("--out-dir").arg(out_dir);
    command.arg("--crate-name").arg(crate_name);
    if matches!(kind, TargetKind::Library) {
        command.arg("--crate-type").arg(crate_type);
        if crate_type == "proc-macro" {
            command.arg("--extern").arg("proc_macro");
        }
    }
    for flag in compile_options {
        command.arg(flag);
    }
    if let Some(linker_name) = linker {
        command.arg("-C").arg(format!("linker={linker_name}"));
    }
    for arg in extern_args {
        command.arg("--extern").arg(arg);
    }
    if !extern_args.is_empty() {
        command.arg("-L").arg(out_dir);
    }
    for lib_dir in extra_lib_dirs {
        command.arg("-L").arg(lib_dir);
    }
    for source in sources {
        command.arg(source);
    }

    let output = command
        .output()
        .map_err(|error| anyhow::anyhow!("failed to execute rustc: {error}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "preflight check failed for '{}':\n{}",
            sources.join(", "),
            stderr
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_edition_is_2021() {
        assert_eq!(DEFAULT_EDITION, "2021");
    }
    #[test]
    fn preflight_multi_target_succeeds() {
        let tmp = std::env::temp_dir().join(format!("rmake-preflight-test-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let math = tmp.join("math.rs");
        let main = tmp.join("main.rs");
        fs::write(&math, "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
        fs::write(
            &main,
            "use math_lib::add;\nfn main() { println!(\"{}\", add(2, 3)); }\n",
        )
        .unwrap();

        let makefile = crate::parser::RMakefile {
            project: Some(crate::parser::Project {
                name: "t".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "calc".into(),
                sources: vec![main.to_str().unwrap().to_string()],
            }],
            libraries: vec![crate::parser::RustLibrary {
                name: "math_lib".into(),
                sources: vec![math.to_str().unwrap().to_string()],
                crate_type: "rlib".to_string(),
            }],
            links: vec![crate::parser::LinkCrates {
                target: "calc".into(),
                dependencies: vec!["math_lib".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            include_dirs: vec![],
            system_libs: vec![],
        };
        assert!(preflight(&makefile, false, None, None, &[], &[]).is_ok());
        let _ = fs::remove_dir_all(&tmp);
    }
}
