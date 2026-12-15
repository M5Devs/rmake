# The Ultimate Build Torture Test: Cargo vs RMake vs Buck2

**Date:** 2026-12-15  
**Project:** `ruffle_web` (Ruffle 0.8.0, commit `862ce3ac`)  
**Target:** `wasm32-unknown-unknown`, release profile  
**Machine:** 4 vCPU AMD EPYC 9B14, 15 GiB RAM, no swap, Linux x86_64  
**Tools:** Cargo 1.100.1, RMake 1.0.0, Buck2 `2026-12-14`  
**Java:** OpenJDK 21.0.13.1 (required by `core/build.rs`)  
**wasm-bindgen CLI:** 0.2.127  
**Host linker for RMake:** `clang` (`RMAKE_HOST_LINKER=clang`)

---

## Executive verdict

All three tools build the real `ruffle_web` graph, but they fail the torture test in different places.

| | Cargo 1.100.1 | RMake 1.0.0 | Buck2 |
|---|---:|---:|---:|
| Clean build, 4 vCPU | **170.62 s** | 172.89 s | 356.42 s |
| Core content invalidation | 46.57 s | **44.98 s** | 67.75 s |
| Clean build, 2 vCPU | 225.88 s | **219.26 s** | 459.21 s |
| No-op, mean of 20 | 394.0 ms | 105.5 ms | **87.7 ms** |
| Peak RSS, clean build | 1.68 GiB | 2.39 GiB | **1.68 GiB** |
| Project artifacts after 3 revisions | **0.956 GiB** | 2.850 GiB | 3.605 GiB |
| Clean restore from a preserved cache | Recompiles (170.62 s) | Recompiles (172.89 s) | Recompiles (356.42 s) |

The headline is not that one tool wins every row. It is that **none of the three has a working portable build cache for this project**:

- Cargo has no shared artifact cache here; a wiped `target/` means a full recompile. It is just very good at that recompile.
- RMake has a global artifact cache, but a clean restore is **not stable**. Restored artifacts get fresh mtimes in manifest order, which makes dependencies newer than their dependents. A clean RMake build is followed by perpetual 16-action rebuilds, and a true `target/` wipe fails outright because the generated RMakefile depends on Cargo-generated build-script output.
- Buck2 has no configured remote/shared cache. `buck2 clean` removed `buck-out` and produced **0% cache hits**; preserving `buck-out/v2/{art,cache}` by hand also produced 0% hits. Only the live daemon gives fast no-ops.

---

## Scenario results

### Scenario 1: Core invalidation ripple

A bare `touch core/src/lib.rs` is not a fair cross-tool invalidation test. Cargo and RMake use mtimes; Buck2 hashes content. Buck2 correctly did nothing for a touch. The table below therefore uses a **content edit** (one comment appended to `core/src/lib.rs`) as the primary result, and reports touch-only separately.

| Tool | Content edit | mtime-only touch | Peak RSS (content edit) | Work performed |
|---|---:|---:|---:|---|
| Cargo | 46.57 s | 46.74 s | 1.679 GiB | `ruffle_core` + `ruffle_web` |
| RMake | **44.98 s** | 45.13 s | 2.391 GiB | 3 steps: core, wasm, wasm-bindgen |
| Buck2 | 67.75 s | **0.09 s** | 1.678 GiB | 6 actions |

![Core invalidation](charts/invalidation.svg)

**Finding:** RMake is marginally faster than Cargo for the actual ripple. Buck2 is 46% slower because the same work is split into 1,748 actions for a clean build and 6 sandboxed actions for this ripple. The touch-only row is not a Buck2 win: it is a different correctness model. Buck2's content hash is the right behavior for reproducible builds, but any benchmark that only touches files will under-report Buck2 invalidation cost.

### Scenario 2: Clean slate with warm global caches

Method:

- **Cargo:** deleted the isolated `target/`, kept `~/.cargo/registry`.
- **RMake:** deleted every local output in `web/` (`build/`, `host/`, `wasm/`, `dist/`, `*.rlib`, `*.rmeta`, `build.ninja`, `.ninja_log`), kept the 689 MiB global cache and the Cargo-generated build-script output.
- **Buck2:** ran `buck2 clean`, then rebuilt. Also tested preserving `buck-out/v2/art` + `buck-out/v2/cache` by hand after deleting the rest of `buck-out`.

