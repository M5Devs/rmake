use std::env;
use std::fs;
use std::path::Path;

fn main() {
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    fs::write(
        Path::new(&out_dir).join("generated.rs"),
        "pub fn message() -> &'static str { \"Hello from build.rs!\" }\n",
    )
    .expect("write generated.rs");
    println!("cargo:rustc-cfg=has_generated");
    println!("cargo:rerun-if-changed=build.rs");
}
