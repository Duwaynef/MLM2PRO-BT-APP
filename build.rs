//! Embeds the application icon into the Windows executable, and the tag of the
//! release being built (see `src/updates.rs`) into all of them.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icons8-golf-48.ico");
    println!("cargo:rerun-if-env-changed=MLM2PRO_RELEASE_TAG");

    // Empty unless the release workflow builds a tag.
    let tag = std::env::var("MLM2PRO_RELEASE_TAG").unwrap_or_default();
    println!("cargo:rustc-env=MLM2PRO_RELEASE_TAG={}", tag.trim());

    // `cfg(windows)` is the build host, where `winresource` is available.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icons8-golf-48.ico");
        // A missing resource compiler costs the icon, not the build.
        if let Err(e) = resource.compile() {
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
