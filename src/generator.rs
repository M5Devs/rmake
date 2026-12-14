use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::path::Path;

use crate::error::Result;

use crate::parser::RMakefile;

const RUSTC_RULE: &str =
    "rule rustc\n  command = env $rustc_env rustc $rustc_flags -o $out $in\n  description = RUSTC $out\n";

const RUSTC_TEST_RULE: &str = "rule rustc_test\n  command = env $rustc_env rustc --test $rustc_flags -o $out $in\n  description = TEST $out\n";

const CC_RULE: &str = "rule cc\n  command = gcc $cflags -MMD -MF $out.d -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CC $out\n";

const CXX_RULE: &str = "rule cxx\n  command = g++ $cxxflags -MMD -MF $out.d -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CXX $out\n";

const AR_RULE: &str = "rule ar\n  command = ar rcs $out $in\n  description = AR $out\n";

const WASM_BINDGEN_RULE: &str = "rule wasm_bindgen\n  command = wasm-bindgen --target web --out-dir $out_dir $in\n  description = WASM_BINDGEN $out_dir\n";

/// Flags appended to an executable's rustc invocation when a custom linker is
/// in effect.
fn linker_flag(linker: &str) -> String {
    format!("-C linker={linker}")
}

const DEFAULT_EDITION: &str = "2021";

/// Rustc flags for the debug profile.
const DEBUG_FLAGS: &str = "-C opt-level=0 -C debuginfo=2 -C embed-bitcode=no";

/// Rustc flags for the release profile.
const RELEASE_FLAGS: &str = "-C opt-level=3 -C debuginfo=0 -C embed-bitcode=no";

