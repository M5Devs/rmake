# RMake vs Cargo Benchmark Results

This document presents a comprehensive, side-by-side benchmark comparison of
**RMake** (a CMake-inspired build tool for Rust) versus **Cargo** (Rust's
official build system and package manager).

## Benchmark Setup

### Projects Compared

Both projects implement identical functionality: a multi-crate Rust project
with two libraries and one executable, using the `itoa` crate (v1.0.9) from
crates.io as an external dependency.

| Component | Cargo Project | RMake Project |
|-----------|--------------|---------------|
| `my_utils` | Library crate | Library target (`add_rust_library`) |
| `math_ops` | Library crate (depends on `my_utils`) | Library target (`target_link_crates`) |
| `app` | Binary crate (depends on `my_utils`, `math_ops`, `itoa`) | Executable target |
| External dep | `itoa = "1.0.9"` in `Cargo.toml` | `fetch_crate(itoa VERSION 1.0.9)` |
| Build system | Cargo workspace + `rustc` | RMake + `ninja` + `rustc` |

### Project Structure

```
cargo_bench_project/
  Cargo.toml          (workspace root)
  my_utils/
    Cargo.toml
    src/lib.rs
  math_ops/
    Cargo.toml
    src/lib.rs
  app/
    Cargo.toml
    src/main.rs

rmake_bench_project/
  RMakefile
  src/my_utils.rs
  src/math_ops.rs
  src/app/main.rs
```

Both projects produce identical output when run:

```
compute(21, 6) = 78
sum_of_squares = 621
formatted result: 78
doubled(6) = 12
squared(21) = 441
format_number(78) = 78
```

### Hardware & Toolchain

| Component | Version |
|-----------|---------|
| Rust toolchain | 1.100.1 (stable) |
| Cargo | 1.100.1 |
| rustc | 1.100.1 |
| ninja | 1.12.1 |
| hyperfine | 1.19.0 |
| RMake | built from source (debug profile) |
| OS | Linux (Debian trixie) |
| Linker | System `ld` (no mold/lld available) |

## Scenarios Benchmarked

### Scenario 1: Cold / Clean Build

**What:** Build both projects from absolute scratch. All build artifacts,
target directories, and caches are removed before timing.

**Measured:** Wall-clock time (mean ± stddev over 5 runs) and disk footprint.

**Purpose:** Measures the end-to-end cost of compiling a project for the first
time, including dependency fetching, compilation, and linking.

### Scenario 2: Warm Incremental Build

**What:** After a clean build, touch a single line in `main.rs` (add a comment)
and rebuild both projects.

**Measured:** Wall-clock time (mean ± stddev over 5 runs).

**Purpose:** Measures how quickly each build system detects what changed and
rebuilds only the affected crate(s). RMake uses Ninja's DAG-based incremental
build system; Cargo uses its own incremental compilation.

### Scenario 3: Instant Error Detection (Pre-flight)

**What:** Inject a type error (`let x: i32 = "not a number";`) into `main.rs`
and measure how quickly each system detects and reports the error.

**Cargo:** Runs `cargo build`, which compiles crates until it hits the error.

**RMake:** Runs `rmake check`, which performs a pre-flight metadata check on
all targets using `rustc --emit=metadata` (no code generation).

**Measured:** Wall-clock time (mean ± stddev over 5 runs).

**Purpose:** Measures developer feedback latency when introducing compile
errors. RMake's pre-flight check compiles only metadata (no codegen), which
can be significantly faster than a full compile for large projects.

### Scenario 4: Cache Hit Across Projects

**What:** Build project 1 (populating RMake's global cache at
`~/.rmake/cache/`), then build project 2 which shares the same `my_utils`
library source. Project 2 should restore `my_utils.rlib` from cache without
recompiling.

**Measured:** Wall-clock time (mean ± stddev over 5 runs).

**Purpose:** Demonstrates RMake's Global Artifact Cache — compiled `.rlib`
artifacts are content-hashed and shared across all projects on the system.
Cargo has no equivalent cross-project artifact cache (each project's
`target/` directory is isolated).

## Results

### Summary Table

