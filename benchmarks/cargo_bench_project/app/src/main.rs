use itoa::Buffer;
use math_ops::{compute, sum_of_squares};
use my_utils::{doubled, format_number, squared};

fn main() {
    let a = 21;
    let b = 6;

    let result = compute(a, b);
    let squares = sum_of_squares(&[a, b, doubled(b)]);

    let mut buf = Buffer::new();
    let formatted = buf.format(result);

    println!("compute({}, {}) = {}", a, b, result);
    println!("sum_of_squares = {}", squares);
    println!("formatted result: {}", formatted);
    println!("doubled({}) = {}", b, doubled(b));
    println!("squared({}) = {}", a, squared(a));
    println!("format_number({}) = {}", result, format_number(result));
}
// touch for benchmark: 1796427330
// touch for benchmark: 1796427354
// touch for benchmark: 1796427390
// touch for benchmark: 1796427411
// touch for benchmark: 1796427451
let x: i32 = "not a number";
// touch for benchmark: 1796427476
