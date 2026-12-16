<div align="center">

<h1>RMake</h1>

<p><strong>CMake's clarity. Ninja's speed. Rust's safety.</strong></p>

<p>A fast, CMake-inspired build system for Rust with a global artifact cache,<br/>
instant pre-flight checks, native C/C++ interop, and a real Ninja DAG underneath.</p>

<p>
  <a href="https://github.com/M5Devs/rmake/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/M5Devs/rmake/actions/workflows/ci.yml/badge.svg"/></a>
  <a href="https://github.com/M5Devs/rmake/releases"><img alt="Version 1.2.0" src="https://img.shields.io/badge/version-1.2.0-blue.svg"/></a>
  <a href="LICENSE"><img alt="License: LGPL-3.0" src="https://img.shields.io/badge/license-LGPL--3.0-blue.svg"/></a>
  <a href="https://doc.rust-lang.org/edition-guide/rust-2021/index.html"><img alt="Rust edition 2021" src="https://img.shields.io/badge/rust-edition%202021-orange.svg"/></a>
  <a href="bootstrap.sh"><img alt="Self-hosted" src="https://img.shields.io/badge/build-self--hosted-brightgreen.svg"/></a>
  <a href="#testing"><img alt="Tests passing" src="https://img.shields.io/badge/tests-passing-brightgreen.svg"/></a>
  <a href="https://ninja-build.org/"><img alt="Ninja backend" src="https://img.shields.io/badge/backend-ninja-00ADD8.svg"/></a>
</p>

<p>
  <strong>100% self-hosted:</strong> RMake has no Cargo manifest. A zero-dependency
  bootstrap compiles it with <code>rustc</code>, then RMake rebuilds itself from its
  own <code>RMakefile</code>.
</p>

<p>
  <a href="#quickstart">Quickstart</a> ·
  <a href="#why-rmake">Why RMake?</a> ·
  <a href="#feature-comparison">Comparison</a> ·
  <a href="#case-study-flash-in-the-browser">Case study</a> ·
  <a href="#cli-reference">CLI</a>
</p>

</div>

---

## Why RMake?

Cargo is excellent. It is the reason Rust feels productive, and it is still the
right tool for publishing crates. But Cargo was designed as a package manager
first and a build system second, and that shows when a project grows beyond a
single crate:

- **One monolithic build graph.** Every project resolves and rebuilds its own
  copy of the world. Two projects that both use `serde` do not share the compiled
  `serde` artifact, even when the source, flags, and toolchain are identical.
- **No multi-project artifact cache.** CI machines and monorepos pay the same
  compilation cost over and over. Incremental builds help inside one target
  directory, but not across projects.
- **Failures arrive late.** A typo in a leaf crate can surface after a long
  native build, a linker step, or a `build.rs` script has already run.
- **`build.rs` is a trapdoor.** Native C/C++ integration is possible, but it
  means writing a Rust program that shells out to a compiler, teaches Cargo about
  include paths, and hopes the linker agrees.

RMake takes a different route. It is a thin, explicit build orchestrator:

1. **Parse** a small, readable `RMakefile`.
2. **Pre-flight** every target with `rustc --emit=metadata` in dependency layers,
   checking independent targets concurrently so syntax and type errors fail in
   seconds.
3. **Generate** a `build.ninja` DAG with exact inputs, outputs, and flags.
4. **Execute** it with Ninja, the fastest widely used DAG executor.
5. **Cache** compiled rlibs globally by content hash, with an mtime-first fast
   path that skips re-reading unchanged sources.

The result is a build that is easy to read, hard to get wrong, and fast in the
places Cargo is slow.

### Ninja does the scheduling

RMake does not reimplement a scheduler. It emits a precise Ninja graph, and Ninja
handles incremental rebuilds, parallelism, dependency ordering, and restat
semantics. You get Ninja's maturity without writing Ninja by hand.

### Cargo-compatible compiler plumbing

