//! 翻译后端：云端/本地 OpenAI 兼容 API + 本地 Basalt 自动启动/复用/关闭。
use crate::config::*;
use crate::text_utils::{build_system_prompt, clean_translation, is_already_target};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x08000000;

fn make_agent(local: bool, read_secs: u64) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(read_secs));
    if !local {
        for var in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            if let Ok(p) = std::env::var(var) {
                if !p.trim().is_empty() {
                    if let Ok(proxy) = ureq::Proxy::new(p.trim()) {
                        b = b.proxy(proxy);
                        break;
                    }
                }
            }
        }
    }
    b.build()
}

fn err_detail(resp: ureq::Response) -> String {
    let s = resp.into_string().unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<Value>(&s) {
        if let Some(m) = v.pointer("/error/message").and_then(|x| x.as_str()) {
            return m.chars().take(240).collect();
        }
        if let Some(m) = v.get("message").and_then(|x| x.as_str()) {
            return m.chars().take(240).collect();
        }
    }
    s.chars().take(240).collect()
}

fn http_error_text(local: bool, status: u16, detail: &str) -> String {
    let d = if detail.is_empty() { String::new() } else { format!("：{}", detail) };
    match status {
        401 | 403 => {
            if local {
                format!("本地服务拒绝请求（HTTP {}）{}。请检查服务是否需要 API Key 或是否允许本机访问。", status, d)
            } else {
                format!("API Key 无效、已过期或没有权限（HTTP {}）{}。请检查设置里的 API Key。", status, d)
            }
        }
        404 => {
            if local {
                format!("本地服务返回 404：接口路径或模型名不正确{}。请确认服务已启动、API 地址通常以 /v1 结尾，并点击“获取模型列表”选择正确的模型名。", d)
            } else {
                format!("接口地址或模型名不正确（HTTP 404）{}。请检查 API 地址（通常以 /v1 结尾）和模型名。", d)
            }
        }
        429 => format!("请求过于频繁或账户余额/额度不足（HTTP 429）{}", d),
        400 => format!("服务拒绝了请求参数（HTTP 400）{}。常见原因是模型名不对，或该模型不支持 temperature / top_p 等参数。", d),
        500..=599 => format!("翻译服务暂时不可用（HTTP {}）{}", status, d),
        _ => format!("翻译服务返回 HTTP {}{}", status, d),
    }
}

fn transport_error(local: bool, e: ureq::Transport) -> String {
    let s = e.to_string();
    let low = s.to_ascii_lowercase();
    if low.contains("timed out") || low.contains("timeout") {
        if local {
            return "请求本地翻译服务超时。请确认本地服务正在运行且没有卡住，或换一个更小的模型。".into();
        }
        return format!("请求翻译服务超时。请检查网络/服务状态，或换一个更快的模型。（{}）", truncate_chars(&s, 80));
    }
    if low.contains("connection refused") || low.contains("failed to connect") || low.contains("connect") {
        if local {
            return "连接不上本地翻译服务。请确认 Ollama / LM Studio / vLLM 等已经启动并正在监听该端口。".into();
        }
        return format!("连接不上翻译服务。请检查网络或 API 地址。（{}）", truncate_chars(&s, 80));
    }
    format!("请求翻译服务失败：{}", truncate_chars(&s, 120))
}

// ===================================================================================== OpenAI 兼容
pub struct OpenAICompatTranslator {
    pub local: bool,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub target_code: String,
    pub target_name: String,
    system_prompt: String,
    agent: ureq::Agent,
    context: VecDeque<(String, String)>,
    pub last_error: String,
    warmup_text: String,
    pub info: String,
    llama_child: Option<Child>,
}

