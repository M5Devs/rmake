use crate::error::{Context, Result};
use crate::hash::sha256_hex;
use crate::json::Value;
use crate::semver::{Version, VersionReq};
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
                .map_err(|e| anyhow!("failed to start curl: {e}"))?;
            if !status.success() {
                let _ = fs::remove_file(&tarball);
                bail!("failed to download {name} {version} from crates.io");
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
                .map_err(|e| anyhow!("failed to start tar: {e}"))?;
            if !status.success() {
                let _ = fs::remove_dir_all(&extract_dir);
                bail!("failed to extract {name}-{version}.crate");
            }
        }

        // Find the library entry point (src/lib.rs).
        let lib_path = find_lib_rs(&extract_dir)
            .ok_or_else(|| anyhow!("{name} {version} does not contain src/lib.rs"))?;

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

    /// Clone a git repository into the cache and register its crate.
    pub fn fetch_git(
        &self,
        name: &str,
        url: &str,
        reference: Option<&crate::parser::FetchReference>,
    ) -> Result<FetchedCrate> {
        let reference_key = match reference {
            Some(crate::parser::FetchReference::Tag(value))
            | Some(crate::parser::FetchReference::Branch(value))
            | Some(crate::parser::FetchReference::Rev(value)) => value.as_str(),
            None => "HEAD",
        };
        let digest = sha256_hex(format!("{url}\n{reference_key}").as_bytes());
        let destination = self
            .cache_dir
            .join("git")
            .join(format!("{}-{}", safe_name(name), &digest[..16]));
        fs::create_dir_all(destination.parent().unwrap_or(&self.cache_dir))?;

        if !destination.is_dir() {
            let mut clone = std::process::Command::new("git");
            clone.arg("clone").arg("--depth").arg("1");
            if let Some(crate::parser::FetchReference::Tag(reference)) = reference {
                clone.arg("--branch").arg(reference);
            } else if let Some(crate::parser::FetchReference::Branch(reference)) = reference {
                clone.arg("--branch").arg(reference);
            }
            clone.arg(url).arg(&destination);
            let status = clone
                .status()
                .map_err(|error| anyhow!("failed to start git clone: {error}"))?;
            if !status.success() {
                let _ = fs::remove_dir_all(&destination);
                bail!("failed to clone {url}");
            }
        }

        if let Some(crate::parser::FetchReference::Rev(revision)) = reference {
            let fetch = std::process::Command::new("git")
                .arg("-C")
                .arg(&destination)
                .args(["fetch", "--depth", "1", "origin", revision])
                .status()
                .map_err(|error| anyhow!("failed to start git fetch: {error}"))?;
            if !fetch.success() {
                bail!("failed to fetch revision {revision} from {url}");
            }
            let checkout = std::process::Command::new("git")
                .arg("-C")
                .arg(&destination)
                .args(["checkout", "--detach", "FETCH_HEAD"])
                .status()
                .map_err(|error| anyhow!("failed to start git checkout: {error}"))?;
            if !checkout.success() {
                bail!("failed to check out revision {revision} from {url}");
            }
        }

        fetched_crate_from_dir(name, &destination, reference_key)
    }

    /// Download and unpack a `.tar.gz` or `.zip` archive into the cache.
    pub fn fetch_url(
        &self,
        name: &str,
        url: &str,
        expected_sha256: Option<&str>,
    ) -> Result<FetchedCrate> {
        let digest = sha256_hex(url.as_bytes());
        let extension = archive_extension(url);
        let archives_dir = self.cache_dir.join("archives");
        let sources_dir = self.cache_dir.join("src");
        fs::create_dir_all(&archives_dir)?;
        fs::create_dir_all(&sources_dir)?;
        let archive = archives_dir.join(format!("{}-{}.{extension}", safe_name(name), &digest[..16]));

        if !archive.is_file() {
            let status = std::process::Command::new("curl")
                .args(["-fsSL", "-o", &archive.to_string_lossy(), url])
                .status()
                .map_err(|error| anyhow!("failed to start curl: {error}"))?;
            if !status.success() {
                let _ = fs::remove_file(&archive);
                bail!("failed to download {url}");
            }
        }

        if let Some(expected) = expected_sha256 {
            let actual = sha256_hex(&fs::read(&archive)?);
            if actual != expected.to_ascii_lowercase() {
                let _ = fs::remove_file(&archive);
                bail!("SHA256 mismatch for {url}: expected {expected}, got {actual}");
            }
        }

        let extract_dir = sources_dir.join(format!("{}-{}", safe_name(name), &digest[..16]));
        if !extract_dir.is_dir() {
            fs::create_dir_all(&extract_dir)?;
            let mut command = if extension == "zip" {
                let mut command = std::process::Command::new("unzip");
                command.arg("-q").arg(&archive).arg("-d").arg(&extract_dir);
                command
            } else {
                let mut command = std::process::Command::new("tar");
                command
                    .arg("-xzf")
                    .arg(&archive)
                    .arg("-C")
                    .arg(&extract_dir);
                command
            };
            let status = command
                .status()
                .map_err(|error| anyhow!("failed to start archive extractor: {error}"))?;
            if !status.success() {
                let _ = fs::remove_dir_all(&extract_dir);
                bail!("failed to extract {url}");
            }
        }

        fetched_crate_from_dir(name, &extract_dir, "archive")
    }

    /// Register a local crate directory without touching the network.
    pub fn fetch_local(&self, name: &str, path: &Path) -> Result<FetchedCrate> {
        let path = fs::canonicalize(path)
            .map_err(|error| anyhow!("failed to resolve local crate '{}': {error}", path.display()))?;
        let path = strip_verbatim_prefix(path);
        let root = if path.is_file() {
            path.parent().unwrap_or(&path).to_path_buf()
        } else {
            path
        };
        fetched_crate_from_dir(name, &root, "local")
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
                "User-Agent: rmake/0.6.0 (https://github.com/M5Devs/rmake)",
                &url,
            ])
            .output()
            .map_err(|error| anyhow!("failed to start curl: {error}"))?;
        if !output.status.success() {
            bail!("failed to query crates.io for {name}");
        }
        let response: Value = crate::json::parse(std::str::from_utf8(&output.stdout)?)
            .with_context(|| format!("failed to parse crates.io response for {name}"))?;
        let entries = response
            .get("versions")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("crates.io response for {name} has no versions"))?;

        let mut candidates = Vec::new();
        for entry in entries {
            let yanked = entry.get("yanked").and_then(Value::as_bool) == Some(true);
            if let Some(number) = entry.get("num").and_then(Value::as_str) {
                if let Ok(version) = Version::parse(number) {
                    candidates.push((version, yanked));
                }
            }
        }
        let resolved = highest_matching(&req, &candidates)
            .ok_or_else(|| anyhow!("no published version of {name} matches `{requirement}`"))?;
        let resolved = resolved.to_string();
        if let Some(parent) = cache_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&cache_path, &resolved)?;
        Ok(resolved)
    }

    fn resolution_cache_path(&self, name: &str, requirement: &str) -> PathBuf {
        let digest = sha256_hex(requirement.as_bytes());
        self.cache_dir
            .join("resolved")
            .join(format!("{name}-{}.txt", &digest[..16]))
    }
}

