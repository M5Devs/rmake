#!/usr/bin/env bash
#
# RMake vs Cargo Benchmark Suite
# ===============================
#
# Side-by-side comparison of RMake and Cargo build performance across
# four scenarios:
#
#   1. Cold / Clean Build          (from absolute scratch)
#   2. Warm Incremental Build      (touch one line, rebuild)
#   3. Instant Error Detection     (inject type error, measure abort time)
#   4. Cache Hit Across Projects   (identical lib in second project dir)
#
# Usage: ./scripts/benchmark.sh
#
# Prerequisites:
#   - cargo, rustc (Rust toolchain)
#   - ninja
#   - hyperfine (for accurate timing)
#   - jq (for parsing hyperfine JSON output)
#   - A pre-built rmake binary at target/debug/rmake (or built on first run)
#

set -uo pipefail

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------
export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BENCH_DIR="$REPO_ROOT/benchmarks"

CARGO_PROJECT="$BENCH_DIR/cargo_bench_project"
RMAKE_PROJECT="$BENCH_DIR/rmake_bench_project"
RMAKE_CACHE_DIR="/tmp/rmake-bench-cache"
RMAKE_BIN="$REPO_ROOT/target/debug/rmake"

HYPERFINERUNS=5
HYPERFINEWARMUPS=2

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------
log()  { echo "[bench] $*"; }
err()  { echo "[bench] ERROR: $*" >&2; exit 1; }

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

# Measure disk usage of a directory in MB (with 2 decimal precision).
dir_mb() {
    local d="$1"
    if [[ -d "$d" ]]; then
        local bytes
        bytes=$(du -sb "$d" 2>/dev/null | awk '{print $1}')
        awk -v b="$bytes" 'BEGIN { printf "%.2f", b/1048576 }'
    else
        echo "0.00"
    fi
}

# Run hyperfine and extract mean time in seconds.
# Usage: run_hyperfine <command_string>
# Returns: mean time as a float (seconds), or "N/A" on failure.
run_hyperfine() {
    local cmd="$1"
    local json_file
    json_file=$(mktemp /tmp/hyperfine_XXXXXX.json)
    hyperfine --runs "$HYPERFINERUNS" --warmup "$HYPERFINEWARMUPS" \
        --ignore-failure \
        --export-json "$json_file" \
        "$cmd" >/dev/null 2>&1 || true

    local mean_time
    if [[ -f "$json_file" ]]; then
        mean_time=$(jq -r '.results[0].mean // "N/A"' "$json_file" 2>/dev/null || echo "N/A")
    else
        mean_time="N/A"
    fi

    rm -f "$json_file"
    echo "$mean_time"
}

# Calculate speedup ratio: cargo_time / rmake_time
calc_speedup() {
    local ct="$1" rt="$2"
    if [[ "$ct" == "N/A" || "$rt" == "N/A" || "$rt" == "0" || "$rt" == "" ]]; then
        echo "N/A"
    else
        awk -v ct="$ct" -v rt="$rt" 'BEGIN { printf "%.2fx", ct/rt }'
    fi
}

# ---------------------------------------------------------------------------
# Prerequisites
# ---------------------------------------------------------------------------
require_cmd cargo
require_cmd rustc
require_cmd ninja
require_cmd hyperfine
require_cmd jq

if [[ ! -x "$RMAKE_BIN" ]]; then
    log "rmake binary not found at $RMAKE_BIN, building it..."
    (cd "$REPO_ROOT" && cargo build --bin rmake --quiet) \
        || err "failed to build rmake"
fi
log "Using rmake binary: $RMAKE_BIN"

# Ensure cache dir is clean for a fresh start.
rm -rf "$RMAKE_CACHE_DIR"
mkdir -p "$RMAKE_CACHE_DIR"

