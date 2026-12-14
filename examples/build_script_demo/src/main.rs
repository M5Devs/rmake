include!(concat!(env!("OUT_DIR"), "/generated.rs"));

fn main() {
    #[cfg(has_generated)]
    println!("{}", message());

    #[cfg(not(has_generated))]
    println!("build.rs did not set has_generated");
}
