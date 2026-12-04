use my_utils::{doubled, squared};

/// Math operations that depend on my_utils.
pub fn compute(a: i32, b: i32) -> i32 {
    doubled(a) + squared(b)
}

pub fn sum_of_squares(values: &[i32]) -> i32 {
    values.iter().map(|v| squared(*v)).sum()
}
