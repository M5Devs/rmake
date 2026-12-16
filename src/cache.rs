use crate::error::Result;
use crate::hash::sha256_hex;
use crate::native;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Subdirectory under the cache dir that holds cached library artifacts.
const LIBS_SUBDIR: &str = "libs";

/// Subdirectory under the cache dir that holds mtime/size fingerprints.
const META_SUBDIR: &str = "meta";

/// How a compile key was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileKeySource {
    /// The source metadata (mtime + size) and flags matched a stored
    /// fingerprint, so the content hash was not recomputed.
    Metadata,
    /// Source contents were read and hashed.
    Content,
}

/// A resolved cache key for a library build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileKey {
    pub hash: String,
    pub source: CompileKeySource,
}

/// Global library artifact cache.
///
/// Lives under `~/.rmake/cache/` by default, or at the path given by the
/// `RMAKE_CACHE_DIR` environment variable. Cached library artifacts are stored
/// as `~/.rmake/cache/libs/<crate_name>-<hash>.rlib`, and lightweight
/// fingerprints as `~/.rmake/cache/meta/<crate_name>-<fingerprint>.meta`.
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

    /// Returns `~/.rmake/cache/meta`.
    pub fn meta_dir(&self) -> PathBuf {
        self.dir.join(META_SUBDIR)
    }

    /// Returns the cache path for a library artifact, formatted as
    /// {dir}/libs/{crate_name}-{hash}.rlib where dir is the cache directory.
    pub fn cache_path(&self, crate_name: &str, hash: &str) -> PathBuf {
        self.libs_dir().join(format!("{crate_name}-{hash}.rlib"))
    }

    /// Returns the cached metadata path matching `cache_path`.
    pub fn cache_meta_path(&self, crate_name: &str, hash: &str) -> PathBuf {
        self.libs_dir().join(format!("{crate_name}-{hash}.rmeta"))
    }

    /// Returns the metadata path for a source fingerprint.
    pub fn meta_path(&self, crate_name: &str, fingerprint: &str) -> PathBuf {
        self.meta_dir()
            .join(format!("{crate_name}-{fingerprint}.meta"))
    }

    /// Read the content hash recorded for a fingerprint, if any.
    fn read_meta_hash(&self, crate_name: &str, fingerprint: &str) -> Option<String> {
        let content = fs::read_to_string(self.meta_path(crate_name, fingerprint)).ok()?;
        let hash = content
            .lines()
            .find_map(|line| line.strip_prefix("hash="))?
            .trim();
        if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Some(hash.to_string())
        } else {
            None
        }
    }

    /// Record the content hash and source stamps associated with a fingerprint.
    fn write_meta(
        &self,
        crate_name: &str,
        fingerprint: &str,
        details: &str,
        hash: &str,
    ) -> Result<()> {
        let path = self.meta_path(crate_name, fingerprint);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, format!("{details}hash={hash}\n"))?;
        Ok(())
    }

    /// Restore a cached `.rlib` to `output` if one exists for `hash`.
    ///
    /// Returns `true` when a cached artifact was restored. The restored file is
    /// copied (not hardlinked) so its modification time is refreshed, which
    /// keeps ninja from treating a freshly restored artifact as out of date.
    #[allow(dead_code)]
    pub fn restore_library(&self, crate_name: &str, hash: &str, output: &Path) -> Result<bool> {
        self.restore_library_with_mtime(crate_name, hash, output, SystemTime::now())
    }

    /// Restore a cached `.rlib` with an explicit modification time.
    ///
    /// RMake restores cached libraries in topological order and assigns a
    /// monotonically increasing timestamp to each one. For every dependency
    /// edge `A -> B`, this makes `mtime(A) <= mtime(B)`, so ninja does not see
    /// a restored dependency as newer than its dependent.
    pub fn restore_library_with_mtime(
        &self,
        crate_name: &str,
        hash: &str,
        output: &Path,
        modified: SystemTime,
    ) -> Result<bool> {
        let cached = self.cache_path(crate_name, hash);
        let cached_meta = self.cache_meta_path(crate_name, hash);
        if !cached.exists() || !cached_meta.exists() {
            return Ok(false);
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&cached, output)?;
        let output_meta = output.with_extension("rmeta");
        fs::copy(&cached_meta, &output_meta)?;
        set_file_mtime(output, modified)?;
        set_file_mtime(&output_meta, modified)?;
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
        let built_meta = built.with_extension("rmeta");
        if built_meta.exists() {
            fs::copy(built_meta, self.cache_meta_path(crate_name, hash))?;
        }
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

fn set_file_mtime(path: &Path, modified: SystemTime) -> Result<()> {
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.set_times(fs::FileTimes::new().set_modified(modified))?;
    Ok(())
}

/// Return a timestamp offset that is strictly increasing with `sequence`.
///
/// A millisecond step is coarse enough to survive filesystems with limited
/// timestamp precision while remaining negligible for build scheduling.
pub fn restore_timestamp(base: SystemTime, sequence: usize) -> SystemTime {
    base + Duration::from_millis(sequence as u64)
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

/// Append the inputs common to both cache keys.
fn push_key_header(
    data: &mut Vec<u8>,
    crate_name: &str,
    edition: &str,
    compile_options: &[String],
    profile: &str,
) {
    data.extend_from_slice(crate_name.as_bytes());
    data.push(0);
    data.extend_from_slice(edition.as_bytes());
    data.push(0);
    data.extend_from_slice(profile.as_bytes());
    data.push(0);
    for flag in compile_options {
        data.extend_from_slice(flag.as_bytes());
        data.push(0);
    }
}

/// Source metadata captured for a fingerprint.
struct MetadataStamp {
    fingerprint: String,
    details: String,
}

/// Compute a lightweight SHA-256 fingerprint from source metadata only.
///
/// Returns `None` when any source is missing or its modification time is
/// unavailable. The fingerprint covers the crate name, edition, profile,
/// compiler flags, source paths, sizes, and mtimes in nanoseconds.
fn metadata_stamp(
    crate_name: &str,
    edition: &str,
    sources: &[String],
    compile_options: &[String],
    profile: &str,
) -> Option<MetadataStamp> {
    let mut data = Vec::new();
    push_key_header(&mut data, crate_name, edition, compile_options, profile);
    let mut details = String::new();
    for source in sources {
        let metadata = fs::metadata(source).ok()?;
        let modified = metadata.modified().ok()?;
        let mtime_nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        data.extend_from_slice(source.as_bytes());
        data.push(0);
        data.extend_from_slice(&mtime_nanos.to_le_bytes());
        data.push(0);
        data.extend_from_slice(&metadata.len().to_le_bytes());
        data.push(0);
        details.push_str(&format!(
            "source={source}\nmtime_ns={mtime_nanos}\nsize={}\n",
            metadata.len()
        ));
    }
    Some(MetadataStamp {
        fingerprint: sha256_hex(&data),
        details,
    })
}

/// Return only the fingerprint from [`metadata_stamp`].
#[allow(dead_code)]
pub fn metadata_fingerprint(
    crate_name: &str,
    edition: &str,
    sources: &[String],
    compile_options: &[String],
    profile: &str,
) -> Option<String> {
    metadata_stamp(crate_name, edition, sources, compile_options, profile)
        .map(|stamp| stamp.fingerprint)
}

/// Compute a SHA-256 content hash identifying a library build.
///
/// The hash covers the crate name, edition, profile, compile flags, and the
/// path and contents of every source file, so any change to those inputs
/// produces a new cache key.
///
/// Each source is fingerprinted with [`native::fast_hash`] over a read-only
/// memory mapping, so the file is never copied into the heap. The per-file
/// digests are then folded into the 256-bit cache key.
pub fn compile_hash(
    crate_name: &str,
    edition: &str,
    sources: &[String],
    compile_options: &[String],
    profile: &str,
) -> String {
    let mut data = Vec::new();
    push_key_header(&mut data, crate_name, edition, compile_options, profile);
    for source in sources {
        data.extend_from_slice(source.as_bytes());
        data.push(0);
        if let Some((len, digest)) = source_digest(source) {
            data.extend_from_slice(&len.to_le_bytes());
            data.extend_from_slice(&digest.to_le_bytes());
        }
        data.push(0);
    }
    sha256_hex(&data)
}

/// Zero-copy fingerprint of a source file: `(length, XXH64 digest)`.
fn source_digest(path: &str) -> Option<(u64, u64)> {
    let mapped: native::MappedFile = native::mmap_file(path).ok()?;
    Some((mapped.len() as u64, native::fast_hash(&mapped)))
}

/// Resolve a cache key using the two-phase strategy.
///
/// If the source metadata matches a stored fingerprint, return the recorded
/// content hash without reading any source file. Otherwise fall back to
/// [`compile_hash`] and remember the mapping.
pub fn resolve_compile_key(
    cache: &Cache,
    crate_name: &str,
    edition: &str,
    sources: &[String],
    compile_options: &[String],
    profile: &str,
) -> Result<CompileKey> {
    let stamp = metadata_stamp(crate_name, edition, sources, compile_options, profile);
    if let Some(stamp) = &stamp {
        if let Some(hash) = cache.read_meta_hash(crate_name, &stamp.fingerprint) {
            return Ok(CompileKey {
                hash,
                source: CompileKeySource::Metadata,
            });
        }
    }

    let hash = compile_hash(crate_name, edition, sources, compile_options, profile);
    if let Some(stamp) = stamp {
        // Only record the mapping when the metadata did not change while the
        // contents were being hashed.
        let unchanged = metadata_stamp(crate_name, edition, sources, compile_options, profile)
            .map(|fresh| fresh.fingerprint)
            .as_deref()
            == Some(stamp.fingerprint.as_str());
        if unchanged {
            cache.write_meta(crate_name, &stamp.fingerprint, &stamp.details, &hash)?;
        }
    }
    Ok(CompileKey {
        hash,
        source: CompileKeySource::Content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn test_cache_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rmake-cache-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn restores_libraries_with_monotonic_timestamps() {
        let dir = test_cache_dir("mtime");
        let cache = Cache::new_in(dir.join("cache")).unwrap();
        for name in ["dep", "app"] {
            let built = dir.join(format!("lib{name}.rlib"));
            fs::write(&built, b"rlib").unwrap();
            fs::write(dir.join(format!("lib{name}.rmeta")), b"rmeta").unwrap();
            assert!(cache.store_library(name, "hash", &built).unwrap());
        }
        let base = SystemTime::now() - Duration::from_secs(60);
        let dep = dir.join("out-dep.rlib");
        let app = dir.join("out-app.rlib");
        cache
            .restore_library_with_mtime("dep", "hash", &dep, restore_timestamp(base, 0))
            .unwrap();
        cache
            .restore_library_with_mtime("app", "hash", &app, restore_timestamp(base, 1))
            .unwrap();
        let dep_time = fs::metadata(&dep).unwrap().modified().unwrap();
        let app_time = fs::metadata(&app).unwrap().modified().unwrap();
        assert!(dep_time <= app_time);
        let _ = fs::remove_dir_all(&dir);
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
        assert_ne!(
            base,
            compile_hash("lib", "2021", &sources, &["-W".to_string()], "debug")
        );
        assert_ne!(base, compile_hash("other", "2021", &sources, &[], "debug"));
    }

    #[test]
    fn compile_hash_tracks_source_contents_via_mmap() {
        let dir = test_cache_dir("content");
        let source = dir.join("lib.rs");
        fs::write(&source, "pub fn value() -> u32 { 1 }\n").unwrap();
        let sources = vec![source.to_string_lossy().to_string()];
        let first = compile_hash("demo", "2021", &sources, &[], "debug");
        // Same length, different bytes: only the content digest can tell.
        fs::write(&source, "pub fn value() -> u32 { 2 }\n").unwrap();
        let second = compile_hash("demo", "2021", &sources, &[], "debug");
        assert_ne!(first, second);
        assert_eq!(second.len(), 64);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_metadata_hit_skips_content_hash() -> Result<()> {
        let dir = test_cache_dir("fast-hit");
        let cache = Cache::new_in(dir.join("cache"))?;
        let source = dir.join("lib.rs");
        fs::write(&source, "pub fn value() -> u32 { 1 }\n")?;
        let sources = vec![source.to_string_lossy().to_string()];
        let opts: Vec<String> = Vec::new();

        let first = resolve_compile_key(&cache, "demo", "2021", &sources, &opts, "debug")?;
        assert_eq!(first.source, CompileKeySource::Content);
        let meta_path = cache.meta_path(
            "demo",
            &metadata_fingerprint("demo", "2021", &sources, &opts, "debug").unwrap(),
        );
        assert!(meta_path.is_file());
        let meta = fs::read_to_string(&meta_path)?;
        assert!(meta.contains("mtime_ns="));
        assert!(meta.contains("size="));
        assert!(meta.contains(&format!("hash={}", first.hash)));

        // The metadata fingerprint is enough for a fast hit; the artifact is
        // not consulted while resolving the key.
        let second = resolve_compile_key(&cache, "demo", "2021", &sources, &opts, "debug")?;
        assert_eq!(second.source, CompileKeySource::Metadata);
        assert_eq!(second.hash, first.hash);

        // Flag changes invalidate the fingerprint.
        let third = resolve_compile_key(
            &cache,
            "demo",
            "2021",
            &sources,
            &["-C".to_string(), "opt-level=2".to_string()],
            "debug",
        )?;
        assert_eq!(third.source, CompileKeySource::Content);
        assert_ne!(third.hash, first.hash);

        // Content/metadata changes invalidate the fingerprint too.
        thread::sleep(Duration::from_millis(5));
        fs::write(&source, "pub fn value() -> u32 { 2 }\n")?;
        let fourth = resolve_compile_key(&cache, "demo", "2021", &sources, &opts, "debug")?;
        assert_eq!(fourth.source, CompileKeySource::Content);
        assert_ne!(fourth.hash, first.hash);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn missing_source_skips_metadata_fingerprint() {
        let sources = vec!["definitely-missing-source.rs".to_string()];
        assert!(metadata_fingerprint("demo", "2021", &sources, &[], "debug").is_none());
    }

    #[test]
    fn cache_store_and_restore_roundtrip() -> Result<()> {
        let dir = test_cache_dir("roundtrip");
        let cache = Cache::new_in(dir.clone())?;
        let built = dir.join("libmy_utils.rlib");
        fs::write(&built, b"fake-rlib-content")?;
        fs::write(built.with_extension("rmeta"), b"fake-rmeta-content")?;

        assert!(cache.store_library("my_utils", "abc123", &built)?);
        assert!(!cache.store_library("my_utils", "abc123", &built)?); // already cached

        let output = dir.join("restored.rlib");
        assert!(cache.restore_library("my_utils", "abc123", &output)?);
        assert_eq!(fs::read(&output)?, b"fake-rlib-content");
        assert_eq!(
            fs::read(output.with_extension("rmeta"))?,
            b"fake-rmeta-content"
        );

        assert!(!cache.restore_library("my_utils", "missing", &output)?);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn cache_key_structure() -> Result<()> {
        let dir = test_cache_dir("key");
        let cache = Cache::new_in(dir.clone())?;
        let expected = cache.cache_path("my_utils", "deadbeef");
        assert_eq!(expected, cache.libs_dir().join("my_utils-deadbeef.rlib"));
        assert_eq!(
            cache.meta_path("my_utils", "deadbeef"),
            cache.meta_dir().join("my_utils-deadbeef.meta")
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn clean_cache_wipes_directory() -> Result<()> {
        let dir = test_cache_dir("clean");
        let cache = Cache::new_in(dir.clone())?;
        let libs = cache.libs_dir();
        let meta = cache.meta_dir();
        fs::create_dir_all(&libs)?;
        fs::create_dir_all(&meta)?;
        fs::write(libs.join("my_utils-abc.rlib"), b"cached")?;
        fs::write(meta.join("my_utils-abc.meta"), b"hash")?;
        assert!(libs.join("my_utils-abc.rlib").exists());

        cache.clean()?;
        assert!(!libs.join("my_utils-abc.rlib").exists());
        assert!(!meta.join("my_utils-abc.meta").exists());
        assert!(cache.dir.exists()); // cache dir itself is recreated empty

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