/// LLVM codegen units used for every rustc invocation. More units let LLVM
/// parallelize within a single crate, at the cost of some cross-unit
/// optimization.
fn codegen_units_override() -> Option<usize> {
    std::env::var("RMAKE_CODEGEN_UNITS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|units| *units > 0)
}

/// Codegen units for dependency crates. Ninja already compiles crates in
/// parallel, so one unit per crate avoids oversubscribing the CPU with
/// per-crate LLVM workers.
pub fn codegen_units() -> usize {
    codegen_units_override().unwrap_or(1)
}

/// Codegen units for the final binary, where intra-crate parallelism wins.
fn final_codegen_units() -> usize {
    codegen_units_override().unwrap_or(16)
}

/// Whether the selected profile should compile with `panic=abort`.
///
/// Cargo's release profile for Ruffle sets `panic = "abort"`; WASM builds also
/// benefit because landing pads and unwind tables are dead weight.
pub fn panic_abort(release: bool, target: Option<&str>) -> bool {
    if let Ok(value) = std::env::var("RMAKE_PANIC_ABORT") {
        return value != "0" && !value.eq_ignore_ascii_case("false");
    }
    release || target.is_some_and(|triple| triple.starts_with("wasm32"))
}

/// Cache-key tag covering the global turbo flags so cached rlibs built with a
/// different codegen-unit or panic strategy are never restored.
pub fn turbo_cache_tag(release: bool, target: Option<&str>) -> String {
    let panic = if panic_abort(release, target) {
        "abort"
    } else {
        "unwind"
    };
    format!("cgu{}-{panic}", codegen_units())
}

/// Generate the contents of a `build.ninja` file from a parsed RMakefile.
///
/// One `build` edge is emitted per library and executable target.
///
/// Rust libraries compile to `lib<name>.rlib`, except `proc-macro` libraries
/// (platform dynamic library) and `cdylib` libraries (`<name>.wasm` on
/// WebAssembly targets, `lib<name>.so` otherwise).
/// When a target links against another target via `target_link_crates`, the
/// dependent edge lists the library artifact as an order-only dependency (so
/// ninja rebuilds it first and tracks changes) and passes `--extern` plus the
/// appropriate `-L` directory to rustc so the crate resolves.
///
/// When `target` is a cross-compilation triple, proc-macro libraries and their
/// transitive dependencies are emitted under `host/` and compiled without
/// `--target`; the requested target links against those host artifacts.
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
    out.push_str(WASM_BINDGEN_RULE);
    out.push('\n');

    let edition = edition(rmakefile);
    let wasm_target = target.is_some_and(|triple| triple.starts_with("wasm32"));
    let base_profile_flags = if release { RELEASE_FLAGS } else { DEBUG_FLAGS };
    let profile_flags = format!("{base_profile_flags} -C codegen-units={}", codegen_units());
    let target_profile_flags = if panic_abort(release, target) {
        format!("{profile_flags} -C panic=abort")
    } else {
        profile_flags.clone()
    };
    let final_flags = format!("{base_profile_flags} -C codegen-units={}", final_codegen_units());
    let final_profile_flags = if panic_abort(release, target) {
        format!("{final_flags} -C panic=abort")
    } else {
        final_flags
    };

    // Names of C/C++ targets this RMakefile builds. Used to distinguish
    // native archives from pre-built externs discovered in the project root.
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

    let crate_names: HashMap<String, String> = rmakefile
        .target_crate_names
        .iter()
        .map(|configured| (configured.target.clone(), configured.crate_name.clone()))
        .collect();
    let aliases: HashMap<(String, String), String> = rmakefile
        .extern_aliases
        .iter()
        .map(|configured| {
            (
                (configured.target.clone(), configured.dependency.clone()),
                configured.alias.clone(),
            )
        })
        .collect();

    // Cross-compilation host/target split. Proc-macros and everything they
    // transitively link to must be built for the host, while the final target
    // is built for the requested triple.
    let host_set = if target.is_some() {
        collect_host_deps(rmakefile, &link_deps)
    } else {
        HashSet::new()
    };
    let target_set = if target.is_some() {
        collect_target_deps(rmakefile, &link_deps, &host_set)
    } else {
        HashSet::new()
    };
    let library_outputs: HashMap<String, String> = rmakefile
        .libraries
        .iter()
        .map(|library| (library.name.clone(), library_output(library, target)))
        .collect();
    let host_outputs: HashMap<String, String> = rmakefile
        .libraries
        .iter()
        .filter(|library| host_set.contains(&library.name))
        .map(|library| (library.name.clone(), host_library_output(library)))
        .collect();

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

    // Merge per-target compile-time environment variables.
    let mut target_envs: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for env in &rmakefile.target_envs {
        target_envs
            .entry(env.target.clone())
            .or_default()
            .push((env.name.clone(), env.value.clone()));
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

        let build_target = (library.crate_type != "proc-macro" || target.is_none())
            && (!host_set.contains(&library.name) || target_set.contains(&library.name));
        if build_target {
            let dep_outputs = dependency_outputs(&rust_deps, &library_outputs, &host_outputs, &target_set);
            let order_only = order_only_inputs(&dep_refs, &c_lib_names, &dep_outputs);
            let extern_flags = extern_flags(&library.name, &rust_deps, &dep_outputs, &aliases, &crate_names);
            let mut lib_path_flag = lib_path_flags(&rust_deps, &dep_outputs);
            if target.is_some() && !host_set.is_empty() && !lib_path_flag.split_whitespace().any(|flag| flag == "host") {
                lib_path_flag.push_str(" -L host");
            }
            let mut flags: Vec<String> = vec![
                format!("--edition {}", target_edition(rmakefile, &library.name, edition)),
                if library.crate_type == "rlib" {
                    target_profile_flags.clone()
                } else {
                    final_profile_flags.clone()
                },
                format!("--crate-type {}", library.crate_type),
                format!("--crate-name {}", internal_crate_name(rmakefile, &library.name)),
                extern_flags,
                lib_path_flag,
            ];
            flags.extend(feature_flags(rmakefile, &library.name));
            if let Some(target_flag) = rustc_target_flag(target, &library.name, &HashSet::new()) {
                flags.push(target_flag);
            }
            flags.extend(compile_options_for(&library.name, rmakefile));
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
            let build_script = crate::build_script::output_for(rmakefile, &library.name);
            if let Some(build_script) = build_script {
                flags.extend(build_script.rustc_flags());
            }
            let flags_str = flags.join(" ").trim().to_string();
            writeln!(
                out,
                "build {}: rustc {}{}{}",
                library_output(library, target),
                library.sources.join(" "),
                build_script_implicit(build_script),
                order_only
            )?;
            writeln!(out, "  rustc_flags = {}", flags_str)?;
            let env = rustc_env(&library.name, build_script, &target_envs);
            if !env.is_empty() {
                writeln!(out, "  rustc_env = {env}")?;
            }
            out.push('\n');
        }

        if host_set.contains(&library.name) {
            let order_only = order_only_inputs(&dep_refs, &c_lib_names, &host_outputs);
            let extern_flags = extern_flags(&library.name, &rust_deps, &host_outputs, &aliases, &crate_names);
            let lib_path_flag = lib_path_flags(&rust_deps, &host_outputs);
            let mut flags: Vec<String> = vec![
                format!("--edition {}", target_edition(rmakefile, &library.name, edition)),
                profile_flags.clone(),
                format!("--crate-type {}", library.crate_type),
                format!("--crate-name {}", internal_crate_name(rmakefile, &library.name)),
                extern_flags,
                lib_path_flag,
            ];
            flags.extend(feature_flags(rmakefile, &library.name));
            if library.crate_type == "proc-macro" {
                flags.push("--extern proc_macro".to_string());
            }
            flags.extend(compile_options_for(&library.name, rmakefile));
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
            let build_script = crate::build_script::output_for(rmakefile, &library.name);
            if let Some(build_script) = build_script {
                flags.extend(build_script.rustc_flags());
            }
            let flags_str = flags.join(" ").trim().to_string();
            let output = if target.is_some() {
                host_library_output(library)
            } else {
                library_output(library, None)
            };
            writeln!(
                out,
                "build {}: rustc {}{}{}",
                output,
                library.sources.join(" "),
                build_script_implicit(build_script),
                order_only
            )?;
            writeln!(out, "  rustc_flags = {}", flags_str)?;
            let env = rustc_env(&library.name, build_script, &target_envs);
            if !env.is_empty() {
                writeln!(out, "  rustc_env = {env}")?;
            }
            out.push('\n');
        }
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
        let dep_outputs = dependency_outputs(&rust_deps, &library_outputs, &host_outputs, &target_set);
        let order_only = order_only_inputs(&dep_refs, &c_lib_names, &dep_outputs);
        let extern_flags = extern_flags(&executable.name, &rust_deps, &dep_outputs, &aliases, &crate_names);
        let mut lib_path_flag = lib_path_flags(&rust_deps, &dep_outputs);
        if target.is_some() && !host_set.is_empty() && !lib_path_flag.split_whitespace().any(|flag| flag == "host") {
            lib_path_flag.push_str(" -L host");
        }
        let mut flags: Vec<String> = vec![
            format!("--edition {}", target_edition(rmakefile, &executable.name, edition)),
            final_profile_flags.clone(),
            format!("--crate-name {}", target_crate_name(rmakefile, &executable.name)),
            extern_flags,
            lib_path_flag,
        ];
        flags.extend(feature_flags(rmakefile, &executable.name));
        if let Some(target_flag) = rustc_target_flag(target, &executable.name, &host_set) {
            flags.push(target_flag);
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
        let build_script = crate::build_script::output_for(rmakefile, &executable.name);
        if let Some(build_script) = build_script {
            flags.extend(build_script.rustc_flags());
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: rustc {}{}{}",
            executable.name,
            executable.sources.join(" "),
            build_script_implicit(build_script),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        let env = rustc_env(&executable.name, build_script, &target_envs);
        if !env.is_empty() {
            writeln!(out, "  rustc_env = {env}")?;
        }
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
        let dep_outputs = dependency_outputs(&rust_deps, &library_outputs, &host_outputs, &target_set);
        let order_only = order_only_inputs(&dep_refs, &c_lib_names, &dep_outputs);
        let extern_flags = extern_flags(&test.name, &rust_deps, &dep_outputs, &aliases, &crate_names);
        let mut lib_path_flag = lib_path_flags(&rust_deps, &dep_outputs);
        if target.is_some() && !host_set.is_empty() && !lib_path_flag.split_whitespace().any(|flag| flag == "host") {
            lib_path_flag.push_str(" -L host");
        }
        let mut flags: Vec<String> = vec![
            format!("--edition {}", target_edition(rmakefile, &test.name, edition)),
            final_profile_flags.clone(),
            format!("--crate-name {}", target_crate_name(rmakefile, &test.name)),
            extern_flags,
            lib_path_flag,
        ];
        flags.extend(feature_flags(rmakefile, &test.name));
        if let Some(target_flag) = rustc_target_flag(target, &test.name, &host_set) {
            flags.push(target_flag);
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
        let build_script = crate::build_script::output_for(rmakefile, &test.name);
        if let Some(build_script) = build_script {
            flags.extend(build_script.rustc_flags());
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: rustc_test {}{}{}",
            test.name,
            test.sources.join(" "),
            build_script_implicit(build_script),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        let env = rustc_env(&test.name, build_script, &target_envs);
        if !env.is_empty() {
            writeln!(out, "  rustc_env = {env}")?;
        }
        out.push('\n');
    }

    // --- wasm-bindgen post-processing ---
    if wasm_target {
        for bindgen in &rmakefile.wasm_bindgens {
            let Some(library) = rmakefile
                .libraries
                .iter()
                .find(|library| library.name == bindgen.target)
            else {
                bail!(
                    "wasm_bindgen references unknown library target '{}'",
                    bindgen.target
                );
            };
            if library.crate_type != "cdylib" {
                bail!(
                    "wasm_bindgen target '{}' must be a cdylib",
                    bindgen.target
                );
            }
            let input = library_output_for(library, target, &host_outputs);
            let wasm = format!("{}/{}_bg.wasm", bindgen.out_dir, bindgen.target);
            let js = format!("{}/{}.js", bindgen.out_dir, bindgen.target);
            writeln!(out, "build {} {}: wasm_bindgen {}", wasm, js, input)?;
            writeln!(out, "  out_dir = {}", bindgen.out_dir)?;
            out.push('\n');
        }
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
        writeln!(
            out,
            "default {}",
            library_output_for(cdylib, target, &host_outputs)
        )?;
    } else if let Some(first) = rmakefile.libraries.first() {
        writeln!(
            out,
            "default {}",
            library_output_for(first, target, &host_outputs)
        )?;
    } else if let Some(first) = rmakefile.c_libraries.first() {
        writeln!(out, "default lib{}.a", first.name)?;
    } else if let Some(first) = rmakefile.cpp_libraries.first() {
        writeln!(out, "default lib{}.a", first.name)?;
    }
    if wasm_target {
        for bindgen in &rmakefile.wasm_bindgens {
            writeln!(
                out,
                "default {}/{}_bg.wasm",
                bindgen.out_dir, bindgen.target
            )?;
        }
    }

    Ok(out)
}

/// Output file name for a Rust library target.
///
/// `rlib` targets produce `lib<name>.rlib`; `proc-macro` targets produce a
/// platform dynamic library (`lib<name>.so`, `.dylib`, or `.dll`); `cdylib`
/// targets produce `<name>.wasm` on WebAssembly targets and `lib<name>.so`
/// otherwise.
fn library_output(library: &crate::parser::RustLibrary, target: Option<&str>) -> String {
    if library.crate_type == "cdylib" {
        if target.is_some_and(|triple| triple.starts_with("wasm32")) {
            format!("{}.wasm", library.name)
        } else {
            format!("lib{}.so", library.name)
        }
    } else if library.crate_type == "proc-macro" {
        format!("lib{}.{}", library.name, host_proc_macro_ext())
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
        .filter(|options| options.target == target)
        .flat_map(|options| options.flags.iter().cloned())
        .collect()
}

/// Linker declared for a target via `set_target_linker`, if any.
fn target_linker<'a>(target: &str, rmakefile: &'a RMakefile) -> Option<&'a str> {
    rmakefile
        .target_linkers
        .iter()
        .find(|linker| linker.target == target)
        .map(|linker| linker.linker.as_str())
}

/// Compute the transitive closure of host-only targets for cross-compilation.
///
/// Every proc-macro library is a host target. Any target linked to by a host
/// target is also built for the host, because a proc-macro cannot depend on a
/// crate compiled for the final target.
pub(crate) fn collect_host_deps(
    rmakefile: &RMakefile,
    links: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut host_set = HashSet::new();
    let mut queue = VecDeque::new();
    for library in &rmakefile.libraries {
        if library.crate_type == "proc-macro" && host_set.insert(library.name.clone()) {
            queue.push_back(library.name.clone());
        }
    }
    while let Some(name) = queue.pop_front() {
        if let Some(dependencies) = links.get(&name) {
            for dependency in dependencies {
                if host_set.insert(dependency.clone()) {
                    queue.push_back(dependency.clone());
                }
            }
        }
    }
    host_set
}

/// Extension used by rustc for a host proc-macro dynamic library.
pub(crate) fn host_proc_macro_ext() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(windows) {
        "dll"
    } else {
        "so"
    }
}

/// Output path for a Rust library compiled for the host.
fn host_library_output(library: &crate::parser::RustLibrary) -> String {
    if library.crate_type == "proc-macro" {
        format!("host/lib{}.{}", library.name, host_proc_macro_ext())
    } else if library.crate_type == "cdylib" {
        format!("host/lib{}.{}", library.name, host_proc_macro_ext())
    } else {
        format!("host/lib{}.rlib", library.name)
    }
}

/// Resolve a library's output path, preferring the host path when the library
/// belongs to the host dependency closure.
/// Crates needed by target artifacts, following proc-macro dependencies only
/// far enough to record the proc-macro itself.
pub(crate) fn collect_target_deps(
    rmakefile: &RMakefile,
    links: &HashMap<String, Vec<String>>,
    _host_set: &HashSet<String>,
) -> HashSet<String> {
    let mut roots: Vec<String> = Vec::new();
    roots.extend(rmakefile.executables.iter().map(|target| target.name.clone()));
    roots.extend(rmakefile.tests.iter().map(|target| target.name.clone()));
    roots.extend(
        rmakefile
            .libraries
            .iter()
            .filter(|library| library.crate_type == "cdylib")
            .map(|library| library.name.clone()),
    );
    let mut reached = HashSet::new();
    let mut queue = VecDeque::from(roots);
    while let Some(name) = queue.pop_front() {
        let is_proc_macro = rmakefile
            .libraries
            .iter()
            .any(|library| library.name == name && library.crate_type == "proc-macro");
        if is_proc_macro || !reached.insert(name.clone()) {
            continue;
        }
        if let Some(deps) = links.get(&name) {
            for dep in deps {
                queue.push_back(dep.clone());
            }
        }
    }
    reached
}

/// Artifact path for each dependency as seen by a target edge.
fn dependency_outputs(
    deps: &[&str],
    library_outputs: &HashMap<String, String>,
    host_outputs: &HashMap<String, String>,
    target_set: &HashSet<String>,
) -> HashMap<String, String> {
    deps.iter()
        .filter_map(|dep| {
            if let Some(output) = host_outputs.get(*dep) {
                if !target_set.contains(*dep) {
                    return Some(((*dep).to_string(), output.clone()));
                }
            }
            library_outputs
                .get(*dep)
                .map(|output| ((*dep).to_string(), output.clone()))
        })
        .collect()
}

fn library_output_for(
    library: &crate::parser::RustLibrary,
    target: Option<&str>,
    host_outputs: &HashMap<String, String>,
) -> String {
    host_outputs
        .get(&library.name)
        .cloned()
        .unwrap_or_else(|| library_output(library, target))
}

/// The `--target` flag for a Rust target, unless it is a host target.
fn rustc_target_flag(
    target: Option<&str>,
    name: &str,
    host_set: &HashSet<String>,
) -> Option<String> {
    if host_set.contains(name) {
        None
    } else {
        target.map(|triple| format!("--target {triple}"))
    }
}

/// `-L` directories needed to resolve the target's Rust dependencies.
fn lib_path_flags(rust_deps: &[&str], dep_outputs: &HashMap<String, String>) -> String {
    let mut dirs = Vec::new();
    if rust_deps.iter().any(|dep| {
        dep_outputs
            .get(*dep)
            .is_some_and(|output| !output.starts_with("host/"))
    }) {
        dirs.push("-L .");
    }
    if rust_deps.iter().any(|dep| {
        dep_outputs
            .get(*dep)
            .is_some_and(|output| output.starts_with("host/"))
    }) {
        dirs.push("-L host");
    }
    dirs.join(" ")
}

/// Flags that make each dependency crate available to rustc.
///
/// Host dependencies use their `host/` artifact so a cross-compiled target can
/// still load proc-macros and host rlibs. Pre-built externs may be `.rlib` or
/// `.so`/`.dylib` (proc-macro) files.
fn extern_flags(
    target: &str,
    deps: &[&str],
    library_outputs: &HashMap<String, String>,
    aliases: &HashMap<(String, String), String>,
    crate_names: &HashMap<String, String>,
) -> String {
    deps.iter()
        .map(|dep| {
            let alias = aliases
                .get(&(target.to_string(), dep.to_string()))
                .map(String::as_str)
                .or_else(|| crate_names.get(*dep).map(String::as_str))
                .unwrap_or(dep);
            if let Some(path) = library_outputs.get(*dep) {
                return format!("--extern {alias}={path}");
            }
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
            format!("--extern {alias}={path}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Implicit Ninja inputs contributed by a build script: the script itself,
/// files it asks us to watch, and code generated into `OUT_DIR`.
fn build_script_implicit(build_script: Option<&crate::build_script::BuildScriptOutput>) -> String {
    let Some(build_script) = build_script else {
        return String::new();
    };
    let mut inputs = Vec::new();
    if !build_script.source.is_empty() {
        inputs.push(build_script.source.clone());
    }
    inputs.extend(build_script.rerun_if_changed.iter().cloned());
    inputs.extend(build_script.generated_files.iter().cloned());
    inputs.sort();
    inputs.dedup();
    if inputs.is_empty() {
        String::new()
    } else {
        format!(" | {}", inputs.join(" "))
    }
}

/// Environment assignments for a target's rustc invocation.
fn rustc_env(
    target: &str,
    build_script: Option<&crate::build_script::BuildScriptOutput>,
    target_envs: &HashMap<String, Vec<(String, String)>>,
) -> String {
    let mut assignments = Vec::new();
    if let Some(build_script) = build_script {
        assignments.push(format!("OUT_DIR={}", shell_quote(&build_script.out_dir)));
        for (name, value) in &build_script.env {
            assignments.push(format!("{name}={}", shell_quote(value)));
        }
    }
    if let Some(envs) = target_envs.get(target) {
        for (name, value) in envs {
            assignments.push(format!("{name}={}", shell_quote(value)));
        }
    }
    assignments.join(" ")
}


fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Order-only ninja dependencies so a target rebuilds when a library changes
/// and ninja builds libraries before dependents, without passing the rlib as a
/// rustc source input.
///
/// Host dependencies use their `host/` artifact. Only targets declared in this
/// RMakefile become order-only inputs; pre-built externs (files already on
/// disk) are not built by ninja.
/// `c_lib_names` is the set of C/C++ library names (which produce `.a` files
/// instead of `.rlib` files).
fn order_only_inputs(
    deps: &[&str],
    c_lib_names: &HashSet<&str>,
    library_outputs: &HashMap<String, String>,
) -> String {
    let parts: Vec<String> = deps
        .iter()
        .filter_map(|dep| {
            if let Some(path) = library_outputs.get(*dep) {
                Some(path.clone())
            } else if c_lib_names.contains(dep) {
                Some(format!("lib{}.a", dep))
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

fn target_edition<'a>(rmakefile: &'a RMakefile, target: &str, default: &'a str) -> &'a str {
    rmakefile
        .target_editions
        .iter()
        .find(|configured| configured.target == target)
        .map(|configured| configured.edition.as_str())
        .unwrap_or(default)
}

fn target_crate_name<'a>(rmakefile: &'a RMakefile, target: &'a str) -> &'a str {
    rmakefile
        .target_crate_names
        .iter()
        .find(|configured| configured.target == target)
        .map(|configured| configured.crate_name.as_str())
        .unwrap_or(target)
}

/// Internal rustc crate name. Version-disambiguated targets use a unique
/// crate name so rustc can find their artifacts transitively by name.
pub(crate) fn internal_crate_name(rmakefile: &RMakefile, name: &str) -> String {
    let configured = target_crate_name(rmakefile, name);
    if configured == name {
        configured.to_string()
    } else {
        name.replace('-', "_")
    }
}

fn feature_flags(rmakefile: &RMakefile, target: &str) -> Vec<String> {
    rmakefile
        .target_features
        .iter()
        .find(|configured| configured.target == target)
        .map(|configured| {
            configured
                .features
                .iter()
                .map(|feature| format!("--cfg 'feature=\"{feature}\"'"))
                .collect()
        })
        .unwrap_or_default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
        assert!(ninja.contains(
            "rustc_flags = --edition 2021 -C opt-level=0 -C debuginfo=2 -C embed-bitcode=no -C codegen-units="
        ));
        assert!(ninja.contains("default hello"));
    }

    #[test]
    fn generate_hello_ninja_release() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, true, None, None).unwrap();
        assert!(ninja.contains(
            "rustc_flags = --edition 2021 -C opt-level=3 -C debuginfo=0 -C embed-bitcode=no -C codegen-units="
        ));
    }

    #[test]
    fn turbo_flags_emit_codegen_units_and_panic_abort_for_wasm() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        assert!(ninja.contains(&format!("-C codegen-units={}", final_codegen_units())));
        assert!(ninja.contains("-C panic=abort"));
    }

    #[test]
    fn native_debug_keeps_unwinding() {
        let makefile = empty_makefile();
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("-C codegen-units="));
        assert!(!ninja.contains("-C panic=abort"));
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("rule rustc_test"));
        assert!(ninja.contains("command = env $rustc_env rustc --test $rustc_flags -o $out $in"));
        assert!(ninja.contains("build math_tests: rustc_test tests/math.rs || libmath_lib.rlib"));
        assert!(ninja.contains("--extern math_lib=libmath_lib.rlib -L ."));
    }

    #[test]
    fn generate_injects_build_script_flags_and_env() {
        let mut makefile = empty_makefile();
        makefile.build_script_outputs = vec![crate::build_script::BuildScriptOutput {
            target: "hello".into(),
            source: "build.rs".into(),
            out_dir: "/tmp/out".into(),
            link_libs: vec!["static=foo".into()],
            link_search: vec!["native=/tmp/lib".into()],
            link_args: vec![],
            cfgs: vec!["has_generated".into()],
            env: vec![("FOO".into(), "bar".into())],
            rerun_if_changed: vec!["build.rs".into()],
            generated_files: vec!["/tmp/out/generated.rs".into()],
            warnings: vec![],
        }];
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("--cfg has_generated"));
        assert!(ninja.contains("-L native=/tmp/lib"));
        assert!(ninja.contains("-l static=foo"));
        assert!(ninja.contains("rustc_env = OUT_DIR='/tmp/out' FOO='bar'"));
        assert!(ninja.contains("| /tmp/out/generated.rs build.rs"));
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
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
        };
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("cflags = -I/usr/include"));
        assert!(ninja.contains("-L/usr/lib -lz"));
    }

    fn host_split_makefile() -> RMakefile {
        RMakefile {
            project: Some(crate::parser::Project {
                name: "host_split".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![
                crate::parser::RustLibrary {
                    name: "unicode_helper".into(),
                    sources: vec!["src/unicode_helper.rs".into()],
                    crate_type: "rlib".into(),
                },
                crate::parser::RustLibrary {
                    name: "my_derive".into(),
                    sources: vec!["src/my_derive.rs".into()],
                    crate_type: "proc-macro".into(),
                },
                crate::parser::RustLibrary {
                    name: "my_app".into(),
                    sources: vec!["src/my_app.rs".into()],
                    crate_type: "cdylib".into(),
                },
            ],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![
                crate::parser::LinkCrates {
                    target: "my_derive".into(),
                    dependencies: vec!["unicode_helper".into()],
                },
                crate::parser::LinkCrates {
                    target: "my_app".into(),
                    dependencies: vec!["my_derive".into()],
                },
            ],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
        }
    }

    fn build_block<'a>(ninja: &'a str, line: &str) -> &'a str {
        let start = ninja
            .find(line)
            .unwrap_or_else(|| panic!("missing build line: {line}\n{ninja}"));
        let rest = &ninja[start..];
        let end = rest.find("\n\n").unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    fn collect_host_deps_includes_transitive_links() {
        let makefile = host_split_makefile();
        let mut links = HashMap::new();
        links.insert("my_derive".to_string(), vec!["unicode_helper".to_string()]);
        links.insert("my_app".to_string(), vec!["my_derive".to_string()]);
        let host = collect_host_deps(&makefile, &links);
        assert!(host.contains("my_derive"));
        assert!(host.contains("unicode_helper"));
        assert!(!host.contains("my_app"));
    }

    #[test]
    fn native_proc_macro_uses_dynamic_library_output() {
        let makefile = host_split_makefile();
        let ninja = generate(&makefile, false, None, None).unwrap();
        let ext = host_proc_macro_ext();
        assert!(ninja.contains(&format!("build libmy_derive.{ext}: rustc")));
        assert!(ninja.contains(&format!("--extern my_derive=libmy_derive.{ext}")));
        assert!(ninja.contains("build libmy_app.so: rustc"));
    }

    #[test]
    fn cross_compilation_partitions_proc_macro_host_deps() {
        let makefile = host_split_makefile();
        let ninja = generate(&makefile, false, None, Some("wasm32-unknown-unknown")).unwrap();

        let helper = build_block(&ninja, "build host/libunicode_helper.rlib: rustc");
        assert!(helper.contains("src/unicode_helper.rs"));
        assert!(!helper.contains("--target"));

        let ext = host_proc_macro_ext();
        let derive_line = format!(
            "build host/libmy_derive.{ext}: rustc src/my_derive.rs || host/libunicode_helper.rlib"
        );
        let derive = build_block(&ninja, &derive_line);
        assert!(!derive.contains("--target"));
        assert!(derive.contains("--extern unicode_helper=host/libunicode_helper.rlib"));

        let app_line = format!("build my_app.wasm: rustc src/my_app.rs || host/libmy_derive.{ext}");
        let app = build_block(&ninja, &app_line);
        assert!(app.contains("--target wasm32-unknown-unknown"));
        assert!(app.contains(&format!("--extern my_derive=host/libmy_derive.{ext}")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cross_compiled_host_split_builds_with_ninja() {
        if std::process::Command::new("ninja")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: ninja is not installed");
            return;
        }
        let host = std::process::Command::new("rustc")
            .arg("-vV")
            .output()
            .ok()
            .and_then(|output| {
                String::from_utf8(output.stdout).ok().and_then(|stdout| {
                    stdout
                        .lines()
                        .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
                })
            })
            .expect("rustc -vV should report a host triple");

        let dir = std::env::temp_dir().join(format!("rmake-host-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/unicode_helper.rs"),
            "pub fn helper() -> u32 { 42 }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/my_derive.rs"),
            "extern crate proc_macro;\n\
             use proc_macro::TokenStream;\n\
             #[proc_macro]\n\
             pub fn make_answer(_input: TokenStream) -> TokenStream {\n\
                 let value = unicode_helper::helper();\n\
                 format!(\"pub fn answer() -> u32 {{ {value} }}\").parse().unwrap()\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/my_app.rs"),
            "extern crate my_derive;\n\
             my_derive::make_answer!();\n\
             #[no_mangle]\n\
             pub extern \"C\" fn exported() -> u32 { answer() }\n",
        )
        .unwrap();

        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "host_split".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![
                crate::parser::RustLibrary {
                    name: "unicode_helper".into(),
                    sources: vec!["src/unicode_helper.rs".into()],
                    crate_type: "rlib".into(),
                },
                crate::parser::RustLibrary {
                    name: "my_derive".into(),
                    sources: vec!["src/my_derive.rs".into()],
                    crate_type: "proc-macro".into(),
                },
                crate::parser::RustLibrary {
                    name: "my_app".into(),
                    sources: vec!["src/my_app.rs".into()],
                    crate_type: "cdylib".into(),
                },
            ],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![
                crate::parser::LinkCrates {
                    target: "my_derive".into(),
                    dependencies: vec!["unicode_helper".into()],
                },
                crate::parser::LinkCrates {
                    target: "my_app".into(),
                    dependencies: vec!["my_derive".into()],
                },
            ],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
            include_dirs: vec![],
            system_libs: vec![],
            system_libraries: vec![],
            subdirectories: vec![],
            build_scripts: vec![],
            build_script_outputs: vec![],
            ..RMakefile::default()
        };
        let ninja = generate(&makefile, false, None, Some(&host)).unwrap();
        std::fs::write(dir.join("build.ninja"), ninja).unwrap();

        let output = std::process::Command::new("ninja")
            .arg("-v")
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ninja failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(dir.join("host/libunicode_helper.rlib").is_file());
        assert!(dir
            .join(format!("host/libmy_derive.{}", host_proc_macro_ext()))
            .is_file());
        assert!(dir.join("libmy_app.so").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
