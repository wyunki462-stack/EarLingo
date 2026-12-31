//! 配置、语言/预设常量、路径与日志（与旧版 config.json 完全兼容）。
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const APP_TITLE: &str = "EarLingo";
pub const VERSION: &str = "2.0.0-rust";
pub const ASR_MODEL: &str = "deepdml/faster-whisper-large-v3-turbo-ct2";
pub const DEFAULT_BASALT_DIR: &str = r"D:\ComputerTools\LocalAI\basalt";
pub const DEFAULT_BASALT_MODEL: &str = r"D:\ComputerTools\LocalAI\Models\Qwen4-35B-A3B-Unbound-Calib\Qwen4-35B-A3B-Unbound-v1.2-GPTQ-NVFP4-MXFP8L4-DFlash2-v072.basalt";
pub const BASALT_ALIAS: &str = "qwen4-translator";
pub const DEFAULT_LOCAL_SERVER_EXE: &str = r"D:\ComputerTools\LocalAI\Dongfangshuo-Qwen3.8-27B-NSFW-Novel\llama.cpp\llama-server.exe";
pub const DEFAULT_LOCAL_MODEL_PATH: &str = r"D:\ComputerTools\LocalAI\Models\Hy-MT3-7B-heresy-ara-GGUF\Hy-MT3-7B-heresy-ara-Q6_K.gguf";

pub fn base_dir() -> &'static PathBuf {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    })
}

pub fn config_path() -> PathBuf {
    base_dir().join("config.json")
}
pub fn logs_dir() -> PathBuf {
    base_dir().join("logs")
}
pub fn configs_dir() -> PathBuf {
    base_dir().join("configs")
}

pub fn now_hms() -> String {
    #[cfg(windows)]
    unsafe {
        let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st);
        format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
    }
    #[cfg(not(windows))]
    {
        "00:00:00".to_string()
    }
}