impl OpenAICompatTranslator {
    pub fn new(local: bool, base_url: &str, api_key: &str, model: &str, target_language: &str) -> Self {
        let base = normalize_base_url(base_url, local);
        let code = resolve_target_language(target_language).to_string();
        let name = target_language_prompt_name(target_language).to_string();
        let info = format!(
            "翻译模型 {} · {}（→ {}）",
            if local { "本地兼容服务" } else { "云端 API" },
            model.trim(),
            name
        );
        Self {
            local,
            base_url: base,
            api_key: api_key.trim().to_string(),
            model: model.trim().to_string(),
            target_code: code,
            target_name: name.clone(),
            system_prompt: build_system_prompt(&name),
            agent: make_agent(local, 45),
            context: VecDeque::with_capacity(2),
            last_error: String::new(),
            warmup_text: String::new(),
            info,
            llama_child: None,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.base_url.is_empty() {
            return Err("还没有填写 API 地址。请打开“设置 → 翻译引擎”，选择服务商或填写 API 地址。".into());
        }
        if self.model.is_empty() {
            return Err("还没有填写模型名称。请打开“设置 → 翻译引擎”选择或填写模型名。".into());
        }
        if !self.local && self.api_key.is_empty() {
            return Err("还没有填写云端 API Key。请打开“设置 → 翻译引擎”，填入 API Key（或设置对应的环境变量）后再试。".into());
        }
        Ok(())
    }

    fn user_message(&self, text: &str, use_context: bool) -> String {
        let mut s = String::new();
        if use_context && !self.context.is_empty() {
            s.push_str("【上文语境（仅供参考，不要翻译）】\n");
            for (src, dst) in &self.context {
                s.push_str(&format!("原文：{}\n译文：{}\n", src, dst));
            }
            s.push('\n');
        }
        s.push_str(&format!("【待翻译文本】\n{}", text));
        s
    }

    fn chat(&mut self, text: &str, max_tokens: u32, use_context: bool) -> Result<String, String> {
        let payload = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system_prompt},
                {"role": "user", "content": self.user_message(text, use_context)}
            ],
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "top_p": 0.9,
            "stream": false
        });
        let url = format!("{}/chat/completions", self.base_url);
        let mut req = self.agent.post(&url).set("Content-Type", "application/json");
        if !self.api_key.is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", self.api_key));
        }
        let resp = match req.send_json(payload) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => return Err(http_error_text(self.local, code, &err_detail(r))),
            Err(ureq::Error::Transport(t)) => return Err(transport_error(self.local, t)),
        };
        let v: Value = resp.into_json().map_err(|e| format!("翻译服务返回的不是 JSON：{e}"))?;
        let choices = v.get("choices").and_then(|c| c.as_array()).cloned().unwrap_or_default();
        if choices.is_empty() {
            return Err("翻译服务返回中没有 choices，无法读取译文。".into());
        }
        let content = choices[0].pointer("/message/content");
        let text = match content {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(arr)) => arr.iter().filter_map(|p| p.get("text").and_then(|x| x.as_str())).collect::<String>(),
            _ => String::new(),
        };
        Ok(clean_translation(&text))
    }

    pub fn load(&mut self) -> Result<String, String> {
        self.validate()?;
        self.context.clear();
        let started = Instant::now();
        let warm = self.chat("こんにちは。", 48, false)?;
        if warm.is_empty() {
            return Err("翻译服务预热失败：接口返回了空内容。请检查模型名是否正确。".into());
        }
        self.warmup_text = warm.clone();
        self.context.clear();
        log_line(&format!(
            "翻译模型预热完成（{:.2}s，{}）：こんにちは。 -> {}",
            started.elapsed().as_secs_f32(),
            self.base_url,
            warm
        ));
        Ok(self.info.clone())
    }

    pub fn translate(&mut self, text: &str, language: &str, final_flag: bool) -> String {
        let src = text.trim();
        if src.is_empty() {
            return String::new();
        }
        if is_already_target(src, language, &self.target_code) {
            return src.to_string();
        }
        self.last_error.clear();
        let max_new = ((src.chars().count() as f32 * 2.5) as u32 + 32).clamp(48, 384);
        for attempt in 0..2 {
            match self.chat(src, max_new, true) {
                Ok(res) if !res.is_empty() => {
                    if final_flag {
                        if self.context.len() >= 2 {
                            self.context.pop_front();
                        }
                        self.context.push_back((src.to_string(), res.clone()));
                    }
                    return res;
                }
                Ok(_) => {
                    self.last_error = "返回空译文".into();
                }
                Err(e) => {
                    self.last_error = e;
                }
            }
            if attempt == 0 {
                thread::sleep(Duration::from_millis(300));
            }
        }
        let err = self.last_error.clone();
        log_line(&format!("翻译失败：{} | 原文：{}", err, truncate_chars(src, 80)));
        String::new()
    }

    pub fn close(&mut self) {
        self.context.clear();
        if let Some(mut c) = self.llama_child.take() {
            let _ = kill_tree(c.id());
            let _ = c.wait();
            log_line("本地 llama-server 已关闭");
        }
    }
}

