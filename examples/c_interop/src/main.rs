extern "C" {
    fn c_multiply(a: i32, b: i32) -> i32;
}

fn main() {
    let result = unsafe { c_multiply(6, 7) };
    println!("c_multiply(6, 7) = {}", result);
}
