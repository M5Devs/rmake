use anyhow::{bail, Result};
use std::collections::HashSet;

/// A parsed `project(<name> EDITION <edition>)` declaration.
#[derive(Debug, Clone)]
pub struct Project {
    #[allow(dead_code)]
    pub name: String,
    pub edition: String,
}

/// A single `add_rust_executable(<name> SOURCES <files...>)` target.
#[derive(Debug, Clone)]
pub struct RustExecutable {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `add_rust_library(<name> SOURCES <files...>)` target.
///
/// Libraries are compiled as `rlib` crate types by default.
#[derive(Debug, Clone)]
pub struct RustLibrary {
    pub name: String,
    pub sources: Vec<String>,
}

/// A single `target_link_crates(<target> PRIVATE <dep1> <dep2> ...)` declaration.
#[derive(Debug, Clone, Default)]
pub struct LinkCrates {
    pub target: String,
    pub dependencies: Vec<String>,
}

/// A single `target_compile_options(<target> PRIVATE <flags...>)` declaration.
///
/// Flags are stored per target and forwarded verbatim to the `rustc`
/// invocation for that target.
#[derive(Debug, Clone, Default)]
pub struct CompileOptions {
    pub target: String,
    pub flags: Vec<String>,
}

/// A single `set_target_linker(<target> <linker_name>)` declaration.
///
/// The linker is stored per target and applied to executable targets when
/// invoking `rustc`.
#[derive(Debug, Clone, Default)]
pub struct TargetLinker {
    pub target: String,
    pub linker: String,
}

/// The top-level structure of an RMakefile.
#[derive(Debug, Clone, Default)]
pub struct RMakefile {
    pub project: Option<Project>,
    pub executables: Vec<RustExecutable>,
    pub libraries: Vec<RustLibrary>,
    pub links: Vec<LinkCrates>,
    pub compile_options: Vec<CompileOptions>,
    pub target_linkers: Vec<TargetLinker>,
}

/// Parse the full contents of an RMakefile into an [`RMakefile`].
///
/// Supported directives:
/// - `project(<name> EDITION <edition>)`
/// - `add_rust_executable(<target_name> SOURCES <files...>)`
/// - `add_rust_library(<target_name> SOURCES <files...>)`
/// - `target_link_crates(<target> PRIVATE <dep1> <dep2> ...)`
/// - `target_compile_options(<target> PRIVATE <flags...>)`
/// - `set_target_linker(<target> <linker_name>)`
pub fn parse(content: &str) -> Result<RMakefile> {
    let mut makefile = RMakefile::default();
    for (lineno, raw_line) in content.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let (directive, args) = split_directive(line, lineno + 1)?;
        match directive {
            "project" => {
                if makefile.project.is_some() {
                    bail!("duplicate project() at line {}", lineno + 1);
                }
                makefile.project = Some(parse_project(args, lineno + 1)?);
            }
            "add_rust_executable" => {
                makefile.executables.push(parse_executable(args, lineno + 1)?);
            }
            "add_rust_library" => {
                makefile.libraries.push(parse_library(args, lineno + 1)?);
            }
            "target_link_crates" => {
                makefile.links.push(parse_link_crates(args, lineno + 1)?);
            }
            "target_compile_options" => {
                makefile
                    .compile_options
                    .push(parse_compile_options(args, lineno + 1)?);
            }
            "set_target_linker" => {
                makefile
                    .target_linkers
                    .push(parse_target_linker(args, lineno + 1)?);
            }
            unknown => bail!("unknown directive '{unknown}' at line {}", lineno + 1),
        }
    }
    validate_references(&makefile)?;
    Ok(makefile)
}

/// Remove a trailing `#` comment from a line.
fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

/// Split `NAME ( args )` into the directive name and the argument string.
fn split_directive(line: &str, lineno: usize) -> Result<(&str, &str)> {
    let open = line
        .find('(')
        .ok_or_else(|| anyhow::anyhow!("expected '(' in directive at line {lineno}"))?;
    let close = line
        .rfind(')')
        .ok_or_else(|| anyhow::anyhow!("expected ')' in directive at line {lineno}"))?;
    if close < open {
        bail!("malformed directive at line {lineno}");
    }
    let name = line[..open].trim();
    let args = line[open + 1..close].trim();
    Ok((name, args))
}

/// Parse the arguments of a `project(...)` directive.
fn parse_project(args: &str, lineno: usize) -> Result<Project> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 3 || tokens[1] != "EDITION" {
        bail!(
            "expected 'project(<name> EDITION <edition>)' at line {lineno}"
        );
    }
    Ok(Project {
        name: tokens[0].to_string(),
        edition: tokens[2].to_string(),
    })
}