| Tool | Clean restore | Cache hits | Result |
|---|---:|---:|---|
| Cargo | 170.62 s | n/a (registry only) | Full recompile |
| RMake | 172.89 s | 244 artifacts present | Full 308-step recompile; cache gave no clean-restore win |
| Buck2 | 356.42 s | **0%** | Full 1,748-action re-execution |

![Clean builds](charts/clean-build.svg)

#### RMake's cache is not clean-restore safe

The RMake cache contained 244 `.rlib` files (689 MiB). It restored them, but the restore order is the order of libraries in the generated RMakefile, not DAG order. `restore_library()` uses `fs::copy`, which gives each restored file a fresh mtime. A dependency restored after its dependent becomes newer than that dependent, so Ninja considers the dependent dirty. The clean build therefore ran all 308 steps.

The damage persists after the build. `ninja -d explain` shows the inversion directly:

```text
ninja explain: output libflv_rs.rmeta older than most recent input libbitflags_2_13_2.rlib
ninja explain: output libnaga_agal.rmeta older than most recent input libnaga.rlib
ninja explain: output libruffle_common.rmeta older than most recent input libgc_arena.rlib
```

A subsequent `rmake build` re-ran 16 actions and took **48.05 s**, not 0.1 s. This is a real RMake 1.0.0 defect, not a benchmark artifact. It does not show up in a simple no-op test because an already-warm tree with no restored files is stable.

#### RMake cannot survive a true `target/` wipe

The generated `web/RMakefile` contains 48 absolute `target_build_output(... OUT_DIR /workspace/.../target/...)` references. These are Cargo build-script outputs, including `serde_core`'s generated `private.rs` and Ruffle's playerglobal ABC. With `target/` moved aside, RMake failed in **6.66 s**:

```text
error: couldn't find file
`/workspace/ruffle_prod/target/release/build/serde_core/b14094c3db4c2afd/out/private.rs`
```

So the "clean slate" result above is the best case: local outputs wiped, but Cargo-generated build-script output preserved. A genuinely empty project cannot be restored by RMake alone.

#### Buck2 has no portable cache in this setup

`buck2 clean` reported `Cache hits: 0%` and re-executed 1,743-1,748 actions. Preserving `buck-out/v2/art` and `buck-out/v2/cache` after deleting the rest of `buck-out` also gave 0% hits and a 5:45 rebuild. Without a remote cache or a preserved buck-out, Buck2's local cache is not a cross-project or post-clean artifact cache.

### Scenario 3: 2-vCPU clean builds

Method: `taskset -c 0,1` for all tools; Cargo `-j2`; RMake `RMAKE_JOBS=2`; Buck2 `-j2`. RMake kept its build-script output; Buck2 was fully cleaned.

| Tool | 4 vCPU | 2 vCPU | Slowdown | User CPU (2 vCPU) | Peak RSS (2 vCPU) |
|---|---:|---:|---:|---:|---:|
| Cargo | 170.62 s | 225.88 s | 1.32x | 399.93 s | 1.624 GiB |
| RMake | 172.89 s | **219.26 s** | 1.27x | 381.39 s | 2.343 GiB |
| Buck2 | 356.42 s | 459.21 s | 1.29x | not captured | 1.608 GiB |

CPU utilization fell from roughly 320-330% on four cores to 189-192% on two cores for Cargo and RMake. The wall-clock penalty is only ~30%, not 2x, because the build is not perfectly parallel: link steps, wasm-bindgen, and dependency chains serialize. Buck2's wall time remains dominated by per-action overhead, not by the two-core limit.

RMake is the fastest 2-vCPU clean build by 6.6 s over Cargo (3%). The difference is small enough to be run-to-run variance; the structural result is Cargo/RMake parity and Buck2 ~2.1x slower.

### Scenario 4: 20 consecutive no-ops

`hyperfine --runs 20 --warmup 1`, all tools in a warm state:

| Tool | Mean | Std. dev. | Min | Max | User / Sys |
|---|---:|---:|---:|---:|---:|
| Cargo | 394.0 ms | 8.3 ms | 382.4 ms | 413.1 ms | 218.6 / 179.2 ms |
| RMake | 105.5 ms | 2.5 ms | 102.1 ms | 111.6 ms | 31.4 / 73.9 ms |
| Buck2 | **87.7 ms** | 2.7 ms | 83.2 ms | 95.2 ms | 8.2 / 18.0 ms |

