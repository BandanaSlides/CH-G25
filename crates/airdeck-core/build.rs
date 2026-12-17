fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Err(err) = pkg_config::Config::new()
        .atleast_version("2.0")
        .probe("mpv")
    {
        // Fallback for older pkg-config version numbering (e.g. 0.37.0 or 1.x)
        if let Err(err2) = pkg_config::probe_library("mpv") {
            println!("cargo:warning=pkg-config failed to find libmpv ({err}; {err2}); linking -lmpv directly");
            println!("cargo:rustc-link-lib=mpv");
        }
    }
}