/// Windows canonicalization returns a `\\?\` verbatim path. Ninja and rustc
/// both handle ordinary drive paths more reliably, so strip the prefix.
fn strip_verbatim_prefix(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path
}

/// Build a [`FetchedCrate`] from a directory containing a Cargo.toml,
/// RMakefile, or plain `src/lib.rs`.
fn fetched_crate_from_dir(name: &str, directory: &Path, version: &str) -> Result<FetchedCrate> {
    let root = find_crate_root(directory).unwrap_or_else(|| directory.to_path_buf());

    let cargo_toml = root.join("Cargo.toml");
    if cargo_toml.is_file() {
        let content = fs::read_to_string(&cargo_toml)?;
        let package_name = detect_package_name(&content).unwrap_or_else(|| name.to_string());
        let lib_path = detect_lib_path(&content)
            .map(|path| root.join(path))
            .unwrap_or_else(|| root.join("src").join("lib.rs"));
        if !lib_path.is_file() {
            bail!(
                "{} does not contain a Rust library entry point ({})",
                root.display(),
                lib_path.display()
            );
        }
        return Ok(FetchedCrate {
            name: name.to_string(),
            crate_name: package_name.replace('-', "_"),
            version: version.to_string(),
            lib_path,
            is_proc_macro: detect_proc_macro(&content),
            edition: detect_edition(&content).unwrap_or_else(|| "2021".to_string()),
        });
    }

    for build_file in ["RMakefile", "RMakeLists.txt", "RMake.toml"] {
        let path = root.join(build_file);
        if !path.is_file() {
            continue;
        }
        let content = fs::read_to_string(&path)?;
        let makefile = if build_file.ends_with(".toml") {
            crate::parser::parse_toml(&content)?
        } else {
            crate::parser::parse(&content)?
        };
        let library = makefile
            .libraries
            .iter()
            .find(|library| library.name == name)
            .or_else(|| makefile.libraries.first())
            .ok_or_else(|| anyhow!("{} declares no Rust library targets", path.display()))?;
        let source = library
            .sources
            .first()
            .ok_or_else(|| anyhow!("library '{}' has no sources", library.name))?;
        let lib_path = if Path::new(source).is_absolute() {
            PathBuf::from(source)
        } else {
            root.join(source)
        };
        return Ok(FetchedCrate {
            name: name.to_string(),
            crate_name: library.name.replace('-', "_"),
            version: version.to_string(),
            lib_path,
            is_proc_macro: library.crate_type == "proc-macro",
            edition: makefile
                .project
                .as_ref()
                .map(|project| project.edition.clone())
                .unwrap_or_else(|| "2021".to_string()),
        });
    }

    let lib_path = root.join("src").join("lib.rs");
    if !lib_path.is_file() {
        bail!(
            "no Cargo.toml, RMakefile, or src/lib.rs found in {}",
            directory.display()
        );
    }
    Ok(FetchedCrate {
        name: name.to_string(),
        crate_name: name.replace('-', "_"),
        version: version.to_string(),
        lib_path,
        is_proc_macro: false,
        edition: "2021".to_string(),
    })
}

