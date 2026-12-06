use crate::error::Result;
use std::path::{Path, PathBuf};

pub const DEFAULT_TEMPLATE: &str = "rust-bin";

const GITIGNORE: &str = "\
/build.ninja
/.ninja_log
*.rlib
*.o
*.a
";

/// Create a new RMake project from a template.
pub fn init(template: &str, directory: &Path) -> Result<()> {
    let project = sanitize_identifier(
        directory
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("hello"),
    );
    let files = match template {
        "rust-bin" => rust_bin(&project),
        "rust-c" => rust_c(&project),
        "wasm" => wasm(&project),
        other => bail!("unknown template '{other}' (expected rust-bin, rust-c, or wasm)"),
    };

    std::fs::create_dir_all(directory)?;
    for (relative, content) in files {
        let path = directory.join(relative);
        if path.exists() {
            bail!("refusing to overwrite existing file '{}'", path.display());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, content)?;
        eprintln!("rmake: created {}", path.display());
    }
    Ok(())
}

fn rust_bin(project: &str) -> Vec<(PathBuf, String)> {
    vec![
        (
            PathBuf::from("RMakefile"),
            format!(
                "project({project} EDITION 2021)\n\nadd_rust_executable({project} SOURCES src/main.rs)\n"
            ),
        ),
        (
            PathBuf::from("src/main.rs"),
            "fn main() {\n    println!(\"Hello from RMake!\");\n}\n".to_string(),
        ),
        (PathBuf::from(".gitignore"), GITIGNORE.to_string()),
    ]
}

fn rust_c(project: &str) -> Vec<(PathBuf, String)> {
    vec![
        (
            PathBuf::from("RMakefile"),
            format!(
                "project({project} EDITION 2021)\n\n\
                 add_c_library(c_math SOURCES c_src/math_utils.c)\n\
                 target_include_directories(c_math PRIVATE include)\n\n\
                 add_rust_executable({project} SOURCES src/main.rs)\n\
                 target_link_crates({project} PRIVATE c_math)\n"
            ),
        ),
        (
            PathBuf::from("include/math_utils.h"),
            "#ifndef MATH_UTILS_H\n#define MATH_UTILS_H\n\nint math_add(int a, int b);\n\n#endif\n"
                .to_string(),
        ),
        (
            PathBuf::from("c_src/math_utils.c"),
            "#include \"math_utils.h\"\n\nint math_add(int a, int b) { return a + b; }\n"
                .to_string(),
        ),
        (
            PathBuf::from("src/main.rs"),
            "#[link(name = \"c_math\")]\n\
             extern \"C\" {\n\
                 fn math_add(a: i32, b: i32) -> i32;\n\
             }\n\n\
             fn main() {\n\
                 let result = unsafe { math_add(2, 3) };\n\
                 println!(\"2 + 3 = {result}\");\n\
             }\n"
            .to_string(),
        ),
        (PathBuf::from(".gitignore"), GITIGNORE.to_string()),
    ]
}

fn wasm(project: &str) -> Vec<(PathBuf, String)> {
    vec![
        (
            PathBuf::from("RMakefile"),
            format!(
                "project({project} EDITION 2021)\n\nadd_rust_cdylib(wasm_app SOURCES src/lib.rs)\n"
            ),
        ),
        (
            PathBuf::from("src/lib.rs"),
            "#[no_mangle]\npub extern \"C\" fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n"
                .to_string(),
        ),
        (
            PathBuf::from("index.html"),
            r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>RMake WASM</title>
  <style>
    body { font-family: system-ui, sans-serif; margin: 2rem; background: #111; color: #eee; }
    button { padding: .6rem 1rem; border-radius: .5rem; border: 0; cursor: pointer; }
  </style>
</head>
<body>
  <h1>RMake WASM</h1>
  <p>Result: <strong id="result">loading…</strong></p>
  <button id="run">Call add(2, 3)</button>
  <script>
    let exports;
    WebAssembly.instantiateStreaming(fetch("wasm_app.wasm"))
      .then(({ instance }) => {
        exports = instance.exports;
        document.getElementById("result").textContent = exports.add(2, 3);
      })
      .catch((error) => {
        document.getElementById("result").textContent = "failed: " + error;
      });
    document.getElementById("run").addEventListener("click", () => {
      if (exports) document.getElementById("result").textContent = exports.add(2, 3);
    });
  </script>
</body>
</html>
"#
            .to_string(),
        ),
        (PathBuf::from(".gitignore"), GITIGNORE.to_string()),
    ]
}

fn sanitize_identifier(value: &str) -> String {
    let mut identifier = String::new();
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            identifier.push(character);
        } else {
            identifier.push('_');
        }
    }
    if identifier.is_empty() {
        identifier.push_str("hello");
    }
    if identifier
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        identifier.insert(0, '_');
    }
    identifier
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rmake-scaffold-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn creates_rust_bin_template() {
        let dir = test_dir("rust-bin");
        init("rust-bin", &dir).unwrap();
        assert!(dir.join("RMakefile").is_file());
        assert!(dir.join("src/main.rs").is_file());
        assert!(dir.join(".gitignore").is_file());
        let makefile = std::fs::read_to_string(dir.join("RMakefile")).unwrap();
        assert!(makefile.contains("add_rust_executable"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_rust_c_template() {
        let dir = test_dir("rust-c");
        init("rust-c", &dir).unwrap();
        assert!(dir.join("c_src/math_utils.c").is_file());
        assert!(dir.join("include/math_utils.h").is_file());
        assert!(dir.join("src/main.rs").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_wasm_template() {
        let dir = test_dir("wasm");
        init("wasm", &dir).unwrap();
        assert!(dir.join("src/lib.rs").is_file());
        assert!(dir.join("index.html").is_file());
        let makefile = std::fs::read_to_string(dir.join("RMakefile")).unwrap();
        assert!(makefile.contains("add_rust_cdylib"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unknown_template() {
        let dir = test_dir("unknown");
        assert!(init("bogus", &dir).is_err());
        assert!(!dir.exists());
    }
}
