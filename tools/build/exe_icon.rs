// Shared by the hub-app and hub-logger build scripts via include!().
// Embeds assets/icon/avatar-hub.ico as the .exe icon (Explorer, pinned shortcuts, Alt+Tab).
// Uses the Windows SDK resource compiler when it is installed; otherwise it warns and builds an
// exe without an icon rather than failing the build.

fn embed_exe_icon() {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest.join("../../assets/icon/avatar-hub.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe (Windows SDK) not found; building without an exe icon");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let script = out.join("avatar-hub-icon.rc");
    let res = out.join("avatar-hub-icon.res");
    let ico = ico.canonicalize().expect("icon file");
    // rc.exe wants backslashes doubled inside the quoted path.
    let ico_text = ico.display().to_string().replace("\\\\?\\", "").replace('\\', "\\\\");
    std::fs::write(&script, format!("1 ICON \"{ico_text}\"\n")).unwrap();
    let status = Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(&script)
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed");
    println!("cargo:rustc-link-arg-bins={}", res.display());

    fn find_rc() -> Option<PathBuf> {
        let root = Path::new(&std::env::var_os("ProgramFiles(x86)")?).join(r"Windows Kits\10\bin");
        let mut versions: Vec<_> = std::fs::read_dir(root)
            .ok()?
            .flatten()
            .map(|entry| entry.path().join("x64").join("rc.exe"))
            .filter(|path| path.is_file())
            .collect();
        versions.sort();
        versions.pop()
    }
}