RMake v1.0.0 adopts the low-level pieces Cargo uses to keep large builds
predictable: stable `-C metadata` disambiguators, Cargo-style path remapping,
and Ninja response files for dependency-heavy crates. Pre-flight runs with the
same codegen-units, panic, strip, metadata, and remap flags as the real build,
so a check and a build never disagree about the compiler configuration.

### Pre-flight beats "failed after two hours"

Before Ninja starts, RMake compiles metadata for every target in dependency
order. Targets with no dependency between them are checked in parallel, layer by
layer, while a dependent target waits for its library's metadata. Missing imports,
type mismatches, bad macros, and malformed modules are reported immediately, with
the same diagnostics you expect from `rustc`. Only after every target passes does
the real build begin.

### C and C++ are first-class

No `build.rs` required, no `cc` crate, no shell scripts hidden in a build dependency.
Declare a C library, point at its headers, and link it:

```rmake
project(c_interop_demo EDITION 2021)

add_c_library(c_math SOURCES c_src/math_utils.c)
target_include_directories(c_math PRIVATE include)

add_rust_executable(demo SOURCES src/main.rs)
target_link_crates(demo PRIVATE c_math)
target_link_system_libraries(demo PRIVATE m)
```

RMake compiles the C sources with `gcc`, archives them with `ar`, and passes the
right `-L`, `-l`, and include flags to `rustc`. Both `gcc` and `g++` emit
`-MMD` depfiles, so editing an included `.h`/`.hpp` rebuilds the dependent
objects and re-archives the library.

`target_compile_options` applies to C and C++ libraries too, so a C library can
be built with `-O3 -fPIC` without leaving the build file:

```rmake
add_c_library(rmake_c SOURCES c_src/fast_io.c)
target_compile_options(rmake_c PRIVATE -O3 -fPIC)
```

### Native C fast-paths

The hot loops inside RMake — hashing source files, launching `rustc` and
`ninja`, and scanning directories — live in three small C files under `c_src/`
and are linked into the Rust binary through a thin `extern "C"` layer
(`src/native.rs`):

| Kernel | C entry points | Used by |
|---|---|---|
| `fast_launcher.c` | `rmake_posix_spawn`, `rmake_posix_spawn_capture` | `rmake build` (ninja), preflight (`rustc --emit=metadata`) |
| `fast_io.c` | `rmake_mmap_file`, `rmake_munmap_file`, `rmake_fast_hash` (XXH64) | cache fingerprints |
| `fast_fs.c` | `rmake_list_dir` (`getdents64`) | extern-lib discovery |

Cache lookups `mmap` each source file and hash it with a 64-bit XXH64 kernel at
about 5 GiB/s; SHA-256 only runs when the fast digest hits, so it confirms the
hit instead of scanning every byte on every build. On a 1 MiB source file that
is roughly 22x faster than reading the file into a `Vec` and running SHA-256
over it, and scanning 5,000 directory entries with `getdents64` is about 7.5x
faster than `read_dir` plus one `stat` per entry.

Windows has no POSIX C runtime in this tree, so `src/native.rs` falls back to
`std::process`, `std::fs`, and `std::time` there. Every wrapper keeps the same
signature on all platforms.

### Native `build.rs` execution

Existing crates can keep their build scripts. Declare one target at a time:

```rmake
add_rust_library(my_lib SOURCES src/lib.rs)
target_build_script(my_lib SOURCES build.rs)
```

RMake compiles the script for the **host** with `rustc`, then runs it with the
Cargo environment (`TARGET`, `HOST`, `OUT_DIR`, `OPT_LEVEL`, `PROFILE`,
`CARGO_MANIFEST_DIR`, and `CARGO_FEATURE_*`). `cargo:` directives on stdout are
translated into rustc flags, environment variables, and Ninja dependencies:

- `cargo:rustc-link-lib` → `-l`
- `cargo:rustc-link-search` → `-L`
- `cargo:rustc-cfg` → `--cfg`
- `cargo:rustc-env` → environment for the target's `rustc`
- `cargo:warning` → terminal warning
- `cargo:rerun-if-changed` → Ninja implicit dependency