pub fn log_line(msg: &str) {
    let _ = fs::create_dir_all(logs_dir());
    let line = format!("{} INFO {}\n", now_hms(), msg);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(logs_dir().join("app.log")) {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn truncate_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 解析字幕色号：支持 `#RRGGBB`、`RRGGBB`、`#RGB`、`RGB`（忽略首尾空格与大小写）。
pub fn parse_hex_color(input: &str) -> Option<(u8, u8, u8)> {
    let t = input.trim().trim_start_matches('#');
    let bytes = t.as_bytes();
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    match bytes.len() {
        3 => {
            let r = hex(bytes[0])?;
            let g = hex(bytes[1])?;
            let b = hex(bytes[2])?;
            Some((r * 17, g * 17, b * 17))
        }
        6 => {
            let mut out = [0u8; 3];
            for i in 0..3 {
                out[i] = hex(bytes[i * 2])? * 16 + hex(bytes[i * 2 + 1])?;
            }
            Some((out[0], out[1], out[2]))
        }
        _ => None,
    }
}

/// 把字幕色号规范成 `#RRGGBB`；空字符串表示“默认颜色”（普通模式白色、透明模式黑色）。
pub fn normalize_hex_color(input: &str) -> String {
    let t = input.trim();
    if t.is_empty() {
        return String::new();
    }
    match parse_hex_color(t) {
        Some((r, g, b)) => format!("#{:02X}{:02X}{:02X}", r, g, b),
        None => String::new(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub source_language: String,
    pub target_language: String,
    pub translation_backend: String,
    pub asr_model: String,
    pub device_mode: String,
    pub model_dir: String,
    pub audio_device_index: i32,
    pub vad_aggressiveness: i32,
    pub basalt_dir: String,
    pub basalt_model: String,
    pub basalt_port: u16,
    pub cloud_preset: String,
    pub cloud_base_url: String,
    pub cloud_api_key: String,
    pub cloud_model: String,
    pub local_preset: String,
    pub local_base_url: String,
    pub local_model: String,
    /// 本地 llama.cpp 服务自动启动（配合 local_api 后端使用）
    pub local_auto_start: bool,
    pub local_server_exe: String,
    pub local_model_path: String,
    pub local_ctx: u16,
    pub show_original: bool,
    pub font_size: i32,
    /// 字幕文字色号：空 = 默认（普通模式白色 / 透明模式黑色）；或 #RRGGBB（如 #FFE14D）
    pub subtitle_color: String,
    pub opacity: i32,
    pub click_through: bool,
    pub hide_delay: i32,
    pub overlay_width: i32,
    /// 字幕窗高度（0 = 自动按内容高度；拖动字幕窗边缘后可固定高度）
    pub overlay_height: i32,
    /// 透明模式：字幕窗无背景、文字变黑
    pub overlay_transparent: bool,
    pub overlay_x: i32,
    pub overlay_y: i32,
    pub bar_x: i32,
    pub bar_y: i32,
    /// 控制条是否收起为精简模式（仅保留「实时字幕 正在监听系统声音」和「展开」按钮）
    pub bar_collapsed: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            source_language: "auto".into(),
            target_language: "system".into(),
            translation_backend: "basalt".into(),
            asr_model: ASR_MODEL.into(),
            device_mode: "auto".into(),
            model_dir: default_model_dir(),
            audio_device_index: -1,
            vad_aggressiveness: 2,
            basalt_dir: DEFAULT_BASALT_DIR.into(),
            basalt_model: DEFAULT_BASALT_MODEL.into(),
            basalt_port: 8093,
            cloud_preset: "deepseek".into(),
            cloud_base_url: "https://api.deepseek.com/v1".into(),
            cloud_api_key: String::new(),
            cloud_model: "deepseek-chat".into(),
            local_preset: "ollama".into(),
            local_base_url: "http://127.0.0.1:11434/v1".into(),
            local_model: "qwen3:8b".into(),
            local_auto_start: false,
            local_server_exe: String::new(),
            local_model_path: String::new(),
            local_ctx: 4096,
            show_original: true,
            font_size: 28,
            subtitle_color: String::new(),
            opacity: 70,
            click_through: false,
            hide_delay: 25,
            overlay_width: 1100,
            overlay_height: 0,
            overlay_transparent: false,
            overlay_x: -1,
            overlay_y: -1,
            bar_x: 36,
            bar_y: 36,
            bar_collapsed: false,
            extra: BTreeMap::new(),
        }
    }
}

pub fn default_model_dir() -> String {
    if let Ok(v) = std::env::var("RT_MODEL_DIR") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    if Path::new(r"D:\").exists() {
        r"D:\ComputerTools\LocalAI\RealtimeTranslator".to_string()
    } else {
        base_dir().join("models").to_string_lossy().to_string()
    }
}

impl AppConfig {
    pub fn sanitize(mut self) -> Self {
        if !SOURCE_LANGUAGES.iter().any(|(k, _)| *k == self.source_language) {
            self.source_language = "auto".into();
        }
        if !TARGET_LANGUAGES.iter().any(|(k, _)| *k == self.target_language) {
            self.target_language = "system".into();
        }
        if !TRANSLATION_BACKENDS.iter().any(|(k, _)| *k == self.translation_backend) {
            self.translation_backend = "basalt".into();
        }
        if !CLOUD_PRESETS.iter().any(|p| p.key == self.cloud_preset) {
            self.cloud_preset = "deepseek".into();
        }
        if !LOCAL_PRESETS.iter().any(|p| p.key == self.local_preset) {
            self.local_preset = "ollama".into();
        }
        self.cloud_base_url = self.cloud_base_url.trim().trim_end_matches('/').to_string();
        self.local_base_url = self.local_base_url.trim().trim_end_matches('/').to_string();
        self.cloud_model = self.cloud_model.trim().to_string();
        self.cloud_api_key = self.cloud_api_key.trim().to_string();
        self.local_model = self.local_model.trim().to_string();
        self.local_server_exe = self.local_server_exe.trim().to_string();
        self.local_model_path = self.local_model_path.trim().to_string();
        if self.local_ctx < 512 { self.local_ctx = 4096; }
        if self.local_ctx > 32768 { self.local_ctx = 32768; }
        if self.basalt_dir.trim().is_empty() {
            self.basalt_dir = DEFAULT_BASALT_DIR.into();
        }
        if self.basalt_model.trim().is_empty() {
            self.basalt_model = DEFAULT_BASALT_MODEL.into();
        }
        if self.basalt_port < 1024 {
            self.basalt_port = 8093;
        }
        if self.device_mode != "auto" && self.device_mode != "cpu" {
            self.device_mode = "auto".into();
        }
        if self.model_dir.trim().is_empty() {
            self.model_dir = default_model_dir();
        }
        self.vad_aggressiveness = self.vad_aggressiveness.clamp(0, 3);
        self.font_size = self.font_size.clamp(14, 64);
        self.subtitle_color = normalize_hex_color(&self.subtitle_color);
        self.opacity = self.opacity.clamp(20, 95);
        self.hide_delay = self.hide_delay.clamp(0, 300);
        self.overlay_width = self.overlay_width.clamp(300, 4000);
        self.overlay_height = self.overlay_height.clamp(0, 4000);
        if self.audio_device_index < -1 {
            self.audio_device_index = -1;
        }
        self.asr_model = ASR_MODEL.into();
        self
    }

    pub fn load() -> Self {
        let p = config_path();
        if !p.exists() {
            let cfg = AppConfig::default();
            cfg.save();
            return cfg;
        }
        match fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<AppConfig>(&s).ok()) {
            Some(c) => c.sanitize(),
            None => {
                log_line("读取 config.json 失败，使用默认配置");
                let cfg = AppConfig::default();
                cfg.save();
                cfg
            }
        }
    }

    pub fn save(&self) {
        let p = config_path();
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let tmp = p.with_extension("json.tmp");
            if fs::write(&tmp, s.as_bytes()).is_ok() {
                let _ = fs::rename(&tmp, &p);
            }
        }
    }
}

