use anyhow::Result;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Subdirectory under the cache dir that holds cached library artifacts.
const LIBS_SUBDIR: &str = "libs";

/// Global library artifact cache.
///
/// Lives under `~/.rmake/cache/` by default, or at the path given by the
/// `RMAKE_CACHE_DIR` environment variable. Cached library artifacts are stored
/// as `~/.rmake/cache/libs/<crate_name>-<hash>.rlib`.
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    /// Open (creating if necessary) the cache directory from the
    /// `RMAKE_CACHE_DIR` environment variable, or `~/.rmake/cache` by default.
    pub fn new() -> Result<Self> {
        let dir = std::env::var("RMAKE_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_cache_dir());
        Self::new_in(dir)
    }

    /// Open (creating if necessary) the cache directory at an explicit path.
    /// Useful for tests that need isolated cache directories.
    pub fn new_in(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Cache { dir })
    }

    /// Returns `~/.rmake/cache/libs`.
    pub fn libs_dir(&self) -> PathBuf {
        self.dir.join(LIBS_SUBDIR)
    }

    /// Returns the cache path for a library artifact, formatted as
    /// {dir}/libs/{crate_name}-{hash}.rlib where dir is the cache directory.
    pub fn cache_path(&self, crate_name: &str, hash: &str) -> PathBuf {
        self.libs_dir().join(format!("{crate_name}-{hash}.rlib"))
    }

    /// Restore a cached `.rlib` to `output` if one exists for `hash`.
    ///
    /// Returns `true` when a cached artifact was restored. The restored file is
    /// copied (not hardlinked) so its modification time is refreshed, which
    /// keeps ninja from treating a freshly restored artifact as out of date.
    pub fn restore_library(&self, crate_name: &str, hash: &str, output: &Path) -> Result<bool> {
        let cached = self.cache_path(crate_name, hash);
        if !cached.exists() {
            return Ok(false);
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&cached, output)?;
        Ok(true)
    }

    /// Store a freshly built `.rlib` into the cache unless already present.
    ///
    /// Returns `true` when the artifact was newly stored.
    pub fn store_library(&self, crate_name: &str, hash: &str, built: &Path) -> Result<bool> {
        let cached = self.cache_path(crate_name, hash);
        if cached.exists() {
            return Ok(false);
        }
        if let Some(parent) = cached.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(built, &cached)?;
        Ok(true)
    }

    /// Wipe the entire cache directory and recreate it empty.
    pub fn clean(&self) -> Result<()> {
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
        }
        fs::create_dir_all(&self.dir)?;
        Ok(())
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self::new().expect("failed to create rmake cache directory")
    }
}

/// Default cache location: `~/.rmake/cache`.
fn default_cache_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".rmake").join("cache")
}

/// Compute a SHA-256 content hash identifying a library build.
///
/// The hash covers the crate name, edition, profile, compile flags, and the
/// contents of every source file, so any change to those inputs produces a new
/// cache key.
pub fn compile_hash(
    crate_name: &str,
    edition: &str,
    sources: &[String],
    compile_options: &[String],
    profile: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(crate_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(edition.as_bytes());
    hasher.update(b"\0");
    hasher.update(profile.as_bytes());
    hasher.update(b"\0");
    for flag in compile_options {
        hasher.update(flag.as_bytes());
        hasher.update(b"\0");
    }
    for source in sources {
        if let Ok(content) = fs::read(source) {
            hasher.update(&content);
        }
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in &digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cache_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn compile_hash_is_deterministic() {
        let sources = vec!["a.rs".to_string(), "b.rs".to_string()];
        let opts = vec!["-A".to_string(), "dead_code".to_string()];
        let h1 = compile_hash("my_utils", "2021", &sources, &opts, "debug");
        let h2 = compile_hash("my_utils", "2021", &sources, &opts, "debug");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64); // SHA-256 hex
    }

    #[test]
    fn compile_hash_changes_with_inputs() {
        let sources = vec!["a.rs".to_string()];
        let base = compile_hash("lib", "2021", &sources, &[], "debug");
        assert_ne!(base, compile_hash("lib", "2021", &sources, &[], "release"));
        assert_ne!(base, compile_hash("lib", "2021", &sources, &["-W".to_string()], "debug"));
        assert_ne!(
            base,
            compile_hash("other", "2021", &sources, &[], "debug")
        );
    }

    #[test]
    fn cache_store_and_restore_roundtrip() -> Result<()> {
        let dir = test_cache_dir("rmake-cache-test-roundtrip");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        let cache = Cache::new_in(dir.clone())?;
        let built = dir.join("libmy_utils.rlib");
        fs::write(&built, b"fake-rlib-content")?;

        assert!(cache.store_library("my_utils", "abc123", &built)?);
        assert!(!cache.store_library("my_utils", "abc123", &built)?); // already cached

        let output = dir.join("restored.rlib");
        assert!(cache.restore_library("my_utils", "abc123", &output)?);
        assert_eq!(fs::read(&output)?, b"fake-rlib-content");

        assert!(!cache.restore_library("my_utils", "missing", &output)?);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn cache_key_structure() -> Result<()> {
        let dir = test_cache_dir("rmake-cache-test-key");
        let _ = fs::remove_dir_all(&dir);

        let cache = Cache::new_in(dir.clone())?;
        let expected = cache.cache_path("my_utils", "deadbeef");
        assert_eq!(
            expected,
            cache.libs_dir().join("my_utils-deadbeef.rlib")
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn clean_cache_wipes_directory() -> Result<()> {
        let dir = test_cache_dir("rmake-cache-test-clean");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        let cache = Cache::new_in(dir.clone())?;
        let libs = cache.libs_dir();
        fs::create_dir_all(&libs)?;
        fs::write(libs.join("my_utils-abc.rlib"), b"cached")?;
        assert!(libs.join("my_utils-abc.rlib").exists());

        cache.clean()?;
        assert!(!libs.join("my_utils-abc.rlib").exists());
        assert!(cache.dir.exists()); // cache dir itself is recreated empty

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