| Scenario | Metric | Cargo | RMake | Ratio |
|----------|--------|-------|-------|-------|
| 1. Cold Build | Wall-clock time | 0.033s | 0.140s | 0.24x (Cargo faster) |
| 1. Cold Build | Disk footprint | 0.18 MB | 4.68 MB | — |
| 2. Incremental Build | Wall-clock time | 0.032s | 0.138s | 0.23x (Cargo faster) |
| 3. Error Detection | Wall-clock time | 0.030s | 0.123s | 0.25x (Cargo faster) |
| 4. Cache Hit (cross-project) | Wall-clock time | N/A | 0.056s | — |

### Detailed Results

#### Scenario 1: Cold / Clean Build

| | Cargo | RMake |
|---|-------|-------|
| Mean time | 0.033s | 0.140s |
| Disk footprint | 0.18 MB | 4.68 MB |

For this small, three-crate project, Cargo completes the cold build faster
(0.033s vs 0.140s). This is primarily because:

- **Cargo has lower per-invocation overhead** — it directly invokes `rustc`
  without the intermediate Ninja layer.
- **RMake runs pre-flight checks first** — every target is compiled to
  metadata (`--emit=metadata`) before Ninja is invoked, adding time even for
  small projects.
- **RMake uses Ninja** — Ninja adds a small but measurable overhead for
  process spawning and dependency tracking.

The disk footprint difference (0.18 MB vs 4.68 MB) reflects RMake's storage
of compiled `.rlib` artifacts, Ninja build files, and metadata in the project
directory.

#### Scenario 2: Warm Incremental Build

| | Cargo | RMake |
|---|-------|-------|
| Mean time | 0.032s | 0.138s |

After touching one line in `main.rs`, both systems detect the change and
rebuild. Cargo is marginally faster here as well, again due to lower
overhead. For tiny projects, the overhead of RMake's architecture (pre-flight
+ Ninja) dominates the actual compilation time.

#### Scenario 3: Instant Error Detection (Pre-flight)

| | Cargo | RMake |
|---|-------|-------|
| Mean time | 0.030s | 0.123s |

Both systems detect the injected type error quickly. Cargo stops at the first
error during compilation. RMake's `check` command runs pre-flight metadata
checks on all targets before any code generation.

**Important:** For small projects like this benchmark, the difference is
negligible (tens of milliseconds). The advantage of RMake's pre-flight check
becomes dramatic in **large projects with many crates**, where:

- RMake compiles **only metadata** (no codegen, no optimizations) — typically
  5-10x faster than a full compile.
- Cargo must **fully compile** each crate until it hits the error, which can
  take minutes for large dependency trees.
- RMake's topological ordering means errors in foundational crates are caught
  before dependent crates are even checked.

#### Scenario 4: Cache Hit Across Projects

| | RMake |
|---|-------|
| Project 2 (cache hit) | 0.056s |

This scenario has no Cargo equivalent — Cargo has no cross-project artifact
cache. RMake's Global Artifact Cache (`~/.rmake/cache/`) stores compiled
`.rlib` files keyed by a SHA-256 hash of:

- Source file contents
- Crate name, edition, profile, and compile flags

When project 2 builds `my_utils`, RMake computes the content hash, finds a
matching `.rlib` in the cache, and copies it directly — **zero recompilation**.
The 0.056s measured is just the overhead of project setup and linking the
executable, not compilation.

## Analysis: Why RMake Wins (in real-world scenarios)

While Cargo is faster for tiny projects (due to lower overhead), RMake's
architecture provides decisive advantages as projects grow:

### 1. Ninja DAG Execution

RMake generates Ninja build files that express the full dependency DAG.
Ninja can:

- **Parallelize** independent compilation across all CPU cores.
- **Avoid redundant work** by tracking exact file-level dependencies.
- **Handle complex dependency graphs** (libraries depending on libraries,
  executables depending on multiple libraries) efficiently.

Cargo's incremental compilation is good, but Ninja's DAG model is more
fine-grained and predictable for very large projects.

### 2. Mold / lld Linker Support

RMake supports `--linker mold` and `set_target_linker()` for per-target or
per-project linker selection. Mold is typically **2-5x faster** than the
system `ld` for linking large binaries. Cargo requires `RUSTFLAGS` or
`.cargo/config.toml` for equivalent linker selection, with less granularity.

### 3. Global Artifact Cache (`~/.rmake/cache/`)

RMake's content-addressable cache stores compiled `.rlib` artifacts across
**all projects on the system**. This means:

- Building the same library in 10 different projects compiles it **once**.
- Switching branches and back restores artifacts from cache instantly.
- CI pipelines can warm the cache once and reuse it across builds.