![No-op latency](charts/noop.svg)

Buck2's persistent daemon wins the no-op contest. RMake is close behind. Cargo is 4.5x slower than Buck2 because every invocation re-checks the workspace and package fingerprints.

**Caveat:** after a clean RMake build, the no-op is not stable. The same command re-ran 16 actions in **48.05 s** on consecutive invocations. The 105.5 ms number is from the stable warm state that existed before the 2-vCPU clean build. This is the cache-mtime inversion described in Scenario 2.

### Scenario 5: Disk growth after three revisions

Three content edits to `core/src/lib.rs`, one build after each. Disk is the project build directory only; global caches are excluded.

| Tool | Baseline | Rev 1 | Rev 2 | Rev 3 | Growth | Per revision |
|---|---:|---:|---:|---:|---:|---:|
| Cargo | 0.956 GiB | 0.956 GiB | 0.956 GiB | 0.956 GiB | 0 | 0 |
| RMake | 2.850 GiB | 2.850 GiB | 2.850 GiB | 2.850 GiB | 0 | 0 |
| Buck2 | 3.490 GiB | 3.528 GiB | 3.567 GiB | 3.605 GiB | **+0.115 GiB (+3.3%)** | **~41.3 MB** |

![Disk growth](charts/disk-growth.svg)

RMake's 2.850 GiB is `web/` outputs (1.271 GiB) plus the Cargo-generated `target/` build-script tree (1.579 GiB). Cargo's isolated target is 0.956 GiB. Buck2's `buck-out` is 3.49-3.61 GiB.

Cargo and RMake overwrite artifacts for a given crate. Buck2 retains old action outputs in its content-addressed store, so every revision adds a new core/web artifact set. Three revisions cost 124 MB; a long-lived Buck2 workspace will need GC or a retention policy.

---

## Peak memory

![Peak RSS](charts/peak-rss.svg)

| Scenario | Cargo | RMake | Buck2 |
|---|---:|---:|---:|
| S1 core ripple | 1.679 GiB | 2.391 GiB | 1.678 GiB |
| S2 clean | 1.679 GiB | 2.395 GiB | 1.675 GiB |
| S3 2-vCPU clean | 1.624 GiB | 2.343 GiB | 1.608 GiB |
| S4 no-op | 0.104 GiB | not captured | 0.052 GiB client |

Cargo and Buck2 peak around 1.6-1.7 GiB. RMake peaks around 2.4 GiB, roughly 40% higher. The likely cause is RMake's Ninja process plus up to four concurrent `rustc` processes plus the wasm-bindgen step; Cargo's jobserver and Buck2's action scheduler keep a lower simultaneous footprint.

Buck2's `/usr/bin/time` RSS is the client only (about 52-60 MiB). The table uses a 0.5 s sampler of the `buck2d` daemon plus all `rustc` processes. The daemon idles at ~481 MiB; peak total during compilation was 1.675 GiB.

---

## Artifact verification

All three outputs are valid WebAssembly (`WebAssembly.validate` returned `true`).

| Tool | Artifact | Size | SHA-256 |
|---|---|---:|---|
| Cargo | `target/wasm32-unknown-unknown/release/ruffle_web.wasm` | 18,093,397 B | `be696f2bad02c2e7c304cd364838b2502dea464b244d73a397d92609d1588492` |
| RMake | `web/ruffle_web.wasm` | 17,289,339 B | `0d5ca062a77d7de549864657847528b98d7cf045813d6b90bba175d4ab331763` |
| Buck2 | `lib_ruffle_web-0.8.so` (raw cdylib) | 21,023,599 B | `cb9b9fab8a735640f707814ea99d9abb2c078a0613a5a995bd1eecc3b0fe1911` |

Buck2's artifact is a raw Buck-linked `cdylib`; Cargo and RMake produce wasm modules, and RMake additionally runs wasm-bindgen. This is a build-system comparison, not a byte-for-byte artifact comparison.

---

## Deep findings

1. **RMake's artifact cache is not clean-restore safe.** `restore_cached_libraries()` copies artifacts in manifest order with fresh mtimes. Dependencies can end up newer than dependents, so Ninja rebuilds the frontier and keeps rebuilding it on later no-op invocations. Fix: restore in topological order, or restore with a common mtime older than all dependents, or use `filetime` to preserve the cache entry's timestamp and then touch outputs in DAG order.

