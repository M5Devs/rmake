use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::path::Path;

use crate::error::Result;

use crate::parser::RMakefile;

const RUSTC_RULE: &str =
    "rule rustc\n  command = env $rustc_env rustc $rustc_flags -o $out $sources\n  description = RUSTC $out\n";

const RUSTC_LIB_RULE: &str = "rule rustc_lib\n  command = env $rustc_env rustc $rustc_flags --emit=metadata=$rmeta,link -o $rlib $sources\n  description = RUSTC $out\n";

const RUSTC_TEST_RULE: &str = "rule rustc_test\n  command = env $rustc_env rustc --test $rustc_flags -o $out $sources\n  description = TEST $out\n";

/// Ninja response-file variants. Rustc reads one argument per line from an
/// `@file`, so the sentinel-separated content is converted to newlines by the
/// POSIX `tr` builtin before rustc runs.
const RUSTC_RSP_RULE: &str = "rule rustc_rsp\n  command = tr '\\037' '\\n' < $rspfile > $rsp_args && env $rustc_env rustc @$rsp_args -o $out $sources && rm -f $rsp_args\n  rspfile = $rspfile_path\n  rspfile_content = $rustc_rsp_flags\n  description = RUSTC $out\n";

const RUSTC_LIB_RSP_RULE: &str = "rule rustc_lib_rsp\n  command = tr '\\037' '\\n' < $rspfile > $rsp_args && env $rustc_env rustc @$rsp_args --emit=metadata=$rmeta,link -o $rlib $sources && rm -f $rsp_args\n  rspfile = $rspfile_path\n  rspfile_content = $rustc_rsp_flags\n  description = RUSTC $out\n";

const RUSTC_TEST_RSP_RULE: &str = "rule rustc_test_rsp\n  command = tr '\\037' '\\n' < $rspfile > $rsp_args && env $rustc_env rustc --test @$rsp_args -o $out $sources && rm -f $rsp_args\n  rspfile = $rspfile_path\n  rspfile_content = $rustc_rsp_flags\n  description = TEST $out\n";

/// Cargo switches to an `@argfile` once the command line grows past the
/// platform limit. RMake uses the same idea earlier for dependency-heavy
/// crates, where a long `--extern` list would otherwise be copied for every
/// process launch.
const RSP_EXTERN_THRESHOLD: usize = 10;
const RSP_SEPARATOR: char = '\u{1f}';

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

/// Host build dependencies (proc macros and build scripts) do not need the
/// target optimization profile; Cargo's `build-override` keeps them at O0.
pub(crate) const HOST_FLAGS: &str = "-C opt-level=0 -C debuginfo=0 -C embed-bitcode=no";

/// LLVM codegen units used for a small dependency crate. Ninja already
/// compiles crates in parallel, so one unit per small crate avoids
/// oversubscribing the CPU with per-crate LLVM workers.
const SMALL_CRATE_CODEGEN_UNITS: usize = 1;

/// A crate with more source files than this is treated as a bottleneck and
/// allowed to use all available cores inside LLVM.
const LARGE_CRATE_SOURCE_FILES: usize = 15;

fn codegen_units_override() -> Option<usize> {
    std::env::var("RMAKE_CODEGEN_UNITS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|units| *units > 0)
}

/// Number of CPUs available to the build.
pub fn host_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(4)
        .max(1)
}

/// Codegen units for dependency crates. Kept for compatibility with the
/// global-cache tag and callers that only need the detected value.
pub fn codegen_units() -> usize {
    codegen_units_override().unwrap_or_else(host_cpus)
}

/// Codegen units for a large crate or the final binary: one LLVM worker per
/// host core, so Ninja's cross-crate parallelism stays balanced.
fn large_codegen_units() -> usize {
    codegen_units_override().unwrap_or_else(host_cpus)
}

/// Codegen units for the final binary, where intra-crate parallelism wins.
fn final_codegen_units() -> usize {
    large_codegen_units()
}

/// Host proc-macros and build scripts are small; one codegen unit lets Ninja
/// keep many of them in flight without oversubscribing host cores.
fn host_codegen_units() -> usize {
    codegen_units_override().unwrap_or(SMALL_CRATE_CODEGEN_UNITS)
}

/// Whether response files may be used. They rely on POSIX `tr`; Windows builds
/// keep the direct command line. `RMAKE_RSP=0` disables them for debugging.
fn response_files_enabled() -> bool {
    match std::env::var("RMAKE_RSP") {
        Ok(value) if value == "0" || value.eq_ignore_ascii_case("false") => false,
        Ok(value) if value == "1" || value.eq_ignore_ascii_case("true") => !cfg!(windows),
        _ => !cfg!(windows),
    }
}

/// Response files pay off when a target has many `--extern` arguments.
fn should_use_response_file(extern_flags: &str) -> bool {
    response_files_enabled()
        && extern_flags
            .split_whitespace()
            .filter(|flag| *flag == "--extern")
            .count()
            > RSP_EXTERN_THRESHOLD
}