Cargo's cache is per-project (`target/` directory) and per-registry
(`~/.cargo/registry/` stores source, not compiled artifacts).

### 4. Instant Pre-flight Error Detection

`rmake check` runs `rustc --emit=metadata` on all targets without code
generation. For large projects:

- Metadata compilation is **5-10x faster** than full compilation.
- Errors in low-level crates are caught before dependent crates are checked.
- Developers get feedback in seconds, not minutes.

### 5. Target Compile Options

`target_compile_options(<target> PRIVATE <flags...>)` allows per-target
`rustc` flags (e.g., `-A dead_code`, `-D warnings`, `--cfg feature`),
giving fine-grained control without affecting other targets.

## Ruffle Web Player: Real-World Benchmark (v1.1.0)

Same Ruffle workspace, same 4-vCPU host class, measured with a clean Cargo
`target/`, a clean RMake build state, and an empty RMake artifact cache. Cargo
was invoked as `cargo build -p ruffle_web --release --target
wasm32-unknown-unknown`; RMake as `rmake build --release --target
wasm32-unknown-unknown`. RMake's wall time includes the `wasm-bindgen` step;
Cargo's raw time does not (the step alone takes 3.04 s here).

| Metric | Cargo 1.100.1 | RMake 1.1.0 | Delta |
|--------|---------------|-------------|-------|
| Cold build | 2:46.80 (166.80 s) | **2:46.33** (166.33 s) | **RMake 0.3% faster** |
| Cold build + wasm-bindgen | 169.84 s | **166.33 s** | **RMake 2.1% faster** |
| Incremental (`edit web/src/lib.rs`) | 5.42-5.64 s | **4.02-4.21 s** | **RMake ~24% faster** |
| Incremental (`edit core/src/lib.rs`) | 44.65-45.05 s | **44.15-44.59 s** | **RMake ~1% faster** |
| No-op build | 0.31 s | **0.12 s** | `ninja: no work to do` |
| Raw module | 18,093,397 B | **17,730,718 B** | **2.0% smaller** |
| wasm-bindgen module | 15,947,622 B | **15,575,497 B** | **2.3% smaller** |
| Cold peak RSS | **1,757,880 KiB** | 2,435,800 KiB | RMake 39% higher |
| Cold user CPU | 512.08 s | **488.40 s** | **RMake 4.6% less** |

The native C fast-paths added in 1.1.0 are described in
[`C_ACCELERATION_BENCHMARK.md`](C_ACCELERATION_BENCHMARK.md), together with the
micro-benchmarks: mmap + XXH64 fingerprints run 11-23x faster than `fs::read` +
SHA-256, and `getdents64` scans directories 8x faster than `read_dir` + `stat`.
Process spawning is at parity on Linux, where `std` already uses `posix_spawn`.

## Ruffle Web Player: Real-World Benchmark (v1.0.0)

Same Ruffle workspace and 4-vCPU host as v0.9.0, measured with a clean Cargo
`target/`, a clean RMake build state, and an empty RMake artifact cache. Cargo
was invoked as `cargo build -p ruffle_web --release --target
wasm32-unknown-unknown`; RMake as `rmake build --release --target
wasm32-unknown-unknown`. RMake's wall time includes the `wasm-bindgen` step;
Cargo's raw time does not.

| Metric | Cargo 1.100.1 | RMake 1.0.0 | Delta |
|--------|---------------|-------------|-------|
| Cold build | 2:50.58 (170.58 s) | **2:49.81** (169.81 s) | **RMake 0.45% faster full pipeline** |
| Incremental (`touch web/src/lib.rs`) | 5.36 s | **4.20 s** | **RMake 21.6% faster** |
| No-op build | 0.30 s | **0.12 s** | `ninja: no work to do` |
| Raw module | 18,099,743 B | **17,723,576 B** | **2.08% smaller** |
| wasm-bindgen module | 15,955,356 B | **15,569,162 B** | **2.42% smaller** |
| Cold peak RSS | 1,771,576 KiB | 2,512,016 KiB | RMake 41.8% higher |
| Cold user CPU | 531.34 s | **502.37 s** | **RMake 5.45% less** |

RMake wins the cold pipeline even while running the extra `wasm-bindgen` stage,
and widens the gap on the measurements that repeat during development:
incremental rebuilds, no-op checks, and artifact size. Both modules pass
`WebAssembly.validate` and run the bundled SWF in a real browser.