2. **RMake's generated RMakefile is coupled to Cargo's build-script output.** `target_build_output()` embeds absolute Cargo `OUT_DIR` paths. Wiping `target/` breaks `serde_core`, `ruffle_core` playerglobal, and others. RMake needs to run or regenerate build scripts itself before claiming a true clean build.

3. **Buck2 has no shared cache here.** `buck2 clean` and even preserving `buck-out/v2/{art,cache}` produced 0% hits. Buck2's fast no-op is the daemon's in-memory state, not a disk artifact cache. A remote cache or an external local cache is required for Scenario 2 to be meaningful for Buck2.

4. **Buck2 is content-addressed; touch is invisible.** A bare `touch` took 0.09 s and executed no actions. Any fair invalidation benchmark must change file content. This is a feature, but it makes mtime-based comparisons misleading.

5. **Buck2's per-action overhead dominates.** 1,748 actions for a clean build versus RMake's 308 logical steps. The clean build is 2.1x Cargo/RMake. Incremental core invalidation is 1.5x because only 6 actions run.

6. **RMake uses the most memory.** 2.4 GiB peak versus 1.6-1.7 GiB for Cargo and Buck2. The 4-way rustc + Ninja + wasm-bindgen overlap is the likely cause. On a 16 GiB machine this is still safe, but it reduces headroom for parallel builds.

7. **Two-core scaling is ~1.3x, not 2x.** Cargo 1.32x, RMake 1.27x, Buck2 1.29x. Dependency chains and serial link/wasm-bindgen phases dominate before the core count does. RMake is the fastest 2-vCPU clean build, but only by 3%.

8. **Cargo wins the reliability contest, not the cache contest.** Cargo has no shared artifact cache in this setup, but its clean build is deterministic, its no-op is stable, and it never needed a special build-script cache. It is the reference implementation for a reason.

9. **RMake's no-op regression is the most important actionable bug.** A 105 ms no-op is excellent. A 48 s "no-op" after a clean build is a release blocker for CI and developer loops. It is also easy to reproduce: clean local outputs, run `rmake`, then run `rmake` again.

10. **Buck2's disk growth is bounded but real.** +41.3 MB per core revision on a 3.5 GiB baseline. For a monorepo with frequent core edits, a GC/retention policy is necessary.

---

## Recommendations

### RMake

- Fix cache restore ordering: topologically sort cached libraries, or set every restored artifact to a fixed timestamp and then `touch` dependents in DAG order.
- Add a regression test: populate cache, delete local outputs, run `rmake` twice, assert the second run is a true no-op.
- Make `target_build_output` self-contained: run build scripts or accept a `--build-script-cache` path, instead of requiring a prior Cargo build.
- Keep the 105 ms no-op path; it is competitive with Buck2.

### Buck2

- Configure a remote cache (or a shared local cache) before using Scenario 2 as a cache benchmark.
- Keep buck-out for incremental work; `buck2 clean` is a full rebuild.
- Add a retention/GC policy for long-lived workspaces.

### Cargo

- No action for correctness. If clean-build time matters more than compatibility, RMake is at parity; if cache portability matters, Cargo still has no answer here without sccache or a similar artifact cache.

---

## Methodology and caveats

- All runs were sequential; no other builds ran during measurement.
- Cargo used an isolated source copy (`/workspace/torture/cargo_src`) and isolated target (`/workspace/torture/cargo-target`) to prevent RMake and Cargo from invalidating each other's build-script outputs. The first attempt without isolation produced cross-tool rebuild noise and was discarded.
- RMake used the real `/workspace/ruffle_prod` tree with `RMAKE_CACHE_DIR=/workspace/torture/rmake-cache` and `RMAKE_HOST_LINKER=clang`. `ld.lld` was selected by RMake's host-linker probe but could not find libc/libgcc without a driver, so `clang` was required for a valid build.
- RMake's "clean" preserved `target/` because the generated RMakefile requires Cargo build-script output. The true `target/` wipe was measured separately as a failure (6.66 s).
- Buck2 used the existing `/workspace/ruffle_buck2` reindeer setup, a bundled prelude, host/target toolchain split, and `clang++`/`wasm-ld`. The target is `//:ruffle_web-0.8[cdylib]` with `root//platforms:wasm32`.
- Buck2's `buck-out` was cleaned with `buck2 clean`; no remote cache was configured. The daemon was killed before clean runs to avoid stale working-directory errors.
- Peak RSS: `/usr/bin/time -v` for Cargo/RMake; a 0.5 s `/proc` sampler summing `buck2d` + `rustc` for Buck2. Buck2 client RSS is reported separately where relevant.
- Run-to-run variance is roughly 2-5% on this shared VM; treat sub-5% differences as noise.

