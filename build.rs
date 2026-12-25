// Compile only the C++ side that remains: the PipeWire video node bridge and the pinned
// pw-video-simple-interface submodule. Everything else in this crate is Rust.
fn main() {
    println!("cargo:rerun-if-changed=cpp/pw_bridge.cpp");
    println!("cargo:rerun-if-changed=lib/pw-video-simple-interface/src/pwvideo.cpp");
    println!("cargo:rerun-if-changed=lib/pw-video-simple-interface/src/pwvideo.hpp");

    let pipewire = pkg_config::Config::new()
        .probe("libpipewire-0.3")
        .expect("libpipewire-0.3 development files are required for the overlay");

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++20")
        .opt_level(2)
        .include("lib/pw-video-simple-interface/src")
        .include("cpp")
        .file("lib/pw-video-simple-interface/src/pwvideo.cpp")
        .file("cpp/pw_bridge.cpp");
    for path in &pipewire.include_paths {
        build.include(path);
    }
    build.define("_REENTRANT", None);
    build.compile("pwvideo_bridge");
    println!("cargo:rustc-link-lib=pthread");
    println!("cargo:rustc-link-lib=m");
}
