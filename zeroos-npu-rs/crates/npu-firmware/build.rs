use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let link_ld = manifest_dir.join("link.ld");
    let crt0_s = manifest_dir.join("asm/crt0_boot.S");
    let op_entry_s = manifest_dir.join("asm/op_entry.S");
    println!("cargo:rerun-if-changed={}", link_ld.display());
    println!("cargo:rerun-if-changed={}", crt0_s.display());
    println!("cargo:rerun-if-changed={}", op_entry_s.display());
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv32") {
        println!("cargo:rustc-link-arg=-T{}", link_ld.display());
        println!("cargo:rustc-link-arg=--gc-sections");
    }
}
