//! Host proof of native Rust Debian extraction; not yet Android JNI wiring.
//! cargo run -p apkforge-runtime --example install_debian -- <archive.tar.gz> <destination>
use apkforge_runtime::{DEBIAN_ARM64_SHA256, install_pinned_rootfs};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: install_debian <verified.tar.gz> <new-dir>".into());
    }
    let report = install_pinned_rootfs(&args[1], &args[2], DEBIAN_ARM64_SHA256)?;
    println!("Debian rootfs unpacked in native Rust: {report:?}");
    Ok(())
}