/// Split a shell-style flag string into individual rustc arguments. RMake
/// stores flags as strings, but rustc response files need one argument per
/// line, so quoted feature cfgs and `--key value` pairs must be separated.
fn shell_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if character == active {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            character if character.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Ninja writes this value verbatim, so arguments are separated by a sentinel
/// that the rule turns into one newline per rustc argument.
fn response_file_content(flags: &[String]) -> String {
    let mut args = Vec::new();
    for flag in flags {
        args.extend(shell_words(flag));
    }
    args.join(&RSP_SEPARATOR.to_string())
}

/// Stable 64-bit FNV-1a hash for Cargo-style `-C metadata` disambiguators.
fn fnv1a(parts: &[&str]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Cargo adds `-C metadata` to every unit so identical crate names from
/// different profiles, targets, or feature sets cannot collide in symbols.
pub(crate) fn metadata_flag(
    name: &str,
    crate_type: &str,
    target: Option<&str>,
    release: bool,
    features: &[String],
) -> String {
    let profile = if release { "release" } else { "debug" };
    let mut parts = vec![name, crate_type, target.unwrap_or("host"), profile];
    parts.extend(features.iter().map(String::as_str));
    format!("-C metadata={:016x}", fnv1a(&parts))
}

/// Remap absolute workspace and cache paths, matching Cargo's reproducibility
/// work. Disable with `RMAKE_REMAP_PATHS=0`.
pub(crate) fn remap_path_flags() -> Vec<String> {
    if std::env::var("RMAKE_REMAP_PATHS")
        .map(|value| value == "0" || value.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let mut flags = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        flags.push(format!(
            "--remap-path-prefix={}=.",
            cwd.to_string_lossy().replace('\\', "/")
        ));
    }
    let cache_dir = std::env::var("RMAKE_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            std::path::PathBuf::from(home).join(".rmake").join("cache")
        });
    flags.push(format!(
        "--remap-path-prefix={}=/cargo/registry",
        cache_dir.to_string_lossy().replace('\\', "/")
    ));
    flags
}

/// Profile flags shared by generation and preflight: Cargo-compatible
/// codegen units, panic strategy, and debuginfo stripping.
pub(crate) fn preflight_profile_flags(release: bool, target: Option<&str>) -> String {
    let base = if release { RELEASE_FLAGS } else { DEBUG_FLAGS };
    let mut flags = format!("{base} -C codegen-units={}", large_codegen_units());
    if panic_abort(release, target) {
        flags.push_str(" -C panic=abort");
    }
    if strip_debuginfo(release, target) {
        flags.push_str(" -C strip=debuginfo");
    }
    flags
}

/// Normalize a crate/target name for comparisons (`foo-bar` and `foo_bar`
/// refer to the same Rust crate).
fn normalized_crate_name(name: &str) -> String {
    name.replace('-', "_")
}

/// Whether a target comes from `fetch_crate`, `fetch_git`, `fetch_url`, or a
/// registry path. `fetch_local` crates are workspace crates and stay local.
pub(crate) fn is_external_target(
    rmakefile: &RMakefile,
    name: &str,
    sources: &[String],
) -> bool {
    let normalized = normalized_crate_name(name);
    if rmakefile
        .fetch_locals
        .iter()
        .any(|fetch| normalized_crate_name(&fetch.name) == normalized)
    {
        return false;
    }
    if rmakefile
        .fetches
        .iter()
        .any(|fetch| normalized_crate_name(&fetch.name) == normalized)
        || rmakefile
            .fetch_gits
            .iter()
            .any(|fetch| normalized_crate_name(&fetch.name) == normalized)
        || rmakefile
            .fetch_urls
            .iter()
            .any(|fetch| normalized_crate_name(&fetch.name) == normalized)
    {
        return true;
    }
    let cache_dir = std::env::var("RMAKE_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            std::path::PathBuf::from(home).join(".rmake").join("cache")
        });
    let cache_prefix = cache_dir.to_string_lossy().replace('\\', "/");
    sources.iter().any(|source| {
        let text = source.replace('\\', "/");
        text.contains("/.cargo/registry/")
            || text.contains("/.cargo/git/")
            || (!cache_prefix.is_empty() && text.starts_with(&cache_prefix))
    })
}

/// Count `.rs` files under a crate's source directory. RMakefiles often list
/// only `lib.rs`/`main.rs`; module files still affect the codegen workload.
fn count_rust_files(dir: &Path, depth: usize) -> usize {
    if depth > 32 {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            count += count_rust_files(&path, depth + 1);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            count += 1;
        }
    }
    count
}

/// Source-file count used by the adaptive codegen heuristic. The declared
/// source list is the floor; crate roots are scanned so `src/lib.rs` targets
/// with many modules count correctly.
fn effective_source_count(sources: &[String]) -> usize {
    let mut scanned = 0;
    for source in sources {
        let path = Path::new(source);
        let file_name = path.file_name().and_then(|value| value.to_str());
        if matches!(file_name, Some("lib.rs") | Some("main.rs")) {
            if let Some(parent) = path.parent() {
                scanned += count_rust_files(parent, 0);
            }
        }
    }
    sources.len().max(scanned)
}