---

## Raw data

### Scenario 1

| Run | Wall | User | Sys | CPU | Max RSS |
|---|---:|---:|---:|---:|---:|
| Cargo content edit | 46.57 s | 104.91 s | 4.21 s | 234% | 1,760,536 KiB |
| RMake content edit | 44.98 s | 96.77 s | 6.39 s | 229% | 2,507,040 KiB |
| Buck2 content edit | 67.75 s | 0.10 s (client) | 0.07 s | n/a | 1,759,872 KiB (daemon+rustc) |
| Cargo touch | 46.74 s | 105.14 s | 4.05 s | 233% | 1,761,620 KiB |
| RMake touch | 45.13 s | 97.09 s | 6.34 s | 229% | 2,537,260 KiB |
| Buck2 touch | 0.09 s | 0.00 s | 0.01 s | 26% | 53,504 KiB client |

### Scenario 2

| Run | Wall | User | Sys | CPU | Max RSS |
|---|---:|---:|---:|---:|---:|
| Cargo clean | 170.62 s | 521.67 s | 45.96 s | 332% | 1,760,684 KiB |
| RMake clean | 172.89 s | 510.98 s | 45.29 s | 321% | 2,511,220 KiB |
| Buck2 clean | 356.42 s | 1.47 s (client) | 0.80 s | n/a | 1,756,968 KiB (daemon+rustc) |
| RMake true target wipe | 6.66 s (failed) | 7.02 s | 2.20 s | 138% | 367,712 KiB |

### Scenario 3

| Run | Wall | User | Sys | CPU | Max RSS |
|---|---:|---:|---:|---:|---:|
| Cargo 2 vCPU | 225.88 s | 399.93 s | 35.46 s | 192% | 1,703,208 KiB |
| RMake 2 vCPU | 219.26 s | 381.39 s | 33.35 s | 189% | 2,456,944 KiB |
| Buck2 2 vCPU | 459.21 s | 1.38 s (client) | 0.73 s | n/a | 1,686,700 KiB (daemon+rustc) |

### Scenario 5

| Tool | Rev 1 | Rev 2 | Rev 3 | Mean build |
|---|---:|---:|---:|---:|
| Cargo | 46.43 s | 46.45 s | 46.58 s | 46.49 s |
| RMake | 45.09 s | 45.35 s | 45.11 s | 45.18 s |
| Buck2 | 66.30 s | 66.42 s | 66.82 s | 66.51 s |

---

## Reproduce

```bash
# Cargo
cd /workspace/torture/cargo_src
rm -rf /workspace/torture/cargo-target
CARGO_TARGET_DIR=/workspace/torture/cargo-target \
  /usr/bin/time -v cargo build -p ruffle_web --release --target wasm32-unknown-unknown

# RMake (local outputs only; target/ is a Cargo build-script prerequisite)
cd /workspace/ruffle_prod/web
rm -rf build build.ninja .ninja_log .ninja_deps host wasm dist *.rlib *.rmeta ruffle_web.wasm
PATH=/workspace/rmake:$PATH \
RMAKE_HOST_LINKER=clang \
RMAKE_CACHE_DIR=/workspace/torture/rmake-cache \
  /usr/bin/time -v rmake build --release --target wasm32-unknown-unknown

# Buck2
cd /workspace/ruffle_buck2
buck2 clean
/usr/bin/time -v buck2 build '//:ruffle_web-0.8[cdylib]' \
  --target-platforms root//platforms:wasm32

# 2-vCPU variants
taskset -c 0,1 ... cargo build -j2 ...
taskset -c 0,1 env RMAKE_JOBS=2 ... rmake build ...
taskset -c 0,1 ... buck2 build -j2 ...
```
