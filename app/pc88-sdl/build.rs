//! Links clang's runtime on macOS for the statically linked SDL.
//!
//! SDL's Objective-C code checks the OS version with `@available`, which
//! compiles to calls to `__isPlatformVersionAtLeast` in `libclang_rt.osx.a`.
//! Rust links with `-nodefaultlibs`, so that archive is not linked on its
//! own. The directive applies to every binary that links this crate, tests
//! included.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let output = Command::new("xcrun")
        .args(["clang", "--print-file-name=libclang_rt.osx.a"])
        .output()
        .expect("run xcrun clang; install the Xcode Command Line Tools");
    let runtime = String::from_utf8(output.stdout).expect("clang printed a UTF-8 path");
    let runtime = Path::new(runtime.trim());
    assert!(
        output.status.success() && runtime.is_file(),
        "libclang_rt.osx.a was not found ({})",
        runtime.display()
    );
    let directory = runtime.parent().expect("the runtime is in a directory");
    println!("cargo:rustc-link-search=native={}", directory.display());
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
}
