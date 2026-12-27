use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=assets/lanvoice.ico");
    slint_build::compile("ui/app.slint").unwrap();

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if let Err(e) = embed_windows_resources() {
            // The icon is cosmetic: never fail the build because of it.
            println!("cargo:warning=未能嵌入 Windows 图标/版本资源：{e}");
        }
    }
}

/// Locate `rc.exe` (Windows SDK resource compiler) or a caller-provided `RC_EXE`.
fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RC_EXE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let c = dir.join("rc.exe");
            if c.is_file() {
                return Some(c);
            }
        }
    }
    for base in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let Ok(rd) = std::fs::read_dir(base) else { continue };
        let mut versions: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("x64").join("rc.exe").is_file())
            .collect();
        versions.sort();
        if let Some(v) = versions.pop() {
            return Some(v.join("x64").join("rc.exe"));
        }
    }
    None
}

fn embed_windows_resources() -> Result<(), String> {
    let rc = find_rc().ok_or("未找到 Windows SDK 的 rc.exe（可设置 RC_EXE 指定）")?;
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").map_err(|_| "缺少 OUT_DIR")?);
    let manifest =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "缺少 CARGO_MANIFEST_DIR")?);
    let ico = manifest.join("assets").join("lanvoice.ico");
    if !ico.is_file() {
        return Err(format!("缺少图标文件 {}", ico.display()));
    }

    // RC treats backslashes as escapes inside strings, so double them.
    let ico_rc = ico.to_string_lossy().replace('\\', "\\\\");
    let script = format!(
        "#pragma code_page(65001)\n\
         1 ICON \"{ico_rc}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION 0,1,0,0\n\
         PRODUCTVERSION 0,1,0,0\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"080404B0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"LAN Voice\"\n\
               VALUE \"FileDescription\", \"LAN Voice - 局域网语音通话\"\n\
               VALUE \"FileVersion\", \"0.1.0\"\n\
               VALUE \"InternalName\", \"lanvoice\"\n\
               VALUE \"OriginalFilename\", \"lanvoice.exe\"\n\
               VALUE \"ProductName\", \"LAN Voice\"\n\
               VALUE \"ProductVersion\", \"0.1.0\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x0804, 1200\n\
           END\n\
         END\n"
    );

    let rc_path = out_dir.join("lanvoice.rc");
    let res_path = out_dir.join("lanvoice.res");
    std::fs::write(&rc_path, script).map_err(|e| format!("写 rc 失败：{e}"))?;
    let output = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .output()
        .map_err(|e| format!("执行 rc.exe 失败：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "rc.exe 返回 {}：{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
    Ok(())
}