pub const SOURCE_LANGUAGES: &[(&str, &str)] = &[
    ("auto", "自动检测（推荐，按每句话判断语言）"),
    ("ja", "日语"),
    ("en", "英语"),
    ("zh", "中文"),
    ("ko", "韩语"),
    ("es", "西班牙语"),
    ("fr", "法语"),
    ("de", "德语"),
    ("ru", "俄语"),
    ("pt", "葡萄牙语"),
];

pub const TARGET_LANGUAGES: &[(&str, &str)] = &[
    ("system", "跟随系统设置"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("en", "English（英语）"),
    ("ja", "日本語（日语）"),
    ("ko", "한국어（韩语）"),
    ("es", "Español（西班牙语）"),
    ("fr", "Français（法语）"),
    ("de", "Deutsch（德语）"),
    ("ru", "Русский（俄语）"),
    ("pt", "Português（葡萄牙语）"),
    ("vi", "Tiếng Việt（越南语）"),
    ("th", "ไทย（泰语）"),
    ("id", "Bahasa Indonesia（印尼语）"),
    ("ar", "العربية（阿拉伯语）"),
];

pub const DEVICE_MODES: &[(&str, &str)] = &[
    ("auto", "自动（优先显卡，显存不足时回退 CPU）"),
    ("cpu", "仅使用 CPU"),
];

pub const TRANSLATION_BACKENDS: &[(&str, &str)] = &[
    ("basalt", "本地 Basalt 大模型（自动启动，退出自动关闭）"),
    ("cloud", "云端 API（OpenAI 兼容：DeepSeek / OpenAI / 通义千问等）"),
    ("local_api", "本地 OpenAI 兼容服务（Ollama / LM Studio / vLLM）"),
];

pub struct Preset {
    pub key: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    pub model: &'static str,
    pub env: &'static str,
}

pub const CLOUD_PRESETS: &[Preset] = &[
    Preset { key: "deepseek", label: "DeepSeek（推荐，速度快、中文好）", base_url: "https://api.deepseek.com/v1", model: "deepseek-chat", env: "DEEPSEEK_API_KEY" },
    Preset { key: "openai", label: "OpenAI", base_url: "https://api.openai.com/v1", model: "gpt-4o-mini", env: "OPENAI_API_KEY" },
    Preset { key: "dashscope", label: "阿里云百炼 · 通义千问", base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", model: "qwen-plus", env: "DASHSCOPE_API_KEY" },
    Preset { key: "siliconflow", label: "硅基流动 SiliconFlow", base_url: "https://api.siliconflow.cn/v1", model: "Qwen/Qwen3-8B", env: "SILICONFLOW_API_KEY" },
    Preset { key: "zhipu", label: "智谱 GLM", base_url: "https://open.bigmodel.cn/api/paas/v4", model: "glm-4-flash", env: "ZHIPUAI_API_KEY" },
    Preset { key: "moonshot", label: "月之暗面 Kimi", base_url: "https://api.moonshot.cn/v1", model: "moonshot-v1-8k", env: "MOONSHOT_API_KEY" },
    Preset { key: "openrouter", label: "OpenRouter", base_url: "https://openrouter.ai/api/v1", model: "openai/gpt-4o-mini", env: "OPENROUTER_API_KEY" },
    Preset { key: "custom", label: "自定义云端 API（OpenAI 兼容）", base_url: "", model: "", env: "OPENAI_API_KEY" },
];

pub const LOCAL_PRESETS: &[Preset] = &[
    Preset { key: "ollama", label: "Ollama（本机 11434 端口）", base_url: "http://127.0.0.1:11434/v1", model: "qwen3:8b", env: "" },
    Preset { key: "lmstudio", label: "LM Studio（本机 1234 端口）", base_url: "http://127.0.0.1:1234/v1", model: "", env: "" },
    Preset { key: "vllm", label: "vLLM / llama.cpp server（本机 8000 端口）", base_url: "http://127.0.0.1:8000/v1", model: "", env: "" },
    Preset { key: "custom_local", label: "自定义本地服务（OpenAI 兼容）", base_url: "", model: "", env: "" },
];

pub fn cloud_preset(key: &str) -> &'static Preset {
    CLOUD_PRESETS.iter().find(|p| p.key == key).unwrap_or(&CLOUD_PRESETS[0])
}
pub fn local_preset(key: &str) -> &'static Preset {
    LOCAL_PRESETS.iter().find(|p| p.key == key).unwrap_or(&LOCAL_PRESETS[0])
}