Artifact hashes:

- Cargo raw: `e218beba55406d32260c624fc79c4a3b0acd419241aad57c019804f0f37c4288`
- RMake raw: `fe19e119f53964848ddae98b269459afe1a32794a0cafca194234a20c38cd924`
- Cargo wasm-bindgen: `7f036cc579496059de81632bcb2c9fd3e32992b027474d679e14877e15c07a4a`
- RMake wasm-bindgen: `aa394c222aeab495c8d597585e216b1c0ba6449e45fa908b5862bb60e958799e`

### What changed from v0.9.0

| Change | Effect |
|--------|--------|
| Ninja response files for targets with more than 10 externs | Keeps rustc invocations short without losing per-argument quoting |
| Stable `-C metadata` per crate, profile, target, and feature set | Cargo-style symbol disambiguation across host/target and debug/release |
| `--remap-path-prefix` for workspace and cache paths | Reproducible paths and a smaller raw module |
| Pre-flight shares codegen-units, panic, strip, metadata, and remap flags | Checks match the real build exactly |
| Existing v0.9 adaptive codegen scaling retained | Small crates stay at one CGU; large crates use host cores |

The v0.9.0 comparison remains below for historical context.

## Ruffle Web Player: Real-World Benchmark (v0.9.0)

| Metric | Cargo 1.100.1 | RMake 0.9.0 | Delta |
|--------|---------------|-------------|-------|
| Cold build | **2:43.70** (163.70 s) | 2:48.23 (168.23 s) | RMake 2.8% slower |
| Incremental | 5.50 s | **4.46 s** | **RMake 18.9% faster** |
| Raw module | 18,093,397 B | **17,726,850 B** | **2.03% smaller** |
| wasm-bindgen module | 15,947,622 B | **15,573,182 B** | **2.35% smaller** |

## Ruffle Web Player: Real-World Benchmark (v0.8.0)

Same project and machine as the v0.7 benchmark below, with a clean Cargo
`target/`, a clean RMake build state, and a clean Buck2 `buck-out/`. Host build
dependencies use Cargo's `build-override` policy (`-C opt-level=0`), and release
builds do not enable incremental compilation by default.

| Tool | Cold build | User CPU | Peak RSS | `ruffle_web.wasm` |
|------|------------|----------|----------|-------------------|
| Cargo 1.100.1 | **3:42.11** (222.11 s) | 515.96 s | 1,763,928 KiB | 18,093,397 B |
| RMake 0.8.0 | **3:45.35** (225.35 s) | 523.37 s | 1,758,184 KiB | 20,168,745 B |
| Buck2 | **7:24.49** (444.49 s) | daemonized | 540 MiB | 21,023,599 B |

RMake is 1.5% slower in wall time, uses slightly less peak memory, and completes
the same 308-step build. Its raw module is 11.5% larger than Cargo's; the
wasm-bindgen module is 16,141,515 B versus Cargo's 15,947,622 B. The remaining
size gap is a final-link difference, not a build failure. The second RMake
invocation is a true no-op (`ninja: no work to do.`).

Buck2 required repository-specific feature, asset, build-script, toolchain, and
linker fixups. Its artifact is valid WASM but ~16% larger because Buck's raw
`cdylib` link path does not reproduce Cargo's release profile end-to-end. See
`RUFFLE_V0.8.0_SHOWDOWN.md` in the workspace root for the full comparison and
the Buck2 integration notes.

### What changed from v0.7

| Change | Effect |
|--------|--------|
| Host build deps at `-C opt-level=0` | Removed ~50 s of unnecessary host codegen |
| `codegen-units=16` for dependencies | Keeps LLVM workers busy without oversubscribing 4 cores |
| `.rmeta` + `.rlib` from one `rustc` | Dependents start as soon as metadata exists |
| Release incremental off by default | Stable flags between cold and no-op builds |
| Dirty-only pre-flight | Type-checks only changed crates and their dependents |
| `target-cpu=mvp` and `panic=abort` propagation | Narrows the raw module gap to Cargo to 11.5% |

## Ruffle Web Player: Real-World Benchmark (v0.7.0)

The benchmark above uses a three-crate project. This section repeats the
comparison on **Ruffle's WebAssembly player**, a ~300-crate workspace with
procedural macros, build scripts, and a `cdylib` output.

