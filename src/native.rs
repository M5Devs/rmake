//! Native C fast-path micro-kernels.
//!
//! `c_src/` holds three small C kernels that sit on RMake's hottest syscall
//! paths:
//!
//! * `fast_launcher.c` - `posix_spawn(3)` with `POSIX_SPAWN_USEVFORK`.
//! * `fast_io.c` - `mmap(2)` zero-copy reads plus a 64-bit block hash.
//! * `fast_fs.c` - `getdents64(2)` batch directory traversal.
//!
//! They are archived into `librmake_c.a` and linked into the binary by
//! `bootstrap.sh`, `bootstrap.py`, and RMake's own `RMakefile`. On Windows the
//! module exposes the same API implemented with `std`, so builds never need a
//! C toolchain.

use crate::error::Result;

/// Captured output and exit status of a child process.
pub struct SpawnOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Kind of a directory entry reported by [`list_dir`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Unknown,
    File,
    Directory,
    Symlink,
    Other,
}

/// A directory entry name and type, resolved without a `stat(2)` call.
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
}

#[cfg(unix)]
mod imp {
    use super::{DirEntry, EntryKind, Result, SpawnOutput};
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int};
    use std::ptr;

    /// Mirrors `rmake_dir_entry` in `c_src/fast_fs.c`.
    #[repr(C)]
    struct RawDirEntry {
        name: [c_char; 256],
        kind: u8,
        _pad: [u8; 7],
    }

    extern "C" {
        fn rmake_posix_spawn(
            path: *const c_char,
            argv: *const *const c_char,
            envp: *const *const c_char,
            exit_code: *mut c_int,
        ) -> c_int;
        fn rmake_posix_spawn_capture(
            path: *const c_char,
            argv: *const *const c_char,
            envp: *const *const c_char,
            out_stdout: *mut *mut c_char,
            out_stdout_len: *mut usize,
            out_stderr: *mut *mut c_char,
            out_stderr_len: *mut usize,
            exit_code: *mut c_int,
        ) -> c_int;
        fn rmake_free_buffer(ptr: *mut c_char, len: usize);
        fn rmake_mmap_file(
            path: *const c_char,
            out_ptr: *mut *const c_char,
            out_len: *mut usize,
        ) -> c_int;
        fn rmake_munmap_file(ptr: *const c_char, len: usize);
        fn rmake_fast_hash(data: *const c_char, len: usize) -> u64;
        fn rmake_list_dir(
            path: *const c_char,
            out_entries: *mut *mut RawDirEntry,
            out_count: *mut usize,
        ) -> c_int;
        fn rmake_free_dir_entries(entries: *mut RawDirEntry);
    }

    fn os_error(code: c_int) -> std::io::Error {
        std::io::Error::from_raw_os_error(-code)
    }

    fn to_cstring(value: &str) -> Result<CString> {
        CString::new(value)
            .map_err(|_| anyhow!("value contains an interior NUL byte: {value:?}"))
    }

    /// Owns the `CString` buffers backing a `char *const argv[]`.
    struct CArgs {
        _owned: Vec<CString>,
        ptrs: Vec<*const c_char>,
    }

    impl CArgs {
        fn new(program: &str, args: &[String]) -> Result<Self> {
            let mut owned = Vec::with_capacity(args.len() + 1);
            owned.push(to_cstring(program)?);
            for arg in args {
                owned.push(to_cstring(arg)?);
            }
            let mut ptrs: Vec<*const c_char> =
                owned.iter().map(|value| value.as_ptr()).collect();
            ptrs.push(ptr::null());
            Ok(CArgs {
                _owned: owned,
                ptrs,
            })
        }
    }

    /// Owns the `KEY=VALUE` override list handed to the C kernel, which merges
    /// it over the inherited environment so `Command::env` semantics hold
    /// without copying `environ` through Rust strings.
    struct CEnv {
        _owned: Vec<CString>,
        ptrs: Vec<*const c_char>,
    }

    impl CEnv {
        fn new(overrides: &[(String, String)]) -> Result<Option<Self>> {
            if overrides.is_empty() {
                return Ok(None);
            }
            let mut owned = Vec::with_capacity(overrides.len());
            for (key, value) in overrides {
                owned.push(to_cstring(&format!("{key}={value}"))?);
            }
            let mut ptrs: Vec<*const c_char> =
                owned.iter().map(|value| value.as_ptr()).collect();
            ptrs.push(ptr::null());
            Ok(Some(CEnv {
                _owned: owned,
                ptrs,
            }))
        }
    }

    fn env_pointer(env: &Option<CEnv>) -> *const *const c_char {
        env.as_ref().map_or(ptr::null(), |env| env.ptrs.as_ptr())
    }

    /// Spawn `program` with inherited stdio and return its exit code.
    pub fn spawn(
        program: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<i32> {
        let program_c = to_cstring(program)?;
        let argv = CArgs::new(program, args)?;
        let env = CEnv::new(envs)?;
        let mut code: c_int = 0;
        let rc = unsafe {
            rmake_posix_spawn(
                program_c.as_ptr(),
                argv.ptrs.as_ptr(),
                env_pointer(&env),
                &mut code,
            )
        };
        if rc < 0 {
            return Err(anyhow!("failed to spawn '{program}': {}", os_error(rc)));
        }
        Ok(code)
    }

    /// Spawn `program` with piped stdout/stderr and return the captured output.
    pub fn spawn_capture(
        program: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<SpawnOutput> {
        let program_c = to_cstring(program)?;
        let argv = CArgs::new(program, args)?;
        let env = CEnv::new(envs)?;
        let mut out_ptr: *mut c_char = ptr::null_mut();
        let mut out_len: usize = 0;
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let mut err_len: usize = 0;
        let mut code: c_int = 0;
        let rc = unsafe {
            rmake_posix_spawn_capture(
                program_c.as_ptr(),
                argv.ptrs.as_ptr(),
                env_pointer(&env),
                &mut out_ptr,
                &mut out_len,
                &mut err_ptr,
                &mut err_len,
                &mut code,
            )
        };
        if rc < 0 {
            return Err(anyhow!("failed to spawn '{program}': {}", os_error(rc)));
        }
        let stdout = take_buffer(out_ptr, out_len);
        let stderr = take_buffer(err_ptr, err_len);
        Ok(SpawnOutput {
            code,
            stdout,
            stderr,
        })
    }

    fn take_buffer(ptr: *mut c_char, len: usize) -> Vec<u8> {
        if ptr.is_null() {
            return Vec::new();
        }
        let data = if len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }.to_vec()
        };
        unsafe { rmake_free_buffer(ptr, len) };
        data
    }

    /// A read-only memory mapping of a file.
    pub struct MappedFile {
        ptr: *const c_char,
        len: usize,
    }

    impl MappedFile {
        pub fn as_slice(&self) -> &[u8] {
            if self.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
            }
        }

        pub fn len(&self) -> usize {
            self.len
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            unsafe { rmake_munmap_file(self.ptr, self.len) };
        }
    }

    impl std::ops::Deref for MappedFile {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            self.as_slice()
        }
    }

    /// Map `path` read-only. The mapping is released when the value drops.
    pub fn mmap_file(path: &str) -> Result<MappedFile> {
        let path_c = to_cstring(path)?;
        let mut ptr: *const c_char = ptr::null();
        let mut len: usize = 0;
        let rc = unsafe { rmake_mmap_file(path_c.as_ptr(), &mut ptr, &mut len) };
        if rc < 0 {
            return Err(anyhow!("failed to map '{path}': {}", os_error(rc)));
        }
        Ok(MappedFile { ptr, len })
    }

    /// 64-bit XXH64 block hash of `data`.
    pub fn fast_hash(data: &[u8]) -> u64 {
        unsafe { rmake_fast_hash(data.as_ptr() as *const c_char, data.len()) }
    }

    /// Enumerate `path` with one `getdents64` pass per 32 KiB of entries.
    pub fn list_dir(path: &str) -> Result<Vec<DirEntry>> {
        let path_c = to_cstring(path)?;
        let mut raw: *mut RawDirEntry = ptr::null_mut();
        let mut count: usize = 0;
        let rc = unsafe { rmake_list_dir(path_c.as_ptr(), &mut raw, &mut count) };
        if rc < 0 {
            return Err(anyhow!(
                "failed to read directory '{path}': {}",
                os_error(rc)
            ));
        }
        if raw.is_null() || count == 0 {
            if !raw.is_null() {
                unsafe { rmake_free_dir_entries(raw) };
            }
            return Ok(Vec::new());
        }
        let entries = unsafe { std::slice::from_raw_parts(raw, count) }
            .iter()
            .map(|entry| DirEntry {
                name: unsafe { CStr::from_ptr(entry.name.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
                kind: kind_from_raw(entry.kind),
            })
            .collect();
        unsafe { rmake_free_dir_entries(raw) };
        Ok(entries)
    }

    fn kind_from_raw(kind: u8) -> EntryKind {
        match kind {
            1 => EntryKind::File,
            2 => EntryKind::Directory,
            3 => EntryKind::Symlink,
            4 => EntryKind::Other,
            _ => EntryKind::Unknown,
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{DirEntry, EntryKind, Result, SpawnOutput};

    /// A file loaded into memory (Windows fallback for `mmap`).
    pub struct MappedFile {
        data: Vec<u8>,
    }

    impl MappedFile {
        pub fn as_slice(&self) -> &[u8] {
            &self.data
        }

        pub fn len(&self) -> usize {
            self.data.len()
        }
    }

    impl std::ops::Deref for MappedFile {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            self.as_slice()
        }
    }

    pub fn mmap_file(path: &str) -> Result<MappedFile> {
        Ok(MappedFile {
            data: std::fs::read(path)?,
        })
    }

    pub fn fast_hash(data: &[u8]) -> u64 {
        xxh64(data)
    }

    pub fn spawn(program: &str, args: &[String], envs: &[(String, String)]) -> Result<i32> {
        let mut command = std::process::Command::new(program);
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        let status = command.status()?;
        Ok(status.code().unwrap_or(-1))
    }

    pub fn spawn_capture(
        program: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<SpawnOutput> {
        let mut command = std::process::Command::new(program);
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command.output()?;
        Ok(SpawnOutput {
            code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    pub fn list_dir(path: &str) -> Result<Vec<DirEntry>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let kind = if file_type.is_file() {
                EntryKind::File
            } else if file_type.is_dir() {
                EntryKind::Directory
            } else if file_type.is_symlink() {
                EntryKind::Symlink
            } else {
                EntryKind::Other
            };
            entries.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                kind,
            });
        }
        Ok(entries)
    }

    /// XXH64 with a zero seed, matching `c_src/fast_io.c` byte for byte so
    /// cache keys are identical on every host.
    fn xxh64(data: &[u8]) -> u64 {
        const P1: u64 = 11400714785074694791;
        const P2: u64 = 14029467366897019727;
        const P3: u64 = 1609587929392839161;
        const P4: u64 = 9650029242287828579;
        const P5: u64 = 2870177450012600261;

        fn round(acc: u64, input: u64) -> u64 {
            acc.wrapping_add(input.wrapping_mul(P2))
                .rotate_left(31)
                .wrapping_mul(P1)
        }
        fn merge(acc: u64, value: u64) -> u64 {
            (acc ^ round(0, value))
                .wrapping_mul(P1)
                .wrapping_add(P4)
        }
        fn read64(data: &[u8], offset: usize) -> u64 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&data[offset..offset + 8]);
            u64::from_le_bytes(bytes)
        }
        fn read32(data: &[u8], offset: usize) -> u32 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(&data[offset..offset + 4]);
            u32::from_le_bytes(bytes)
        }

        let len = data.len();
        let mut cursor = 0usize;
        let mut hash = if len >= 32 {
            let mut v1 = P1.wrapping_add(P2);
            let mut v2 = P2;
            let mut v3 = 0u64;
            let mut v4 = 0u64.wrapping_sub(P1);
            while cursor + 32 <= len {
                v1 = round(v1, read64(data, cursor));
                v2 = round(v2, read64(data, cursor + 8));
                v3 = round(v3, read64(data, cursor + 16));
                v4 = round(v4, read64(data, cursor + 24));
                cursor += 32;
            }
            let mut hash = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18));
            hash = merge(hash, v1);
            hash = merge(hash, v2);
            hash = merge(hash, v3);
            merge(hash, v4)
        } else {
            P5
        };

        hash = hash.wrapping_add(len as u64);

        while cursor + 8 <= len {
            hash ^= round(0, read64(data, cursor));
            hash = hash
                .rotate_left(27)
                .wrapping_mul(P1)
                .wrapping_add(P4);
            cursor += 8;
        }
        if cursor + 4 <= len {
            hash ^= u64::from(read32(data, cursor)).wrapping_mul(P1);
            hash = hash
                .rotate_left(23)
                .wrapping_mul(P2)
                .wrapping_add(P3);
            cursor += 4;
        }
        while cursor < len {
            hash ^= u64::from(data[cursor]).wrapping_mul(P5);
            hash = hash.rotate_left(11).wrapping_mul(P1);
            cursor += 1;
        }

        hash ^= hash >> 33;
        hash = hash.wrapping_mul(P2);
        hash ^= hash >> 29;
        hash = hash.wrapping_mul(P3);
        hash ^= hash >> 32;
        hash
    }
}

