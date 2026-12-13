fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rerun-if-changed=src/network.m");
        cc::Build::new()
            .file("src/network.m")
            .flag("-fobjc-arc")
            .compile("network");
        for framework in ["Foundation", "SystemConfiguration", "IOKit"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