`RMake.toml` accepts the same idea with `build = "build.rs"` under `[project]`,
`[[bin]]`, or `[[lib]]`. `rmake from-cargo` emits `target_build_script(...)`
automatically when `Cargo.toml` has `package.build` or a `build.rs` file exists.

### Retire a `build.rs`

For the common `cc::Build` chain, convert the imperative script into declarative
directives:

```bash
rmake convert-build-rs                    # print directives for ./build.rs
rmake convert-build-rs --output RMakefile # append to an existing RMakefile
rmake from-cargo --convert-build-rs       # convert Cargo + build.rs in one step
```

The converter recognizes `.file(...)`, `.files([...])`, `.include(...)`,
`.includes([...])`, `.compile(...)`, `.cpp(true)`, and
`cargo:rustc-link-lib` / `cargo:rustc-link-search` prints. It emits
`add_c_library` (or `add_cpp_library`), `target_include_directories`, and
`target_link_crates`. After verification, the original `build.rs` can be retired.

### One command from Cargo

`rmake from-cargo` reads `Cargo.toml`, detects `src/main.rs` / `src/lib.rs`,
translates crates.io dependencies into `fetch_crate(...)`, and writes a
ready-to-run `RMakefile`. Path, git, workspace, and renamed dependencies are
reported as comments so nothing silently disappears.

---

## Feature comparison