/// Parse the arguments of an `add_rust_executable(...)` directive.
fn parse_executable(args: &str, lineno: usize) -> Result<RustExecutable> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow::anyhow!("expected SOURCES in add_rust_executable at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!("no sources listed for target '{}' at line {lineno}", tokens[0]);
    }
    Ok(RustExecutable {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of an `add_rust_library(...)` directive.
fn parse_library(args: &str, lineno: usize) -> Result<RustLibrary> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let sources_idx = tokens
        .iter()
        .position(|token| *token == "SOURCES")
        .ok_or_else(|| anyhow::anyhow!("expected SOURCES in add_rust_library at line {lineno}"))?;
    if sources_idx != 1 {
        bail!("expected '<name> SOURCES <files...>' at line {lineno}");
    }
    let sources: Vec<String> = tokens[sources_idx + 1..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if sources.is_empty() {
        bail!("no sources listed for library '{}' at line {lineno}", tokens[0]);
    }
    Ok(RustLibrary {
        name: tokens[0].to_string(),
        sources,
    })
}

/// Parse the arguments of a `target_link_crates(...)` directive.
fn parse_link_crates(args: &str, lineno: usize) -> Result<LinkCrates> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!(
            "expected '<target> PRIVATE <dep1> <dep2> ...' at line {lineno}"
        );
    }
    let dependencies: Vec<String> = tokens[2..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if dependencies.is_empty() {
        bail!("no dependencies listed for target '{}' at line {lineno}", tokens[0]);
    }
    Ok(LinkCrates {
        target: tokens[0].to_string(),
        dependencies,
    })
}

/// Parse the arguments of a `target_compile_options(...)` directive.
fn parse_compile_options(args: &str, lineno: usize) -> Result<CompileOptions> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() < 3 || tokens[1] != "PRIVATE" {
        bail!(
            "expected '<target> PRIVATE <flags...>' at line {lineno}"
        );
    }
    let flags: Vec<String> = tokens[2..]
        .iter()
        .map(|token| token.to_string())
        .collect();
    if flags.is_empty() {
        bail!(
            "no compile flags listed for target '{}' at line {lineno}",
            tokens[0]
        );
    }
    Ok(CompileOptions {
        target: tokens[0].to_string(),
        flags,
    })
}

/// Parse the arguments of a `set_target_linker(...)` directive.
fn parse_target_linker(args: &str, lineno: usize) -> Result<TargetLinker> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.len() != 2 {
        bail!(
            "expected '<target> <linker_name>' at line {lineno}"
        );
    }
    Ok(TargetLinker {
        target: tokens[0].to_string(),
        linker: tokens[1].to_string(),
    })
}

