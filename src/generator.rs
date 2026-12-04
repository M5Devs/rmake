use std::collections::HashMap;
use std::fmt::Write;

use anyhow::Result;

use crate::parser::RMakefile;

const RUSTC_RULE: &str = "rule rustc\n  command = rustc $rustc_flags -o $out $in\n  description = RUSTC $out\n";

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
/// `release` selects the optimization/profile flags.
/// `linker` is an optional CLI-supplied linker name applied to executables
/// when no per-target linker is set via `set_target_linker`.
pub fn generate(
    rmakefile: &RMakefile,
    release: bool,
    linker: Option<&str>,
) -> Result<String> {
    let mut out = String::new();
    out.push_str(RUSTC_RULE);
    out.push('\n');

    let edition = edition(rmakefile);
    let profile_flags = if release {
        RELEASE_FLAGS
    } else {
        DEBUG_FLAGS
    };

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

    // Libraries first so their rlib artifacts exist for dependents.
    for library in &rmakefile.libraries {
        let deps = link_deps
            .get(&library.name)
            .cloned()
            .unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let order_only = order_only_inputs(&dep_refs);
        let extern_flags = extern_flags(&dep_refs);
        let lib_path_flag = if dep_refs.is_empty() {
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
        // Proc-macro crates need the `proc_macro` compiler plugin available.
        if library.crate_type == "proc-macro" {
            flags.push("--extern proc_macro".to_string());
        }
        flags.extend(compile_options_for(&library.name, rmakefile));
        let flags_str = flags.join(" ").trim().to_string();
        writeln!(
            out,
            "build lib{}.rlib: rustc {}{}",
            library.name,
            library.sources.join(" "),
            order_only
        )?;
        writeln!(out, "  rustc_flags = {}", flags_str)?;
        out.push('\n');
    }

    // Executables.
    for executable in &rmakefile.executables {
        let deps = link_deps
            .get(&executable.name)
            .cloned()
            .unwrap_or_default();
        let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
        let order_only = order_only_inputs(&dep_refs);
        let extern_flags = extern_flags(&dep_refs);
        let lib_path_flag = if dep_refs.is_empty() {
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
        // A per-target linker (set_target_linker) takes precedence over the
        // CLI-supplied linker.
        let effective_linker = target_linker(&executable.name, rmakefile).or(linker);
        if let Some(linker_name) = effective_linker {
            flags.push(linker_flag(linker_name));
        }
        flags.extend(compile_options_for(&executable.name, rmakefile));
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

    // Default target: first executable, otherwise first library.
    if let Some(first) = rmakefile.executables.first() {
        writeln!(out, "default {}", first.name)?;
    } else if let Some(first) = rmakefile.libraries.first() {
        writeln!(out, "default lib{}.rlib", first.name)?;
    }

    Ok(out)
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
fn extern_flags(deps: &[&str]) -> String {
    deps.iter()
        .map(|dep| format!("--extern {}=lib{}.rlib", dep, dep))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Order-only ninja dependencies so a target rebuilds when a library changes
/// and ninja builds libraries before dependents, without passing the rlib as a
/// rustc source input.
fn order_only_inputs(deps: &[&str]) -> String {
    if deps.is_empty() {
        String::new()
    } else {
        format!(
            " || {}",
            deps.iter()
                .map(|dep| format!("lib{}.rlib", dep))
                .collect::<Vec<_>>()
                .join(" ")
        )
    }
}

fn edition(rmakefile: &RMakefile) -> &str {
    rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_hello_ninja_debug() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "hello".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "hello".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("rule rustc"));
        assert!(ninja.contains("build hello: rustc src/main.rs"));
        assert!(ninja.contains(
            "rustc_flags = --edition 2021 -C opt-level=0 -C debuginfo=2"
        ));
        assert!(ninja.contains("default hello"));
    }

    #[test]
    fn generate_hello_ninja_release() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "hello".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "hello".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, true, None).unwrap();
        assert!(ninja.contains(
            "rustc_flags = --edition 2021 -C opt-level=3 -C debuginfo=0"
        ));
    }

    #[test]
    fn generate_library_rlib() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![crate::parser::RustLibrary {
                name: "math_lib".into(),
                sources: vec!["src/math.rs".into()],
                crate_type: "rlib".to_string(),
            }],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build libmath_lib.rlib: rustc src/math.rs"));
        assert!(ninja.contains("--crate-type rlib"));
        assert!(ninja.contains("default libmath_lib.rlib"));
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
            links: vec![crate::parser::LinkCrates {
                target: "calc".into(),
                dependencies: vec!["math_lib".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build libmath_lib.rlib: rustc src/math.rs"));
        // The executable depends on the library artifact (order-only).
        assert!(ninja.contains("build calc: rustc src/main.rs || libmath_lib.rlib"));
        // rustc is told where to find the crate.
        assert!(ninja.contains("--extern math_lib=libmath_lib.rlib -L ."));
        assert!(ninja.contains("default calc"));
    }

    #[test]
    fn generate_library_links_library_dag() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "dag".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![
                crate::parser::RustLibrary {
                    name: "lib_a".into(),
                    sources: vec!["src/a.rs".into()],
                    crate_type: "rlib".to_string(),
                },
                crate::parser::RustLibrary {
                    name: "lib_b".into(),
                    sources: vec!["src/b.rs".into()],
                    crate_type: "rlib".to_string(),
                },
            ],
            links: vec![crate::parser::LinkCrates {
                target: "lib_b".into(),
                dependencies: vec!["lib_a".into()],
            }],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build liblib_a.rlib: rustc src/a.rs"));
        assert!(ninja.contains("build liblib_b.rlib: rustc src/b.rs || liblib_a.rlib"));
        assert!(ninja.contains("--extern lib_a=liblib_a.rlib -L ."));
    }

    #[test]
    fn generate_library_compile_options() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc".into(),
                edition: "2021".into(),
            }),
            executables: vec![],
            libraries: vec![crate::parser::RustLibrary {
                name: "my_utils".into(),
                sources: vec!["src/my_utils.rs".into()],
                crate_type: "rlib".to_string(),
            }],
            links: vec![],
            compile_options: vec![crate::parser::CompileOptions {
                target: "my_utils".into(),
                flags: vec!["-A".into(), "dead_code".into()],
            }],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build libmy_utils.rlib: rustc src/my_utils.rs"));
        assert!(ninja.contains("--crate-type rlib"));
        assert!(ninja.contains("-A dead_code"));
        assert!(ninja.contains("default libmy_utils.rlib"));
    }

    #[test]
    fn generate_executable_compile_options() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![crate::parser::CompileOptions {
                target: "app".into(),
                flags: vec!["-W".into(), "unused".into()],
            }],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build app: rustc src/main.rs"));
        assert!(ninja.contains("-W unused"));
    }

    #[test]
    fn generate_executable_custom_linker() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![crate::parser::TargetLinker {
                target: "app".into(),
                linker: "mold".into(),
            }],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, None).unwrap();
        assert!(ninja.contains("build app: rustc src/main.rs"));
        assert!(ninja.contains("-C linker=mold"));
    }

    #[test]
    fn generate_executable_cli_linker() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, Some("lld")).unwrap();
        assert!(ninja.contains("-C linker=lld"));
    }

    #[test]
    fn generate_per_target_linker_overrides_cli_linker() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "calc_app".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![],
            links: vec![],
            compile_options: vec![],
            target_linkers: vec![crate::parser::TargetLinker {
                target: "app".into(),
                linker: "mold".into(),
            }],
            fetches: vec![],
        };
        let ninja = generate(&makefile, false, Some("lld")).unwrap();
        assert!(ninja.contains("-C linker=mold"));
        assert!(!ninja.contains("-C linker=lld"));
    }
}