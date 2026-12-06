use anyhow::{bail, Context, Result};
use semver::{Version, VersionReq};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Information about a fetched crate, ready to be compiled as a library.
#[derive(Debug)]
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

        // Accept Cargo-style requirements ("1", "1.0", "^1.2") as well as
        // exact versions. Non-exact requirements are resolved to the highest
        // matching non-yanked release on crates.io and cached.
        let version = self.resolve_version(name, version)?;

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
                .args([
                    "-xzf",
                    &tarball.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .status()
                .map_err(|e| anyhow::anyhow!("failed to start tar: {e}"))?;
            if !status.success() {
                let _ = fs::remove_dir_all(&extract_dir);
                anyhow::bail!("failed to extract {name}-{version}.crate");
            }
        }

        // Find the library entry point (src/lib.rs).
        let lib_path = find_lib_rs(&extract_dir)
            .ok_or_else(|| anyhow::anyhow!("{name} {version} does not contain src/lib.rs"))?;

        // Read Cargo.toml to detect proc-macro and edition.
        let cargo_toml = extract_dir.join("Cargo.toml");
        let cargo_content = fs::read_to_string(&cargo_toml).unwrap_or_default();
        let is_proc_macro = detect_proc_macro(&cargo_content);
        let edition = detect_edition(&cargo_content).unwrap_or_else(|| "2021".to_string());

        Ok(FetchedCrate {
            name: name.to_string(),
            crate_name: name.replace('-', "_"),
            version,
            lib_path,
            is_proc_macro,
            edition,
        })
    }

    /// Resolve a Cargo-style version requirement to the highest matching
    /// non-yanked release published on crates.io.
    ///
    /// Exact versions are returned unchanged without touching the network.
    /// Resolved requirements are cached under `cache/resolved/`.
    fn resolve_version(&self, name: &str, requirement: &str) -> Result<String> {
        let requirement = requirement.trim();
        if let Ok(exact) = Version::parse(requirement) {
            return Ok(exact.to_string());
        }
        let req = VersionReq::parse(requirement)
            .with_context(|| format!("invalid version requirement `{requirement}` for {name}"))?;

        let cache_path = self.resolution_cache_path(name, requirement);
        if let Ok(cached) = fs::read_to_string(&cache_path) {
            let cached = cached.trim();
            if !cached.is_empty() {
                return Ok(cached.to_string());
            }
        }

        let url = format!("https://crates.io/api/v1/crates/{name}");
        let output = std::process::Command::new("curl")
            .args([
                "-fsSL",
                "-H",
                "User-Agent: rmake/0.1.0 (https://github.com/M5Devs/rmake)",
                &url,
            ])
            .output()
            .map_err(|error| anyhow::anyhow!("failed to start curl: {error}"))?;
        if !output.status.success() {
            bail!("failed to query crates.io for {name}");
        }
        let response: Value = serde_json::from_slice(&output.stdout)
            .with_context(|| format!("failed to parse crates.io response for {name}"))?;
        let entries = response
            .get("versions")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow::anyhow!("crates.io response for {name} has no versions"))?;

        let mut candidates = Vec::new();
        for entry in entries {
            let yanked = entry.get("yanked").and_then(Value::as_bool) == Some(true);
            if let Some(number) = entry.get("num").and_then(Value::as_str) {
                if let Ok(version) = Version::parse(number) {
                    candidates.push((version, yanked));
                }
            }
        }
        let resolved = highest_matching(&req, &candidates).ok_or_else(|| {
            anyhow::anyhow!("no published version of {name} matches `{requirement}`")
        })?;
        let resolved = resolved.to_string();
        if let Some(parent) = cache_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&cache_path, &resolved)?;
        Ok(resolved)
    }

    fn resolution_cache_path(&self, name: &str, requirement: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(requirement.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        self.cache_dir
            .join("resolved")
            .join(format!("{name}-{}.txt", &digest[..16]))
    }
}

/// Pick the highest non-yanked version that satisfies `req`.
fn highest_matching(req: &VersionReq, candidates: &[(Version, bool)]) -> Option<Version> {
    candidates
        .iter()
        .filter(|(_, yanked)| !*yanked)
        .map(|(version, _)| version)
        .filter(|version| req.matches(version))
        .max()
        .cloned()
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
        trimmed == "proc-macro = true" || trimmed.starts_with("proc-macro = true ")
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
        assert_eq!(detect_edition("edition = 2021\n"), Some("2021".to_string()));
    }

    #[test]
    fn detect_edition_defaults_none() {
        assert_eq!(detect_edition(""), None);
        assert_eq!(detect_edition("[package]\nname = \"foo\"\n"), None);
    }

    #[test]
    fn highest_matching_skips_yanked_versions() {
        let req = VersionReq::parse("1").unwrap();
        let versions = vec![
            (Version::parse("1.0.0").unwrap(), false),
            (Version::parse("1.2.0").unwrap(), false),
            (Version::parse("1.10.0").unwrap(), true),
            (Version::parse("2.0.0").unwrap(), false),
        ];
        assert_eq!(
            highest_matching(&req, &versions).unwrap().to_string(),
            "1.2.0"
        );
    }

    #[test]
    fn highest_matching_returns_none_without_a_match() {
        let req = VersionReq::parse("3").unwrap();
        let versions = vec![(Version::parse("1.0.0").unwrap(), false)];
        assert!(highest_matching(&req, &versions).is_none());
    }
}