/// Ensure every link target and dependency refers to a declared target.
fn validate_references(makefile: &RMakefile) -> Result<()> {
    let targets: HashSet<&str> = makefile
        .executables
        .iter()
        .map(|e| e.name.as_str())
        .chain(makefile.libraries.iter().map(|l| l.name.as_str()))
        .collect();
    for link in &makefile.links {
        if !targets.contains(link.target.as_str()) {
            bail!(
                "target_link_crates references unknown target '{}'",
                link.target
            );
        }
        for dep in &link.dependencies {
            if !targets.contains(dep.as_str()) {
                bail!(
                    "target_link_crates dependency '{}' is not a known target",
                    dep
                );
            }
        }
    }
    for options in &makefile.compile_options {
        if !targets.contains(options.target.as_str()) {
            bail!(
                "target_compile_options references unknown target '{}'",
                options.target
            );
        }
    }
    for linker in &makefile.target_linkers {
        if !targets.contains(linker.target.as_str()) {
            bail!(
                "set_target_linker references unknown target '{}'",
                linker.target
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hello_makefile() {
        let content = "\
project(hello EDITION 2021)
add_rust_executable(hello SOURCES src/main.rs)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.project.as_ref().unwrap().name, "hello");
        assert_eq!(makefile.project.as_ref().unwrap().edition, "2021");
        assert_eq!(makefile.executables.len(), 1);
        assert_eq!(makefile.executables[0].name, "hello");
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
    }

    #[test]
    fn parse_comments_and_blank_lines() {
        let content = "\
# a comment
project(hello EDITION 2021)

add_rust_executable(hello SOURCES src/main.rs) # inline comment
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.executables[0].sources, vec!["src/main.rs"]);
    }

    #[test]
    fn parse_multiple_sources() {
        let content = "project(hello EDITION 2021)\nadd_rust_executable(hello SOURCES a.rs b.rs c.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.executables[0].sources,
            vec!["a.rs", "b.rs", "c.rs"]
        );
    }

    #[test]
    fn parse_unknown_directive_fails() {
        assert!(parse("custom_thing()\n").is_err());
    }

    #[test]
    fn parse_missing_edition_fails() {
        assert!(parse("project(hello 2021)\n").is_err());
    }

    #[test]
    fn parse_library() {
        let content = "project(calc EDITION 2021)\nadd_rust_library(math_lib SOURCES src/math.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.libraries.len(), 1);
        assert_eq!(makefile.libraries[0].name, "math_lib");
        assert_eq!(makefile.libraries[0].sources, vec!["src/math.rs"]);
    }

    #[test]
    fn parse_library_multiple_sources() {
        let content = "add_rust_library(lib_a SOURCES a.rs b.rs c.rs)\n";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.libraries[0].sources,
            vec!["a.rs", "b.rs", "c.rs"]
        );
    }

    #[test]
    fn parse_library_no_sources_fails() {
        assert!(parse("add_rust_library(lib_a SOURCES)\n").is_err());
    }

    #[test]
    fn parse_link_crates() {
        let content = "\
add_rust_library(math_lib SOURCES src/math.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE math_lib)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links.len(), 1);
        assert_eq!(makefile.links[0].target, "calc");
        assert_eq!(makefile.links[0].dependencies, vec!["math_lib"]);
    }

    #[test]
    fn parse_link_crates_multiple_deps() {
        let content = "\
add_rust_library(a SOURCES a.rs)
add_rust_library(b SOURCES b.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE a b)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links[0].dependencies, vec!["a", "b"]);
    }

    #[test]
    fn parse_link_crates_multiple_lines_merge() {
        let content = "\
add_rust_library(a SOURCES a.rs)
add_rust_library(b SOURCES b.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE a)
target_link_crates(calc PRIVATE b)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.links.len(), 2);
    }

    #[test]
    fn parse_link_crates_missing_private_fails() {
        assert!(parse("target_link_crates(calc math_lib)\n").is_err());
    }

    #[test]
    fn parse_link_crates_no_deps_fails() {
        assert!(parse("target_link_crates(calc PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_link_crates_unknown_target_fails() {
        assert!(parse("target_link_crates(missing PRIVATE math_lib)\n").is_err());
    }

    #[test]
    fn parse_link_crates_unknown_dep_fails() {
        let content = "\
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE math_lib)
";
        assert!(parse(content).is_err());
    }

    #[test]
    fn parse_compile_options() {
        let content = "\
add_rust_library(my_utils SOURCES src/my_utils.rs)
target_compile_options(my_utils PRIVATE -A dead_code)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.compile_options.len(), 1);
        assert_eq!(makefile.compile_options[0].target, "my_utils");
        assert_eq!(makefile.compile_options[0].flags, vec!["-A".to_string(), "dead_code".to_string()]);
    }

    #[test]
    fn parse_compile_options_various_flags() {
        let content = "\
add_rust_library(my_utils SOURCES src/my_utils.rs)
target_compile_options(my_utils PRIVATE -A dead_code -D warnings -W unused --cfg feature)
";
        let makefile = parse(content).unwrap();
        assert_eq!(
            makefile.compile_options[0].flags,
            vec![
                "-A".to_string(),
                "dead_code".to_string(),
                "-D".to_string(),
                "warnings".to_string(),
                "-W".to_string(),
                "unused".to_string(),
                "--cfg".to_string(),
                "feature".to_string(),
            ]
        );
    }

    #[test]
    fn parse_compile_options_on_executable() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
target_compile_options(app PRIVATE -C opt-level=3)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.compile_options[0].target, "app");
        assert_eq!(makefile.compile_options[0].flags, vec!["-C".to_string(), "opt-level=3".to_string()]);
    }

    #[test]
    fn parse_compile_options_missing_private_fails() {
        assert!(parse("target_compile_options(calc -A dead_code)\n").is_err());
    }

    #[test]
    fn parse_compile_options_no_flags_fails() {
        assert!(parse("target_compile_options(calc PRIVATE)\n").is_err());
    }

    #[test]
    fn parse_compile_options_unknown_target_fails() {
        assert!(parse("target_compile_options(missing PRIVATE -A dead_code)\n").is_err());
    }

    #[test]
    fn parse_set_target_linker() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
set_target_linker(app mold)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.target_linkers.len(), 1);
        assert_eq!(makefile.target_linkers[0].target, "app");
        assert_eq!(makefile.target_linkers[0].linker, "mold");
    }

    #[test]
    fn parse_set_target_linker_lld() {
        let content = "\
add_rust_executable(app SOURCES src/main.rs)
set_target_linker(app lld)
";
        let makefile = parse(content).unwrap();
        assert_eq!(makefile.target_linkers[0].linker, "lld");
    }

    #[test]
    fn parse_set_target_linker_unknown_target_fails() {
        assert!(parse("set_target_linker(missing mold)\n").is_err());
    }

    #[test]
    fn parse_set_target_linker_wrong_arg_count_fails() {
        assert!(parse("set_target_linker(app)\n").is_err());
        assert!(parse("set_target_linker(app mold extra)\n").is_err());
    }
}