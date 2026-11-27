//! Builds the small C function that formats the cores' log messages (see src/log.c).
fn main() {
    println!("cargo:rerun-if-changed=src/log.c");
    cc::Build::new().file("src/log.c").compile("limoniter_retro_log");
}
