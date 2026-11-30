//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        println!("cargo:rustc-link-arg-bin=usql=-Wl,-no_exported_symbols");
        println!("cargo:rustc-link-arg-bin=usql=-Wl,-dead_strip");
    } else if target_os == "linux" {
        println!("cargo:rustc-link-arg-bin=usql=-Wl,--gc-sections");
    }
}
