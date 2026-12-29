//! whisper.cpp（CUDA 预编译版）本地语音识别服务管理：自动启动 whisper-server.exe、HTTP /inference 调用、退出时结束进程。
use crate::config::{log_line, truncate_chars, logs_dir, base_dir};
use crate::text_utils::normalize_whisper_language;
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const CREATE_NO_WINDOW: u32 = 0x08000000;

pub fn default_whisper_dir() -> PathBuf {
    if let Ok(v) = std::env::var("RT_WHISPER_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(r"D:\ComputerTools\LocalAI\RealtimeTranslator\asr\whisper-cpp\Release")
}
pub fn default_whisper_model() -> PathBuf {
    if let Ok(v) = std::env::var("RT_WHISPER_MODEL") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(r"D:\ComputerTools\LocalAI\RealtimeTranslator\asr\whisper-cpp\models\ggml-large-v3-turbo-q5_0.bin")
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout_read(Duration::from_secs(90))
        .build()
}

fn wav_bytes(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&16000u32.to_le_bytes());
    b.extend_from_slice(&32000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

#[derive(Clone, Debug)]
pub struct AsrResult {
    pub text: String,
    pub language: String,
}

pub struct WhisperClient {
    child: Option<Child>,
    port: u16,
    lite: bool,
    pub info: String,
}

impl WhisperClient {
    pub fn start(device_mode: &str) -> Result<Self, String> {
        let dir = default_whisper_dir();
        let exe = dir.join("whisper-server.exe");
        let model = default_whisper_model();
        if !exe.is_file() {
            return Err(format!("未找到语音识别程序 whisper-server.exe：{}", exe.display()));
        }
        if !model.is_file() {
            return Err(format!("未找到语音识别模型 ggml-large-v3-turbo-q5_0.bin：{}", model.display()));
        }
        fs::create_dir_all(logs_dir()).ok();
        let port = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("无法分配本地端口：{e}"))?
            .local_addr()
            .map_err(|e| format!("无法读取本地端口：{e}"))?
            .port();
        let log_path = logs_dir().join("whisper_server.log");
        let log_file = OpenOptions::new().create(true).append(true).open(&log_path).ok();
        let mut cmd = Command::new(&exe);
        cmd.current_dir(&dir)
            .arg("-m")
            .arg(&model)
            .arg("-l")
            .arg("auto")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("-t")
            .arg("8")
            .arg("-nt")
            // 关键：禁止 whisper.cpp server 在多次请求之间沿用上一段音频的解码上下文。
            // 流式 partial 是“同一句不断增长的前缀快照”，如果服务端保留上一请求的文本上下文，
            // 下一次请求会跳过已识别前缀，只返回尾巴或复读旧词（表现为字幕只出 "I"/"you"/"我" 卡住）。
            .arg("-nc")
            .stdin(Stdio::null());
        if let Some(lf) = log_file {
            if let Ok(err) = lf.try_clone() {
                cmd.stdout(Stdio::from(lf)).stderr(Stdio::from(err));
            }
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        if device_mode == "cpu" {
            cmd.env("CUDA_VISIBLE_DEVICES", "-1");
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().map_err(|e| format!("启动 whisper-server.exe 失败：{e}"))?;
        // 等待端口可连接
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = false;
        while Instant::now() < deadline {
            if let Ok(Some(st)) = child.try_wait() {
                return Err(format!("whisper-server 提前退出（code={:?}）。请查看 logs/whisper_server.log", st.code()));
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !ready {
            let _ = child.kill();
            return Err("等待 whisper-server 启动超时（30 秒）。".into());
        }
        let mut client = WhisperClient {
            child: Some(child),
            port,
            lite: false,
            info: format!("语音识别 whisper.cpp CUDA·large-v3-turbo-q5_0"),
        };
        // 预热：加载模型并完成首次 CUDA 初始化（首次可能 10~25 秒）
        let started = Instant::now();
        let silence = vec![0.0f32; 8000];
        match client.infer(&silence, "en") {
            Ok(_) => {
                log_line(&format!("语音识别模型预热完成（{:.2}s，whisper.cpp port {}）", started.elapsed().as_secs_f32(), port));
                Ok(client)
            }
            Err(e) => {
                let tail = read_log_tail(10);
                Err(format!("whisper-server 预热失败：{} {}", e, tail))
            }
        }
    }

    fn infer(&mut self, samples: &[f32], source_language: &str) -> Result<Option<AsrResult>, String> {
        if samples.len() < 1600 {
            return Ok(None);
        }
        let wav = wav_bytes(samples);
        let boundary = "----RealtimeTranslatorBoundary7MA4YWxk";
        let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 512);
        fn add_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
            body.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", boundary, name, value).as_bytes());
        }
        body.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n", boundary).as_bytes());
        body.extend_from_slice(&wav);
        body.extend_from_slice(b"\r\n");
        add_field(&mut body, boundary, "response_format", "verbose_json");
        let lang = if source_language.is_empty() || source_language == "auto" { "auto" } else { source_language };
        add_field(&mut body, boundary, "language", lang);
        add_field(&mut body, boundary, "temperature", "0.0");
        add_field(&mut body, boundary, "translate", "false");
        body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());

        let url = format!("http://127.0.0.1:{}/inference", self.port);
        let a = agent();
        let resp = a
            .post(&url)
            .set("Content-Type", &format!("multipart/form-data; boundary={}", boundary))
            .send_bytes(&body)
            .map_err(|e| format!("whisper-server 请求失败：{e}"))?;
        let text_body = resp.into_string().map_err(|e| format!("读取 whisper 响应失败：{e}"))?;
        let v: Value = serde_json::from_str(&text_body).map_err(|e| format!("whisper 响应不是 JSON：{e}"))?;
        let raw_text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
        let text = clean_asr_text(raw_text);
        if text.is_empty() || is_hallucination(&text) || is_repetition_loop(&text) {
            return Ok(None);
        }
        // 单个字母/单字（如 "I" → "我"、背景音乐空耳"省"）信息量过低，多为音乐/噪声触发的 Whisper 幻觉，直接丢弃
        let compact: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).collect();
        if compact.len() <= 1 {
            return Ok(None);
        }
        // 用 whisper.cpp verbose_json 的置信度信息挡掉音乐/噪声上的低置信幻觉
        if let Some(segs) = v.get("segments").and_then(|x| x.as_array()) {
            let mut count = 0usize;
            let mut max_no_speech = 0.0f64;
            let mut min_logprob = 0.0f64;
            let mut max_cr = 0.0f64;
            for s in segs {
                count += 1;
                max_no_speech = max_no_speech.max(s.get("no_speech_prob").and_then(|x| x.as_f64()).unwrap_or(0.0));
                min_logprob = min_logprob.min(s.get("avg_logprob").and_then(|x| x.as_f64()).unwrap_or(0.0));
                max_cr = max_cr.max(s.get("compression_ratio").and_then(|x| x.as_f64()).unwrap_or(0.0));
            }
            let low_conf = count > 0
                && (max_cr > 2.5
                    || min_logprob < -1.1
                    || max_no_speech > 0.85
                    || (max_no_speech > 0.6 && min_logprob < -0.35));
            if low_conf {
                log_line(&format!(
                    "识别丢弃低置信片段：{}（no_speech={:.2}, logprob={:.2}, cr={:.2}）",
                    truncate_chars(&text, 40),
                    max_no_speech,
                    min_logprob,
                    max_cr
                ));
                return Ok(None);
            }
        }
        let language = if lang != "auto" {
            lang.to_string()
        } else {
            normalize_whisper_language(v.get("language").and_then(|x| x.as_str()).unwrap_or("english"))
        };
        Ok(Some(AsrResult { text, language }))
    }

    pub fn transcribe(&mut self, samples: &[f32], source_language: &str) -> Option<AsrResult> {
        let started = Instant::now();
        match self.infer(samples, source_language) {
            Ok(r) => {
                if let Some(ref res) = r {
                    log_line(&format!("识别[{}]：{}（{:.2}s）", res.language, truncate_chars(&res.text, 90), started.elapsed().as_secs_f32()));
                }
                r
            }
            Err(e) => {
                log_line(&format!("识别失败：{}", e));
                None
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let pid = c.id();
            let _ = c.kill();
            let _ = c.wait();
            if cfg!(windows) {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
            log_line("whisper-server 已关闭");
        }
    }
}

impl Drop for WhisperClient {
    fn drop(&mut self) {
        self.stop();
    }
}

fn clean_asr_text(raw: &str) -> String {
    let t = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    // 去掉日文/中文字符之间被插入的空格
    let mut out = String::new();
    let mut prev_cjk = false;
    for c in t.chars() {
        let cjk = ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c);
        if c == ' ' && prev_cjk {
            // 先跳过，看下一个字符是不是也是 CJK；简单保留英文字符间空格
            out.push('\u{0001}');
        } else {
            out.push(c);
        }
        prev_cjk = cjk;
    }
    let chars: Vec<char> = out.chars().collect();
    let mut res = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '\u{0001}' {
            let next_cjk = chars.get(i + 1).map(|&n| ('\u{3040}'..='\u{30ff}').contains(&n) || ('\u{4e00}'..='\u{9fff}').contains(&n)).unwrap_or(false);
            if next_cjk {
                continue;
            }
            res.push(' ');
        } else {
            res.push(c);
        }
    }
    res.trim().to_string()
}

fn is_hallucination(text: &str) -> bool {
    let key: String = text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    if key.is_empty() {
        return true;
    }
    const BAD: &[&str] = &[
        "ご視聴ありがとうございました",
        "ご視聴ありがとうございます",
        "チャンネル登録お願いします",
        "チャンネル登録よろしくお願いします",
        "thankyouforwatching",
        "thanksforwatching",
        "pleasesubscribe",
        "subtitlesby",
    ];
    if BAD.iter().any(|b| key == *b) {
        return true;
    }
    let uniq: std::collections::BTreeSet<char> = key.chars().collect();
    key.chars().count() >= 8 && uniq.len() <= 2
}

/// 检测 Whisper 在音乐/噪声上常见的复读幻觉，如 "I was I was I was"、"乱乱乱"、"music music music"。
fn is_repetition_loop(text: &str) -> bool {
    let key: Vec<char> = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if key.len() < 2 {
        return false;
    }
    // 同一字符连续出现（如 "乱乱"、"哈哈哈"）
    if key.iter().all(|&c| c == key[0]) {
        return true;
    }
    let max_p = (key.len() / 3).min(24);
    for p in 1..=max_p {
        let reps = key.len() / p;
        if reps < 3 {
            continue;
        }
        let covered = p * reps;
        // 允许末尾差一点不足一个完整周期（如 "I was I was I was I"）
        if covered * 100 / key.len() >= 80 && (p..covered).all(|i| key[i] == key[i - p]) {
            return true;
        }
    }
    false
}

fn read_log_tail(n: usize) -> String {
    let p = logs_dir().join("whisper_server.log");
    let data = fs::read_to_string(p).unwrap_or_default();
    let lines: Vec<&str> = data.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_repetition_loops() {
        assert!(is_repetition_loop("I was I was I was"));
        assert!(is_repetition_loop("乱乱乱"));
        assert!(is_repetition_loop("music music music music"));
        assert!(!is_repetition_loop("Hello everyone, welcome to the show."));
        assert!(!is_repetition_loop("今天天气很好"));
    }
}