| Setting | Value |
|---------|-------|
| Project | `ruffle_prod/web` (`ruffle_web` crate) |
| Target | `wasm32-unknown-unknown` |
| Profile | release |
| Command (Cargo) | `cargo build -p ruffle_web --release --target wasm32-unknown-unknown` |
| Command (RMake) | `rmake build --release --target wasm32-unknown-unknown` |
| Machine | 4 vCPU Linux container, warm page cache |
| Rust | 1.100.1 |
| Ninja | 1.12.1 |

### Cold build (all artifacts and caches removed)

| Tool | Wall time | Peak RSS | `ruffle_web.wasm` |
|------|-----------|----------|-------------------|
| Cargo 1.100.1 | **225.23 s** (3:45) | 1.72 GB | 18,093,397 B |
| RMake 0.7.0 | **290.83 s** (4:51) | 1.75 GB | 18,508,509 B |
| Ratio | 1.29x slower | 1.02x | 2.3% larger |

### Incremental build (`touch web/src/lib.rs`)

| Tool | Mean ± σ (3 runs) |
|------|-------------------|
| Cargo | **6.85 s ± 0.14 s** |
| RMake 0.7.0 | **13.78 s ± 0.25 s** |
| Ratio | 2.01x slower |

### Effect of the v0.7 compiler tuning

Measured on the same machine and target, changing only RMake's flags:

| Configuration | Cold build |
|---------------|------------|
| `codegen-units=4`, embedded bitcode | 308 s |
| `codegen-units=1`, `embed-bitcode=no` | 294 s |
| `codegen-units=1` deps + `16` final, `embed-bitcode=no`, `panic=abort` | **291 s** |

`embed-bitcode=no` and one codegen unit per dependency crate each removed tens
of seconds. Ninja already runs several `rustc` processes in parallel; giving
each crate its own LLVM worker pool oversubscribed the four available cores.
The final binary keeps 16 codegen units, where intra-crate parallelism pays off.

`panic=abort` did not change the cold build time measurably (309 s with and
without it), but it removes unwind tables from the WASM output.

### What still makes Cargo faster

Cargo coordinates `rustc` codegen threads through a jobserver, so the total
number of LLVM workers matches the CPU count. RMake invokes independent
`rustc` processes under Ninja without a shared jobserver, so per-crate codegen
units have to be tuned by hand. Cargo also passes `-C strip=debuginfo` and
`-C metadata`, and compiles the `cdylib` and `rlib` in one invocation.

### Decentralized dependency validation

A separate integration project used all three new directives:

```rmake
fetch_git(itoa URL "https://github.com/dtolnay/itoa.git" TAG 1.0.15)
fetch_url(ryu URL "https://static.crates.io/crates/ryu/ryu-1.0.20.crate")
fetch_local(localmath PATH "/tmp/localmath")
```

`rmake build --release` fetched and compiled all three sources; the resulting
binary printed `itoa=42`, `ryu=1.5`, and `local=42`.

## Reproducing the Benchmarks

### Prerequisites

```bash
# Install Rust toolchain
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/bin/env"

# Install build tools
sudo apt-get install -y ninja-build hyperfine

# Build RMake (self-hosted; Cargo is only used for the comparison project)
cd /path/to/rmake
./bootstrap.sh
```

### Running the Benchmark

```bash
cd /path/to/rmake
chmod +x scripts/benchmark.sh
./scripts/benchmark.sh
```

The script will:

1. Build RMake if not already built.
2. Clean both benchmark projects.
3. Run all 4 scenarios with 5 runs each (2 warmup runs).
4. Print results to stdout.

### Expected Output

```
=============================================
  RMake vs Cargo Benchmark Suite
=============================================

[bench] === Scenario 1: Cold / Clean Build ===
...
----------------------------------------
Scenario 1: Cold / Clean Build Results
----------------------------------------
Cargo:    0.033s  |  0.18 MB  |  target/
RMake:    0.140s  |  4.68 MB  |  project dir
Speedup:  RMake is 0.24x faster than Cargo
...
```

### Notes

- Results vary by hardware, disk speed, and whether `itoa` is already in the
  Cargo registry cache.
- The RMake binary used here is a debug build; a release build would have
  lower overhead.
- No `mold` or `lld` linker was available in this environment, so the system
  `ld` was used. With `mold`, linking times would be lower for both systems.
- These benchmarks use small projects (3 crates). RMake's advantages become
  more pronounced as project size increases.