pub fn system_locale_name() -> String {
    if let Ok(v) = std::env::var("RT_TARGET_LANGUAGE") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    #[cfg(windows)]
    unsafe {
        let mut buf = [0u16; 85];
        let n = windows_sys::Win32::Globalization::GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32);
        if n > 0 {
            return String::from_utf16_lossy(&buf[..(n - 1) as usize]);
        }
    }
    "zh-CN".into()
}

pub fn normalize_locale_to_target(raw: &str) -> &'static str {
    let r = raw.replace('_', "-").to_ascii_lowercase();
    if r.starts_with("zh") {
        if ["tw", "hk", "mo", "hant"].iter().any(|x| r.contains(x)) {
            return "zh-TW";
        }
        return "zh-CN";
    }
    for code in ["ja", "ko", "en", "es", "fr", "de", "ru", "pt", "vi", "th", "id", "ar"] {
        if r.starts_with(code) {
            return TARGET_LANGUAGES.iter().find(|(k, _)| *k == code).map(|(k, _)| *k).unwrap_or("en");
        }
    }
    "zh-CN"
}

pub fn resolve_target_language(code: &str) -> &'static str {
    if code.is_empty() || code == "system" {
        return normalize_locale_to_target(&system_locale_name());
    }
    TARGET_LANGUAGES.iter().find(|(k, _)| *k == code).map(|(k, _)| *k).unwrap_or("zh-CN")
}