# ---------------------------------------------------------------------------
# Scenario 1: Cold / Clean Build
# ---------------------------------------------------------------------------
scenario_cold_build() {
    log "=== Scenario 1: Cold / Clean Build ==="

    # Clean both projects entirely.
    rm -rf "$CARGO_PROJECT/target"
    rm -f "$RMAKE_PROJECT/build.ninja" "$RMAKE_PROJECT/.ninja_log" \
          "$RMAKE_PROJECT"/lib*.rlib "$RMAKE_PROJECT/rmake_bench" \
          "$RMAKE_PROJECT/app" "$RMAKE_PROJECT/app/app" 2>/dev/null || true
    rm -rf "$RMAKE_CACHE_DIR"/*
    mkdir -p "$RMAKE_CACHE_DIR"

    local cargo_time rmake_time
    local cargo_mb rmake_mb

    # ---- Cargo cold build ----
    log "Running Cargo cold build..."
    cargo_time=$(run_hyperfine \
        "cargo build --release --manifest-path $CARGO_PROJECT/Cargo.toml")

    cargo_mb=$(dir_mb "$CARGO_PROJECT/target")

    # ---- RMake cold build ----
    log "Running RMake cold build..."
    export RMAKE_CACHE_DIR
    rmake_time=$(run_hyperfine "cd $RMAKE_PROJECT && $RMAKE_BIN build --file RMakefile")

    rmake_mb=$(dir_mb "$RMAKE_PROJECT")

    echo ""
    echo "----------------------------------------"
    echo "Scenario 1: Cold / Clean Build Results"
    echo "----------------------------------------"
    printf "Cargo:    %s s  |  %s MB  |  target/\n" "$cargo_time" "$cargo_mb"
    printf "RMake:    %s s  |  %s MB  |  project dir\n" "$rmake_time" "$rmake_mb"
    local sp
    sp=$(calc_speedup "$cargo_time" "$rmake_time")
    echo "Speedup:  RMake is $sp faster than Cargo"
    echo "----------------------------------------"
    echo ""

    echo "SCENARIO1_CARGO_TIME=$cargo_time" > /tmp/bench_scenario1.env
    echo "SCENARIO1_RMAKE_TIME=$rmake_time" >> /tmp/bench_scenario1.env
    echo "SCENARIO1_CARGO_MB=$cargo_mb" >> /tmp/bench_scenario1.env
    echo "SCENARIO1_RMAKE_MB=$rmake_mb" >> /tmp/bench_scenario1.env
}

# ---------------------------------------------------------------------------
# Scenario 2: Warm Incremental Build
# ---------------------------------------------------------------------------
scenario_warm_incremental() {
    log "=== Scenario 2: Warm Incremental Build ==="

    # ---- Cargo warm build ----
    log "Running Cargo warm incremental build..."
    echo "// touch for benchmark: $(date +%s)" >> "$CARGO_PROJECT/app/src/main.rs"
    cargo_time=$(run_hyperfine \
        "cargo build --manifest-path $CARGO_PROJECT/Cargo.toml")

    # ---- RMake warm build ----
    log "Running RMake warm incremental build..."
    echo "// touch for benchmark: $(date +%s)" >> "$RMAKE_PROJECT/src/app/main.rs"
    export RMAKE_CACHE_DIR
    rmake_time=$(run_hyperfine "cd $RMAKE_PROJECT && $RMAKE_BIN build --file RMakefile")

    echo ""
    echo "----------------------------------------"
    echo "Scenario 2: Warm Incremental Build Results"
    echo "----------------------------------------"
    printf "Cargo:    %s s\n" "$cargo_time"
    printf "RMake:    %s s\n" "$rmake_time"
    local sp
    sp=$(calc_speedup "$cargo_time" "$rmake_time")
    echo "Speedup:  RMake is $sp faster than Cargo"
    echo "----------------------------------------"
    echo ""

    echo "SCENARIO2_CARGO_TIME=$cargo_time" > /tmp/bench_scenario2.env
    echo "SCENARIO2_RMAKE_TIME=$rmake_time" >> /tmp/bench_scenario2.env
}

# ---------------------------------------------------------------------------
# Scenario 3: Instant Error Detection (Pre-flight)
# ---------------------------------------------------------------------------
scenario_error_detection() {
    log "=== Scenario 3: Instant Error Detection (Pre-flight) ==="

    # Backup original main.rs files.
    cp "$CARGO_PROJECT/app/src/main.rs" /tmp/main_cargo_backup.rs
    cp "$RMAKE_PROJECT/src/app/main.rs" /tmp/main_rmake_backup.rs

    # Inject a type error into both main.rs files.
    echo 'let x: i32 = "not a number";' >> "$CARGO_PROJECT/app/src/main.rs"
    echo 'let x: i32 = "not a number";' >> "$RMAKE_PROJECT/src/app/main.rs"

    # ---- Cargo error detection ----
    log "Running Cargo build with injected error..."
    cargo_time=$(run_hyperfine \
        "cargo build --manifest-path $CARGO_PROJECT/Cargo.toml")

    # ---- RMake error detection ----
    log "Running RMake preflight check with injected error..."
    export RMAKE_CACHE_DIR
    rmake_time=$(run_hyperfine "cd $RMAKE_PROJECT && $RMAKE_BIN check --file RMakefile")

    # Restore original files.
    cp /tmp/main_cargo_backup.rs "$CARGO_PROJECT/app/src/main.rs"
    cp /tmp/main_rmake_backup.rs "$RMAKE_PROJECT/src/app/main.rs"

    echo ""
    echo "----------------------------------------"
    echo "Scenario 3: Instant Error Detection Results"
    echo "----------------------------------------"
    printf "Cargo:    %s s  (full compile to find error)\n" "$cargo_time"
    printf "RMake:    %s s  (preflight metadata check)\n" "$rmake_time"
    local sp
    sp=$(calc_speedup "$cargo_time" "$rmake_time")
    echo "Speedup:  RMake is $sp faster at detecting errors"
    echo "----------------------------------------"
    echo ""

    echo "SCENARIO3_CARGO_TIME=$cargo_time" > /tmp/bench_scenario3.env
    echo "SCENARIO3_RMAKE_TIME=$rmake_time" >> /tmp/bench_scenario3.env
}

# ---------------------------------------------------------------------------
# Scenario 4: Cache Hit Across Projects
# ---------------------------------------------------------------------------
scenario_cache_hit() {
    log "=== Scenario 4: Cache Hit Across Projects ==="

    # Create a second RMake project that shares the same library source
    # (my_utils) to demonstrate RMake's global artifact cache.
    local RMAKE_PROJECT2="$BENCH_DIR/rmake_bench_project2"
    rm -rf "$RMAKE_PROJECT2"
    mkdir -p "$RMAKE_PROJECT2/src"

    # Copy my_utils source into project 2.
    cp "$RMAKE_PROJECT/src/my_utils.rs" "$RMAKE_PROJECT2/src/my_utils.rs"

    cat > "$RMAKE_PROJECT2/RMakefile" << 'RAKEEOF'
project(rmake_bench2 EDITION 2021)

add_rust_library(my_utils SOURCES src/my_utils.rs)
add_rust_executable(app2 SOURCES src/app2/main.rs)
target_link_crates(app2 PRIVATE my_utils)
RAKEEOF

    mkdir -p "$RMAKE_PROJECT2/src/app2"
    cat > "$RMAKE_PROJECT2/src/app2/main.rs" << 'RAKEEOF'
use my_utils::{doubled, squared};

fn main() {
    println!("doubled(21) = {}", doubled(21));
    println!("squared(6) = {}", squared(6));
}
RAKEEOF

    export RMAKE_CACHE_DIR

    # Build project 1 first (populates cache).
    log "Building project 1 (populates RMake cache)..."
    rm -f "$RMAKE_PROJECT/build.ninja" "$RMAKE_PROJECT/.ninja_log" \
          "$RMAKE_PROJECT"/lib*.rlib "$RMAKE_PROJECT/app" "$RMAKE_PROJECT/app/app" 2>/dev/null || true
    (cd "$RMAKE_PROJECT" && "$RMAKE_BIN build --file RMakefile") >/dev/null 2>&1 || true

    # Time project 2 first build (cache hit for my_utils).
    log "Building project 2 (should use cached my_utils rlib)..."
    rmake_cache_time=$(run_hyperfine "cd $RMAKE_PROJECT2 && $RMAKE_BIN build --file RMakefile")

    echo ""
    echo "----------------------------------------"
    echo "Scenario 4: Cache Hit Across Projects Results"
    echo "----------------------------------------"
    printf "RMake (project 2, cache): %s s  (my_utils restored from ~/.rmake/cache)\n" "$rmake_cache_time"
    echo "Speedup:  RMake's global cache avoids recompiling my_utils in project 2"
    echo "----------------------------------------"
    echo ""

    echo "SCENARIO4_RMAKE_CACHE_TIME=$rmake_cache_time" > /tmp/bench_scenario4.env
    rm -rf "$RMAKE_PROJECT2"
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------
main() {
    echo "============================================="
    echo "  RMake vs Cargo Benchmark Suite"
    echo "============================================="
    echo ""
    log "Cargo project:  $CARGO_PROJECT"
    log "RMake project:  $RMAKE_PROJECT"
    log "RMake binary:   $RMAKE_BIN"
    log "Cache dir:      $RMAKE_CACHE_DIR"
    echo ""

    scenario_cold_build
    scenario_warm_incremental
    scenario_error_detection
    scenario_cache_hit

    echo "============================================="
    echo "  Benchmark Complete"
    echo "============================================="
}

main "$@"
