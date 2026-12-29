#![windows_subsystem = "windows"]
mod audio;
mod config;
mod pipeline;
mod text_utils;
mod translator;
mod ui;
mod vad;
mod whisper;

use config::{log_line, APP_TITLE};
use ui::TranslatorApp;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 单实例：同一程序目录只允许运行一个实例；重复启动时通知已有实例显示控制条（例如从托盘恢复）并退出
fn single_instance_check() -> bool {
    let dir = config::base_dir().to_string_lossy().to_string();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&dir, &mut hasher);
    let hash = std::hash::Hasher::finish(&hasher);
    let name = wide(&format!("Local\\RealtimeTranslator_{:x}", hash));
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            return true;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 通知已运行实例把控制条从托盘恢复出来
            let flag = config::base_dir().join(".show_bar");
            let _ = std::fs::write(&flag, b"1");
            return false;
        }
    }
    true
}

fn main() {
    if !single_instance_check() {
        return;
    }
    let options = ui::native_options();
    let result = eframe::run_native(
        APP_TITLE,
        options,
        Box::new(|cc| Ok(Box::new(TranslatorApp::new(cc)))),
    );
    if let Err(e) = result {
        log_line(&format!("eframe 运行失败：{}", e));
        unsafe {
            let msg = wide(&format!("实时字幕翻译启动失败：\n{}\n\n请查看同目录 logs\\app.log。", e));
            let title = wide(APP_TITLE);
            MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
        }
    }
}