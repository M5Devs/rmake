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

/// The top-level structure of an RMakefile.
#[derive(Debug, Clone, Default)]
pub struct RMakefile {
    pub project: Option<Project>,
    pub executables: Vec<RustExecutable>,
    pub libraries: Vec<RustLibrary>,
    pub links: Vec<LinkCrates>,
}

/// Parse the full contents of an RMakefile into an [`RMakefile`].
///
/// Supported directives:
/// - `project(<name> EDITION <edition>)`
/// - `add_rust_executable(<target_name> SOURCES <files...>)`
/// - `add_rust_library(<target_name> SOURCES <files...>)`
/// - `target_link_crates(<target> PRIVATE <dep1> <dep2> ...)`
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
}