| Feature | Cargo | RMake |
|---|---|---|
| Build Backend | Monolithic internal | Ninja (World's fastest DAG) |
| Hardware-Aware Scheduling | Fixed job count | ✅ CPU/RAM detection + DAG clusters |
| Pipelined Metadata | One rustc pass per crate | ✅ `.rmeta` and `.rlib` in one pass |
| Multi-project Global Artifact Cache | ❌ No (Recompiles per project) | ✅ Yes (`~/.rmake/cache/`) |
| Dirty-Only Pre-flight | Full rebuild or no check | ✅ Checks changed crates only |
| Pre-flight Syntax/Type Fast Fail | ❌ No | ✅ Yes (`rustc --emit=metadata`) |
| Native C/C++ FFI without build.rs | ❌ Clunky `build.rs` + `cc` crate | ✅ Native (`add_c_library`, etc.) |
| Cross-Platform Targets | Requires wrappers / Docker | ✅ Built-in (`--target` + host proc-macro split) |
| Instant Migration from Cargo | N/A | ✅ `rmake from-cargo` |

---

## How it works

```mermaid
flowchart LR
    A[RMakefile] --> B[Parser]
    B --> C[Pre-flight<br/>rustc --emit=metadata]
    C --> D[Ninja generator]
    D --> E[build.ninja]
    E --> F[Ninja DAG]
    F --> G[Executables / rlibs / wasm]
    H[(~/.rmake/cache)] <--> F
    I[Cargo.toml] -.->|rmake from-cargo| A
```

RMake is intentionally small. The parser understands a fixed set of directives,
the generator emits deterministic Ninja, and the cache is content-addressed. There
is no plugin system, no hidden build script, and no second resolver. Build
scripts are opt-in and declared with `target_build_script`.

---

## Case study: Flash in the browser

[Ruffle](https://github.com/ruffle-rs/ruffle) contains `swf`, a pure-Rust parser
for the Flash SWF format. We wanted that engine in a browser as WebAssembly, with
canvas graphics and Web Audio, without a JavaScript bundler or `wasm-bindgen`.

The entire build is one `RMakefile`:

```rmake
project(swf_player EDITION 2021)

# Ruffle's pure-Rust SWF engine, vendored from ruffle/swf.
add_rust_library(swf SOURCES vendor/swf/src/lib.rs)
target_link_crates(swf PRIVATE bitflags bitter encoding_rs num_traits num_derive log enum_map simple_asn1)

# WebAssembly cdylib exposing a small C ABI to JavaScript.
add_rust_cdylib(swf_player SOURCES src/lib.rs)
target_link_crates(swf_player PRIVATE swf flate2)
target_compile_options(swf_player PRIVATE -C panic=abort -C opt-level=s)
```

```bash
rmake build --target wasm32-unknown-unknown
# [1/2] RUSTC libswf.rlib
# [2/2] RUSTC swf_player.wasm
```

The result is a ~550 KB stripped `swf_player.wasm` with a direct C ABI:
`alloc`, `dealloc`, `parse_swf`, and getters for extracted bitmaps and audio
payloads. The host page reads WASM memory directly, draws stage shapes and
embedded PNG/JPEG bitmaps on a `<canvas>`, and feeds PCM/MP3 payloads into an
`AudioContext`. Compressed `CWS` files are expanded with `flate2` inside the
cdylib before Ruffle's parser sees them.

No `build.rs`. No Node toolchain. No glue crate. Just `rustc` and Ninja, driven
by a file you can read in one sitting.

---

## Quickstart

### Prerequisites

- A Rust toolchain with `rustc` (edition 2021 or newer). Cargo is **not** required.
- [Ninja](https://ninja-build.org/) on `PATH`.
- Optional: `gcc`, `g++`, and `ar` for C/C++ targets.
- Optional: `curl`, `tar`, and `unzip` for `fetch_crate`, `fetch_url`, and
  `fetch_git` (standard on macOS, Linux, and modern Windows).
- Optional: `git` for `fetch_git`.

```bash
# macOS
brew install ninja

# Debian / Ubuntu
sudo apt install ninja-build

# Windows (Chocolatey)
choco install ninja
```

### Install (self-hosted bootstrap)

RMake builds itself without Cargo. The bootstrap script compiles a minimal
`rmake` with plain `rustc`, then uses it to build the optimized release binary
from the root `RMakefile`:

```bash
git clone https://github.com/M5Devs/rmake.git
cd rmake
./bootstrap.sh          # Windows: python bootstrap.py
```

The finished binary is `./rmake` (`rmake.exe` on Windows). Put it on your PATH:

```bash
install -m 755 rmake ~/.local/bin/rmake
```

To run the full test suite during bootstrap:

```bash
./bootstrap.sh --test   # Windows: python bootstrap.py --test
```

### Hello, RMake

`src/main.rs`:

```rust
fn main() {
    println!("Hello, RMake!");
}
```

`RMakefile`:

```rmake
project(hello EDITION 2021)
add_rust_executable(hello SOURCES src/main.rs)
```

```bash
rmake build
./hello
# Hello, RMake!
```

RMake writes `build.ninja` next to the `RMakefile` and runs Ninja. Add
`build.ninja` and `.ninja_log` to `.gitignore`.

### Build-file discovery

`rmake build`, `rmake check`, and `rmake test` search the current directory when
`-f/--file` is not given. The first match wins:

1. `RMakefile`
2. `RMakeLists.txt`
3. `RMake.toml`
4. `rmakefile`
5. `rmakelists.txt`

If none exists, RMake stops with:

```text
Error: No RMake build file found. (Looked for: RMakefile, RMakeLists.txt, RMake.toml)
```

Pass `-f <file>` to select a file explicitly.

### RMake.toml manifests

For a Cargo-like experience, `RMake.toml` maps tables onto the same target
model:

```toml
[project]
name = "calc_app"
edition = "2021"

[[bin]]
name = "calc"
sources = ["src/main.rs"]

[[lib]]
name = "math_lib"
sources = ["src/math.rs"]
crate-type = "rlib"

[[test]]
name = "math_tests"
sources = ["tests/math.rs"]

[dependencies]
itoa = "1"
```

`[[bin]]`, `[[lib]]`, and `[[test]]` are arrays of tables, so a manifest can
declare several targets. `[dependencies]` accepts a version string or a table
with a `version` key; each dependency is fetched and linked into every declared
target.

### Release and check

```bash
rmake build --release      # -C opt-level=3 -C debuginfo=0
rmake check                # parse + pre-flight only, no code generation
rmake build --target wasm32-unknown-unknown
```

### Libraries and multiple targets

```rmake
project(calc_app EDITION 2021)

add_rust_library(math_lib SOURCES src/math.rs)
add_rust_executable(calc SOURCES src/main.rs)
target_link_crates(calc PRIVATE math_lib)
```

### Proc-macros and cross-compilation

When `--target` is set, RMake partitions the DAG into host and target halves.
Every `proc-macro` library, plus everything it transitively links to, is built
for the host under `host/` without `--target`. The final target still receives
`--target <triple>` and loads those host artifacts with `--extern`, so a
proc-macro compiled for the build machine can be used while producing a
WebAssembly, embedded, or foreign-OS binary. In `RMake.toml`, declare one with
`crate-type = "proc-macro"`.

### Native tests

Declare a test target with `add_rust_test`. RMake compiles it with `rustc --test`,
runs the resulting harness, forwards its output, and exits with the harness's exit
code.

```rmake
project(calc_app EDITION 2021)

add_rust_library(math_lib SOURCES src/math.rs)
add_rust_test(math_tests SOURCES tests/math.rs)
target_link_crates(math_tests PRIVATE math_lib)
```

```bash
rmake test                          # build and run every test target
rmake test --filter math            # pass a filter pattern to the harness
rmake test --no-run                 # build test binaries without running them
```

### Fetch a crate

```rmake
project(fetch_demo EDITION 2021)

fetch_crate(itoa VERSION 1)
add_rust_executable(demo SOURCES src/main.rs)
target_link_crates(demo PRIVATE itoa)
```

`VERSION` accepts an exact version (`1.0.9`) or a Cargo-style requirement (`1`,
`1.0`, `^1.2`). Requirements are resolved against crates.io and cached, so
`rmake from-cargo` output builds without manual pinning.

### Decentralized dependencies

Dependencies do not have to come from crates.io. `fetch_git`, `fetch_url`, and
`fetch_local` register a crate from any source; the fetched name is then used by
`target_link_crates`.

```rmake
# Git tag, branch, or exact revision
fetch_git(itoa URL "https://github.com/dtolnay/itoa.git" TAG 1.0.15)
fetch_git(ryu URL "https://github.com/dtolnay/ryu.git" BRANCH master)
fetch_git(log URL "https://github.com/rust-lang/log.git" REV 0f9c9c0)

# Tarball or zip, optionally pinned by SHA-256
fetch_url(demo URL "https://example.com/demo-0.1.0.tar.gz" SHA256 "abc123...")

# Path on this machine (no network, no copy)
fetch_local(shared PATH "../shared")
```

Fetched sources live under the RMake cache and are reused across builds. Git
clones are shallow; `REV` fetches only the requested commit. `fetch_url`
accepts `.tar.gz`, `.tgz`, `.tar`, `.zip`, and `.crate` archives and extracts
them into the cache. `fetch_local` reads a directory containing `Cargo.toml`,
`RMakefile`, or `src/lib.rs` and does not modify it.

### Migrate an existing Cargo project

```bash
cd my-crate
rmake from-cargo
rmake build
```

Useful flags:

```bash
rmake from-cargo --print                 # write to stdout, do not touch disk
rmake from-cargo --output RMakefile.gen  # choose a different output path
rmake from-cargo --force                 # overwrite an existing file
rmake from-cargo --convert-build-rs      # convert build.rs into declarative directives
rmake from-cargo --workspace             # include every reachable workspace member
rmake from-cargo --target <TRIPLE>       # cross-compile (default: host triple)
```

The default target is the host triple, so a native workspace converts into a
native build plan. Feature selection matches Cargo: `cargo tree` supplies the
package-scoped resolution, features are unified across every dependent, and
`dep/feature` activations (`std = ["serde_core/std"]`) are resolved to a fixed
point. `[build-dependencies]` are compiled for the host (with their own build
scripts, `OUT_DIR`, and cfgs) and linked into the matching build scripts with
`--extern`.

What gets migrated:

- `[package] name`, `edition` (defaults to 2021), `src/main.rs`, `src/lib.rs`.
- `[dependencies]` with string or table syntax.
- Hyphenated names are mapped to Rust crate names for linking.
- Packages with both a binary and a library get `<name>_lib` plus a link edge.
- `package.build` (or a default `build.rs`) becomes `target_build_script(...)`.
  Add `--convert-build-rs` to replace it with declarative `add_c_library` /
  `add_cpp_library` directives instead.

What is reported instead of guessed:

- `path`, `git`, and `workspace` dependencies.
- Renamed dependencies (`package = "..."`).
- Cargo features and `default-features = false` (noted next to the fetch line).

### Clean the global cache

```bash
rmake clean-cache
```

The cache lives at `~/.rmake/cache` by default. Override it with
`RMAKE_CACHE_DIR=/path/to/cache`. It stores downloaded `.crate` files, extracted
sources, resolved version requirements, and content-addressed `.rlib` artifacts.
Cache keys are resolved in two phases: a stored mtime+size fingerprint is checked
first, and only when it misses does RMake read and hash source contents. Each
`meta` file records `source=`, `mtime_ns=`, `size=`, and `hash=` lines; artifacts
live under `libs/`.

### Compiler tuning

Release builds use `-C opt-level=3 -C debuginfo=0 -C embed-bitcode=no`.
Release and WASM builds also propagate `-C panic=abort` and
`-C strip=debuginfo` through every dependency rlib, not just the final link.

Codegen units scale with the crate and the host:

- Small external crates (≤ 15 Rust source files) use one codegen unit each, so
  Ninja keeps many `rustc` processes in flight without oversubscribing LLVM.
- Large external crates and local workspace crates use one unit per detected
  host core (`std::thread::available_parallelism`).
- The final executable, test, or `cdylib` also uses one unit per core.

Override the codegen-unit count for every crate with
`RMAKE_CODEGEN_UNITS=<n>`. Set `RMAKE_PANIC_ABORT=0` to keep unwinding in a
release build, or `RMAKE_STRIP_DEBUGINFO=0` to keep debug sections. Cache
entries include the codegen-unit, panic, and strip settings, so changing any of
them invalidates reused `.rlib` artifacts.

Every Rust unit gets a stable `-C metadata` hash derived from its crate name,
profile, target, and feature set. Workspace and cache paths are remapped with
`--remap-path-prefix` for reproducible artifacts; set `RMAKE_REMAP_PATHS=0` to
keep absolute paths. Targets with more than ten `--extern` arguments switch to a
Ninja response file, and `RMAKE_RSP=0` forces direct command lines.

Third-party crates are compiled with `--cap-lints allow`, matching Cargo's
dependency lint suppression. An explicit `--cap-lints` in
`target_compile_options` wins. Local workspace crates still report every lint.

Root and small local targets also get rustc's incremental cache at
`build/incremental/<target_name>`. Large local crates skip it so a cold build
does not pay the incremental-cache setup cost; `RMAKE_INCREMENTAL=0` disables
incremental mode entirely and `RMAKE_INCREMENTAL_DIR` relocates the cache.

When a fast host linker (`mold`, `ld.lld`, or `lld`) is available, proc-macro
dylibs are linked with it. Set `RMAKE_HOST_LINKER=<path>` to choose one
explicitly.

---

## Workspaces, system libraries, and tooling

### Nested workspaces

A root build file can merge child projects into one global DAG:

```cmake
project(workspace EDITION 2021)
add_subdirectory(core)
add_subdirectory(plugins)

add_rust_executable(app SOURCES src/main.rs)
target_link_crates(app PRIVATE corelib)
```

`core/RMakefile` declares `corelib` normally. Its sources are prefixed with
`core/` (for example `core/src/lib.rs`) when merged, and `app` can link
`corelib` across the directory boundary. `RMake.toml` workspaces use the same
mechanism:

```toml
[workspace]
members = ["core", "plugins"]
```

### System libraries

```cmake
find_system_library(zlib NAMES z zlib PKG_CONFIG zlib HEADERS zlib.h REQUIRED)

add_rust_executable(tool SOURCES src/main.rs)
target_link_crates(tool PRIVATE zlib)
```

RMake tries `pkg-config --cflags --libs` first, then searches standard include
and library directories. Resolved include directories and `-l` flags are applied
to targets that link the declared name. `REQUIRED` turns a miss into a preflight
failure with package-manager hints.

### Profiling, graphs, and scaffolding

```bash
rmake why-slow                 # slowest .ninja_log steps, with a bar chart
rmake graph                    # Mermaid flowchart
rmake graph --format dot       # Graphviz DOT
rmake init my-app              # rust-bin template
rmake init --template rust-c my-app
rmake init --template wasm my-app
```

---


## CLI reference

| Command | What it does |
|---|---|
| `rmake build` | Parse, generate `build.ninja`, and run Ninja (preflight off by default). |
| `rmake build --release` | Build with release flags. |
| `rmake build --preflight` | Run the full preflight pass before Ninja. |
| `rmake build --target <triple>` | Cross-compile, e.g. `wasm32-unknown-unknown`. |
| `rmake build --linker <name>` | Use `mold`, `lld`, or another linker. |
| `rmake build -f <file>` | Use a specific build file (default: auto-discovered). |
| `rmake check` | Parse and pre-flight only; no Ninja invocation. |
| `rmake test` | Build and run targets declared with `add_rust_test`. |
| `rmake test --filter <pattern>` | Run only matching test cases. |
| `rmake test --no-run` | Build test binaries without running them. |
| `rmake why-slow` | Show the slowest steps from `.ninja_log` as a table. |
| `rmake graph` | Print the target DAG as Mermaid (`--format mermaid`, default). |
| `rmake graph --format dot` | Print the target DAG as Graphviz DOT. |
| `rmake init [dir]` | Scaffold a new project (`rust-bin`, `rust-c`, or `wasm`). |
| `rmake init --template wasm [dir]` | Scaffold a WASM cdylib with an HTML harness. |
| `rmake from-cargo` | Convert `Cargo.toml` in the current directory to `RMakefile`. |
| `rmake from-cargo --convert-build-rs` | Convert Cargo metadata and translate `build.rs` to declarative directives. |
| `rmake convert-build-rs [path]` | Convert a `build.rs` (default `./build.rs`) into RMake directives. |
| `rmake convert-build-rs --output <file>` | Append generated directives to an existing RMakefile. |
| `rmake clean-cache` | Delete the global artifact cache. |

### Directives

| Directive | Purpose |
|---|---|
| `project(<name> EDITION <edition>)` | Set the project name and Rust edition. |
| `add_rust_executable(<name> SOURCES <files...>)` | Build a Rust binary. |
| `add_rust_library(<name> SOURCES <files...>)` | Build an `rlib`. |
| `add_rust_test(<name> SOURCES <files...>)` | Build a `rustc --test` harness binary. |
| `add_rust_cdylib(<name> SOURCES <files...>)` | Build a C ABI shared library (`.wasm` on wasm). |
| `add_c_library(<name> SOURCES <files...>)` | Compile and archive C sources. |
| `add_cpp_library(<name> SOURCES <files...>)` | Compile and archive C++ sources. |
| `target_link_crates(<target> PRIVATE <deps...>)` | Link Rust libraries or fetched crates. |
| `target_compile_options(<target> PRIVATE <flags...>)` | Add `rustc` flags for one target, or `gcc`/`g++` flags for a C/C++ library. |
| `target_include_directories(<target> PRIVATE <dirs...>)` | Add C/C++ include directories. |
| `target_link_system_libraries(<target> PRIVATE <libs...>)` | Link system libraries such as `m` or `pthread`. |
| `set_target_linker(<target> <linker>)` | Select a linker for one target. |
| `fetch_crate(<name> VERSION <version>)` | Download and compile a crates.io dependency. |
| `fetch_git(<name> URL <url> [TAG\|BRANCH\|REV <ref>])` | Clone a git dependency into the cache. |
| `fetch_url(<name> URL <url> [SHA256 <hash>])` | Download and extract a tar/zip dependency. |
| `fetch_local(<name> PATH <path>)` | Register a crate from a local directory. |
| `target_build_script(<target> SOURCES <file>)` | Compile and run a Cargo-style `build.rs` for one target. |
| `add_subdirectory(<dir>)` | Merge a child build file into the global DAG. |
| `if(<predicate>)` / `else()` / `endif()` | Include directives only when a predicate holds. Predicates: `UNIX`, `WINDOWS`, `LINUX`, `MACOS`, `TRUE`, `FALSE`, and `NOT <predicate>`. |
| `find_system_library(<NAME> NAMES <names...> [PKG_CONFIG <pkg>] [HEADERS <headers...>] [REQUIRED])` | Discover a system library with pkg-config or standard paths. |

Comments start with `#`. Strings may use single or double quotes. `${VAR}` is
highlighted by the editor grammar and reserved for future variable expansion.

---

## Examples

| Example | Shows |
|---|---|
| [`examples/hello`](examples/hello) | The smallest possible RMakefile. |
| [`examples/multi_target`](examples/multi_target) | A library linked into a binary. |
| [`examples/m3_features`](examples/m3_features) | Per-target compile options. |
| [`examples/c_interop`](examples/c_interop) | C library, headers, and a system library. |
| [`examples/fetch_demo`](examples/fetch_demo) | Fetching `itoa` from crates.io. |
| [`examples/build_script_demo`](examples/build_script_demo) | Native `build.rs` execution with `OUT_DIR` code generation and `cargo:rustc-cfg`. |

Run any of them with:

```bash
cd examples/hello
rmake build
```

---

## Editor support

A TextMate grammar and a minimal VS Code extension manifest are included:

- [`syntaxes/rmake.tmLanguage.json`](syntaxes/rmake.tmLanguage.json) — scope
  `source.rmake`, covering directives, modifiers, comments, strings, numbers, and
  `${variables}`.
- [`package.json`](package.json) — VS Code language contribution for `RMakefile`,
  `RMakeLists.txt`, and `*.rmake`.
- [`language-configuration.json`](language-configuration.json) — comments,
  brackets, and auto-closing pairs.

The grammar is suitable for GitHub Linguist, VS Code, Sublime Text, and any other
TextMate-compatible editor.

---

## Testing

RMake tests itself with `rustc --test`; there is no Cargo harness:

```bash
./bootstrap.sh --test   # Windows: python bootstrap.py --test
./rmake check           # parse and pre-flight the root RMakefile
```

The suite covers the parser, pre-flight, generator, cache, fetcher, executor, the
Cargo converter, semver resolution, TOML parsing, JSON parsing, and the local
SHA-256 implementation. CI runs it on Linux, macOS, and Windows.

---

## Benchmarks

See [`BENCHMARKS.md`](BENCHMARKS.md) for the methodology and numbers comparing
Cargo and RMake on the included benchmark projects, and
[`C_ACCELERATION_BENCHMARK.md`](C_ACCELERATION_BENCHMARK.md) for the native C
fast-path measurements (spawn, hashing, directory traversal, and the Ruffle web
build).

---

## Contributing

Issues and pull requests are welcome. Before sending a change:

```bash
rustfmt --edition 2021 src/*.rs
./bootstrap.sh --test
```

Please keep the parser and generator deterministic. A build file should produce
the same `build.ninja` on every machine for the same inputs.

---

## License

RMake is released under the [GNU Lesser General Public License v3.0](LICENSE).