impl Drop for OpenAICompatTranslator {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn fetch_models(local: bool, base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let base = normalize_base_url(base_url, local);
    if base.is_empty() {
        return Err("请先填写 API 地址。".into());
    }
    let agent = make_agent(local, 10);
    let mut req = agent.get(&format!("{}/models", base));
    if !api_key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", api_key));
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => return Err(http_error_text(local, code, &err_detail(r))),
        Err(ureq::Error::Transport(t)) => return Err(transport_error(local, t)),
    };
    let v: Value = resp.into_json().map_err(|e| format!("模型列表接口返回的不是 JSON：{e}"))?;
    let rows = v.get("data").or_else(|| v.get("models")).and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let mut ids: Vec<String> = Vec::new();
    for row in rows {
        let id = match row {
            Value::String(s) => Some(s),
            Value::Object(m) => m.get("id").or_else(|| m.get("name")).or_else(|| m.get("model")).and_then(|x| x.as_str()).map(|s| s.to_string()),
            _ => None,
        };
        if let Some(id) = id {
            if !id.is_empty() && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.sort();
    Ok(ids)
}

pub fn test_connection(local: bool, base_url: &str, api_key: &str, model: &str, target_language: &str) -> (bool, String) {
    let started = Instant::now();
    let mut tr = OpenAICompatTranslator::new(local, base_url, api_key, model, target_language);
    match tr.load() {
        Ok(_) => (true, format!("连接成功（{:.2} 秒）：こんにちは。 → {}", started.elapsed().as_secs_f32(), tr.warmup_text)),
        Err(e) => (false, e),
    }
}

// ===================================================================================== Basalt
struct BasaltServer {
    child: Option<Child>,
    owned: bool,
    external: bool,
    port: u16,
    model_id: String,
}

fn health(port: u16, timeout_secs: f64) -> Option<Value> {
    let a = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(600))
        .timeout_read(Duration::from_secs_f64(timeout_secs))
        .build();
    let r = a.get(&format!("http://127.0.0.1:{}/health", port)).call().ok()?;
    let v: Value = r.into_json().ok()?;
    if v.get("service").and_then(|x| x.as_str()) == Some("basalt")
        || (v.get("loaded").is_some() && v.get("model").is_some())
    {
        Some(v)
    } else {
        None
    }
}

fn models_list(port: u16) -> Vec<String> {
    let a = ureq::AgentBuilder::new().timeout_read(Duration::from_secs(2)).build();
    let mut out = Vec::new();
    if let Ok(r) = a.get(&format!("http://127.0.0.1:{}/v1/models", port)).call() {
        if let Ok(v) = r.into_json::<Value>() {
            let rows = v.get("data").or_else(|| v.get("models")).and_then(|x| x.as_array()).cloned().unwrap_or_default();
            for row in rows {
                if let Some(id) = row.get("id").and_then(|x| x.as_str()) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

fn available_ram_gb() -> f64 {
    #[cfg(windows)]
    unsafe {
        let mut mem: windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX = std::mem::zeroed();
        mem.dwLength = std::mem::size_of::<windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX>() as u32;
        if windows_sys::Win32::System::SystemInformation::GlobalMemoryStatusEx(&mut mem) != 0 {
            return mem.ullAvailPhys as f64 / 1024.0 / 1024.0 / 1024.0;
        }
    }
    0.0
}

fn free_port(start: u16) -> Result<u16, String> {
    for p in start..start.saturating_add(20) {
        if TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return Ok(p);
        }
    }
    Err(format!("无法找到可用的本地端口（{}~{}）", start, start + 19))
}

fn write_basalt_runtime_config(path: &Path, model_path: &str, port: u16) -> Result<(), String> {
    let cfg = json!({
        "version": 2,
        "models": [{
            "model": model_path,
            "alias": BASALT_ALIAS,
            "gpu": "0",
            "vision": "off",
            "max-running": 1,
            "reasoning-effort": "none"
        }],
        "engine": {
            "kv": "int8",
            "max-context": 2048,
            "ple-io": "direct",
            "kv-resident": 0,
            "resident-budget-gib": 8,
            "ram-reserve-mib": 2048,
            "vram-reserve-mib": 2300,
            "conversation-cache-disk-mib": 256
        },
        "server": {"host": "127.0.0.1", "port": port, "totals-file": "none"}
    });
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("创建 configs 目录失败：{e}"))?;
    }
    fs::write(path, serde_json::to_string_pretty(&cfg).unwrap_or_default()).map_err(|e| format!("写入 Basalt 运行配置失败：{e}"))
}

impl BasaltServer {
    fn start_or_attach(basalt_dir: &str, model_path: &str, preferred_port: u16) -> Result<Self, String> {
        let bd = Path::new(if basalt_dir.is_empty() { DEFAULT_BASALT_DIR } else { basalt_dir });
        let model = if model_path.is_empty() { DEFAULT_BASALT_MODEL } else { model_path };
        // 1) 复用外部已运行的 Basalt
        if let Some(h) = health(preferred_port, 1.5) {
            let avail = available_ram_gb();
            if avail < 4.4 {
                return Err(format!(
                    "检测到已运行的 Basalt（端口 {}，模型 {}），但系统当前可用内存只有 {:.1} GB（复用至少需要 4.4 GB）；再加载语音识别模型会低于它的内存保护线，翻译请求会被中止。请先关闭正在运行的 Basalt（可运行 D:\\ComputerTools\\LocalAI\\stop-all-llm.bat），再点击“重试”。",
                    preferred_port,
                    h.get("model").and_then(|x| x.as_str()).unwrap_or("?"),
                    avail
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(180);
            let mut mid = String::new();
            while Instant::now() < deadline {
                if let Some(h) = health(preferred_port, 1.5) {
                    if h.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false) {
                        let ids = models_list(preferred_port);
                        mid = if ids.iter().any(|x| x == BASALT_ALIAS) {
                            BASALT_ALIAS.to_string()
                        } else if let Some(first) = ids.first() {
                            first.clone()
                        } else {
                            h.get("model").and_then(|x| x.as_str()).unwrap_or(BASALT_ALIAS).to_string()
                        };
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(500));
            }
            if mid.is_empty() {
                return Err(format!("检测到端口 {} 上有 Basalt 服务，但它在 180 秒内没有完成模型加载。", preferred_port));
            }
            log_line(&format!("复用已运行的 Basalt 服务：port={} model={}（退出时不会关闭它）", preferred_port, mid));
            return Ok(Self { child: None, owned: false, external: true, port: preferred_port, model_id: mid });
        }
        // 2) 自己启动
        let exe = bd.join("bin").join("basalt.exe");
        let venv_scripts = bd.join(".venv").join("Scripts");
        if !exe.is_file() {
            return Err(format!("未找到 Basalt 程序：{}。请检查 Basalt 目录设置。", exe.display()));
        }
        if !Path::new(model).is_file() {
            return Err(format!("未找到 Basalt 大模型文件：{}。请在设置里选择已下载的 .basalt 模型。", model));
        }
        let port = free_port(preferred_port)?;
        fs::create_dir_all(configs_dir()).ok();
        fs::create_dir_all(logs_dir()).ok();
        let runtime_cfg = configs_dir().join("basalt_runtime.json");
        write_basalt_runtime_config(&runtime_cfg, model, port)?;
        let log_path = logs_dir().join("basalt_server.log");
        let log_file = OpenOptions::new().create(true).append(true).open(&log_path).ok();
        let mut cmd = Command::new(&exe);
        cmd.current_dir(bd)
            .arg("serve")
            .arg("--config")
            .arg(&runtime_cfg)
            .stdin(Stdio::null());
        let old_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{};{};{}", venv_scripts.display(), bd.join("bin").display(), old_path);
        cmd.env("PATH", new_path).env("PYTHONUNBUFFERED", "1").env("PYTHONUTF8", "1");
        if let Some(lf) = log_file {
            if let Ok(err) = lf.try_clone() {
                cmd.stdout(Stdio::from(lf)).stderr(Stdio::from(err));
            }
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().map_err(|e| format!("启动 Basalt 失败：{e}"))?;
        log_line(&format!("已启动 Basalt 翻译服务：pid={} port={} model={}", child.id(), port, model));
        let deadline = Instant::now() + Duration::from_secs(240);
        let mut last_pct: Option<i64> = None;
        let mut exit_seen: Option<Instant> = None;
        loop {
            if Instant::now() >= deadline {
                let _ = kill_tree(child.id());
                let _ = child.wait();
                return Err("等待 Basalt 加载模型超时（240 秒）。".into());
            }
            if exit_seen.is_none() {
                if let Ok(Some(_)) = child.try_wait() {
                    exit_seen = Some(Instant::now());
                }
            }
            if let Some(h) = health(port, 1.2) {
                if h.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false) {
                    let ids = models_list(port);
                    let mid = if ids.iter().any(|x| x == BASALT_ALIAS) {
                        BASALT_ALIAS.to_string()
                    } else {
                        ids.first().cloned().unwrap_or_else(|| h.get("model").and_then(|x| x.as_str()).unwrap_or(BASALT_ALIAS).to_string())
                    };
                    log_line(&format!("Basalt 翻译模型已加载：{}", mid));
                    return Ok(Self { child: Some(child), owned: true, external: false, port, model_id: mid });
                }
                if let Some(p) = h.get("percent").and_then(|x| x.as_i64()) {
                    if last_pct != Some(p) {
                        last_pct = Some(p);
                        log_line(&format!("正在加载 Basalt 大模型… {}%", p));
                    }
                }
            } else if let Some(t) = exit_seen {
                if t.elapsed() > Duration::from_secs(4) {
                    let tail = log_tail(&log_path, 6);
                    let _ = child.wait();
                    return Err(format!("Basalt 进程提前退出，模型未加载成功。{}", tail));
                }
            }
            thread::sleep(Duration::from_millis(600));
        }
    }

    fn stop(&mut self) {
        if !self.owned {
            return;
        }
        if let Some(mut c) = self.child.take() {
            let _ = kill_tree(c.id());
            let _ = c.wait();
        }
        log_line(&format!("Basalt 翻译服务已关闭（端口 {}），显存/内存已释放", self.port));
    }
}

fn kill_tree(pid: u32) -> std::io::Result<()> {
    let mut c = Command::new("taskkill");
    c.args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.status();
    Ok(())
}

fn log_tail(p: &Path, n: usize) -> String {
    let data = fs::read_to_string(p).unwrap_or_default();
    let lines: Vec<&str> = data.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join(" / ")
}

pub struct BasaltTranslator {
    server: Option<BasaltServer>,
    model_path: String,
    target_code: String,
    target_name: String,
    system_prompt: String,
    agent: ureq::Agent,
    context: VecDeque<(String, String)>,
    pub last_error: String,
    warmup_text: String,
    pub info: String,
    llama_child: Option<Child>,
}

impl BasaltTranslator {
    pub fn new(basalt_dir: &str, model_path: &str, port: u16, target_language: &str) -> Result<Self, String> {
        let server = BasaltServer::start_or_attach(basalt_dir, model_path, port)?;
        let code = resolve_target_language(target_language).to_string();
        let name = target_language_prompt_name(target_language).to_string();
        let mode_text = if server.external { "复用已运行的服务" } else { "自动启动" };
        let short = short_model_name(if model_path.is_empty() { DEFAULT_BASALT_MODEL } else { model_path });
        let info = format!("翻译模型 Basalt·{}（{}，→ {}）", short, mode_text, name);
        let mut tr = Self {
            server: Some(server),
            model_path: model_path.to_string(),
            target_code: code,
            target_name: name.clone(),
            system_prompt: build_system_prompt(&name),
            agent: make_agent(true, 60),
            context: VecDeque::with_capacity(2),
            last_error: String::new(),
            warmup_text: String::new(),
            info,
            llama_child: None,
        };
        let started = Instant::now();
        let warm = tr.chat("こんにちは。", 32, false)?;
        if warm.is_empty() {
            tr.close();
            return Err("Basalt 模型预热失败：翻译接口没有返回内容。".into());
        }
        tr.warmup_text = warm.clone();
        tr.context.clear();
        log_line(&format!("Basalt 翻译模型预热完成（{:.2}s）：こんにちは。 -> {}", started.elapsed().as_secs_f32(), warm));
        Ok(tr)
    }

    fn user_message(&self, text: &str, use_context: bool) -> String {
        let mut s = String::new();
        if use_context && !self.context.is_empty() {
            s.push_str("【上文语境（仅供参考，不要翻译）】\n");
            for (src, dst) in &self.context {
                s.push_str(&format!("原文：{}\n译文：{}\n", src, dst));
            }
            s.push('\n');
        }
        s.push_str(&format!("【待翻译文本】\n{}", text));
        s
    }

    fn chat(&mut self, text: &str, max_tokens: u32, use_context: bool) -> Result<String, String> {
        let server = self.server.as_ref().ok_or("Basalt 服务未启动")?;
        let payload = json!({
            "model": server.model_id,
            "messages": [
                {"role": "system", "content": self.system_prompt},
                {"role": "user", "content": self.user_message(text, use_context)}
            ],
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "top_p": 0.9,
            "top_k": 20,
            "stream": false,
            "enable_thinking": false
        });
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", server.port);
        let resp = match self.agent.post(&url).set("Content-Type", "application/json").send_json(payload) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let detail = err_detail(r);
                return Err(format!("Basalt HTTP {}: {}", code, detail));
            }
            Err(ureq::Error::Transport(t)) => return Err(transport_error(true, t)),
        };
        let v: Value = resp.into_json().map_err(|e| format!("Basalt 响应不是 JSON：{e}"))?;
        let choices = v.get("choices").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        if choices.is_empty() {
            return Err("Basalt 返回中没有 choices".into());
        }
        let content = choices[0].pointer("/message/content").and_then(|x| x.as_str()).unwrap_or("");
        Ok(clean_translation(content))
    }

    pub fn translate(&mut self, text: &str, language: &str, final_flag: bool) -> String {
        let src = text.trim();
        if src.is_empty() {
            return String::new();
        }
        if is_already_target(src, language, &self.target_code) {
            return src.to_string();
        }
        self.last_error.clear();
        let max_new = ((src.chars().count() as f32 * 2.2) as u32 + 24).clamp(48, 192);
        for attempt in 0..2 {
            match self.chat(src, max_new, true) {
                Ok(res) if !res.is_empty() => {
                    if final_flag {
                        if self.context.len() >= 2 {
                            self.context.pop_front();
                        }
                        self.context.push_back((src.to_string(), res.clone()));
                    }
                    return res;
                }
                Ok(_) => self.last_error = "返回空译文".into(),
                Err(e) => self.last_error = e,
            }
            if attempt == 0 {
                thread::sleep(Duration::from_millis(300));
            }
        }
        let err = self.last_error.clone();
        log_line(&format!("Basalt 翻译失败：{} | 原文：{}", err, truncate_chars(src, 80)));
        String::new()
    }

    pub fn close(&mut self) {
        if let Some(mut s) = self.server.take() {
            s.stop();
        }
    }
}

impl Drop for BasaltTranslator {
    fn drop(&mut self) {
        self.close();
    }
}

fn short_model_name(path: &str) -> String {
    let low = path.to_ascii_lowercase();
    if low.contains("qwen4") && low.contains("35b") {
        return "Qwen4-35B-A3B".into();
    }
    Path::new(path).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "本地大模型".into())
}

// ===================================================================================== 本地 llama.cpp 服务
fn local_llama_port(base_url: &str) -> Option<u16> {
    let rest = base_url.trim().trim_start_matches("http://").trim_start_matches("https://");
    let hostport = rest.split('/').next()?;
    if hostport.starts_with("127.0.0.1:") || hostport.starts_with("localhost:") {
        hostport.rsplit(':').next()?.parse::<u16>().ok()
    } else {
        None
    }
}

fn llama_http_ready(port: u16) -> bool {
    let a = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(500))
        .timeout_read(Duration::from_secs(1))
        .build();
    match a.get(&format!("http://127.0.0.1:{}/health", port)).call() {
        Ok(r) => r.status() == 200,
        Err(_) => false,
    }
}

/// 当翻译后端选择 local_api 且开启 local_auto_start 时，使用本机 llama.cpp 的 llama-server.exe 自动加载模型；
/// 如果端口上已经有服务在运行则直接复用（不托管、不负责关闭）。
fn ensure_local_llama(cfg: &AppConfig) -> Result<Option<Child>, String> {
    if !cfg.local_auto_start {
        return Ok(None);
    }
    if cfg.local_server_exe.trim().is_empty() || cfg.local_model_path.trim().is_empty() {
        return Ok(None);
    }
    let port = local_llama_port(&cfg.local_base_url).ok_or_else(|| {
        "已开启本地模型自动启动，但本地服务地址不是 http://127.0.0.1:端口/v1 或 http://localhost:端口/v1，无法确定 llama-server 端口。".to_string()
    })?;
    if llama_http_ready(port) {
        log_line(&format!("复用已运行的本地 llama.cpp 服务：port={}（退出时不会关闭它）", port));
        return Ok(None);
    }
    let exe = Path::new(cfg.local_server_exe.trim());
    if !exe.is_file() {
        return Err(format!("未找到 llama-server.exe：{}。请检查“本地 llama.cpp 服务程序路径”。", exe.display()));
    }
    let model = Path::new(cfg.local_model_path.trim());
    if !model.is_file() {
        return Err(format!("未找到本地翻译模型文件：{}。请检查“本地翻译模型文件路径”。", model.display()));
    }
    let alias = if cfg.local_model.trim().is_empty() { "local-model" } else { cfg.local_model.trim() };
    fs::create_dir_all(logs_dir()).ok();
    let log_path = logs_dir().join("llama_server.log");
    let log_file = OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let mut cmd = Command::new(exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.arg("-m").arg(model)
        .arg("--alias").arg(alias)
        .arg("--host").arg("127.0.0.1")
        .arg("--port").arg(port.to_string())
        .arg("-c").arg(cfg.local_ctx.max(512).to_string())
        .arg("-ngl").arg("99")
        .arg("--jinja")
        .stdin(Stdio::null());
    if let Some(lf) = log_file {
        if let Ok(err) = lf.try_clone() {
            cmd.stdout(Stdio::from(lf)).stderr(Stdio::from(err));
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    log_line(&format!("正在启动本地 llama-server：port={} model={}", port, model.display()));
    let mut child = cmd.spawn().map_err(|e| format!("启动 llama-server.exe 失败：{e}"))?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("llama-server 提前退出（code={:?}）。请查看 logs/llama_server.log", st.code()));
        }
        if llama_http_ready(port) {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(300));
    }
    if !ready {
        let _ = kill_tree(child.id());
        let _ = child.wait();
        return Err("等待 llama-server 启动超时（180 秒）。请查看 logs/llama_server.log".into());
    }
    log_line(&format!("本地 llama-server 已就绪：port={} alias={}", port, alias));
    Ok(Some(child))
}
// ===================================================================================== 统一封装
pub enum Translator {
    Basalt(BasaltTranslator),
    OpenAI(OpenAICompatTranslator),
}

impl Translator {
    pub fn load_from_config(cfg: &AppConfig) -> Result<Self, String> {
        match cfg.translation_backend.as_str() {
            "basalt" => Ok(Translator::Basalt(BasaltTranslator::new(&cfg.basalt_dir, &cfg.basalt_model, cfg.basalt_port, &cfg.target_language)?)),
            "cloud" => {
                let (key, _src) = resolve_cloud_api_key(cfg);
                let mut t = OpenAICompatTranslator::new(false, &cfg.cloud_base_url, &key, &cfg.cloud_model, &cfg.target_language);
                t.load().map(|_| Translator::OpenAI(t))
            }
            _ => {
                let owned = ensure_local_llama(cfg)?;
                let mut t = OpenAICompatTranslator::new(true, &cfg.local_base_url, "", &cfg.local_model, &cfg.target_language);
                t.llama_child = owned;
                match t.load() {
                    Ok(_) => Ok(Translator::OpenAI(t)),
                    Err(e) => {
                        t.close();
                        Err(e)
                    }
                }
            }
        }
    }
    pub fn info(&self) -> String {
        match self {
            Translator::Basalt(t) => t.info.clone(),
            Translator::OpenAI(t) => t.info.clone(),
        }
    }
    pub fn translate(&mut self, text: &str, language: &str, final_flag: bool) -> String {
        match self {
            Translator::Basalt(t) => t.translate(text, language, final_flag),
            Translator::OpenAI(t) => t.translate(text, language, final_flag),
        }
    }
    pub fn last_error(&self) -> &str {
        match self {
            Translator::Basalt(t) => &t.last_error,
            Translator::OpenAI(t) => &t.last_error,
        }
    }
    pub fn close(&mut self) {
        match self {
            Translator::Basalt(t) => t.close(),
            Translator::OpenAI(t) => t.close(),
        }
    }
}

