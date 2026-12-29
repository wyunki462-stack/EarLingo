fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let rc = format!("{}\\assets\\app.rc", manifest);
    let res = format!("{}\\assets\\app.res", manifest);
    let status = std::process::Command::new("windres").args([&rc, "-O", "coff", "-o", &res]).status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", res);
        }
        _ => {
            println!("cargo:warning=windres 未找到或资源编译失败，exe 将不带图标资源");
        }
    }
    // GNU 工具链：隐藏控制台窗口（Windows GUI 子系统）
    println!("cargo:rustc-link-arg-bins=-mwindows");
}