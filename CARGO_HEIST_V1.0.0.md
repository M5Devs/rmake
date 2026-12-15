# The Cargo Heist: RMake v1.0.0

RMake v1.0.0 ports the low-level compiler plumbing that makes Cargo predictable
on large dependency graphs. The work was driven by a real failure: `naga-30.0.2`
in the Ruffle web build exceeded the operating system's command-line limit.

## What Cargo does

Cargo's compiler layer lives mainly in `src/compiler/mod.rs`,
`src/compiler/fingerprint/mod.rs`, and `src/util/rustc.rs`.

| Cargo mechanism | Source | RMake v1.0.0 response |
|-----------------|--------|------------------------|
| Retry long rustc invocations with an `@argfile` | `ProcessBuilder::retry_with_argfile(true)` in `src/util/rustc.rs` | Ninja response files for targets with more than 10 `--extern` arguments |
| Emit `.rmeta` and `.rlib` together | `--emit=dep-info,metadata,link` in `src/compiler/mod.rs` | Already emitted both from one rustc invocation; Ninja consumes both |
| Stable per-unit metadata | Cargo's unit hash / `-C metadata` | FNV-1a hash of crate name, crate type, target, profile, and features |
| Reproducible absolute paths | `--remap-path-prefix` handling | Workspace cwd mapped to `.`; cache mapped to `/cargo/registry` |
| `-Zembed-metadata=no` on nightly | `src/compiler/mod.rs`, gated on nightly | Not adopted: RMake supports stable rustc, and `.rmeta` is already emitted |
| Jobserver-aware parallelism | `src/compiler/build_runner/mod.rs` | Ninja owns scheduling; small crates use one CGU, large crates use host cores |

Cargo's fingerprint model is richer than Ninja's mtime graph: it hashes compiler
flags, features, target metadata, environment, and dependency fingerprints.
RMake keeps Ninja for scheduling and adds a content-addressed global rlib cache;
v1.0.0 closes the most visible compiler-flag gaps rather than cloning Cargo's
fingerprint database.

## Changes

### Response files

`src/generator.rs` defines `rustc_rsp`, `rustc_lib_rsp`, and `rustc_test_rsp`.
Ninja requires `rspfile` and `rspfile_content` on the **rule**, so the rule uses
`rspfile = $rspfile_path` and each edge supplies its own `rspfile_path`.
Arguments are stored with a `\037` separator and expanded by:

```sh
tr '\037' '\n' < $rspfile > $rsp_args
rustc @$rsp_args ...
rm -f $rsp_args
```

This preserves quoted `--cfg 'feature="..."'` values while keeping the command
line short. `RMAKE_RSP=0` disables the path; Windows keeps direct command lines.

### Metadata and path remapping

Every unit receives `-C metadata=<16 hex digits>` derived from its crate name,
crate type, target, profile, and feature set. Workspace and cache paths are
remapped with `--remap-path-prefix`; `RMAKE_REMAP_PATHS=0` disables it.

### Pre-flight parity

`src/preflight.rs` no longer carries its own debug/release constants. It calls
`generator::preflight_profile_flags`, `generator::metadata_flag`, and
`generator::remap_path_flags`, so a metadata check uses the same codegen units,
panic strategy, strip setting, metadata hash, and path remapping as the build.

### Windows correctness

Two release blockers were fixed after CI exposed them:

- Canonicalized local crate paths start with `\\?\` and contain a drive colon.
  `fetcher::strip_verbatim_prefix` removes the verbatim prefix, and
  `generator::ninja_escape` escapes `:`, `$`, and spaces in build lines.
- `bootstrap.py` renames an extensionless PE image to `rmake.exe` before CLI
  integration tests run.

`bootstrap.sh` and `bootstrap.py` also build the production binary before the
test suite, because the CLI tests execute `./rmake`.

## Validation

Ruffle web, 4 vCPU, release, clean Cargo target and clean RMake state:

| Metric | Cargo 1.100.1 | RMake 1.0.0 |
|--------|---------------|-------------|
| Cold build | 170.58 s | **169.81 s** |
| Incremental (`touch web/src/lib.rs`) | 5.36 s | **4.20 s** |
| No-op | 0.30 s | **0.12 s** |
| Raw wasm | 18,099,743 B | **17,723,576 B** |
| wasm-bindgen wasm | 15,955,356 B | **15,569,162 B** |
| Cold user CPU | 531.34 s | **502.37 s** |
| Cold peak RSS | 1,771,576 KiB | 2,512,016 KiB |

RMake wins cold wall time even though its number includes the extra
`wasm-bindgen` step. The full test suite is 210 tests. GitHub Actions passes on
Ubuntu, Windows, and macOS, and the `v1.0.0` release publishes Linux, Windows,
and both macOS archives.
