use crate::error::Result;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use crate::generator;
use crate::parser;

const DEFAULT_EDITION: &str = "2021";

static PREFLIGHT_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// The kind of a compilation target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Library,
    Executable,
    Test,
}

/// A target's name, kind, sources, and crate type.
type TargetSpec = (String, TargetKind, Vec<String>, String);

/// Shared, read-only inputs for checking one target.
struct PreflightContext<'a> {
    targets: &'a [TargetSpec],
    name_to_idx: &'a HashMap<&'a str, usize>,
    link_deps: &'a HashMap<String, Vec<String>>,
    host_set: &'a HashSet<String>,
    target_set: &'a HashSet<String>,
    rmakefile: &'a parser::RMakefile,
    edition: &'a str,
    profile_flags: &'a str,
    release: bool,
    linker: Option<&'a str>,
    target: Option<&'a str>,
    extern_libs: &'a [(String, PathBuf)],
    extra_lib_dirs: &'a [PathBuf],
    tmp_dir: &'a Path,
    clean_artifacts: &'a HashMap<(String, bool), PathBuf>,
}

/// Run rustc checks on every target to catch syntax and type errors instantly,
/// before invoking ninja. Cross targets use `--emit=metadata`; host targets
/// emit linkable artifacts because proc-macros must be loaded by rustc.
///
/// Targets are grouped into dependency layers. Every target in a layer has no
/// dependency on another target in the same layer, so the whole layer is
/// checked concurrently. A layer only starts after the previous layer has
/// succeeded, which keeps `--extern` metadata paths valid.
///
/// `include_tests` controls whether `add_rust_test` targets participate.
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
    include_tests: bool,
) -> Result<()> {
    preflight_filtered(
        rmakefile,
        release,
        linker,
        target,
        extern_libs,
        extra_lib_dirs,
        include_tests,
        &HashSet::new(),
        &HashMap::new(),
    )
}

