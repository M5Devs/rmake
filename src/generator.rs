use std::fmt::Write;

use anyhow::Result;

use crate::parser::RMakefile;

const RUSTC_RULE: &str = "rule rustc\n  command = rustc $rustc_flags -o $out $in\n  description = RUSTC $out\n";

const DEFAULT_EDITION: &str = "2021";

/// Generate the contents of a `build.ninja` file from a parsed RMakefile.
///
/// One `build` edge is emitted per `add_rust_executable` target, invoking
/// the `rustc` rule with `--edition`, an output binary and the sources.
pub fn generate(rmakefile: &RMakefile) -> Result<String> {
    let mut out = String::new();
    out.push_str(RUSTC_RULE);
    out.push('\n');

    for executable in &rmakefile.executables {
        writeln!(out, "build {}: rustc {}", executable.name, executable.sources.join(" "))?;
        writeln!(out, "  rustc_flags = --edition {}", edition(rmakefile))?;
        out.push('\n');
    }

    if let Some(first) = rmakefile.executables.first() {
        writeln!(out, "default {}", first.name)?;
    }

    Ok(out)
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
    fn generate_hello_ninja() {
        let makefile = RMakefile {
            project: Some(crate::parser::Project {
                name: "hello".into(),
                edition: "2021".into(),
            }),
            executables: vec![crate::parser::RustExecutable {
                name: "hello".into(),
                sources: vec!["src/main.rs".into()],
            }],
        };
        let ninja = generate(&makefile).unwrap();
        assert!(ninja.contains("rule rustc"));
        assert!(ninja.contains("build hello: rustc src/main.rs"));
        assert!(ninja.contains("rustc_flags = --edition 2021"));
        assert!(ninja.contains("default hello"));
    }
}