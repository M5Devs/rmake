use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

use crate::error::Result;

use crate::parser::RMakefile;

const RUSTC_RULE: &str =
    "rule rustc\n  command = rustc $rustc_flags -o $out $in\n  description = RUSTC $out\n";

const RUSTC_TEST_RULE: &str = "rule rustc_test\n  command = rustc --test $rustc_flags -o $out $in\n  description = TEST $out\n";

const CC_RULE: &str = "rule cc\n  command = gcc $cflags -MMD -MF $out.d -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CC $out\n";

const CXX_RULE: &str = "rule cxx\n  command = g++ $cxxflags -MMD -MF $out.d -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CXX $out\n";

const AR_RULE: &str = "rule ar\n  command = ar rcs $out $in\n  description = AR $out\n";

/// Flags appended to an executable's rustc invocation when a custom linker is
/// in effect.
fn linker_flag(linker: &str) -> String {
    format!("-C linker={linker}")
}

const DEFAULT_EDITION: &str = "2021";

/// Rustc flags for the debug profile.
const DEBUG_FLAGS: &str = "-C opt-level=0 -C debuginfo=2";

/// Rustc flags for the release profile.
const RELEASE_FLAGS: &str = "-C opt-level=3 -C debuginfo=0";

/// Generate the contents of a `build.ninja` file from a parsed RMakefile.
///
/// One `build` edge is emitted per library and executable target.
///
/// Libraries are compiled with `--crate-type rlib` producing `lib<name>.rlib`.
/// When a target links against another target via `target_link_crates`, the
/// dependent edge lists the library artifact as an order-only dependency (so
/// ninja rebuilds it first and tracks changes) and passes `--extern` plus `-L .`
/// to rustc so the crate resolves.
///
/// C/C++ libraries are compiled with `gcc`/`g++` and archived with `ar`
/// producing `lib<name>.a`. Each source file compiles to an object file
/// (`.o`), which are then archived into the static library.
///
/// `release` selects the optimization/profile flags.
/// `linker` is an optional CLI-supplied linker name applied to executables
/// when no per-target linker is set via `set_target_linker`.
pub fn generate(
    rmakefile: &RMakefile,
    release: bool,
    linker: Option<&str>,
    target: Option<&str>,
) -> Result<String> {
    crate::parser::ensure_required_system_libraries(rmakefile)?;

    let mut out = String::new();
    out.push_str(RUSTC_RULE);
    out.push_str(RUSTC_TEST_RULE);
    out.push_str(CC_RULE);
    out.push_str(CXX_RULE);
    out.push_str(AR_RULE);
    out.push('\n');

    let edition = edition(rmakefile);
    let profile_flags = if release { RELEASE_FLAGS } else { DEBUG_FLAGS };

    // Names of targets this RMakefile builds. Used to distinguish freshly
    // built libraries from pre-built externs discovered in the project root.
    let rust_lib_names: HashSet<&str> = rmakefile
        .libraries
        .iter()
        .map(|library| library.name.as_str())
        .collect();
    let mut c_lib_names: HashSet<&str> = HashSet::new();
    for cl in &rmakefile.c_libraries {
        c_lib_names.insert(cl.name.as_str());
    }
    for cl in &rmakefile.cpp_libraries {
        c_lib_names.insert(cl.name.as_str());
    }
    let system_library_map: HashMap<&str, &crate::parser::SystemLibrary> = rmakefile
        .system_libraries
        .iter()
        .map(|library| (library.name.as_str(), library))
        .collect();
    let system_library_names: HashSet<&str> = system_library_map.keys().copied().collect();

    // Merge link dependencies per target (multiple target_link_crates lines merge).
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

    // Merge include directories per target.
    let mut include_dirs: HashMap<String, Vec<String>> = HashMap::new();
    for inc in &rmakefile.include_dirs {
        include_dirs
            .entry(inc.target.clone())
            .or_default()
            .extend(inc.dirs.iter().cloned());
    }
    for dirs in include_dirs.values_mut() {
        dirs.sort();
        dirs.dedup();
    }

    // Merge system libraries per target.
    let mut system_libs: HashMap<String, Vec<String>> = HashMap::new();
    for sys in &rmakefile.system_libs {
        system_libs
            .entry(sys.target.clone())
            .or_default()
            .extend(sys.libs.iter().cloned());
    }
    for libs in system_libs.values_mut() {
        libs.sort();
        libs.dedup();
    }

    // --- C libraries: compile each source to .o, then archive into .a ---
    for c_lib in &rmakefile.c_libraries {
        let mut cflags: Vec<String> = include_dirs
            .get(&c_lib.name)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|directory| format!("-I{}", directory))
            .collect();
        cflags.extend(system_compile_flags_for(
            &c_lib.name,
            &link_deps,
            &system_libs,
            &system_library_map,
        ));
        cflags.sort();
        cflags.dedup();
        let cflags_str = if cflags.is_empty() {
            String::new()
        } else {
            format!("cflags = {}", cflags.join(" "))
        };

        let object_files: Vec<String> = c_lib.sources.iter().map(|src| object_path(src)).collect();

        // Compile each source to an object file.
        for (src, obj) in c_lib.sources.iter().zip(object_files.iter()) {
            writeln!(out, "build {}: cc {}", obj, src)?;
            if !cflags_str.is_empty() {
                writeln!(out, "  {}", cflags_str)?;
            }
            out.push('\n');
        }

        // Archive object files into a static library.
        let archive_name = format!("lib{}.a", c_lib.name);
        let objs_str = object_files.join(" ");
        writeln!(out, "build {}: ar {}", archive_name, objs_str)?;
        out.push('\n');
    }

    // --- C++ libraries: compile each source to .o, then archive into .a ---
    for cpp_lib in &rmakefile.cpp_libraries {
        let mut cxxflags: Vec<String> = include_dirs
            .get(&cpp_lib.name)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|directory| format!("-I{}", directory))
            .collect();
        cxxflags.extend(system_compile_flags_for(
            &cpp_lib.name,
            &link_deps,
            &system_libs,
            &system_library_map,
        ));
        cxxflags.sort();
        cxxflags.dedup();
        let cxxflags_str = if cxxflags.is_empty() {
            String::new()
        } else {
            format!("cxxflags = {}", cxxflags.join(" "))
        };

        let object_files: Vec<String> =
            cpp_lib.sources.iter().map(|src| object_path(src)).collect();

        // Compile each source to an object file.
        for (src, obj) in cpp_lib.sources.iter().zip(object_files.iter()) {
            writeln!(out, "build {}: cxx {}", obj, src)?;
            if !cxxflags_str.is_empty() {
                writeln!(out, "  {}", cxxflags_str)?;
            }
            out.push('\n');
        }

        // Archive object files into a static library.
        let archive_name = format!("lib{}.a", cpp_lib.name);
        let objs_str = object_files.join(" ");
        writeln!(out, "build {}: ar {}", archive_name, objs_str)?;
        out.push('\n');
    }

    // --- Rust libraries ---
    for library in &rmakefile.libraries {
        let deps = link_deps.get(&library.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let order_only = order_only_inputs(&dep_refs, &c_lib_names, &rust_lib_names);
        let extern_flags = extern_flags(&rust_deps);
        let lib_path_flag = if rust_deps.is_empty() {
            String::new()
        } else {
            "-L .".to_string()
        };
        let mut flags: Vec<String> = vec![
            format!("--edition {}", edition),
            profile_flags.to_string(),
            format!("--crate-type {}", library.crate_type),
            format!("--crate-name {}", library.name),
            extern_flags,
            lib_path_flag,
        ];
        if let Some(triple) = target {
            flags.push(format!("--target {triple}"));
        }
        // Proc-macro crates need the `proc_macro` compiler plugin available.
        if library.crate_type == "proc-macro" {
            flags.push("--extern proc_macro".to_string());
        }
        flags.extend(compile_options_for(&library.name, rmakefile));
        // Add -l flags for C/C++ and system library dependencies.
        let native_lib_flags = native_lib_flags_for(
            &library.name,
            &link_deps,
            &system_libs,
            &c_lib_names,
            &system_library_map,
        );
        if !native_lib_flags.is_empty() {
            flags.push(native_lib_flags);
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: rustc {}{}",
            library_output(library, target),
            library.sources.join(" "),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        out.push('\n');
    }

    // --- Rust executables ---
    for executable in &rmakefile.executables {
        let deps = link_deps.get(&executable.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let order_only = order_only_inputs(&dep_refs, &c_lib_names, &rust_lib_names);
        let extern_flags = extern_flags(&rust_deps);
        let lib_path_flag = if rust_deps.is_empty() {
            String::new()
        } else {
            "-L .".to_string()
        };
        let mut flags: Vec<String> = vec![
            format!("--edition {}", edition),
            profile_flags.to_string(),
            extern_flags,
            lib_path_flag,
        ];
        if let Some(triple) = target {
            flags.push(format!("--target {triple}"));
        }
        // A per-target linker (set_target_linker) takes precedence over the
        // CLI-supplied linker.
        let effective_linker = target_linker(&executable.name, rmakefile).or(linker);
        if let Some(linker_name) = effective_linker {
            flags.push(linker_flag(linker_name));
        }
        flags.extend(compile_options_for(&executable.name, rmakefile));
        // Add -l flags for C/C++ and system library dependencies.
        let native_lib_flags = native_lib_flags_for(
            &executable.name,
            &link_deps,
            &system_libs,
            &c_lib_names,
            &system_library_map,
        );
        if !native_lib_flags.is_empty() {
            flags.push(native_lib_flags);
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: rustc {}{}",
            executable.name,
            executable.sources.join(" "),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        out.push('\n');
    }

    // --- Rust test targets ---
    for test in &rmakefile.tests {
        let deps = link_deps.get(&test.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let order_only = order_only_inputs(&dep_refs, &c_lib_names, &rust_lib_names);
        let extern_flags = extern_flags(&rust_deps);
        let lib_path_flag = if rust_deps.is_empty() {
            String::new()
        } else {
            "-L .".to_string()
        };
        let mut flags: Vec<String> = vec![
            format!("--edition {}", edition),
            profile_flags.to_string(),
            format!("--crate-name {}", test.name),
            extern_flags,
            lib_path_flag,
        ];
        if let Some(triple) = target {
            flags.push(format!("--target {triple}"));
        }
        let effective_linker = target_linker(&test.name, rmakefile).or(linker);
        if let Some(linker_name) = effective_linker {
            flags.push(linker_flag(linker_name));
        }
        flags.extend(compile_options_for(&test.name, rmakefile));
        let native_lib_flags = native_lib_flags_for(
            &test.name,
            &link_deps,
            &system_libs,
            &c_lib_names,
            &system_library_map,
        );
        if !native_lib_flags.is_empty() {
            flags.push(native_lib_flags);
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: rustc_test {}{}",
            test.name,
            test.sources.join(" "),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        out.push('\n');
    }

    // Default target: first executable, otherwise the first cdylib (the
    // primary deliverable for library-only projects), otherwise the first
    // library/C lib/C++ lib.
    if let Some(first) = rmakefile.executables.first() {
        writeln!(out, "default {}", first.name)?;
    } else if let Some(cdylib) = rmakefile
        .libraries
        .iter()
        .find(|library| library.crate_type == "cdylib")
    {
        writeln!(out, "default {}", library_output(cdylib, target))?;
    } else if let Some(first) = rmakefile.libraries.first() {
        writeln!(out, "default {}", library_output(first, target))?;
    } else if let Some(first) = rmakefile.c_libraries.first() {
        writeln!(out, "default lib{}.a", first.name)?;
    } else if let Some(first) = rmakefile.cpp_libraries.first() {
        writeln!(out, "default lib{}.a", first.name)?;
    }

    Ok(out)
}

/// Output file name for a Rust library target.
///
/// `rlib`/`proc-macro` targets produce `lib<name>.rlib`. `cdylib` targets
/// produce `<name>.wasm` on WebAssembly targets and `lib<name>.so` otherwise.
fn library_output(library: &crate::parser::RustLibrary, target: Option<&str>) -> String {
    if library.crate_type == "cdylib" {
        if target.is_some_and(|triple| triple.starts_with("wasm32")) {
            format!("{}.wasm", library.name)
        } else {
            format!("lib{}.so", library.name)
        }
    } else {
        format!("lib{}.rlib", library.name)
    }
}

/// Native library flags (-L and -l) for a Rust target that links C/C++ or
/// system libraries. Rust library dependencies are linked via `--extern` and
/// must not produce `-l` flags.
fn native_lib_flags_for(
    target: &str,
    link_deps: &HashMap<String, Vec<String>>,
    system_libs: &HashMap<String, Vec<String>>,
    c_lib_names: &HashSet<&str>,
    system_libraries: &HashMap<&str, &crate::parser::SystemLibrary>,
) -> String {
    let mut flags: Vec<String> = Vec::new();

    // Collect C/C++ library dependencies (these produce .a files).
    if let Some(deps) = link_deps.get(target) {
        for dep in deps {
            if c_lib_names.contains(dep.as_str()) {
                push_unique(&mut flags, "-L .".to_string());
                push_unique(&mut flags, format!("-l{}", dep));
            }
        }
    }

    // Discovered system libraries reached directly or through another target.
    for library in system_libraries_for_target(target, link_deps, system_libs, system_libraries) {
        append_system_library_flags(&mut flags, library);
    }

    // Legacy target_link_system_libraries entries. If the name was declared
    // with find_system_library, use its resolved flags; otherwise emit -l.
    if let Some(libs) = system_libs.get(target) {
        for lib in libs {
            if let Some(discovered) = system_libraries.get(lib.as_str()) {
                append_system_library_flags(&mut flags, discovered);
            } else {
                push_unique(&mut flags, format!("-l{}", lib));
            }
        }
    }

    flags.join(" ")
}

fn system_compile_flags_for(
    target: &str,
    link_deps: &HashMap<String, Vec<String>>,
    system_libs: &HashMap<String, Vec<String>>,
    system_libraries: &HashMap<&str, &crate::parser::SystemLibrary>,
) -> Vec<String> {
    let mut flags = Vec::new();
    for library in system_libraries_for_target(target, link_deps, system_libs, system_libraries) {
        append_system_compile_flags(&mut flags, library);
    }
    if let Some(libs) = system_libs.get(target) {
        for lib in libs {
            if let Some(discovered) = system_libraries.get(lib.as_str()) {
                append_system_compile_flags(&mut flags, discovered);
            }
        }
    }
    flags
}

fn append_system_compile_flags(flags: &mut Vec<String>, library: &crate::parser::SystemLibrary) {
    for directory in &library.include_dirs {
        push_unique(flags, format!("-I{}", directory));
    }
    for flag in &library.compile_flags {
        push_unique(flags, flag.clone());
    }
}

fn system_libraries_for_target<'a>(
    target: &str,
    link_deps: &HashMap<String, Vec<String>>,
    system_libs: &HashMap<String, Vec<String>>,
    system_libraries: &'a HashMap<&str, &'a crate::parser::SystemLibrary>,
) -> Vec<&'a crate::parser::SystemLibrary> {
    let mut found = Vec::new();
    let mut visited = HashSet::new();
    collect_system_libraries(
        target,
        link_deps,
        system_libs,
        system_libraries,
        &mut visited,
        &mut found,
    );
    found
}

fn collect_system_libraries<'a>(
    target: &str,
    link_deps: &HashMap<String, Vec<String>>,
    system_libs: &HashMap<String, Vec<String>>,
    system_libraries: &'a HashMap<&str, &'a crate::parser::SystemLibrary>,
    visited: &mut HashSet<String>,
    found: &mut Vec<&'a crate::parser::SystemLibrary>,
) {
    if !visited.insert(target.to_string()) {
        return;
    }
    if let Some(libs) = system_libs.get(target) {
        for lib in libs {
            if let Some(library) = system_libraries.get(lib.as_str()) {
                if !found.iter().any(|candidate| candidate.name == library.name) {
                    found.push(library);
                }
            }
        }
    }
    let Some(dependencies) = link_deps.get(target) else {
        return;
    };
    for dependency in dependencies {
        if let Some(library) = system_libraries.get(dependency.as_str()) {
            if !found.iter().any(|candidate| candidate.name == library.name) {
                found.push(library);
            }
        } else if link_deps.contains_key(dependency) || system_libs.contains_key(dependency) {
            collect_system_libraries(
                dependency,
                link_deps,
                system_libs,
                system_libraries,
                visited,
                found,
            );
        }
    }
}

fn append_system_library_flags(flags: &mut Vec<String>, library: &crate::parser::SystemLibrary) {
    if !library.found {
        push_unique(flags, format!("-l{}", library.name));
        return;
    }
    for directory in &library.link_dirs {
        push_unique(flags, format!("-L{}", directory));
    }
    for name in &library.libs {
        push_unique(flags, format!("-l{}", name));
    }
    for argument in &library.link_args {
        push_unique(flags, argument.clone());
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// Compile flags declared for a target via `target_compile_options`.
fn compile_options_for(target: &str, rmakefile: &RMakefile) -> Vec<String> {
    rmakefile
        .compile_options
        .iter()
        .find(|options| options.target == target)
        .map(|options| options.flags.clone())
        .unwrap_or_default()
}

/// Linker declared for a target via `set_target_linker`, if any.
fn target_linker<'a>(target: &str, rmakefile: &'a RMakefile) -> Option<&'a str> {
    rmakefile
        .target_linkers
        .iter()
        .find(|linker| linker.target == target)
        .map(|linker| linker.linker.as_str())
}

/// Flags that make each dependency crate available to rustc.
///
/// Pre-built externs may be `.rlib` or `.so`/`.dylib` (proc-macro) files. When
/// the artifact is not present yet (it is being built by this run), fall back
/// to the conventional `lib<name>.rlib` name.
fn extern_flags(deps: &[&str]) -> String {
    deps.iter()
        .map(|dep| {
            let candidates = [
                format!("lib{dep}.rlib"),
                format!("lib{dep}.so"),
                format!("lib{dep}.dylib"),
            ];
            let path = candidates
                .iter()
                .find(|candidate| Path::new(candidate).exists())
                .cloned()
                .unwrap_or_else(|| candidates[0].clone());
            format!("--extern {dep}={path}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Order-only ninja dependencies so a target rebuilds when a library changes
/// and ninja builds libraries before dependents, without passing the rlib as a
/// rustc source input.
///
/// Only targets declared in this RMakefile become order-only inputs; pre-built
/// externs (files already on disk) are not built by ninja.
/// `c_lib_names` is the set of C/C++ library names (which produce `.a` files
/// instead of `.rlib` files).
fn order_only_inputs(
    deps: &[&str],
    c_lib_names: &HashSet<&str>,
    rust_lib_names: &HashSet<&str>,
) -> String {
    let parts: Vec<String> = deps
        .iter()
        .filter_map(|dep| {
            if c_lib_names.contains(dep) {
                Some(format!("lib{}.a", dep))
            } else if rust_lib_names.contains(dep) {
                Some(format!("lib{}.rlib", dep))
            } else {
                None
            }
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" || {}", parts.join(" "))
    }
}

fn edition(rmakefile: &RMakefile) -> &str {
    rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION)
}

fn object_path(source: &str) -> String {
    Path::new(source).with_extension("o").display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_makefile() -> RMakefile {
        RMakefile {
            project: Some(crate::parser::Project {
                name: "hello".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "hello".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        }
    }

    #[test]
    fn generate_hello_ninja_debug() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("rule rustc"));
        assert!(ninja.contains("rule cc"));
        assert!(ninja.contains("rule cxx"));
        assert!(ninja.contains("rule ar"));
        assert!(ninja.contains("build hello: rustc src/main.rs"));
        assert!(ninja.contains("rustc_flags = --edition 2021 -C opt-level=0 -C debuginfo=2"));
        assert!(ninja.contains("default hello"));
    }

    #[test]
    fn generate_hello_ninja_release() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, true, None, None).unwrap();
        assert!(ninja.contains("rustc_flags = --edition 2021 -C opt-level=3 -C debuginfo=0"));
    }

    #[test]
    fn generate_c_and_cpp_rules_use_depfiles() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("command = gcc $cflags -MMD -MF $out.d -c $in -o $out"));
        assert!(ninja.contains("command = g++ $cxxflags -MMD -MF $out.d -c $in -o $out"));
        assert_eq!(ninja.matches("depfile = $out.d").count(), 2);
        assert_eq!(ninja.matches("deps = gcc").count(), 2);
    }

    #[test]
    fn generate_c_library() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![crate::parser::CLibrary {
                name: "c_math".into(),
                sources: vec!["c_src/math_utils.c".into()],
            }],
            cpp_libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("rule cc"));
        assert!(ninja.contains("rule ar"));
        assert!(ninja.contains("build c_src/math_utils.o: cc c_src/math_utils.c"));
        assert!(ninja.contains("build libc_math.a: ar c_src/math_utils.o"));
        assert!(ninja.contains("default libc_math.a"));
    }

    #[test]
    fn generate_c_library_with_include_dirs() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![crate::parser::CLibrary {
                name: "c_math".into(),
                sources: vec!["c_src/math_utils.c".into()],
            }],
            cpp_libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![crate::parser::IncludeDirectories {
                target: "c_math".into(),
                dirs: vec!["include".into()],
            }],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("build c_src/math_utils.o: cc c_src/math_utils.c"));
        assert!(ninja.contains("cflags = -Iinclude"));
    }

    #[test]
    fn generate_cpp_library() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![crate::parser::CppLibrary {
                name: "cpp_math".into(),
                sources: vec!["cpp_src/math_utils.cpp".into()],
            }],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("rule cxx"));
        assert!(ninja.contains("rule ar"));
        assert!(ninja.contains("build cpp_src/math_utils.o: cxx cpp_src/math_utils.cpp"));
        assert!(ninja.contains("build libcpp_math.a: ar cpp_src/math_utils.o"));
    }

    #[test]
    fn generate_rust_links_c_library() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "demo".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![crate::parser::CLibrary {
                name: "c_math".into(),
                sources: vec!["c_src/math_utils.c".into()],
            }],
            cpp_libraries: vec![],
            links: vec![crate::parser::LinkCrates {
                target: "demo".into(),
                dependencies: vec!["c_math".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        // The executable depends on the C archive (order-only).
        assert!(ninja.contains("build demo: rustc src/main.rs || libc_math.a"));
        // rustc is told to link the C library.
        assert!(ninja.contains("-L . -lc_math"));
    }

    #[test]
    fn generate_rust_links_system_libraries() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "demo".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![crate::parser::SystemLibraries {
                target: "demo".into(),
                libs: vec!["m".into(), "pthread".into()],
            }],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("-lm"));
        assert!(ninja.contains("-lpthread"));
    }

    #[test]
    fn generate_executable_links_library() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "calc".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![crate::parser::RustLibrary {
                name: "math_lib".into(),
                sources: vec!["src/math.rs".into()],
                crate_type: "rlib".to_string(),
            }],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![crate::parser::LinkCrates {
                target: "calc".into(),
                dependencies: vec!["math_lib".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("build libmath_lib.rlib: rustc src/math.rs"));
        assert!(ninja.contains("build calc: rustc src/main.rs || libmath_lib.rlib"));
        assert!(ninja.contains("--extern math_lib=libmath_lib.rlib -L ."));
        assert!(ninja.contains("default calc"));
    }

    #[test]
    fn generate_rust_test_links_library() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![crate::parser::RustLibrary {
                name: "math_lib".into(),
                sources: vec!["src/math.rs".into()],
                crate_type: "rlib".to_string(),
            }],
            tests: vec![crate::parser::RustTest {
                name: "math_tests".into(),
                sources: vec!["tests/math.rs".into()],
            }],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![crate::parser::LinkCrates {
                target: "math_tests".into(),
                dependencies: vec!["math_lib".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("rule rustc_test"));
        assert!(ninja.contains("command = rustc --test $rustc_flags -o $out $in"));
        assert!(ninja.contains("build math_tests: rustc_test tests/math.rs || libmath_lib.rlib"));
        assert!(ninja.contains("--extern math_lib=libmath_lib.rlib -L ."));
    }

    #[test]
    fn generate_uses_discovered_system_library_flags() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "demo".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![crate::parser::CLibrary {
                name: "c_math".into(),
                sources: vec!["c_src/math.c".into()],
            }],
            cpp_libraries: vec![],
            links: vec![crate::parser::LinkCrates {
                target: "demo".into(),
                dependencies: vec!["c_math".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![crate::parser::SystemLibraries {
                target: "c_math".into(),
                libs: vec!["zlib".into()],
            }],
            system_libraries: vec![crate::parser::SystemLibrary {
                name: "zlib".into(),
                names: vec!["z".into()],
                pkg_config: Some("zlib".into()),
                headers: vec!["zlib.h".into()],
                required: true,
                include_dirs: vec!["/usr/include".into()],
                link_dirs: vec!["/usr/lib".into()],
                libs: vec!["z".into()],
                compile_flags: vec![],
                link_args: vec![],
                found: true,
            }],
            subdirectories: vec![],
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("cflags = -I/usr/include"));
        assert!(ninja.contains("-L/usr/lib -lz"));
    }
}