/// Locate the crate root inside an unpacked archive.
fn find_crate_root(directory: &Path) -> Option<PathBuf> {
    if directory.join("Cargo.toml").is_file()
        || directory.join("RMakefile").is_file()
        || directory.join("src").join("lib.rs").is_file()
    {
        return Some(directory.to_path_buf());
    }
    for entry in fs::read_dir(directory).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.is_dir()
            && (path.join("Cargo.toml").is_file()
                || path.join("RMakefile").is_file()
                || path.join("src").join("lib.rs").is_file())
        {
            return Some(path);
        }
    }
    None
}

fn detect_package_name(content: &str) -> Option<String> {
    let mut in_package = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(value) = trimmed.strip_prefix("name") {
                let value = value.trim_start().strip_prefix('=')?.trim();
                let value = value.trim_matches('"');
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn detect_lib_path(content: &str) -> Option<String> {
    let mut in_lib = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_lib = trimmed == "[lib]";
            continue;
        }
        if in_lib {
            if let Some(value) = trimmed.strip_prefix("path") {
                let value = value.trim_start().strip_prefix('=')?.trim();
                let value = value.trim_matches('"');
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn archive_extension(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".zip") {
        "zip"
    } else if path.ends_with(".tar.gz") || path.ends_with(".tgz") || path.ends_with(".crate") {
        "tar.gz"
    } else {
        "tar"
    }
}

fn safe_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect()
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
    fn fetch_local_resolves_cargo_crate() {
        let dir = std::env::temp_dir().join(format!("rmake-fetch-local-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo-crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("src").join("lib.rs"), "pub fn value() -> u32 { 1 }\n").unwrap();

        let fetcher = Fetcher {
            cache_dir: dir.join("cache"),
        };
        let fetched = fetcher.fetch_local("demo", &dir).unwrap();
        assert_eq!(fetched.crate_name, "demo_crate");
        assert_eq!(fetched.version, "local");
        assert_eq!(fetched.edition, "2021");
        assert!(fetched.lib_path.ends_with("src/lib.rs"));
        assert!(fetched.lib_path.is_file());
        assert!(!fetched.is_proc_macro);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_local_resolves_rmakefile_crate() {
        let dir = std::env::temp_dir().join(format!("rmake-fetch-rmake-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src").join("lib.rs"), "pub fn value() -> u32 { 2 }\n").unwrap();
        fs::write(
            dir.join("RMakefile"),
            "project(demo EDITION 2021)\nadd_rust_library(local_lib SOURCES src/lib.rs)\n",
        )
        .unwrap();

        let fetcher = Fetcher {
            cache_dir: dir.join("cache"),
        };
        let fetched = fetcher.fetch_local("local_lib", &dir).unwrap();
        assert_eq!(fetched.crate_name, "local_lib");
        assert!(fetched.lib_path.is_file());
        let _ = fs::remove_dir_all(&dir);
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
