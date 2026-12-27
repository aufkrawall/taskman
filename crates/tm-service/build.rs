include!("../build_support/version_resource.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../build_support/version_resource.rs");
    // The artifact's OS, not the build machine's: see tm-app's build.rs.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version = write_version_resource("TRusty Task Man Core Service", "taskman-service.exe");
        println!("cargo:rustc-link-arg-bins={}", version.display());
        load_dlls_from_system32_only();
    }
}
