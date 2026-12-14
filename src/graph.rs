use crate::error::Result;
use crate::parser::RMakefile;
use std::collections::HashSet;
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphFormat {
    Mermaid,
    Dot,
}

impl GraphFormat {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "mermaid" => Ok(Self::Mermaid),
            "dot" => Ok(Self::Dot),
            other => bail!("unsupported graph format '{other}' (expected mermaid or dot)"),
        }
    }
}

/// Render the target dependency DAG as Mermaid or Graphviz DOT.
pub fn render(makefile: &RMakefile, format: GraphFormat) -> String {
    let targets = target_names(makefile);
    let known: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let mut edges = Vec::new();
    let mut seen = HashSet::new();
    for link in &makefile.links {
        if !known.contains(link.target.as_str()) {
            continue;
        }
        for dependency in &link.dependencies {
            if known.contains(dependency.as_str())
                && seen.insert((link.target.clone(), dependency.clone()))
            {
                edges.push((link.target.clone(), dependency.clone()));
            }
        }
    }

    match format {
        GraphFormat::Mermaid => render_mermaid(&targets, &edges),
        GraphFormat::Dot => render_dot(&targets, &edges),
    }
}

fn render_mermaid(targets: &[String], edges: &[(String, String)]) -> String {
    let mut out = String::from("flowchart TD\n");
    for target in targets {
        let _ = writeln!(out, "  {}[\"{}\"]", node_id(target), escape_label(target));
    }
    for (target, dependency) in edges {
        let _ = writeln!(out, "  {} --> {}", node_id(target), node_id(dependency));
    }
    out
}

fn render_dot(targets: &[String], edges: &[(String, String)]) -> String {
    let mut out = String::from("digraph rmake {\n  rankdir=TD;\n");
    for target in targets {
        let _ = writeln!(out, "  \"{}\";", escape_label(target));
    }
    for (target, dependency) in edges {
        let _ = writeln!(
            out,
            "  \"{}\" -> \"{}\";",
            escape_label(target),
            escape_label(dependency)
        );
    }
    out.push_str("}\n");
    out
}

fn target_names(makefile: &RMakefile) -> Vec<String> {
    makefile
        .executables
        .iter()
        .map(|target| target.name.clone())
        .chain(makefile.libraries.iter().map(|target| target.name.clone()))
        .chain(makefile.tests.iter().map(|target| target.name.clone()))
        .chain(
            makefile
                .c_libraries
                .iter()
                .map(|target| target.name.clone()),
        )
        .chain(
            makefile
                .cpp_libraries
                .iter()
                .map(|target| target.name.clone()),
        )
        .collect()
}

fn node_id(name: &str) -> String {
    if !name.is_empty()
        && !name
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return name.to_string();
    }
    let mut id = String::from("t_");
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            id.push(character);
        } else {
            id.push('_');
        }
    }
    id
}

fn escape_label(value: &str) -> String {
    value.replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{LinkCrates, Project, RMakefile, RustExecutable, RustLibrary};

    fn makefile() -> RMakefile {
        RMakefile {
            project: Some(Project {
                name: "demo".into(),
                edition: "2021".into(),
            }),
            executables: vec![RustExecutable {
                name: "app".into(),
                sources: vec!["src/main.rs".into()],
            }],
            libraries: vec![RustLibrary {
                name: "math".into(),
                sources: vec!["src/math.rs".into()],
                crate_type: "rlib".into(),
            }],
            tests: vec![],
            c_libraries: vec![],
            cpp_libraries: vec![],
            links: vec![LinkCrates {
                target: "app".into(),
                dependencies: vec!["math".into()],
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
        }
    }

    #[test]
    fn renders_mermaid_flowchart() {
        let graph = render(&makefile(), GraphFormat::Mermaid);
        assert!(graph.starts_with("flowchart TD\n"));
        assert!(graph.contains("app[\"app\"]"));
        assert!(graph.contains("math[\"math\"]"));
        assert!(graph.contains("app --> math"));
    }

    #[test]
    fn renders_dot_digraph() {
        let graph = render(&makefile(), GraphFormat::Dot);
        assert!(graph.starts_with("digraph rmake {\n"));
        assert!(graph.contains("rankdir=TD;"));
        assert!(graph.contains("\"app\" -> \"math\";"));
    }

    #[test]
    fn parses_graph_format() {
        assert_eq!(GraphFormat::parse("mermaid").unwrap(), GraphFormat::Mermaid);
        assert_eq!(GraphFormat::parse("dot").unwrap(), GraphFormat::Dot);
        assert!(GraphFormat::parse("svg").is_err());
    }
}
