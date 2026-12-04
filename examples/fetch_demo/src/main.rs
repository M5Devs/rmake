use itoa::Buffer;

fn main() {
    let mut buf = Buffer::new();
    let s = buf.format(42);
    println!("{s}");
}
