// Embeds the manifest (needed for layered child windows on the desktop).
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=app.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{dir}/app.manifest");
    } else {
        let out = std::env::var("OUT_DIR").unwrap();
        std::fs::write(format!("{out}/app.rc"), format!("1 24 \"{dir}/app.manifest\"\n")).unwrap();
        let ok = std::process::Command::new("x86_64-w64-mingw32-windres")
            .args([format!("{out}/app.rc"), "-O".into(), "coff".into(), "-o".into(), format!("{out}/app.o")])
            .status().unwrap().success();
        assert!(ok, "windres failed");
        println!("cargo:rustc-link-arg-bins={out}/app.o");
    }
}
