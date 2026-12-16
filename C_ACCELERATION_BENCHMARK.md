# RMake 1.1.0: Native C Fast-Paths

RMake 1.1.0 moves the three hottest kernel interactions out of Rust and into
small C files under `c_src/`, compiled with the system C compiler and linked
into the `rmake` binary through an `extern "C"` layer (`src/native.rs`). This
document records what those kernels replace, how much faster they are in
isolation, and what the difference looks like on a real 300-crate project
(Ruffle's WebAssembly player).

Everything here is reproducible with the system `cc`/`ar` and the tools already
required by RMake; no crates were added.

## The kernels

| File | Entry points | Replaces | Windows |
|------|--------------|----------|---------|
| `c_src/fast_launcher.c` | `rmake_posix_spawn`, `rmake_posix_spawn_capture` | `std::process::Command` for `ninja` and pre-flight `rustc` | `std::process` fallback |
| `c_src/fast_io.c` | `rmake_mmap_file`, `rmake_munmap_file`, `rmake_fast_hash` (XXH64) | `fs::read` + SHA-256 over the whole file | `std::fs` fallback |
| `c_src/fast_fs.c` | `rmake_list_dir` (`getdents64`) | `read_dir` + `stat` per entry | `std::fs` fallback |

The launcher resets signal dispositions, clears the signal mask, and passes
`POSIX_SPAWN_USEVFORK` so the child shares the parent's address space until
`exec`. Environment overrides are merged over `environ` inside the C kernel, so
`Command::env` semantics are preserved without copying the environment through
Rust strings.

The hashing kernel maps the file read-only and runs a 64-bit XXH64 pass over the
mapping. Cache lookups use it as the fast fingerprint; SHA-256 still runs when
the fast digest hits, so a hit is confirmed byte-for-byte instead of assumed.

The directory kernel fills a 32 KiB buffer with `getdents64` and classifies each
entry from `d_type`, so a 5,000-entry scan costs one syscall per buffer instead
of two syscalls per entry.

## Micro-benchmarks

Measured with the ignored `bench_native_fast_paths` test (release build, 4 vCPU
Linux container, warm page cache). Each row runs the C fast path and the Rust
`std` equivalent over the same workload:

```bash
rustc --test --edition 2021 -O src/main.rs -o /tmp/rmake_bench_tests -L . -l static=rmake_c
/tmp/rmake_bench_tests --ignored --nocapture bench_native_fast_paths
```

| Operation | C fast path | `std` | Ratio |
|-----------|-------------|-------|-------|
| Spawn `/bin/true` | 614 µs/op | 608 µs/op | 0.99x |
| Spawn + capture output | 720 µs/op | 724 µs/op | 1.01x |
| Spawn with a 512 MiB heap | 605 µs/op | 571 µs/op | 0.94x |
| Hash 1 KiB | 18.5 µs (53 MiB/s) | 20.4 µs (48 MiB/s) | 1.1x |
| Hash 64 KiB | 26.3 µs (2,378 MiB/s) | 309 µs (202 MiB/s) | **11.8x** |
| Hash 1 MiB | 208 µs (4,808 MiB/s) | 4,371 µs (229 MiB/s) | **21.0x** |
| Hash 8 MiB | 1,562 µs (5,123 MiB/s) | 35,453 µs (226 MiB/s) | **22.7x** |
| List 5,000 entries | 2,102 µs | 17,044 µs | **8.1x** |

The spawn rows are a tie on Linux, and that is expected: since Rust 1.62
`std::process::Command` already uses `posix_spawn` for simple invocations, so
both paths pay the same kernel cost and `exec` dominates either way. The C
launcher is still the path RMake takes because it keeps the call allocation-free
and behaves identically on macOS, where `std` still forks. It is not a
performance win on Linux and this document does not claim one.

Hashing is where the gap is real. `fs::read` copies the file into the heap and
SHA-256 is a slow digest; `mmap` plus XXH64 runs at 5 GiB/s on the same data,
22.7x faster on an 8 MiB file. Cache lookups now do that on every build, and
SHA-256 only runs to confirm a hit.

## End-to-end: Ruffle Web player

| Setting | Value |
|---------|-------|
| Project | `ruffle/web` (`ruffle_web` crate, 308 build steps) |
| Target | `wasm32-unknown-unknown` |
| Profile | release |
| Cargo command | `cargo build -p ruffle_web --release --target wasm32-unknown-unknown` |
| RMake command | `rmake build --release --target wasm32-unknown-unknown` |
| Machine | 4 vCPU Linux container, warm page cache |
| Rust / Cargo | 1.100.1 |
| Ninja | 1.12.1 |
| Java | OpenJDK 21 (required by `ruffle_core`'s build script) |

Both builds started from an empty `target/` (Cargo) or an empty artifact cache
plus no `build.ninja` (RMake). The RMake invocation also runs `wasm-bindgen`;
Cargo's does not, so the wasm-bindgen time is reported separately.

### Cold build

| Metric | Cargo 1.100.1 | RMake 1.1.0 | Delta |
|--------|---------------|-------------|-------|
| Wall clock | 166.80 s | **166.33 s** | 0.3% faster |
| User CPU | 512.08 s | **488.40 s** | 4.6% less |
| System CPU | 45.55 s | **39.31 s** | 13.7% less |
| Peak RSS | **1,757,880 KiB** | 2,435,800 KiB | 39% higher |
| Raw module | 18,093,397 B | **17,730,718 B** | 2.0% smaller |
| wasm-bindgen module | 15,947,622 B | **15,575,497 B** | 2.3% smaller |
| wasm-bindgen step | 3.04 s (separate) | included | — |

Cargo's wall clock excludes wasm-bindgen; adding it gives 169.84 s, so RMake
finishes the same pipeline 2.1% sooner while spending 4.6% less CPU. RMake's
peak RSS is higher because Ninja keeps more `rustc` processes in flight.

### No-op build

| Tool | Wall clock (3 runs) |
|------|---------------------|
| Cargo 1.100.1 | 0.31 s |
| RMake 1.1.0 | **0.12 s** |

RMake is 2.6x faster on a build with nothing to do: it regenerates `build.ninja`
from the RMakefile, then Ninja reports `ninja: no work to do.` without touching
a single artifact.

### Incremental builds

| Change | Cargo 1.100.1 | RMake 1.1.0 | Delta |
|--------|---------------|-------------|-------|
| Edit `web/src/lib.rs` (2-3 runs) | 5.42-5.64 s | **4.02-4.21 s** | ~24% faster |
| Edit `core/src/lib.rs` (2 runs) | 44.65-45.05 s | **44.15-44.59 s** | ~1% faster |

The leaf edit rebuilds the `cdylib`, links the module, and re-runs wasm-bindgen.
RMake wins there because its DAG has no fingerprint sweep and it reuses the
compiled dependencies directly. The deep edit recompiles `ruffle_core` and every
dependent crate; both tools are bound by `rustc` and the gap closes.

## Fixes found while benchmarking

Two issues surfaced only when the numbers were compared, and both are fixed in
1.1.0:

- **`wasm-bindgen` re-ran on every build.** Refreshing the `cdylib` timestamp
  after a build left it newer than the wasm-bindgen outputs, so the step looked
  permanently dirty and a no-op build cost 3.1 s. The outputs are now refreshed
  after the artifact they consume, and a no-op build is 0.12 s.
- **Output timestamps drifted into the future.** Each of the ~1,200 artifacts
  touched after a build advanced the clock by 1 ms, so an edit saved within
  ~1.2 s of a build was masked by a newer artifact and skipped. The step is now
  1 µs, which keeps the whole sequence within a millisecond of `now` while
  preserving the dependency order Ninja relies on.

## Known limitation

RMake tracks the sources declared for a target. For Rust crates that is the
crate root (`src/lib.rs`), so editing a *module* file inside a crate (for
example `core/src/avm2/globals.rs`) does not, by itself, mark the crate dirty.
Cargo catches that through rustc's dep-info files. The benchmarks above edit
crate roots, which both tools track. Emitting dep-info for `rustc` edges is the
natural next step for the generator.

## Reproducing

```bash
# Build RMake with the C kernels (see README)
./bootstrap.sh

# Micro-benchmarks
rustc --test --edition 2021 -O src/main.rs -o /tmp/rmake_bench_tests -L . -l static=rmake_c
/tmp/rmake_bench_tests --ignored --nocapture bench_native_fast_paths

# Ruffle web player
git clone https://github.com/ruffle-rs/ruffle /tmp/ruffle
cd /tmp/ruffle && cargo fetch
cd web && /path/to/rmake from-cargo --force     # writes web/RMakefile
/path/to/rmake build --release --target wasm32-unknown-unknown

# Baseline
cd /tmp/ruffle && rm -rf target
/usr/bin/time -v cargo build -p ruffle_web --release --target wasm32-unknown-unknown
```

`from-cargo` materializes Cargo's build-script output into `build/out_dirs/`.
Keep that directory when resetting a benchmark run: deleting it drops the
generated `playerglobal_*.swf` files that `ruffle_core` includes.

## Caveats

- Timings are single runs on a shared container; expect a few percent of
  variance between runs. The ratios above were stable across repeats.
- The cold-build comparison excludes dependency downloads for both tools.
- `std` already spawns processes through `posix_spawn` on Linux, so the launcher
  is a parity change there, not an acceleration.
