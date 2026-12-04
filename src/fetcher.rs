use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};

/// Information about a fetched crate, ready to be compiled as a library.
pub struct FetchedCrate {
    pub name: String,
    /// Rust-compatible crate name (hyphens replaced with underscores).
    pub crate_name: String,
    pub version: String,
    /// Path to the crate's `src/lib.rs` (extracted into the cache).
    pub lib_path: PathBuf,
    /// Whether the crate is a proc-macro crate (`--crate-type proc-macro`).
    pub is_proc_macro: bool,
    /// Edition declared in the crate's Cargo.toml.
    pub edition: String,
}

/// Fetches crates from crates.io into a local cache.
///
/// Lives under `~/.rmake/cache/` by default, or at the path given by the
/// `RMAKE_CACHE_DIR` environment variable. Downloaded `.crate` tarballs are
/// stored in `cache/crates/`, and extracted sources in `cache/src/`.
pub struct Fetcher {
    cache_dir: PathBuf,
}

impl Fetcher {
    /// Open (creating if necessary) the cache directory.
    pub fn new() -> Result<Self> {
        let dir = std::env::var("RMAKE_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_cache_dir());
        fs::create_dir_all(&dir)?;
        Ok(Fetcher { cache_dir: dir })
    }

    /// Fetch a crate from crates.io, downloading and extracting it if needed.
    ///
    /// Returns a [`FetchedCrate`] describing the crate's entry point.
    pub fn fetch(&self, name: &str, version: &str) -> Result<FetchedCrate> {
        let crates_dir = self.cache_dir.join("crates");
        let src_dir = self.cache_dir.join("src");
        fs::create_dir_all(&crates_dir)?;
        fs::create_dir_all(&src_dir)?;

        let tarball = crates_dir.join(format!("{name}-{version}.crate"));
        let extract_dir = src_dir.join(format!("{name}-{version}"));

        // Download the tarball if not already cached.
        if !tarball.exists() {
            let url = format!("https://static.crates.io/crates/{name}/{name}-{version}.crate");
            let status = std::process::Command::new("curl")
                .args(["-fsSL", "-o", &tarball.to_string_lossy(), &url])
                .status()
                .map_err(|e| anyhow::anyhow!("failed to start curl: {e}"))?;
            if !status.success() {
                let _ = fs::remove_file(&tarball);
                anyhow::bail!("failed to download {name} {version} from crates.io");
            }
        }

        // Extract the tarball if not already extracted.
        if !extract_dir.exists() {
            fs::create_dir_all(&extract_dir)?;
            let status = std::process::Command::new("tar")
                .args(["-xzf", &tarball.to_string_lossy(), "-C", &extract_dir.to_string_lossy()])
                .status()
                .map_err(|e| anyhow::anyhow!("failed to start tar: {e}"))?;
            if !status.success() {
                let _ = fs::remove_dir_all(&extract_dir);
                anyhow::bail!("failed to extract {name}-{version}.crate");
            }
        }

        // Find the library entry point (src/lib.rs).
        let lib_path = find_lib_rs(&extract_dir).ok_or_else(|| {
            anyhow::anyhow!("{name} {version} does not contain src/lib.rs")
        })?;

        // Read Cargo.toml to detect proc-macro and edition.
        let cargo_toml = extract_dir.join("Cargo.toml");
        let cargo_content = fs::read_to_string(&cargo_toml).unwrap_or_default();
        let is_proc_macro = detect_proc_macro(&cargo_content);
        let edition = detect_edition(&cargo_content).unwrap_or_else(|| "2021".to_string());

        Ok(FetchedCrate {
            name: name.to_string(),
            crate_name: name.replace('-', "_"),
            version: version.to_string(),
            lib_path,
            is_proc_macro,
            edition,
        })
    }
}

/// Default cache location: `~/.rmake/cache`.
fn default_cache_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".rmake").join("cache")
}

/// Find `src/lib.rs` inside an extracted crate directory.
///
/// Crates.io tarballs unpack as `<name>-<version>/src/lib.rs`, so we look one
/// level deep for a directory containing `src/lib.rs`.
fn find_lib_rs(extract_dir: &Path) -> Option<PathBuf> {
    // First check for a top-level src/lib.rs (in case of --strip-components).
    let direct = extract_dir.join("src").join("lib.rs");
    if direct.exists() {
        return Some(direct);
    }
    // Otherwise look for <name>-<version>/src/lib.rs.
    for entry in fs::read_dir(extract_dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.is_dir() {
            let lib = path.join("src").join("lib.rs");
            if lib.exists() {
                return Some(lib);
            }
        }
    }
    None
}

/// Detect whether a crate is a proc-macro crate from its Cargo.toml content.
fn detect_proc_macro(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "proc-macro = true"
            || trimmed.starts_with("proc-macro = true ")
    })
}

/// Detect the edition from a crate's Cargo.toml content.
fn detect_edition(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("edition = ") {
            let value = trimmed["edition = ".len()..].trim();
            let value = value.trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_proc_macro_returns_true() {
        assert!(detect_proc_macro("proc-macro = true\n"));
        assert!(detect_proc_macro("[lib]\nproc-macro = true\n"));
    }

    #[test]
    fn detect_proc_macro_returns_false() {
        assert!(!detect_proc_macro("proc-macro = \"1.0\"\n"));
        assert!(!detect_proc_macro("[dependencies]\n"));
        assert!(!detect_proc_macro(""));
    }

    #[test]
    fn detect_edition_from_cargo_toml() {
        assert_eq!(
            detect_edition("edition = \"2021\"\n"),
            Some("2021".to_string())
        );
        assert_eq!(
            detect_edition("edition = 2021\n"),
            Some("2021".to_string())
        );
    }

    #[test]
    fn detect_edition_defaults_none() {
        assert_eq!(detect_edition(""), None);
        assert_eq!(detect_edition("[package]\nname = \"foo\"\n"), None);
    }
}