/// Find a fast host linker for proc-macro dylibs. Only `std` is used to scan
/// `PATH`; the first available candidate wins.
fn host_linker() -> Option<String> {
    if let Ok(value) = std::env::var("RMAKE_HOST_LINKER") {
        if !value.trim().is_empty() {
            return Some(value);
        }
    }
    let path = std::env::var_os("PATH")?;
    for candidate in ["mold", "ld.lld", "lld"] {
        let file_name = format!("{candidate}{}", std::env::consts::EXE_SUFFIX);
        if std::env::split_paths(&path).any(|dir| {
            let executable = dir.join(&file_name);
            executable.is_file()
        }) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Whether the selected profile should compile with `panic=abort`.
///
/// Cargo's release profile defaults to `panic = "unwind"`, and proc-macro units
/// can never unwind-abort mix, so `--release` alone must not force abort. WASM
/// builds keep it because landing pads and unwind tables are dead weight there;
/// native release can opt in with `RMAKE_PANIC_ABORT=1`.
pub fn panic_abort(_release: bool, target: Option<&str>) -> bool {
    if let Ok(value) = std::env::var("RMAKE_PANIC_ABORT") {
        return value != "0" && !value.eq_ignore_ascii_case("false");
    }
    target.is_some_and(|triple| triple.starts_with("wasm32"))
}

/// Whether debuginfo should be stripped from every artifact in the graph.
/// Cargo does this for release builds; keeping it uniform avoids debug sections
/// in dependency rlibs and in the final WASM module.
pub fn strip_debuginfo(release: bool, target: Option<&str>) -> bool {
    if let Ok(value) = std::env::var("RMAKE_STRIP_DEBUGINFO") {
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
    let strip = if strip_debuginfo(release, target) {
        "strip"
    } else {
        "keep"
    };
    format!("cgu{}-{panic}-{strip}", codegen_units())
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
    out.push_str(RUSTC_LIB_RULE);
    out.push_str(RUSTC_TEST_RULE);
    out.push_str(RUSTC_RSP_RULE);
    out.push_str(RUSTC_LIB_RSP_RULE);
    out.push_str(RUSTC_TEST_RSP_RULE);
    out.push_str(CC_RULE);
    out.push_str(CXX_RULE);
    out.push_str(AR_RULE);
    out.push_str(WASM_BINDGEN_RULE);
    let resources = crate::resources::Resources::detect();
    out.push_str(&format!(
        "pool codegen_pool\n  depth = {}\npool heavy_link_pool\n  depth = {}\n",
        resources.jobs,
        resources.link_pool_depth()
    ));
    out.push('\n');

    let edition = edition(rmakefile);
    let wasm_target = target.is_some_and(|triple| triple.starts_with("wasm32"));
    let base_profile_flags = if release { RELEASE_FLAGS } else { DEBUG_FLAGS };
    let mut host_profile_flags = format!("{HOST_FLAGS} -C codegen-units={}", host_codegen_units());
    if strip_debuginfo(release, target) {
        host_profile_flags.push_str(" -C strip=debuginfo");
    }
    let final_flags = format!("{base_profile_flags} -C codegen-units={}", final_codegen_units());
    let mut final_profile_flags = final_flags;
    if panic_abort(release, target) {
        final_profile_flags.push_str(" -C panic=abort");
    }
    if strip_debuginfo(release, target) {
        final_profile_flags.push_str(" -C strip=debuginfo");
    }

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
    //
    // Build-dependency crates (`[build-dependencies]`) are host artifacts even
    // for native builds: a `build.rs` always runs on the host.
    let build_dep_set = collect_build_deps(rmakefile, &link_deps);
    let host_set = if target.is_some() || !build_dep_set.is_empty() {
        // A proc-macro and everything it links runs on the host, so it needs
        // its own `host/` copies as soon as any crate is host-only: mixing a
        // host `syn` with the target `proc_macro2` is rejected by rustc.
        let mut set = collect_host_deps(rmakefile, &link_deps);
        set.extend(build_dep_set.iter().cloned());
        set
    } else {
        HashSet::new()
    };
    let target_set = if target.is_some() || !build_dep_set.is_empty() {
        collect_target_deps(rmakefile, &link_deps, &host_set)
    } else {
        HashSet::new()
    };
    let schedule = crate::scheduler::plan(&target_infos(rmakefile), &link_deps);
    let order_index: HashMap<&str, usize> = schedule
        .order
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();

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
    // Every rlib emits an `.rmeta` alongside the artifact. Dependent library
    // compiles use the metadata file; final links use the rlib.
    let library_metadata: HashMap<String, String> = rmakefile
        .libraries
        .iter()
        .map(|library| {
            let output = if library.crate_type == "rlib" {
                metadata_output(library, false)
            } else {
                library_output(library, target)
            };
            (library.name.clone(), output)
        })
        .collect();
    let host_metadata: HashMap<String, String> = rmakefile
        .libraries
        .iter()
        .filter(|library| host_set.contains(&library.name))
        .map(|library| {
            let output = if library.crate_type == "rlib" {
                metadata_output(library, true)
            } else {
                host_library_output(library)
            };
            (library.name.clone(), output)
        })
        .collect();

    if !schedule.critical_path.is_empty() {
        writeln!(out, "# critical-path: {}", schedule.critical_path.join(" -> "))?;
    }
    writeln!(out, "# independent-clusters: {}", schedule.clusters.len())?;
    out.push('\n');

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
        cflags.extend(compile_options_for(&c_lib.name, rmakefile));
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
            writeln!(out, "build {}: cc {}", ninja_escape(obj), ninja_escape(src))?;
            if !cflags_str.is_empty() {
                writeln!(out, "  {}", cflags_str)?;
            }
            out.push('\n');
        }

        // Archive object files into a static library.
        let archive_name = format!("lib{}.a", c_lib.name);
        writeln!(out, "build {}: ar {}", archive_name, ninja_paths(&object_files))?;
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
        cxxflags.extend(compile_options_for(&cpp_lib.name, rmakefile));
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
            writeln!(out, "build {}: cxx {}", ninja_escape(obj), ninja_escape(src))?;
            if !cxxflags_str.is_empty() {
                writeln!(out, "  {}", cxxflags_str)?;
            }
            out.push('\n');
        }

        // Archive object files into a static library.
        let archive_name = format!("lib{}.a", cpp_lib.name);
        writeln!(out, "build {}: ar {}", archive_name, ninja_paths(&object_files))?;
        out.push('\n');
    }

    // --- Rust libraries ---
    let mut libraries: Vec<&crate::parser::RustLibrary> = rmakefile.libraries.iter().collect();
    libraries.sort_by_key(|library| {
        order_index
            .get(library.name.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    for library in libraries {
        let deps = link_deps.get(&library.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let build_script = crate::build_script::output_for(rmakefile, &library.name);
        let env = rustc_env(&library.name, build_script, &target_envs);
        let is_rlib = library.crate_type == "rlib";
        let build_target = (library.crate_type != "proc-macro" || target.is_none())
            && (!host_set.contains(&library.name) || target_set.contains(&library.name));

        if build_target {
            // A proc-macro is a host tool, so every crate it links must come
            // from `host/`: mixing a host `syn` with the target `proc_macro2`
            // makes rustc reject the pair as incompatible.
            let prefer_host = library.crate_type == "proc-macro";
            let metadata_deps = dependency_outputs(
                &rust_deps,
                &library_metadata,
                &host_metadata,
                &target_set,
                prefer_host,
            );
            let dep_outputs = dependency_outputs(
                &rust_deps,
                &library_outputs,
                &host_outputs,
                &target_set,
                prefer_host,
            );
            let extern_outputs = if is_rlib {
                &metadata_deps
            } else {
                &dep_outputs
            };
            let implicit = implicit_inputs(
                build_script,
                None,
                &dep_refs,
                &c_lib_names,
                &dep_outputs,
            );
            let extern_flags =
                extern_flags(&library.name, &rust_deps, extern_outputs, &aliases, &crate_names);
            let use_rsp = should_use_response_file(&extern_flags);
            let mut lib_path_flag = lib_path_flags(&rust_deps, extern_outputs);
            // Proc-macros and build dependencies of a dependency live in
            // `host/` even for native builds, and rustc resolves those
            // transitive crates by searching `-L` dirs, not from `--extern`.
            if !host_set.is_empty()
                && !lib_path_flag
                    .split_whitespace()
                    .any(|flag| flag == "host")
            {
                lib_path_flag.push_str(" -L host");
            }
            let external = is_external_target(rmakefile, &library.name, &library.sources);
            // Cargo compiles proc-macros with the build-override profile
            // (unoptimised) and never with `-C panic=abort`: rustc rejects
            // `--crate-type proc-macro` under abort because the compiler
            // plugin host needs unwinding.
            let artifact_flags = if library.crate_type == "proc-macro" {
                format!("{HOST_FLAGS} -C codegen-units={}", host_codegen_units())
            } else {
                artifact_profile_flags(
                    base_profile_flags,
                    &schedule,
                    &library.name,
                    &library.sources,
                    external,
                    release,
                    target,
                )
            };
            let compile_options = compile_options_for(&library.name, rmakefile);
            let features = feature_flags(rmakefile, &library.name);
            let mut flags: Vec<String> = vec![
                format!("--edition {}", target_edition(rmakefile, &library.name, edition)),
                artifact_flags,
                format!("--crate-type {}", library.crate_type),
                format!("--crate-name {}", internal_crate_name(rmakefile, &library.name)),
                metadata_flag(
                    &library.name,
                    &library.crate_type,
                    target,
                    release,
                    &features,
                ),
                extern_flags.clone(),
                lib_path_flag,
            ];
            flags.extend(features.iter().cloned());
            flags.extend(remap_path_flags());
            if let Some(target_flag) = rustc_target_flag(target, &library.name, &HashSet::new()) {
                flags.push(target_flag);
            }
            flags.extend(compile_options.iter().cloned());
            if let Some(flag) = cap_lints_flag(external, &compile_options) {
                flags.push(flag.to_string());
            }
            if library.crate_type == "proc-macro" {
                flags.push("--extern proc_macro".to_string());
            }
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
            if let Some(build_script) = build_script {
                flags.extend(build_script.rustc_flags());
            }
            let root = rmakefile
                .project
                .as_ref()
                .is_some_and(|project| normalized_crate_name(&project.name) == normalized_crate_name(&library.name));
            if let Some(flag) = incremental_flag(&library.name, &library.sources, external, root) {
                flags.push(flag);
            }
            let flags_str = flags.join(" ").trim().to_string();
            let output = library_output(library, target);
            if is_rlib {
                let rmeta = metadata_output(library, false);
                writeln!(
                    out,
                    "build {} {}: {} {}{}",
                    output,
                    rmeta,
                    if use_rsp { "rustc_lib_rsp" } else { "rustc_lib" },
                    ninja_paths(&library.sources),
                    implicit
                )?;
                writeln!(out, "  rlib = {output}")?;
                writeln!(out, "  rmeta = {rmeta}")?;
            } else {
                writeln!(
                    out,
                    "build {}: {} {}{}",
                    output,
                    if use_rsp { "rustc_rsp" } else { "rustc" },
                    ninja_paths(&library.sources),
                    implicit
                )?;
            }
            writeln!(out, "  sources = {}", library.sources.join(" "))?;
            writeln!(out, "  rustc_flags = {}", flags_str)?;
            if use_rsp {
                writeln!(out, "  rustc_rsp_flags = {}", response_file_content(&flags))?;
                writeln!(out, "  rspfile_path = {output}.rsp")?;
                writeln!(out, "  rsp_args = {output}.rsp.args")?;
            }
            let pool = if library.crate_type == "cdylib" {
                "heavy_link_pool"
            } else {
                "codegen_pool"
            };
            writeln!(out, "  pool = {pool}")?;
            if !env.is_empty() {
                writeln!(out, "  rustc_env = {env}")?;
            }
            out.push('\n');
        }

        if host_set.contains(&library.name) {
            // Host artifacts always live under `host/`, even for native builds:
            // `[build-dependencies]` are compiled there for the build script.
            let output = host_library_output(library);
            let metadata_deps = dependency_outputs(
                &rust_deps,
                &host_metadata,
                &host_outputs,
                &HashSet::new(),
                true,
            );
            let extern_outputs = if is_rlib {
                &metadata_deps
            } else {
                &host_outputs
            };
            let implicit = implicit_inputs(
                build_script,
                None,
                &dep_refs,
                &c_lib_names,
                &host_outputs,
            );
            let extern_flags =
                extern_flags(&library.name, &rust_deps, extern_outputs, &aliases, &crate_names);
            let use_rsp = should_use_response_file(&extern_flags);
            let lib_path_flag = lib_path_flags(&rust_deps, extern_outputs);
            let external = is_external_target(rmakefile, &library.name, &library.sources);
            let compile_options = compile_options_for(&library.name, rmakefile);
            let features = feature_flags(rmakefile, &library.name);
            let mut flags: Vec<String> = vec![
                format!("--edition {}", target_edition(rmakefile, &library.name, edition)),
                host_profile_flags.clone(),
                format!("--crate-type {}", library.crate_type),
                format!("--crate-name {}", internal_crate_name(rmakefile, &library.name)),
                metadata_flag(&library.name, &library.crate_type, None, release, &features),
                extern_flags.clone(),
                lib_path_flag,
            ];
            flags.extend(features.iter().cloned());
            flags.extend(remap_path_flags());
            if library.crate_type == "proc-macro" {
                flags.push("--extern proc_macro".to_string());
            }
            flags.extend(compile_options.iter().cloned());
            if let Some(flag) = cap_lints_flag(external, &compile_options) {
                flags.push(flag.to_string());
            }
            if library.crate_type == "proc-macro" {
                if let Some(linker_name) = host_linker() {
                    if !compile_options.iter().any(|flag| flag.starts_with("-C linker=")) {
                        flags.push(format!("-C linker={linker_name}"));
                    }
                }
            }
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
            if let Some(build_script) = build_script {
                flags.extend(build_script.rustc_flags());
            }
            let flags_str = flags.join(" ").trim().to_string();
            if is_rlib {
                let rmeta = metadata_output(library, true);
                writeln!(
                    out,
                    "build {} {}: {} {}{}",
                    output,
                    rmeta,
                    if use_rsp { "rustc_lib_rsp" } else { "rustc_lib" },
                    ninja_paths(&library.sources),
                    implicit
                )?;
                writeln!(out, "  rlib = {output}")?;
                writeln!(out, "  rmeta = {rmeta}")?;
            } else {
                writeln!(
                    out,
                    "build {}: {} {}{}",
                    output,
                    if use_rsp { "rustc_rsp" } else { "rustc" },
                    ninja_paths(&library.sources),
                    implicit
                )?;
            }
            writeln!(out, "  sources = {}", library.sources.join(" "))?;
            writeln!(out, "  rustc_flags = {}", flags_str)?;
            if use_rsp {
                writeln!(out, "  rustc_rsp_flags = {}", response_file_content(&flags))?;
                writeln!(out, "  rspfile_path = {output}.rsp")?;
                writeln!(out, "  rsp_args = {output}.rsp.args")?;
            }
            writeln!(out, "  pool = codegen_pool")?;
            if !env.is_empty() {
                writeln!(out, "  rustc_env = {env}")?;
            }
            out.push('\n');
        }
    }

    // --- Rust executables ---
    let mut executables: Vec<&crate::parser::RustExecutable> =
        rmakefile.executables.iter().collect();
    executables.sort_by_key(|executable| {
        order_index
            .get(executable.name.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    for executable in executables {
        let deps = link_deps.get(&executable.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let dep_outputs = dependency_outputs(
            &rust_deps,
            &library_outputs,
            &host_outputs,
            &target_set,
            false,
        );
        let build_script = crate::build_script::output_for(rmakefile, &executable.name);
        let implicit =
            implicit_inputs(build_script, None, &dep_refs, &c_lib_names, &dep_outputs);
        let extern_flags = extern_flags(&executable.name, &rust_deps, &dep_outputs, &aliases, &crate_names);
        let use_rsp = should_use_response_file(&extern_flags);
        let mut lib_path_flag = lib_path_flags(&rust_deps, &dep_outputs);
        if !host_set.is_empty() && !lib_path_flag.split_whitespace().any(|flag| flag == "host") {
            lib_path_flag.push_str(" -L host");
        }
        let features = feature_flags(rmakefile, &executable.name);
        let mut flags: Vec<String> = vec![
            format!("--edition {}", target_edition(rmakefile, &executable.name, edition)),
            final_profile_flags.clone(),
            format!("--crate-name {}", target_crate_name(rmakefile, &executable.name)),
            metadata_flag(&executable.name, "bin", target, release, &features),
            extern_flags.clone(),
            lib_path_flag,
        ];
        flags.extend(features.iter().cloned());
        flags.extend(remap_path_flags());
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
        if let Some(build_script) = build_script {
            flags.extend(build_script.rustc_flags());
        }
        if let Some(flag) = incremental_flag(&executable.name, &executable.sources, false, true) {
            flags.push(flag);
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: {} {}{}",
            executable.name,
            if use_rsp { "rustc_rsp" } else { "rustc" },
            ninja_paths(&executable.sources),
            implicit
        )?;
        writeln!(out, "  sources = {}", executable.sources.join(" "))?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        if use_rsp {
            writeln!(out, "  rustc_rsp_flags = {}", response_file_content(&flags))?;
            writeln!(out, "  rspfile_path = {}.rsp", executable.name)?;
            writeln!(out, "  rsp_args = {}.rsp.args", executable.name)?;
        }
        writeln!(out, "  pool = heavy_link_pool")?;
        let env = rustc_env(&executable.name, build_script, &target_envs);
        if !env.is_empty() {
            writeln!(out, "  rustc_env = {env}")?;
        }
        out.push('\n');
    }

    // --- Rust test targets ---
    let mut tests: Vec<&crate::parser::RustTest> = rmakefile.tests.iter().collect();
    tests.sort_by_key(|test| {
        order_index
            .get(test.name.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    for test in tests {
        let deps = link_deps.get(&test.name).cloned().unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let rust_deps: Vec<&str> = deps
            .iter()
            .filter(|d| {
                !c_lib_names.contains(d.as_str()) && !system_library_names.contains(d.as_str())
            })
            .map(|s| s.as_str())
            .collect();
        let dep_outputs = dependency_outputs(
            &rust_deps,
            &library_outputs,
            &host_outputs,
            &target_set,
            false,
        );
        let build_script = crate::build_script::output_for(rmakefile, &test.name);
        let implicit =
            implicit_inputs(build_script, None, &dep_refs, &c_lib_names, &dep_outputs);
        let extern_flags = extern_flags(&test.name, &rust_deps, &dep_outputs, &aliases, &crate_names);
        let use_rsp = should_use_response_file(&extern_flags);
        let mut lib_path_flag = lib_path_flags(&rust_deps, &dep_outputs);
        if !host_set.is_empty() && !lib_path_flag.split_whitespace().any(|flag| flag == "host") {
            lib_path_flag.push_str(" -L host");
        }
        let features = feature_flags(rmakefile, &test.name);
        let mut flags: Vec<String> = vec![
            format!("--edition {}", target_edition(rmakefile, &test.name, edition)),
            final_profile_flags.clone(),
            format!("--crate-name {}", target_crate_name(rmakefile, &test.name)),
            metadata_flag(&test.name, "test", target, release, &features),
            extern_flags.clone(),
            lib_path_flag,
        ];
        flags.extend(features.iter().cloned());
        flags.extend(remap_path_flags());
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
        if let Some(build_script) = build_script {
            flags.extend(build_script.rustc_flags());
        }
        if let Some(flag) = incremental_flag(&test.name, &test.sources, false, true) {
            flags.push(flag);
        }
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build {}: {} {}{}",
            test.name,
            if use_rsp { "rustc_test_rsp" } else { "rustc_test" },
            ninja_paths(&test.sources),
            implicit
        )?;
        writeln!(out, "  sources = {}", test.sources.join(" "))?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        if use_rsp {
            writeln!(out, "  rustc_rsp_flags = {}", response_file_content(&flags))?;
            writeln!(out, "  rspfile_path = {}.rsp", test.name)?;
            writeln!(out, "  rsp_args = {}.rsp.args", test.name)?;
        }
        writeln!(out, "  pool = heavy_link_pool")?;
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
            writeln!(out, "  pool = heavy_link_pool")?;
            out.push('\n');
        }
    }

    // Default target: first executable, otherwise the project's own library
    // (the crate the RMakefile is named after, which for a converted Cargo
    // workspace is the root package), otherwise the first cdylib, otherwise
    // the first library/C lib/C++ lib.
    let project_name = rmakefile
        .project
        .as_ref()
        .map(|project| normalized_crate_name(&project.name));
    let project_library = project_name.as_ref().and_then(|root| {
        rmakefile
            .libraries
            .iter()
            .find(|library| &normalized_crate_name(&library.name) == root)
    });
    // `project()` names the package the build is for, which in a workspace is
    // the default member. Prefer its binary over whichever executable happens
    // to be declared first, since that is often a build-dependency tool.
    let project_executable = project_name.as_ref().and_then(|root| {
        rmakefile
            .executables
            .iter()
            .find(|executable| &normalized_crate_name(&executable.name) == root)
    });
    if let Some(executable) = project_executable {
        writeln!(out, "default {}", executable.name)?;
    } else if let Some(first) = rmakefile.executables.first() {
        writeln!(out, "default {}", first.name)?;
    } else if let Some(root) = project_library {
        writeln!(out, "default {}", library_output_for(root, target, &host_outputs))?;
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

/// All Rust targets in the RMakefile, used for scheduling.
fn target_infos(rmakefile: &RMakefile) -> Vec<crate::scheduler::TargetInfo> {
    rmakefile
        .libraries
        .iter()
        .map(|target| crate::scheduler::TargetInfo {
            name: target.name.clone(),
            sources: target.sources.clone(),
        })
        .chain(rmakefile.executables.iter().map(|target| {
            crate::scheduler::TargetInfo {
                name: target.name.clone(),
                sources: target.sources.clone(),
            }
        }))
        .chain(rmakefile.tests.iter().map(|target| crate::scheduler::TargetInfo {
            name: target.name.clone(),
            sources: target.sources.clone(),
        }))
        .collect()
}

/// Metadata output for an rlib target.
pub(crate) fn metadata_output(library: &crate::parser::RustLibrary, host: bool) -> String {
    let stem = artifact_stem(library);
    if host {
        format!("host/lib{stem}.rmeta")
    } else {
        format!("lib{stem}.rmeta")
    }
}


/// Adaptive codegen units for a crate.
///
/// Small external crates use one unit so Ninja can run many of them at once.
/// Large crates and local workspace crates use all available cores so LLVM can
/// parallelize a single long-running compilation.
fn dynamic_codegen_units(
    schedule: &crate::scheduler::Schedule,
    name: &str,
    sources: &[String],
    external: bool,
) -> usize {
    if let Some(units) = codegen_units_override() {
        return units;
    }
    if !external {
        return large_codegen_units();
    }
    let declared = schedule
        .node(name)
        .map(|node| node.source_count)
        .unwrap_or_default();
    let source_count = effective_source_count(sources).max(declared);
    if source_count > LARGE_CRATE_SOURCE_FILES {
        large_codegen_units()
    } else {
        SMALL_CRATE_CODEGEN_UNITS
    }
}

fn artifact_profile_flags(
    base: &str,
    schedule: &crate::scheduler::Schedule,
    name: &str,
    sources: &[String],
    external: bool,
    release: bool,
    target: Option<&str>,
) -> String {
    let mut flags = format!(
        "{base} -C codegen-units={}",
        dynamic_codegen_units(schedule, name, sources, external)
    );
    if panic_abort(release, target) {
        flags.push_str(" -C panic=abort");
    }
    if strip_debuginfo(release, target) {
        flags.push_str(" -C strip=debuginfo");
    }
    flags
}

/// Cargo compiles third-party dependencies with `--cap-lints allow`. Apply the
/// same cap automatically to fetched crates, but never to local workspace
/// crates. An explicit `--cap-lints` in `target_compile_options` wins.
fn cap_lints_flag(external: bool, compile_options: &[String]) -> Option<&'static str> {
    if external && !compile_options.iter().any(|flag| flag == "--cap-lints" || flag.starts_with("--cap-lints=")) {
        Some("--cap-lints allow")
    } else {
        None
    }
}

/// Enable rustc's native incremental cache for local workspace crates.
/// Fetched dependency sources live under the RMake cache and are left out.
fn incremental_flag(
    name: &str,
    sources: &[String],
    external: bool,
    root: bool,
) -> Option<String> {
    if external {
        return None;
    }
    if !root && effective_source_count(sources) > LARGE_CRATE_SOURCE_FILES {
        return None;
    }
    if std::env::var("RMAKE_INCREMENTAL")
        .map(|value| value == "0" || value.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return None;
    }
    if sources.is_empty() {
        return None;
    }
    let base = std::env::var("RMAKE_INCREMENTAL_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("build/incremental"));
    let safe_name: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect();
    let dir = base.join(safe_name);
    Some(format!("-C incremental={}", dir.display()))
}

/// Output file name for a Rust library target.
///
/// `rlib` targets produce `lib<name>.rlib`; `proc-macro` targets produce a
/// platform dynamic library (`lib<name>.so`, `.dylib`, or `.dll`); `cdylib`
/// targets produce `<name>.wasm` on WebAssembly targets and `lib<name>.so`
/// otherwise.
fn library_output(library: &crate::parser::RustLibrary, target: Option<&str>) -> String {
    let stem = artifact_stem(library);
    if library.crate_type == "cdylib" {
        if target.is_some_and(|triple| triple.starts_with("wasm32")) {
            format!("{stem}.wasm")
        } else {
            format!("lib{stem}.so")
        }
    } else if library.crate_type == "proc-macro" {
        format!("lib{stem}.{}", host_proc_macro_ext())
    } else {
        format!("lib{stem}.rlib")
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

/// Transitive closure of every `target_build_dependencies` declaration.
///
/// These crates are compiled for the host so a build script can link them with
/// `--extern`, and they never reach the final target artifact.
pub(crate) fn collect_build_deps(
    rmakefile: &RMakefile,
    links: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut set = HashSet::new();
    let mut queue: VecDeque<String> = rmakefile
        .build_dependencies
        .iter()
        .flat_map(|entry| entry.dependencies.iter().cloned())
        .collect();
    while let Some(name) = queue.pop_front() {
        if !set.insert(name.clone()) {
            continue;
        }
        if let Some(dependencies) = links.get(&name) {
            queue.extend(dependencies.iter().cloned());
        }
    }
    set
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
pub(crate) fn host_library_output(library: &crate::parser::RustLibrary) -> String {
    let stem = artifact_stem(library);
    if library.crate_type == "proc-macro" {
        format!("host/lib{stem}.{}", host_proc_macro_ext())
    } else if library.crate_type == "cdylib" {
        format!("host/lib{stem}.{}", host_proc_macro_ext())
    } else {
        format!("host/lib{stem}.rlib")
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
    if let Some(project) = &rmakefile.project {
        let root = normalized_crate_name(&project.name);
        roots.extend(
            rmakefile
                .libraries
                .iter()
                .filter(|library| normalized_crate_name(&library.name) == root)
                .map(|library| library.name.clone()),
        );
    }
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
    prefer_host: bool,
) -> HashMap<String, String> {
    deps.iter()
        .filter_map(|dep| {
            if let Some(output) = host_outputs.get(*dep) {
                if prefer_host || !target_set.contains(*dep) {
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
                .unwrap_or(dep)
                .replace('-', "_");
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
fn build_script_inputs(
    build_script: Option<&crate::build_script::BuildScriptOutput>,
) -> Vec<String> {
    let Some(build_script) = build_script else {
        return Vec::new();
    };
    let mut inputs = Vec::new();
    if !build_script.source.is_empty() {
        inputs.push(build_script.source.clone());
    }
    // Cargo tolerates `rerun-if-changed` paths that no longer exist; Ninja
    // rejects them as missing inputs, so only existing files are listed.
    inputs.extend(
        build_script
            .rerun_if_changed
            .iter()
            .filter(|path| Path::new(path).exists())
            .cloned(),
    );
    inputs.extend(build_script.generated_files.iter().cloned());
    inputs.sort();
    inputs.dedup();
    inputs
}

/// Escape a path for Ninja's build-line grammar. Windows drive letters and
/// verbatim paths contain `:`, which Ninja otherwise treats as the rule
/// separator.
fn ninja_escape(path: &str) -> String {
    path.replace('$', "$$")
        .replace(' ', "$ ")
        .replace(':', "$:")
        .replace('\n', "$0x0a")
}

fn ninja_paths(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| ninja_escape(path))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Ninja implicit inputs: build-script outputs plus dependency artifacts.
/// Implicit inputs dirty the output when they change but are not passed to
/// rustc through `$in`.
fn implicit_inputs(
    build_script: Option<&crate::build_script::BuildScriptOutput>,
    extra: Option<&str>,
    deps: &[&str],
    c_lib_names: &HashSet<&str>,
    library_outputs: &HashMap<String, String>,
) -> String {
    let mut inputs = build_script_inputs(build_script);
    if let Some(extra) = extra {
        inputs.push(extra.to_string());
    }
    for dep in deps {
        if let Some(path) = library_outputs.get(*dep) {
            inputs.push(path.clone());
        } else if c_lib_names.contains(dep) {
            inputs.push(format!("lib{dep}.a"));
        }
    }
    inputs.sort();
    inputs.dedup();
    if inputs.is_empty() {
        String::new()
    } else {
        format!(" | {}", ninja_paths(&inputs))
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
        assignments.push(format!(
            "OUT_DIR={}",
            shell_quote(&crate::build_script::absolute_out_dir(&build_script.out_dir))
        ));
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
fn edition(rmakefile: &RMakefile) -> &str {
    rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION)
}

pub(crate) fn target_edition<'a>(rmakefile: &'a RMakefile, target: &str, default: &'a str) -> &'a str {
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

/// Rustc crate name for a target. Version-disambiguated targets keep the real
/// crate name (`nix_0_32_0` compiles as `nix`) because crates such as `nix`
/// declare `#![crate_name]`; uniqueness comes from `-C metadata` and the
/// per-target output filename.
pub(crate) fn internal_crate_name(rmakefile: &RMakefile, name: &str) -> String {
    target_crate_name(rmakefile, name).replace('-', "_")
}

/// File stem for a target's artifact.
///
/// rustc only picks up `lib<ident>.rlib` from a search path, so a hyphenated
/// target name (`my-sub-lib`) would produce an artifact its own dependents can
/// never resolve; the stem always uses underscores.
fn artifact_stem(library: &crate::parser::RustLibrary) -> String {
    library.name.replace('-', "_")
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
    fn ninja_escape_protects_drive_letters_and_spaces() {
        assert_eq!(
            ninja_escape(r"\\?\C:\work\my file.rs"),
            r"\\?\C$:\work\my$ file.rs"
        );
    }

    #[test]
    fn shell_words_splits_rustc_arguments() {
        assert_eq!(
            shell_words("--cfg 'feature=\"wgsl-in\"' --extern a=b"),
            vec!["--cfg", "feature=\"wgsl-in\"", "--extern", "a=b"]
        );
    }

    #[test]
    fn response_file_content_has_one_separator_per_argument() {
        let content = response_file_content(&["--edition 2021".into(), "-C opt-level=3".into()]);
        assert_eq!(
            content,
            ["--edition", "2021", "-C", "opt-level=3"].join(&RSP_SEPARATOR.to_string())
        );
    }

    #[test]
    fn metadata_flag_differs_by_profile_and_target() {
        let debug = metadata_flag("demo", "rlib", None, false, &[]);
        let release = metadata_flag("demo", "rlib", None, true, &[]);
        let wasm = metadata_flag("demo", "rlib", Some("wasm32-unknown-unknown"), true, &[]);
        assert_ne!(debug, release);
        assert_ne!(release, wasm);
        assert!(release.starts_with("-C metadata="));
    }

    #[cfg(not(windows))]
    #[test]
    fn dependency_heavy_target_uses_response_file() {
        let mut makefile = empty_makefile();
        makefile.executables[0].name = "app".into();
        makefile.executables[0].sources = vec!["src/app.rs".into()];
        makefile.libraries = (0..RSP_EXTERN_THRESHOLD + 1)
            .map(|index| crate::parser::RustLibrary {
                name: format!("dep{index}"),
                sources: vec![format!("src/dep{index}.rs")],
                crate_type: "rlib".into(),
            })
            .collect();
        makefile.links = vec![crate::parser::LinkCrates {
            target: "app".into(),
            dependencies: makefile.libraries.iter().map(|lib| lib.name.clone()).collect(),
        }];
        let ninja = generate(&makefile, true, None, None).unwrap();
        assert!(ninja.contains("build app: rustc_rsp src/app.rs"));
        assert!(ninja.contains("rspfile_path = app.rsp"));
        assert!(ninja.contains("rsp_args = app.rsp.args"));
        assert!(ninja.contains("rspfile_content = $rustc_rsp_flags"));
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
    fn generate_c_library_uses_compile_options() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![],
            tests: vec![],
            c_libraries: vec![crate::parser::CLibrary {
                name: "rmake_c".into(),
                sources: vec!["c_src/fast_io.c".into()],
            }],
            cpp_libraries: vec![],
            links: vec![],
            compile_options: vec![crate::parser::CompileOptions {
                target: "rmake_c".into(),
                flags: vec!["-O3".into(), "-fPIC".into()],
            }],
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
        assert!(ninja.contains("cflags = -O3 -fPIC"));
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
        assert!(ninja.contains("build demo: rustc src/main.rs | libc_math.a"));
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
        assert!(ninja.contains(
            "build libmath_lib.rlib libmath_lib.rmeta: rustc_lib src/math.rs"
        ));
        assert!(ninja.contains("build calc: rustc src/main.rs | libmath_lib.rlib"));
        assert!(ninja.contains("--extern math_lib=libmath_lib.rlib -L ."));
        assert!(ninja.contains("default calc"));
    }

    #[test]
    fn emits_pipelined_metadata_edges_for_library_chain() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "pipeline".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![
                crate::parser::RustLibrary {
                    name: "math".into(),
                    sources: vec!["src/math.rs".into()],
                    crate_type: "rlib".to_string(),
                },
                crate::parser::RustLibrary {
                    name: "util".into(),
                    sources: vec!["src/util.rs".into()],
                    crate_type: "rlib".to_string(),
                },
            ],
            links: vec![
                crate::parser::LinkCrates {
                    target: "util".into(),
                    dependencies: vec!["math".into()],
                },
                crate::parser::LinkCrates {
                    target: "app".into(),
                    dependencies: vec!["util".into()],
                },
            ],
            ..empty_makefile()
        };
        let ninja = generate(&makefile, true, None, None).unwrap();
        assert!(ninja.contains("build libmath.rlib libmath.rmeta: rustc_lib src/math.rs"));
        assert!(ninja.contains(
            "build libutil.rlib libutil.rmeta: rustc_lib src/util.rs | libmath.rlib"
        ));
        assert!(ninja.contains("build app: rustc src/main.rs | libutil.rlib"));
        assert!(ninja.contains("--extern math=libmath.rmeta"));
        assert!(ninja.contains("  rmeta = libmath.rmeta"));
        assert!(ninja.contains("rule rustc_lib"));
        assert!(ninja.contains("  sources = src/util.rs"));
    }

    #[test]
    fn every_rlib_emits_metadata() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "leaf".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![crate::parser::RustLibrary {
                name: "math".into(),
                sources: vec!["src/math.rs".into()],
                crate_type: "rlib".to_string(),
            }],
            links: vec![crate::parser::LinkCrates {
                target: "app".into(),
                dependencies: vec!["math".into()],
            }],
            ..empty_makefile()
        };
        let ninja = generate(&makefile, true, None, None).unwrap();
        assert!(ninja.contains("libmath.rlib libmath.rmeta: rustc_lib"));
    }

    #[test]
    fn emits_adaptive_ninja_pools() {
        let ninja = generate(&empty_makefile(), false, None, None).unwrap();
        assert!(ninja.contains("pool codegen_pool\n  depth = "));
        assert!(ninja.contains("pool heavy_link_pool\n  depth = "));
        assert!(ninja.contains("  pool = heavy_link_pool"));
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
        assert!(ninja.contains("command = env $rustc_env rustc --test $rustc_flags -o $out $sources"));
        assert!(ninja.contains("build math_tests: rustc_test tests/math.rs | libmath_lib.rlib"));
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
            metadata: vec![],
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
    fn release_host_deps_use_build_override_opt_level() {
        let makefile = host_split_makefile();
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        let helper = build_block(
            &ninja,
            "build host/libunicode_helper.rlib host/libunicode_helper.rmeta: rustc_lib",
        );
        assert!(helper.contains("-C opt-level=0"));
        let app = build_block(&ninja, "build my_app.wasm: rustc src/my_app.rs");
        assert!(app.contains("-C opt-level=3"));
    }

    #[test]
    fn cross_compilation_partitions_proc_macro_host_deps() {
        let makefile = host_split_makefile();
        let ninja = generate(&makefile, false, None, Some("wasm32-unknown-unknown")).unwrap();

        let helper = build_block(
            &ninja,
            "build host/libunicode_helper.rlib host/libunicode_helper.rmeta: rustc_lib",
        );
        assert!(helper.contains("src/unicode_helper.rs"));
        assert!(!helper.contains("--target"));

        let ext = host_proc_macro_ext();
        let derive_line = format!(
            "build host/libmy_derive.{ext}: rustc src/my_derive.rs | host/libunicode_helper.rlib"
        );
        let derive = build_block(&ninja, &derive_line);
        assert!(!derive.contains("--target"));
        assert!(derive.contains("--extern unicode_helper=host/libunicode_helper.rlib"));

        let app_line = format!("build my_app.wasm: rustc src/my_app.rs | host/libmy_derive.{ext}");
        let app = build_block(&ninja, &app_line);
        assert!(app.contains("--target wasm32-unknown-unknown"));
        assert!(app.contains(&format!("--extern my_derive=host/libmy_derive.{ext}")));
    }

    #[test]
    fn build_dependencies_are_compiled_for_the_host() {
        let mut makefile = empty_makefile();
        makefile.libraries = vec![
            crate::parser::RustLibrary {
                name: "helper".into(),
                sources: vec!["src/helper.rs".into()],
                crate_type: "rlib".into(),
            },
            crate::parser::RustLibrary {
                name: "consumer".into(),
                sources: vec!["src/consumer.rs".into()],
                crate_type: "rlib".into(),
            },
        ];
        makefile.links.push(crate::parser::LinkCrates {
            target: "consumer".into(),
            dependencies: vec!["helper".into()],
        });
        makefile.build_scripts.push(crate::parser::BuildScript {
            target: "consumer".into(),
            source: "build.rs".into(),
        });
        makefile
            .build_dependencies
            .push(crate::parser::BuildDependencies {
                target: "consumer".into(),
                dependencies: vec!["helper".into()],
            });

        let ninja = generate(&makefile, false, None, None).unwrap();

        // The build dependency is a host artifact even for native builds, so
        // the build script can link it with `--extern`.
        let helper = build_block(&ninja, "build host/libhelper.rlib host/libhelper.rmeta: rustc_lib");
        assert!(helper.contains("src/helper.rs"));
        assert!(!helper.contains("--target"));

        // The consumer itself is still a native target artifact.
        // An rlib only needs its dependencies' metadata to type-check.
        let consumer = build_block(&ninja, "build libconsumer.rlib libconsumer.rmeta: rustc_lib");
        assert!(consumer.contains("--extern helper=host/libhelper.rmeta"));
        assert!(consumer.contains("| host/libhelper.rlib"));
    }

    #[test]
    fn default_target_prefers_the_project_library() {
        let mut makefile = empty_makefile();
        makefile.project = Some(crate::parser::Project {
            name: "zebra".into(),
            edition: "2021".into(),
        });
        makefile.executables.clear();
        makefile.libraries = vec![
            crate::parser::RustLibrary {
                name: "aardvark".into(),
                sources: vec!["src/aardvark.rs".into()],
                crate_type: "rlib".into(),
            },
            crate::parser::RustLibrary {
                name: "zebra".into(),
                sources: vec!["src/zebra.rs".into()],
                crate_type: "rlib".into(),
            },
        ];
        let ninja = generate(&makefile, false, None, None).unwrap();
        assert!(ninja.contains("\ndefault libzebra.rlib\n"));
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

    fn flags_for(ninja: &str, target: &str) -> String {
        let marker = format!("build {target}");
        let mut lines = ninja.lines();
        while let Some(line) = lines.next() {
            if line.starts_with(&marker) {
                for line in lines.by_ref() {
                    if let Some(flags) = line.strip_prefix("  rustc_flags = ") {
                        return flags.to_string();
                    }
                    if line.starts_with("build ") {
                        break;
                    }
                }
            }
        }
        panic!("no rustc_flags for {target} in:\n{ninja}");
    }

    fn adaptive_makefile() -> RMakefile {
        let mut makefile = empty_makefile();
        makefile.executables.clear();
        makefile.fetches = vec![
            crate::parser::FetchCrate {
                name: "small_dep".into(),
                version: "1.0.0".into(),
            },
            crate::parser::FetchCrate {
                name: "large_dep".into(),
                version: "1.0.0".into(),
            },
        ];
        makefile.libraries = vec![
            crate::parser::RustLibrary {
                name: "small_dep".into(),
                sources: (0..3).map(|index| format!("deps/small/{index}.rs")).collect(),
                crate_type: "rlib".into(),
            },
            crate::parser::RustLibrary {
                name: "large_dep".into(),
                sources: (0..16)
                    .map(|index| format!("deps/large/{index}.rs"))
                    .collect(),
                crate_type: "rlib".into(),
            },
            crate::parser::RustLibrary {
                name: "local_lib".into(),
                sources: (0..3).map(|index| format!("src/{index}.rs")).collect(),
                crate_type: "rlib".into(),
            },
        ];
        makefile
    }

    #[test]
    fn adaptive_codegen_units_scale_for_external_and_local_crates() {
        let makefile = adaptive_makefile();
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        assert!(flags_for(&ninja, "libsmall_dep.rlib").contains("-C codegen-units=1"));
        assert!(flags_for(&ninja, "liblarge_dep.rlib").contains(&format!(
            "-C codegen-units={}",
            large_codegen_units()
        )));
        assert!(flags_for(&ninja, "liblocal_lib.rlib").contains(&format!(
            "-C codegen-units={}",
            large_codegen_units()
        )));
    }

    #[test]
    fn external_crates_get_cap_lints_and_local_crates_do_not() {
        let makefile = adaptive_makefile();
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        assert!(flags_for(&ninja, "libsmall_dep.rlib").contains("--cap-lints allow"));
        assert!(flags_for(&ninja, "liblarge_dep.rlib").contains("--cap-lints allow"));
        assert!(!flags_for(&ninja, "liblocal_lib.rlib").contains("--cap-lints"));
    }

    #[test]
    fn release_wasm_propagates_panic_abort_strip_and_incremental() {
        let makefile = adaptive_makefile();
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        for target in ["libsmall_dep.rlib", "liblarge_dep.rlib", "liblocal_lib.rlib"] {
            let flags = flags_for(&ninja, target);
            assert!(flags.contains("-C panic=abort"), "{target}: {flags}");
            assert!(flags.contains("-C strip=debuginfo"), "{target}: {flags}");
        }
        let local = flags_for(&ninja, "liblocal_lib.rlib");
        assert!(local.contains("incremental") && local.contains("local_lib"));
        assert!(!flags_for(&ninja, "libsmall_dep.rlib").contains("-C incremental="));
    }

    #[test]
    fn explicit_cap_lints_is_not_duplicated() {
        let mut makefile = adaptive_makefile();
        makefile.compile_options.push(crate::parser::CompileOptions {
            target: "small_dep".into(),
            flags: vec!["--cap-lints".into(), "allow".into()],
        });
        let ninja = generate(&makefile, true, None, Some("wasm32-unknown-unknown")).unwrap();
        let flags = flags_for(&ninja, "libsmall_dep.rlib");
        assert_eq!(flags.matches("--cap-lints").count(), 1, "{flags}");
    }
}