pub fn target_language_prompt_name(code: &str) -> &'static str {
    match resolve_target_language(code) {
        "zh-CN" => "简体中文",
        "zh-TW" => "繁体中文",
        "en" => "英文（English）",
        "ja" => "日语（日本語）",
        "ko" => "韩语（한국어）",
        "es" => "西班牙语（Español）",
        "fr" => "法语（Français）",
        "de" => "德语（Deutsch）",
        "ru" => "俄语（Русский）",
        "pt" => "葡萄牙语（Português）",
        "vi" => "越南语（Tiếng Việt）",
        "th" => "泰语（ไทย）",
        "id" => "印尼语（Bahasa Indonesia）",
        "ar" => "阿拉伯语（العربية）",
        _ => "简体中文",
    }
}

pub fn resolve_cloud_api_key(cfg: &AppConfig) -> (String, String) {
    if !cfg.cloud_api_key.trim().is_empty() {
        return (cfg.cloud_api_key.trim().to_string(), "配置".into());
    }
    let p = cloud_preset(&cfg.cloud_preset);
    for name in [p.env, "RT_API_KEY", "OPENAI_API_KEY"] {
        if name.is_empty() {
            continue;
        }
        if let Ok(v) = std::env::var(name) {
            if !v.trim().is_empty() {
                return (v.trim().to_string(), format!("环境变量 {}", name));
            }
        }
    }
    (String::new(), p.env.to_string())
}

pub fn normalize_base_url(url: &str, local: bool) -> String {
    let mut u = url.trim().trim_end_matches('/').to_string();
    if u.is_empty() {
        return u;
    }
    if u.to_ascii_lowercase().ends_with("/chat/completions") {
        u.truncate(u.len() - "/chat/completions".len());
        u = u.trim_end_matches('/').to_string();
    }
    if !u.to_ascii_lowercase().starts_with("http://") && !u.to_ascii_lowercase().starts_with("https://") {
        let host = u.split('/').next().unwrap_or("").to_ascii_lowercase();
        if local || host.starts_with("127.0.0.1") || host.starts_with("localhost") || host.contains(':') {
            u = format!("http://{}", u);
        } else {
            u = format!("https://{}", u);
        }
    }
    let after_scheme = u.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &u[after_scheme..];
    let path_start = rest.find('/');
    match path_start {
        None => u.push_str("/v1"),
        Some(i) if rest[i..].trim_matches('/').is_empty() => u.push_str("/v1"),
        _ => {}
    }
    u
}

pub fn basalt_models(basalt_dir: &str, current: &str) -> Vec<(String, String)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let bd = Path::new(if basalt_dir.is_empty() { DEFAULT_BASALT_DIR } else { basalt_dir });
    for cand in [bd.parent().map(|p| p.join("Models")), Some(PathBuf::from(r"D:\ComputerTools\LocalAI\Models"))] {
        if let Some(c) = cand {
            if c.is_dir() && !roots.iter().any(|r| r == &c) {
                roots.push(c);
            }
        }
    }
    let mut found: Vec<PathBuf> = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
        if depth == 0 {
            return;
        }
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() && p.extension().map(|x| x.eq_ignore_ascii_case("basalt")).unwrap_or(false) {
                    out.push(p);
                } else if p.is_dir() {
                    walk(&p, out, depth - 1);
                }
            }
        }
    }
    for r in &roots {
        walk(r, &mut found, 4);
    }
    if !current.is_empty() {
        let cp = PathBuf::from(current);
        if cp.is_file() && !found.iter().any(|p| p.to_string_lossy().eq_ignore_ascii_case(current)) {
            found.push(cp);
        }
    }
    found.sort_by(|a, b| a.to_string_lossy().to_ascii_lowercase().cmp(&b.to_string_lossy().to_ascii_lowercase()));
    let mut items: Vec<(String, String)> = Vec::new();
    for p in found {
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let parent = p.parent().and_then(|x| x.file_name()).map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        items.push((p.to_string_lossy().to_string(), format!("{} · {}（{:.1} GB）", parent, name, size as f64 / 1024.0 / 1024.0 / 1024.0)));
    }
    if items.is_empty() {
        let name = Path::new(DEFAULT_BASALT_MODEL).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        items.push((DEFAULT_BASALT_MODEL.into(), format!("默认模型 · {}（文件未找到）", name)));
    }
    items
}