pub use imp::{fast_hash, list_dir, mmap_file, spawn, spawn_capture, MappedFile};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rmake-native-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fast_hash_matches_known_xxh64_vectors() {
        assert_eq!(fast_hash(b""), 0xef46_db37_51d8_e999);
        assert_eq!(fast_hash(b"a"), 0xd24e_c4f1_a98c_6e5b);
        assert_eq!(fast_hash(b"abc"), 0x44bc_2cf5_ad77_0999);
        assert_eq!(
            fast_hash(b"Nobody inspects the spammish repetition"),
            0xfbce_a83c_8a37_8bf1
        );
    }

    #[test]
    fn fast_hash_detects_single_byte_changes() {
        let mut data = vec![0u8; 4096];
        let baseline = fast_hash(&data);
        data[4095] = 1;
        assert_ne!(fast_hash(&data), baseline);
        data[4095] = 0;
        assert_eq!(fast_hash(&data), baseline);
    }

    #[test]
    fn mmap_reads_file_contents() {
        let dir = test_dir("mmap");
        let path = dir.join("payload.bin");
        let payload: Vec<u8> = (0..100_000u32).map(|value| value as u8).collect();
        fs::write(&path, &payload).unwrap();

        let mapped = mmap_file(path.to_str().unwrap()).unwrap();
        assert_eq!(mapped.len(), payload.len());
        assert_eq!(mapped.as_slice(), payload.as_slice());
        assert_eq!(fast_hash(&mapped), fast_hash(&payload));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mmap_empty_file() {
        let dir = test_dir("mmap-empty");
        let path = dir.join("empty.bin");
        fs::write(&path, b"").unwrap();
        let mapped = mmap_file(path.to_str().unwrap()).unwrap();
        assert_eq!(mapped.len(), 0);
        assert!(mapped.as_slice().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mmap_missing_file_errors() {
        assert!(mmap_file("/definitely/not/a/real/rmake/file").is_err());
    }

    #[test]
    fn list_dir_reports_names_and_kinds() {
        let dir = test_dir("list-dir");
        fs::write(dir.join("alpha.txt"), b"a").unwrap();
        fs::write(dir.join("beta.rs"), b"b").unwrap();
        fs::create_dir(dir.join("nested")).unwrap();

        let mut entries = list_dir(dir.to_str().unwrap()).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "alpha.txt");
        assert_eq!(entries[1].name, "beta.rs");
        assert_eq!(entries[2].name, "nested");
        for entry in &entries {
            let expected = if entry.name == "nested" {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            let actual = if entry.kind == EntryKind::Unknown {
                let metadata = fs::metadata(dir.join(&entry.name)).unwrap();
                if metadata.is_dir() {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                }
            } else {
                entry.kind
            };
            assert_eq!(actual, expected);
        }
        assert!(entries.iter().all(|entry| entry.name != ".."));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_dir_missing_directory_errors() {
        assert!(list_dir("/definitely/not/a/real/rmake/dir").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn spawn_captures_stdout_stderr_and_exit_code() {
        let output = spawn_capture(
            "/bin/sh",
            &[
                "-c".to_string(),
                "printf out; printf err >&2; exit 3".to_string(),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(output.code, 3);
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
    }

    #[cfg(unix)]
    #[test]
    fn spawn_forwards_arguments() {
        let output = spawn_capture(
            "/bin/sh",
            &[
                "-c".to_string(),
                "printf '%s|%s' \"$1\" \"$2\"".to_string(),
                "sh".to_string(),
                "alpha".to_string(),
                "beta".to_string(),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, b"alpha|beta");
    }

    #[cfg(unix)]
    #[test]
    fn spawn_forwards_environment_overrides() {
        let output = spawn_capture(
            "/bin/sh",
            &["-c".to_string(), "printf '%s' \"$RMAKE_NATIVE_TEST\"".to_string()],
            &[("RMAKE_NATIVE_TEST".to_string(), "fast-path".to_string())],
        )
        .unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, b"fast-path");
    }

    #[cfg(unix)]
    #[test]
    fn spawn_keeps_inherited_environment_alongside_overrides() {
        std::env::set_var("RMAKE_NATIVE_INHERITED", "kept");
        let output = spawn_capture(
            "/bin/sh",
            &[
                "-c".to_string(),
                "printf '%s/%s' \"$RMAKE_NATIVE_INHERITED\" \"$RMAKE_NATIVE_TEST\"".to_string(),
            ],
            &[("RMAKE_NATIVE_TEST".to_string(), "fast-path".to_string())],
        )
        .unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, b"kept/fast-path");
    }

    #[cfg(unix)]
    #[test]
    fn spawn_returns_child_exit_code() {
        assert_eq!(
            spawn("/bin/sh", &["-c".to_string(), "exit 7".to_string()], &[]).unwrap(),
            7
        );
    }

    #[cfg(unix)]
    #[test]
    fn spawn_resolves_programs_through_path() {
        assert_eq!(
            spawn("sh", &["-c".to_string(), "exit 0".to_string()], &[]).unwrap(),
            0
        );
    }

    #[test]
    fn spawn_missing_program_errors() {
        assert!(spawn("/definitely/not/a/real/rmake/binary", &[], &[]).is_err());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "benchmark: run ./rmake-tests bench_native_fast_paths --ignored --nocapture"]
    fn bench_native_fast_paths() {
        use std::time::{Duration, Instant};

        fn rate(bytes: u64, elapsed: Duration) -> f64 {
            let seconds = elapsed.as_secs_f64();
            if seconds == 0.0 {
                0.0
            } else {
                bytes as f64 / seconds / (1024.0 * 1024.0)
            }
        }

        // --- process spawn latency -------------------------------------
        let spawn_iters = 40u32;
        for _ in 0..5 {
            spawn("/bin/true", &[], &[]).unwrap();
            std::process::Command::new("/bin/true").status().unwrap();
        }
        let start = Instant::now();
        for _ in 0..spawn_iters {
            spawn("/bin/true", &[], &[]).unwrap();
        }
        let native_spawn = start.elapsed() / spawn_iters;
        let start = Instant::now();
        for _ in 0..spawn_iters {
            std::process::Command::new("/bin/true").status().unwrap();
        }
        let std_spawn = start.elapsed() / spawn_iters;
        println!(
            "spawn          posix_spawnp {:>9.1} us/op | std::process {:>9.1} us/op | {:.2}x",
            native_spawn.as_secs_f64() * 1e6,
            std_spawn.as_secs_f64() * 1e6,
            std_spawn.as_secs_f64() / native_spawn.as_secs_f64(),
        );

        let start = Instant::now();
        for _ in 0..spawn_iters {
            let _ = spawn_capture("/bin/true", &[], &[]).unwrap();
        }
        let native_capture = start.elapsed() / spawn_iters;
        let start = Instant::now();
        for _ in 0..spawn_iters {
            let _ = std::process::Command::new("/bin/true").output().unwrap();
        }
        let std_capture = start.elapsed() / spawn_iters;
        println!(
            "spawn+capture  posix_spawnp {:>9.1} us/op | std::process {:>9.1} us/op | {:.2}x",
            native_capture.as_secs_f64() * 1e6,
            std_capture.as_secs_f64() * 1e6,
            std_capture.as_secs_f64() / native_capture.as_secs_f64(),
        );

        // `fork` copies page tables in proportion to the mapping; `vfork` does
        // not, so the gap widens once the parent holds a large heap.
        let ballast = vec![0xA5u8; 512 * 1024 * 1024];
        let heap_iters = 20u32;
        let start = Instant::now();
        for _ in 0..heap_iters {
            spawn("/bin/true", &[], &[]).unwrap();
        }
        let native_heap = start.elapsed() / heap_iters;
        let start = Instant::now();
        for _ in 0..heap_iters {
            std::process::Command::new("/bin/true").status().unwrap();
        }
        let std_heap = start.elapsed() / heap_iters;
        println!(
            "spawn 512 MiB  posix_spawnp {:>9.1} us/op | std::process {:>9.1} us/op | {:.2}x",
            native_heap.as_secs_f64() * 1e6,
            std_heap.as_secs_f64() * 1e6,
            std_heap.as_secs_f64() / native_heap.as_secs_f64(),
        );
        drop(ballast);

        // --- cache fingerprint: mmap + XXH64 vs read + SHA-256 ---------
        let dir = test_dir("bench");
        for (label, size, iters) in [
            ("1 KiB", 1024usize, 200u32),
            ("64 KiB", 64 * 1024, 200),
            ("1 MiB", 1024 * 1024, 100),
            ("8 MiB", 8 * 1024 * 1024, 20),
        ] {
            let path = dir.join(format!("blob-{size}.bin"));
            let payload: Vec<u8> = (0..size).map(|index| (index * 31) as u8).collect();
            fs::write(&path, &payload).unwrap();
            let path_str = path.to_string_lossy().to_string();

            for _ in 0..3 {
                let _ = fs::read(&path).map(|data| crate::hash::sha256_hex(&data));
                let mapped = mmap_file(&path_str).unwrap();
                let _ = fast_hash(&mapped);
            }

            let start = Instant::now();
            for _ in 0..iters {
                let data = fs::read(&path).unwrap();
                let _ = crate::hash::sha256_hex(&data);
            }
            let std_hash = start.elapsed() / iters;

            let start = Instant::now();
            for _ in 0..iters {
                let mapped = mmap_file(&path_str).unwrap();
                let _ = fast_hash(&mapped);
            }
            let native_hash = start.elapsed() / iters;

            println!(
                "hash {label:<9} mmap+xxh64  {:>9.2} us ({:>7.0} MiB/s) | read+sha256 {:>9.2} us ({:>7.0} MiB/s) | {:.1}x",
                native_hash.as_secs_f64() * 1e6,
                rate(size as u64, native_hash),
                std_hash.as_secs_f64() * 1e6,
                rate(size as u64, std_hash),
                std_hash.as_secs_f64() / native_hash.as_secs_f64(),
            );
        }

        // --- directory traversal: getdents64 vs read_dir + stat --------
        let entries_dir = dir.join("entries");
        fs::create_dir_all(&entries_dir).unwrap();
        for index in 0..5000 {
            fs::write(entries_dir.join(format!("file-{index:05}.rs")), b"x").unwrap();
        }
        let entries_str = entries_dir.to_string_lossy().to_string();
        for _ in 0..2 {
            let _ = list_dir(&entries_str).unwrap();
            let _ = fs::read_dir(&entries_dir).map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().is_file())
                    .count()
            });
        }
        let start = Instant::now();
        let native_count = list_dir(&entries_str).unwrap().len();
        let native_dir = start.elapsed();
        let start = Instant::now();
        let std_count = fs::read_dir(&entries_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .count();
        let std_dir = start.elapsed();
        assert_eq!(native_count, std_count);
        println!(
            "dir 5000       getdents64   {:>9.2} us | read_dir+stat {:>9.2} us | {:.1}x",
            native_dir.as_secs_f64() * 1e6,
            std_dir.as_secs_f64() * 1e6,
            std_dir.as_secs_f64() / native_dir.as_secs_f64(),
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn spawn_capture_handles_output_larger_than_pipe_buffer() {
        let output = spawn_capture(
            "/bin/sh",
            &[
                "-c".to_string(),
                "head -c 300000 /dev/zero | tr '\\0' 'x'".to_string(),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout.len(), 300_000);
        assert!(output.stdout.iter().all(|byte| *byte == b'x'));
    }
}
