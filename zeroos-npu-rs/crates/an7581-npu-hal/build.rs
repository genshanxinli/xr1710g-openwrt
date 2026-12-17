fn main() {
    println!("cargo:rerun-if-changed=asm/hot_kernels.S");
}