/// Run a dirty-only preflight. Targets in `skip` are assumed to have valid
/// artifacts in `clean_artifacts`; only dirty targets and their reverse
/// dependents are checked.
#[allow(clippy::too_many_arguments)]
pub fn preflight_filtered(
    rmakefile: &parser::RMakefile,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
    extern_libs: &[(String, std::path::PathBuf)],
    extra_lib_dirs: &[std::path::PathBuf],
    include_tests: bool,
    skip: &HashSet<String>,
    clean_artifacts: &HashMap<(String, bool), PathBuf>,
) -> Result<()> {
    let mut system_check = rmakefile.clone();
    parser::resolve_system_libraries(&mut system_check)?;
    parser::ensure_required_system_libraries(&system_check)?;

    let edition = rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION);
    let profile_flags = generator::preflight_profile_flags(release, target);

    let tmp_dir = std::env::temp_dir().join(format!(
        "rmake-preflight-{}-{}",
        std::process::id(),
        PREFLIGHT_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;

    let mut targets: Vec<TargetSpec> = Vec::new();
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
    if include_tests {
        for test in &rmakefile.tests {
            let idx = targets.len();
            name_to_idx.insert(test.name.as_str(), idx);
            targets.push((
                test.name.clone(),
                TargetKind::Test,
                test.sources.clone(),
                String::new(),
            ));
        }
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

    let host_set = generator::collect_host_deps(rmakefile, &link_deps);
    let target_set = generator::collect_target_deps(rmakefile, &link_deps, &host_set);
    let schedule = crate::scheduler::plan(
        &targets
            .iter()
            .map(|(name, _, sources, _)| crate::scheduler::TargetInfo {
                name: name.clone(),
                sources: sources.clone(),
            })
            .collect::<Vec<_>>(),
        &link_deps,
    );
    let context = PreflightContext {
        targets: &targets,
        name_to_idx: &name_to_idx,
        link_deps: &link_deps,
        host_set: &host_set,
        target_set: &target_set,
        rmakefile,
        edition,
        profile_flags: &profile_flags,
        release,
        linker,
        target,
        extern_libs,
        extra_lib_dirs,
        tmp_dir: &tmp_dir,
        clean_artifacts,
    };

    if !skip.is_empty() {
        let total = targets.len();
        eprintln!(
            "rmake: preflight: checking {} of {} targets ({} clean)",
            total - skip.len().min(total),
            total,
            skip.len().min(total)
        );
    }
    let result = check_parallel(&context, &schedule, skip);

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

/// Group targets into dependency layers. A target belongs to the layer after
/// the deepest target it depends on; independent targets share a layer.
#[cfg(test)]
fn plan_layers(
    target_count: usize,
    link_deps: &HashMap<String, Vec<String>>,
    name_to_idx: &HashMap<&str, usize>,
) -> Result<Vec<Vec<usize>>> {
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut indegree: Vec<usize> = vec![0; target_count];

    for (target_name, deps) in link_deps {
        let Some(&target_idx) = name_to_idx.get(target_name.as_str()) else {
            continue;
        };
        let mut seen = HashSet::new();
        for dep in deps {
            // External crates (pre-built .rlib files) are not in name_to_idx;
            // they don't need to be built first, so skip them here.
            let Some(&dep_idx) = name_to_idx.get(dep.as_str()) else {
                continue;
            };
            if seen.insert(dep_idx) {
                dependents.entry(dep_idx).or_default().push(target_idx);
                indegree[target_idx] += 1;
            }
        }
    }

    let mut current: Vec<usize> = (0..target_count)
        .filter(|&idx| indegree[idx] == 0)
        .collect();
    let mut layers = Vec::new();
    let mut visited = 0;
    while !current.is_empty() {
        current.sort_unstable();
        let mut next = Vec::new();
        for &idx in &current {
            visited += 1;
            if let Some(children) = dependents.get(&idx) {
                for &child in children {
                    indegree[child] -= 1;
                    if indegree[child] == 0 {
                        next.push(child);
                    }
                }
            }
        }
        layers.push(current);
        current = next;
    }

    if visited != target_count {
        bail!("circular dependency detected among targets");
    }
    Ok(layers)
}

/// Check dirty targets with a priority-queue worker pool. A target becomes
/// ready as soon as its checked dependencies finish; independent subgraphs run
/// concurrently without layer barriers.
fn check_parallel(
    context: &PreflightContext<'_>,
    schedule: &crate::scheduler::Schedule,
    skip: &HashSet<String>,
) -> Result<()> {
    let mut checked = Vec::new();
    let mut checked_set = HashSet::new();
    for idx in 0..context.targets.len() {
        if !skip.contains(&context.targets[idx].0) {
            checked.push(idx);
            checked_set.insert(idx);
        }
    }
    if checked.is_empty() {
        return Ok(());
    }

    let mut indegree: HashMap<usize, usize> = checked.iter().map(|&idx| (idx, 0)).collect();
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    for &idx in &checked {
        let name = &context.targets[idx].0;
        let mut seen = HashSet::new();
        for dependency in context.link_deps.get(name).into_iter().flatten() {
            let Some(&dep_idx) = context.name_to_idx.get(dependency.as_str()) else {
                continue;
            };
            if checked_set.contains(&dep_idx) && seen.insert(dep_idx) {
                children.entry(dep_idx).or_default().push(idx);
                *indegree.get_mut(&idx).unwrap() += 1;
            }
        }
    }

    let mut ready: BinaryHeap<(u64, Reverse<usize>)> = BinaryHeap::new();
    for &idx in &checked {
        if indegree[&idx] == 0 {
            ready.push((schedule.weight(&context.targets[idx].0), Reverse(idx)));
        }
    }

    let max_workers = crate::resources::Resources::detect().jobs;
    let (sender, receiver) = mpsc::channel();
    let mut finished = 0;
    std::thread::scope(|scope| -> Result<()> {
        let mut running = 0;
        while finished < checked.len() {
            while running < max_workers {
                let Some((_, Reverse(idx))) = ready.pop() else {
                    break;
                };
                let sender = sender.clone();
                scope.spawn(move || {
                    let _ = sender.send((idx, check_target(context, idx)));
                });
                running += 1;
            }
            if running == 0 {
                bail!("circular dependency detected among targets");
            }
            let (idx, result) = receiver
                .recv()
                .map_err(|_| anyhow!("preflight worker channel closed unexpectedly"))?;
            running -= 1;
            finished += 1;
            result?;
            if let Some(dependents) = children.get(&idx) {
                for &child in dependents {
                    let value = indegree.get_mut(&child).unwrap();
                    *value -= 1;
                    if *value == 0 {
                        ready.push((
                            schedule.weight(&context.targets[child].0),
                            Reverse(child),
                        ));
                    }
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
fn target_for_check<'a>(
    target: Option<&'a str>,
    name: &str,
    host_set: &HashSet<String>,
) -> Option<&'a str> {
    if host_set.contains(name) {
        None
    } else {
        target
    }
}

/// Build the rustc invocation for one target and run it.
fn check_target(context: &PreflightContext<'_>, idx: usize) -> Result<()> {
    let (name, kind, sources, crate_type) = &context.targets[idx];
    // Host-only targets are checked with the native toolchain. Crates used by
    // both a proc-macro and the final target are compiled twice: metadata for
    // the target and a real artifact for the host.
    let host_only = crate_type == "proc-macro"
        || (context.host_set.contains(name.as_str())
            && !context.target_set.contains(name.as_str()));
    let dual = !host_only
        && context.host_set.contains(name.as_str())
        && context.target_set.contains(name.as_str());

    let compile_options: Vec<String> = context
        .rmakefile
        .compile_options
        .iter()
        .filter(|options| options.target == name.as_str())
        .flat_map(|options| options.flags.iter().cloned())
        .collect();
    let target_linker = context
        .rmakefile
        .target_linkers
        .iter()
        .find(|linker| linker.target == name.as_str())
        .map(|linker| linker.linker.as_str())
        .or(context.linker);
    let external = generator::is_external_target(context.rmakefile, name, sources);
    let build_script = crate::build_script::output_for(context.rmakefile, name);
    let edition = context
        .rmakefile
        .target_editions
        .iter()
        .find(|configured| configured.target == *name)
        .map(|configured| configured.edition.as_str())
        .unwrap_or(context.edition);
    let crate_name = generator::internal_crate_name(context.rmakefile, name);
    let features: Vec<String> = context
        .rmakefile
        .target_features
        .iter()
        .find(|configured| configured.target == *name)
        .map(|configured| configured.features.clone())
        .unwrap_or_default();

    let envs: Vec<(String, String)> = context
        .rmakefile
        .target_envs
        .iter()
        .filter(|configured| configured.target == *name)
        .map(|configured| (configured.name.clone(), configured.value.clone()))
        .collect();
    for host_mode in [false, true] {
        if (host_mode && !(host_only || dual)) || (!host_mode && host_only) {
            continue;
        }
        let extern_args = extern_args_for(context, name, host_mode);
        let target = if host_mode { None } else { context.target };
        run_metadata_check(
            edition,
            context.profile_flags,
            sources,
            *kind,
            &crate_name,
            crate_type,
            &extern_args,
            &compile_options,
            external,
            context.release,
            target_linker,
            target,
            host_mode,
            context.tmp_dir,
            context.extra_lib_dirs,
            build_script,
            &features,
            &envs,
        )?;
    }
    Ok(())
}

/// Build the `--extern` arguments for a target, selecting host artifacts for
/// host builds and metadata for target builds.
fn extern_args_for(context: &PreflightContext<'_>, name: &str, host_mode: bool) -> Vec<String> {
    let deps = context.link_deps.get(name).cloned().unwrap_or_default();
    let mut extern_args: Vec<String> = Vec::new();
    for dep in &deps {
        let alias = context
            .rmakefile
            .extern_aliases
            .iter()
            .find(|configured| configured.target == name && configured.dependency == *dep)
            .map(|configured| configured.alias.as_str())
            .or_else(|| {
                context
                    .rmakefile
                    .target_crate_names
                    .iter()
                    .find(|configured| configured.target == *dep)
                    .map(|configured| configured.crate_name.as_str())
            })
            .unwrap_or(dep);
        if let Some(&dep_idx) = context.name_to_idx.get(dep.as_str()) {
            let dep_kind = context.targets[dep_idx].1;
            let dep_crate_type = context.targets[dep_idx].3.as_str();
            let dep_is_host = host_mode
                || dep_crate_type == "proc-macro"
                || (context.host_set.contains(dep.as_str())
                    && !context.target_set.contains(dep.as_str()));
            let dep_internal = generator::internal_crate_name(context.rmakefile, dep);
            let dep_path = context
                .clean_artifacts
                .get(&(dep.clone(), dep_is_host))
                .cloned()
                .unwrap_or_else(|| {
                    if dep_is_host {
                        host_artifact_path(
                            context.tmp_dir,
                            &dep_internal,
                            dep_kind,
                            dep_crate_type,
                        )
                    } else {
                        metadata_path(context.tmp_dir, &dep_internal, dep_kind)
                    }
                });
            extern_args.push(format!("{}={}", alias, dep_path.display()));
        } else if context.extern_libs.iter().any(|(n, _)| n == dep) {
            extern_args.push(alias.to_string());
        }
    }
    // Add --extern flags for all external libs, since the source may import
    // them directly even without a declared link.
    for (crate_name, _) in context.extern_libs {
        if !extern_args.iter().any(|arg| arg == crate_name) {
            extern_args.push(crate_name.clone());
        }
    }
    extern_args
}

/// Filesystem path where a target's metadata is emitted during preflight.
fn metadata_path(out_dir: &Path, name: &str, kind: TargetKind) -> PathBuf {
    match kind {
        TargetKind::Library | TargetKind::Test => out_dir.join(format!("lib{}.rmeta", name)),
        TargetKind::Executable => out_dir.join(name),
    }
}

/// Host dependencies must be real artifacts: a proc-macro is a dynamic library
/// that rustc loads, and its rlib dependencies need linkable object code.
fn host_artifact_path(out_dir: &Path, name: &str, kind: TargetKind, crate_type: &str) -> PathBuf {
    match kind {
        TargetKind::Library => {
            if crate_type == "proc-macro" || crate_type == "cdylib" {
                out_dir.join(format!("lib{}.{}", name, generator::host_proc_macro_ext()))
            } else {
                out_dir.join(format!("lib{}.rlib", name))
            }
        }
        TargetKind::Test | TargetKind::Executable => metadata_path(out_dir, name, kind),
    }
}

/// Compile a single target. Host targets emit linkable artifacts because
/// proc-macros are loaded by rustc; cross targets only need metadata.
#[allow(clippy::too_many_arguments)]
fn run_metadata_check(
    edition: &str,
    profile_flags: &str,
    sources: &[String],
    kind: TargetKind,
    crate_name: &str,
    crate_type: &str,
    extern_args: &[String],
    compile_options: &[String],
    external: bool,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
    emit_link: bool,
    out_dir: &Path,
    extra_lib_dirs: &[PathBuf],
    build_script: Option<&crate::build_script::BuildScriptOutput>,
    features: &[String],
    envs: &[(String, String)],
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
    if matches!(kind, TargetKind::Test) {
        command.arg("--test");
    }
    command
        .arg(if emit_link {
            "--emit=link"
        } else {
            "--emit=metadata"
        })
        .arg("--out-dir")
        .arg(out_dir);
    command.arg("--crate-name").arg(crate_name);
    let metadata_crate_type = if crate_type.is_empty() {
        if matches!(kind, TargetKind::Test) {
            "test"
        } else {
            "bin"
        }
    } else {
        crate_type
    };
    let metadata = generator::metadata_flag(
        crate_name,
        metadata_crate_type,
        target,
        release,
        features,
    );
    if let Some(value) = metadata.strip_prefix("-C ") {
        command.arg("-C").arg(value);
    } else {
        command.arg(metadata);
    }
    for flag in generator::remap_path_flags() {
        command.arg(flag);
    }
    for feature in features {
        command.arg("--cfg").arg(format!("feature=\"{feature}\""));
    }
    if matches!(kind, TargetKind::Library) {
        command.arg("--crate-type").arg(crate_type);
        if crate_type == "proc-macro" {
            command.arg("--extern").arg("proc_macro");
        }
    }
    for flag in compile_options {
        command.arg(flag);
    }
    if external
        && !compile_options
            .iter()
            .any(|flag| flag == "--cap-lints" || flag.starts_with("--cap-lints="))
    {
        command.arg("--cap-lints").arg("allow");
    }
    if let Some(linker_name) = linker {
        command.arg("-C").arg(format!("linker={linker_name}"));
    }
    for (name, value) in envs {
        command.env(name, value);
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
    if let Some(build_script) = build_script {
        command.env(
            "OUT_DIR",
            crate::build_script::absolute_out_dir(&build_script.out_dir),
        );
        for (name, value) in &build_script.env {
            command.env(name, value);
        }
        for cfg in &build_script.cfgs {
            command
                .arg("--cfg")
                .arg(crate::build_script::cfg_flag(cfg));
        }
        for search in &build_script.link_search {
            command.arg("-L").arg(search);
        }
        for lib in &build_script.link_libs {
            command.arg("-l").arg(lib);
        }
        for arg in &build_script.link_args {
            command.arg("-C").arg(format!("link-arg={arg}"));
        }
    }
    for source in sources {
        command.arg(source);
    }

    let program = command.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let envs: Vec<(String, String)> = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        })
        .collect();
    let output = crate::native::spawn_capture(&program, &args, &envs)
        .map_err(|error| anyhow!("failed to execute rustc: {error}"))?;

    if output.code != 0 {
        let mut details = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.stdout.is_empty() {
            details.push_str(&String::from_utf8_lossy(&output.stdout));
        }
        bail!(
            "preflight check failed for '{}':\n{}",
            sources.join(", "),
            details
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rmake-preflight-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn makefile(
        executables: Vec<parser::RustExecutable>,
        libraries: Vec<parser::RustLibrary>,
        tests: Vec<parser::RustTest>,
        links: Vec<parser::LinkCrates>,
    ) -> parser::RMakefile {
        parser::RMakefile {
            project: Some(parser::Project {
                name: "t".into(),
                edition: "2021".into(),
            }),
            executables,
            libraries,
            tests,
            c_libraries: vec![],
            cpp_libraries: vec![],
            links,
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..parser::RMakefile::default()
        }
    }

    #[test]
    fn default_edition_is_2021() {
        assert_eq!(DEFAULT_EDITION, "2021");
    }

    #[test]
    fn plan_layers_groups_independent_targets() {
        let mut name_to_idx = HashMap::new();
        name_to_idx.insert("a", 0);
        name_to_idx.insert("b", 1);
        name_to_idx.insert("app", 2);
        name_to_idx.insert("tests", 3);
        let mut link_deps = HashMap::new();
        link_deps.insert("app".to_string(), vec!["a".to_string(), "b".to_string()]);
        link_deps.insert("tests".to_string(), vec!["a".to_string()]);

        let layers = plan_layers(4, &link_deps, &name_to_idx).unwrap();
        assert_eq!(layers, vec![vec![0, 1], vec![2, 3]]);
    }

    #[test]
    fn plan_layers_rejects_cycles() {
        let mut name_to_idx = HashMap::new();
        name_to_idx.insert("a", 0);
        name_to_idx.insert("b", 1);
        let mut link_deps = HashMap::new();
        link_deps.insert("a".to_string(), vec!["b".to_string()]);
        link_deps.insert("b".to_string(), vec!["a".to_string()]);
        assert!(plan_layers(2, &link_deps, &name_to_idx).is_err());
    }

    #[test]
    fn preflight_multi_target_succeeds() {
        let tmp = test_dir("multi-target");
        let math = tmp.join("math.rs");
        let main = tmp.join("main.rs");
        fs::write(&math, "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
        fs::write(
            &main,
            "use math_lib::add;\nfn main() { println!(\"{}\", add(2, 3)); }\n",
        )
        .unwrap();

        let makefile = makefile(
            vec![parser::RustExecutable {
                name: "calc".into(),
                sources: vec![main.to_str().unwrap().to_string()],
            }],
            vec![parser::RustLibrary {
                name: "math_lib".into(),
                sources: vec![math.to_str().unwrap().to_string()],
                crate_type: "rlib".to_string(),
            }],
            vec![],
            vec![parser::LinkCrates {
                target: "calc".into(),
                dependencies: vec!["math_lib".into()],
            }],
        );
        let result = preflight(&makefile, false, None, None, &[], &[], false);
        assert!(result.is_ok(), "{result:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preflight_reports_compilation_error() {
        let tmp = test_dir("error");
        let good = tmp.join("good.rs");
        let bad = tmp.join("bad.rs");
        fs::write(&good, "pub fn good() -> u32 { 1 }\n").unwrap();
        fs::write(&bad, "pub fn bad() -> u32 { \"not a number\" }\n").unwrap();

        let makefile = makefile(
            vec![],
            vec![
                parser::RustLibrary {
                    name: "good".into(),
                    sources: vec![good.to_str().unwrap().to_string()],
                    crate_type: "rlib".to_string(),
                },
                parser::RustLibrary {
                    name: "bad".into(),
                    sources: vec![bad.to_str().unwrap().to_string()],
                    crate_type: "rlib".to_string(),
                },
            ],
            vec![],
            vec![],
        );
        let error = preflight(&makefile, false, None, None, &[], &[], false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("preflight check failed for"), "{error}");
        assert!(error.contains("bad.rs"), "{error}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preflight_includes_test_targets_when_requested() {
        let tmp = test_dir("tests");
        let tests = tmp.join("sample.rs");
        fs::write(&tests, "#[test]\nfn passes() { assert_eq!(2 + 2, 4); }\n").unwrap();
        let makefile = makefile(
            vec![],
            vec![],
            vec![parser::RustTest {
                name: "sample_tests".into(),
                sources: vec![tests.to_str().unwrap().to_string()],
            }],
            vec![],
        );
        assert!(preflight(&makefile, false, None, None, &[], &[], false).is_ok());
        assert!(preflight(&makefile, false, None, None, &[], &[], true).is_ok());
        let _ = fs::remove_dir_all(&tmp);
    }
    #[test]
    fn host_targets_skip_cross_target_flag() {
        let host_set: HashSet<String> = ["my_derive".to_string()].into_iter().collect();
        assert_eq!(
            target_for_check(Some("wasm32-unknown-unknown"), "my_derive", &host_set),
            None
        );
        assert_eq!(
            target_for_check(Some("wasm32-unknown-unknown"), "my_app", &host_set),
            Some("wasm32-unknown-unknown")
        );
        assert_eq!(target_for_check(None, "my_app", &host_set), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preflight_checks_host_targets_natively_for_cross_build() {
        let probe = std::process::Command::new("rustc")
            .args([
                "--target",
                "wasm32-unknown-unknown",
                "--print",
                "target-libdir",
            ])
            .output();
        if !probe.is_ok_and(|output| output.status.success()) {
            eprintln!("skipping: wasm32-unknown-unknown target is not installed");
            return;
        }

        let tmp = test_dir("host-split");
        let helper = tmp.join("unicode_helper.rs");
        let derive = tmp.join("my_derive.rs");
        let app = tmp.join("my_app.rs");
        fs::write(&helper, "pub fn helper() -> u32 { 42 }\n").unwrap();
        fs::write(
            &derive,
            "extern crate proc_macro;\n\
             use proc_macro::TokenStream;\n\
             #[proc_macro]\n\
             pub fn make_answer(_input: TokenStream) -> TokenStream {\n\
                 let value = unicode_helper::helper();\n\
                 format!(\"pub fn answer() -> u32 {{ {value} }}\").parse().unwrap()\n\
             }\n",
        )
        .unwrap();
        fs::write(
            &app,
            "extern crate my_derive;\n\
             my_derive::make_answer!();\n\
             #[no_mangle]\n\
             pub extern \"C\" fn exported() -> u32 { answer() }\n",
        )
        .unwrap();

        let makefile = makefile(
            vec![],
            vec![
                parser::RustLibrary {
                    name: "unicode_helper".into(),
                    sources: vec![helper.to_str().unwrap().to_string()],
                    crate_type: "rlib".into(),
                },
                parser::RustLibrary {
                    name: "my_derive".into(),
                    sources: vec![derive.to_str().unwrap().to_string()],
                    crate_type: "proc-macro".into(),
                },
                parser::RustLibrary {
                    name: "my_app".into(),
                    sources: vec![app.to_str().unwrap().to_string()],
                    crate_type: "cdylib".into(),
                },
            ],
            vec![],
            vec![
                parser::LinkCrates {
                    target: "my_derive".into(),
                    dependencies: vec!["unicode_helper".into()],
                },
                parser::LinkCrates {
                    target: "my_app".into(),
                    dependencies: vec!["my_derive".into()],
                },
            ],
        );
        preflight(
            &makefile,
            false,
            None,
            Some("wasm32-unknown-unknown"),
            &[],
            &[],
            false,
        )
        .unwrap();
        let _ = fs::remove_dir_all(&tmp);
    }
}
