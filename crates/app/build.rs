//! Gives Lifeboat.exe its icon and version details on Windows. Linux needs nothing here.
//!
//! Uses windres from MinGW (Debian: mingw-w64), which is what a cross-build from Linux
//! has. A Windows build with Visual Studio's tools gets no icon in Explorer, but still
//! shows it on its window and in the Start menu.

fn main() {
    println!("cargo:rerun-if-changed=../../dist/icons/lifeboat.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = std::fs::canonicalize("../../dist/icons/lifeboat.ico").unwrap();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let nums = version.replace('.', ",") + ",0";
    let rc = out.join("lifeboat.rc");
    std::fs::write(
        &rc,
        format!(
            r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "Lifeboat backup and recovery"
      VALUE "ProductName", "Lifeboat"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "OriginalFilename", "Lifeboat.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
            ico = ico.display().to_string().replace('\\', "/")
        ),
    )
    .unwrap();
    let obj = out.join("lifeboat-res.o");
    let windres = ["x86_64-w64-mingw32-windres", "windres"].into_iter().find(|w| {
        std::process::Command::new(w).arg("-i").arg(&rc).arg("-o").arg(&obj).status().is_ok_and(|s| s.success())
    });
    match windres {
        Some(_) => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        None => println!("cargo:warning=windres not found: Lifeboat.exe gets no icon of its own"),
    }
}
