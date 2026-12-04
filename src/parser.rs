use anyhow::{bail, Result};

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

/// The top-level structure of an RMakefile.
#[derive(Debug, Clone, Default)]
pub struct RMakefile {
    pub project: Option<Project>,
    pub executables: Vec<RustExecutable>,
}

/// Parse the full contents of an RMakefile into an [`RMakefile`].
///
/// Supported directives:
/// - `project(<name> EDITION <edition>)`
/// - `add_rust_executable(<target_name> SOURCES <files...>)`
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
            unknown => bail!("unknown directive '{unknown}' at line {}", lineno + 1),
        }
    }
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
}