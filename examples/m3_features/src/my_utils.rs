pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

/// Intentionally unused; demonstrates that `-A dead_code` silences the
/// dead_code warning for this library target.
fn unused_helper() -> i32 {
    42
}
