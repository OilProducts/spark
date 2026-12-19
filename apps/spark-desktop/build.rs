fn main() {
    tauri_build::build();
    // Tauri links the Common Controls v6 manifest only into binaries. The
    // desktop integration tests also import TaskDialogIndirect on Windows.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let out = std::env::var("OUT_DIR").unwrap();
        println!("cargo:rustc-link-arg-tests={out}/resource.lib");
    }
}
