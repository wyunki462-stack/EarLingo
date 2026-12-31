//! 字幕流水线：系统声音 → VAD 分句 → whisper.cpp 识别 → 翻译（云端 API / 本地 Basalt / 本地兼容服务）。
//! 翻译引擎可随时启动/停止（GitHub 版默认不随软件自动启动本地 Basalt 大模型）。
use crate::audio::{start_capture, CaptureHandle};
use crate::config::{log_line, truncate_chars, AppConfig};
use crate::translator::Translator;
use crate::vad::{SpeechSegmenter, VadEvent, VadKind};
use crate::whisper::WhisperClient;
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum UiEvent {
    State(String, String),
    Progress(f32, String),
    Source { id: i64, text: String, lang: String },
    Translation { id: i64, source: String, translation: String, lang: String, is_final: bool },
    EngineInfo(String),
    /// 翻译引擎状态：stopped / starting / running / stopped / error
    Engine { state: String, detail: String },
    Error(String),
}

struct AsrJob {
    utt_id: u64,
    kind: VadKind,
    samples: Vec<f32>,
}
struct MtJob {
    id: i64,
    text: String,
    lang: String,
    is_final: bool,
}

enum MtMsg {
    Job(MtJob),
    StartEngine,
    StopEngine,
}

pub struct PipelineHandle {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    source_lang: Arc<RwLock<String>>,
    capture: Arc<Mutex<Option<CaptureHandle>>>,
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
    engine_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
    loader: Option<JoinHandle<()>>,
    mt_tx: Sender<MtMsg>,
}

impl PipelineHandle {
    pub fn start(cfg: AppConfig, tx: Sender<UiEvent>, lazy_basalt: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let source_lang = Arc::new(RwLock::new(cfg.source_language.clone()));
        let capture: Arc<Mutex<Option<CaptureHandle>>> = Arc::new(Mutex::new(None));
        let threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
        let engine_threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
        let (mt_tx, mt_rx) = bounded::<MtMsg>(16);
        let mt_tx_loader = mt_tx.clone();

        let stop2 = stop.clone();
        let paused2 = paused.clone();
        let source_lang2 = source_lang.clone();
        let capture2 = capture.clone();
        let threads2 = threads.clone();
        let engine_threads2 = engine_threads.clone();
        let tx2 = tx.clone();
        let loader = thread::Builder::new()
            .name("rt-loader".into())
            .spawn(move || {
                let emit = |e: UiEvent| {
                    let _ = tx2.send(e);
                };
                emit(UiEvent::State("preparing".into(), "正在检查模型与翻译服务…".into()));
                emit(UiEvent::Progress(0.1, "正在准备翻译服务…".into()));
                log_line(&format!("========== 启动 EarLingo {} (Rust) ==========", crate::config::VERSION));
                let lazy_now = lazy_basalt && (cfg.translation_backend == "basalt" || cfg.translation_backend == "local_api");
                let mut translator: Option<Translator> = None;
                if lazy_now {
                    emit(UiEvent::Engine {
                        state: "not_started".into(),
                        detail: "点击控制条「启动引擎」加载本地翻译大模型（约 5~35 秒，首次加载较慢）。".into(),
                    });
                    log_line("GitHub 版：本地翻译大模型不随软件启动，等待点击「启动引擎」");
                } else {
                    match Translator::load_from_config(&cfg) {
                        Ok(t) => {
                            let info = t.info();
                            translator = Some(t);
                            emit(UiEvent::Engine { state: "running".into(), detail: info });
                        }
                        Err(e) => {
                            if !stop2.load(Ordering::SeqCst) {
                                emit(UiEvent::Error(e));
                                emit(UiEvent::State("error".into(), "启动失败，点击重试".into()));
                            }
                            return;
                        }
                    }
                }
                if stop2.load(Ordering::SeqCst) {
                    if let Some(mut t) = translator.take() {
                        t.close();
                    }
                    return;
                }
                emit(UiEvent::Progress(0.72, "翻译服务已就绪，正在加载语音识别模型…".into()));
                emit(UiEvent::State("loading".into(), "正在加载语音识别模型…".into()));
                let whisper = match WhisperClient::start(&cfg.device_mode) {
                    Ok(w) => w,
                    Err(e) => {
                        if let Some(mut t) = translator.take() {
                            t.close();
                        }
                        if !stop2.load(Ordering::SeqCst) {
                            emit(UiEvent::Error(e));
                            emit(UiEvent::State("error".into(), "启动失败，点击重试".into()));
                        }
                        return;
                    }
                };
                if stop2.load(Ordering::SeqCst) {
                    drop(whisper);
                    if let Some(mut t) = translator.take() {
                        t.close();
                    }
                    return;
                }
                log_line(&format!("whisper 已就绪：{}", whisper.info));
                let engine_line = if let Some(t) = translator.as_ref() {
                    format!("{} ｜ {}", whisper.info, t.info())
                } else {
                    format!("{} ｜ 翻译引擎未启动（点击「启动引擎」）", whisper.info)
                };
                emit(UiEvent::EngineInfo(engine_line));
                emit(UiEvent::Progress(0.9, "正在启动系统声音捕获…".into()));
                let (audio_tx, audio_rx) = bounded::<Vec<f32>>(400);
                match start_capture(cfg.audio_device_index, audio_tx) {
                    Ok(cap) => {
                        if let Ok(mut g) = capture2.lock() {
                            *g = Some(cap);
                        }
                    }
                    Err(e) => {
                        drop(whisper);
                        if let Some(mut t) = translator.take() {
                            t.close();
                        }
                        if !stop2.load(Ordering::SeqCst) {
                            emit(UiEvent::Error(format!("无法打开系统声音回环设备：{}。请确认电脑正在使用扬声器/耳机播放声音，或点击“重试”。", e)));
                            emit(UiEvent::State("error".into(), "启动失败，点击重试".into()));
                        }
                        return;
                    }
                }
                // 启动三个工作线程
                let (asr_tx, asr_rx) = bounded::<AsrJob>(6);
                let whisper_info = whisper.info.clone();

                // VAD 线程
                let vad_handle = {
                    let stop = stop2.clone();
                    let paused = paused2.clone();
                    let tx = tx2.clone();
                    let asr_tx = asr_tx.clone();
                    thread::Builder::new().name("rt-vad".into()).spawn(move || {
                        vad_loop(audio_rx, asr_tx, stop, paused, tx);
                    })
                };
                // ASR 线程
                let asr_handle = {
                    let stop = stop2.clone();
                    let paused = paused2.clone();
                    let tx = tx2.clone();
                    let source_lang = source_lang2.clone();
                    let mt_tx = mt_tx_loader.clone();
                    thread::Builder::new().name("rt-asr".into()).spawn(move || {
                        asr_loop(asr_rx, mt_tx, whisper, source_lang, stop, paused, tx);
                    })
                };
                // 翻译线程（引擎可在运行中启动/停止）
                let mt_handle = {
                    let stop = stop2.clone();
                    let paused = paused2.clone();
                    let tx = tx2.clone();
                    let cfg_mt = cfg.clone();
                    let engine_threads = engine_threads2.clone();
                    thread::Builder::new().name("rt-mt".into()).spawn(move || {
                        mt_loop(mt_rx, translator, cfg_mt, whisper_info, stop, paused, tx, engine_threads);
                    })
                };
                if let Ok(mut g) = threads2.lock() {
                    for h in [vad_handle, asr_handle, mt_handle].into_iter().flatten() {
                        g.push(h);
                    }
                }
                if !stop2.load(Ordering::SeqCst) && !paused2.load(Ordering::SeqCst) {
                    emit(UiEvent::Progress(1.0, "模型已就绪".into()));
                    emit(UiEvent::State("running".into(), "正在监听系统声音".into()));
                    log_line("正在监听系统声音");
                } else if paused2.load(Ordering::SeqCst) {
                    emit(UiEvent::State("paused".into(), "已暂停（点击“继续”恢复监听）".into()));
                }
            });
        Self { stop, paused, source_lang, capture, threads, engine_threads, loader: loader.ok(), mt_tx }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }
    pub fn set_source_language(&self, lang: &str) {
        if let Ok(mut g) = self.source_lang.write() {
            *g = lang.to_string();
        }
    }
    pub fn start_engine(&self) {
        let _ = self.mt_tx.send(MtMsg::StartEngine);
    }
    pub fn stop_engine(&self) {
        let _ = self.mt_tx.send(MtMsg::StopEngine);
    }
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.capture.lock() {
            if let Some(mut c) = g.take() {
                c.stop();
            }
        }
        if let Some(l) = self.loader.take() {
            let _ = l.join();
        }
        // 再取一次（加载线程可能刚设置 capture）
        if let Ok(mut g) = self.capture.lock() {
            if let Some(mut c) = g.take() {
                c.stop();
            }
        }
        let handles: Vec<JoinHandle<()>> = self.threads.lock().map(|mut g| g.drain(..).collect()).unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
        // 若正在启动翻译引擎，等加载线程收尾（会按 stop 标志关闭刚启动的 Basalt）
        let engine_handles: Vec<JoinHandle<()>> = self.engine_threads.lock().map(|mut g| g.drain(..).collect()).unwrap_or_default();
        for h in engine_handles {
            let _ = h.join();
        }
        log_line("流水线与模型已关闭");
    }
}

impl Drop for PipelineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn vad_loop(audio_rx: Receiver<Vec<f32>>, asr_tx: Sender<AsrJob>, stop: Arc<AtomicBool>, paused: Arc<AtomicBool>, tx: Sender<UiEvent>) {
    let mut seg = SpeechSegmenter::new();
    let silence = vec![0.0f32; 320];
    let mut last_audio = Instant::now();
    let mut last_zero = Instant::now() - Duration::from_secs(1);
    while !stop.load(Ordering::SeqCst) {
        if paused.load(Ordering::SeqCst) {
            while audio_rx.try_recv().is_ok() {}
            seg.reset();
            last_audio = Instant::now();
            thread::sleep(Duration::from_millis(30));
            continue;
        }
        let mut events: Vec<VadEvent> = Vec::new();
        match audio_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(chunk) => {
                last_audio = Instant::now();
                events.extend(seg.feed(&chunk));
            }
            Err(_) => {
                // 无新声音：补静音让句子收尾
                if last_audio.elapsed() > Duration::from_millis(300) && last_zero.elapsed() > Duration::from_millis(100) {
                    last_zero = Instant::now();
                    events.extend(seg.feed(&silence));
                }
                if last_audio.elapsed() > Duration::from_secs(1) {
                    if let Some(ev) = seg.flush() {
                        events.push(ev);
                    }
                }
            }
        }
        for ev in events {
            let job = AsrJob { utt_id: ev.utt_id, kind: ev.kind, samples: ev.samples };
            if job.kind == VadKind::Partial {
                let _ = asr_tx.try_send(job);
            } else {
                // 最终结果不能丢：队列满时等待（带提示），直到识别线程取走
                let mut pending_job = Some(job);
                while let Some(j) = pending_job.take() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match asr_tx.try_send(j) {
                        Ok(_) => break,
                        Err(crossbeam_channel::TrySendError::Full(returned)) => {
                            let _ = tx.try_send(UiEvent::Progress(0.0, "识别排队中…".into()));
                            pending_job = Some(returned);
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
                    }
                }
            }
        }
    }
}

fn asr_loop(
    asr_rx: Receiver<AsrJob>,
    mt_tx: Sender<MtMsg>,
    mut whisper: WhisperClient,
    source_lang: Arc<RwLock<String>>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    tx: Sender<UiEvent>,
) {
    let mut seg_counter: i64 = 0;
    let mut pending: std::collections::VecDeque<AsrJob> = std::collections::VecDeque::new();
    let mut last_final_key = String::new();
    let mut last_final_at: Option<Instant> = None;
    let mut last_partial_key = String::new();
    let mut last_partial_at: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        if paused.load(Ordering::SeqCst) {
            while asr_rx.try_recv().is_ok() {}
            pending.clear();
            thread::sleep(Duration::from_millis(30));
            continue;
        }
        if pending.is_empty() {
            match asr_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(j) => pending.push_back(j),
                Err(_) => continue,
            }
        }
        while let Ok(j) = asr_rx.try_recv() {
            pending.push_back(j);
        }
        let job = pending.pop_front().unwrap();
        if job.kind == VadKind::Partial {
            // 队列中已有同一句更新的快照/最终片段 → 跳过旧的中间快照
            if pending.iter().any(|q| q.utt_id == job.utt_id) {
                continue;
            }
        }
        let lang = source_lang.read().map(|g| g.clone()).unwrap_or_else(|_| "auto".into());
        let started = Instant::now();
        let res = whisper.transcribe(&job.samples, &lang);
        if let Some(r) = res {
            if stop.load(Ordering::SeqCst) || paused.load(Ordering::SeqCst) {
                continue;
            }
            seg_counter += 1;
            let id = seg_counter;
            let is_final = job.kind == VadKind::Final;
            log_line(&format!(
                "识别{}[{}]：{}（{:.2}s）",
                if is_final { "·终" } else { "·中" },
                r.language,
                truncate_chars(&r.text, 90),
                started.elapsed().as_secs_f32()
            ));
            if is_final {
                // 短时间连续重复的同一句（多为背景音乐/噪声触发的 Whisper 复读）只保留第一次
                let key: String = r.text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
                if !key.is_empty()
                    && key == last_final_key
                    && last_final_at.map(|t| t.elapsed() < Duration::from_secs(5)).unwrap_or(false)
                {
                    log_line(&format!("识别：跳过 5 秒内重复片段「{}」", truncate_chars(&r.text, 30)));
                    continue;
                }
                last_final_key = key;
                last_final_at = Some(Instant::now());
                let _ = tx.send(UiEvent::Source { id, text: r.text.clone(), lang: r.language.clone() });
                let _ = mt_tx.send(MtMsg::Job(MtJob { id, text: r.text, lang: r.language, is_final: true }));
            } else {
                // 中间快照和上一张快照完全一样时无需重复刷新界面；过短的单字/单词快照（如 "you"、"in"）也先不显示，避免只闪一个词
                let key: String = r.text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
                if key.chars().count() <= 2 {
                    continue;
                }
                if !key.is_empty()
                    && key == last_partial_key
                    && last_partial_at.map(|t| t.elapsed() < Duration::from_secs(5)).unwrap_or(false)
                {
                    continue;
                }
                last_partial_key = key;
                last_partial_at = Some(Instant::now());
                let _ = mt_tx.try_send(MtMsg::Job(MtJob { id, text: r.text, lang: r.language, is_final: false }));
            }
        }
    }
    whisper.stop();
}

fn mt_loop(
    mt_rx: Receiver<MtMsg>,
    mut translator: Option<Translator>,
    cfg: AppConfig,
    whisper_info: String,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    tx: Sender<UiEvent>,
    engine_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    let mut engine_res_rx: Option<Receiver<Result<Translator, String>>> = None;
    let mut engine_loading = false;
    while !stop.load(Ordering::SeqCst) {
        if let Some(rx) = engine_res_rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok(t)) => {
                    engine_res_rx = None;
                    engine_loading = false;
                    let info = t.info();
                    log_line(&format!("翻译引擎已启动：{}", info));
                    translator = Some(t);
                    let _ = tx.send(UiEvent::Engine { state: "running".into(), detail: info.clone() });
                    let _ = tx.send(UiEvent::EngineInfo(format!("{} ｜ {}", whisper_info, info)));
                }
                Ok(Err(e)) => {
                    engine_res_rx = None;
                    engine_loading = false;
                    log_line(&format!("翻译引擎启动失败：{}", e));
                    let _ = tx.send(UiEvent::Engine { state: "error".into(), detail: e });
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    engine_res_rx = None;
                    engine_loading = false;
                    let _ = tx.send(UiEvent::Engine { state: "error".into(), detail: "翻译引擎加载线程异常退出".into() });
                }
            }
        }
        match mt_rx.recv_timeout(Duration::from_millis(80)) {
            Ok(MtMsg::StartEngine) => {
                if translator.is_some() || engine_loading {
                    continue;
                }
                let (res_tx, res_rx) = bounded::<Result<Translator, String>>(1);
                let cfg2 = cfg.clone();
                let stop2 = stop.clone();
                let spawned = thread::Builder::new().name("rt-engine".into()).spawn(move || {
                    let res = Translator::load_from_config(&cfg2);
                    if stop2.load(Ordering::SeqCst) {
                        if let Ok(mut t) = res {
                            t.close();
                        }
                        return;
                    }
                    let _ = res_tx.send(res);
                });
                match spawned {
                    Ok(h) => {
                        if let Ok(mut g) = engine_threads.lock() {
                            g.push(h);
                        }
                        engine_res_rx = Some(res_rx);
                        engine_loading = true;
                        log_line("收到「启动引擎」：开始启动翻译引擎…");
                        let _ = tx.send(UiEvent::Engine {
                            state: "starting".into(),
                            detail: "正在加载本地翻译大模型（约 5~35 秒，首次加载较慢）…".into(),
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::Engine { state: "error".into(), detail: format!("无法创建引擎加载线程：{}", e) });
                    }
                }
            }
            Ok(MtMsg::StopEngine) => {
                if engine_loading {
                    continue; // 启动中不中断加载；界面在 starting 状态下禁用了“停止引擎”
                }
                if let Some(mut t) = translator.take() {
                    t.close();
                    log_line("收到「停止引擎」：翻译引擎已停止，显存/内存已释放");
                    let detail = "已释放显存/内存，点击控制条「启动引擎」可重新加载本地翻译大模型。".to_string();
                    let _ = tx.send(UiEvent::Engine { state: "stopped".into(), detail });
                    let _ = tx.send(UiEvent::EngineInfo(format!("{} ｜ 翻译引擎已停止", whisper_info)));
                }
            }
            Ok(MtMsg::Job(job)) => {
                if paused.load(Ordering::SeqCst) {
                    continue;
                }
                let Some(active) = translator.as_mut() else {
                    if job.is_final {
                        let msg = if engine_loading {
                            "（翻译引擎正在启动，请稍候…）"
                        } else {
                            "（翻译引擎未启动，点击控制条「启动引擎」）"
                        };
                        let _ = tx.send(UiEvent::Translation {
                            id: job.id,
                            source: job.text,
                            translation: msg.to_string(),
                            lang: job.lang,
                            is_final: true,
                        });
                    }
                    continue;
                };
                let started = Instant::now();
                let mut zh = active.translate(&job.text, &job.lang, job.is_final);
                if zh.is_empty() && job.is_final {
                    let err = active.last_error().to_ascii_lowercase();
                    if err.contains("ram low") {
                        zh = "（翻译失败：Basalt 内存不足，请关闭占用内存的程序后重试）".into();
                    } else if err.contains("timeout") || err.contains("timed out") || active.last_error().contains("超时") {
                        zh = "（翻译失败：翻译请求超时，请检查网络/服务状态）".into();
                    } else if !active.last_error().is_empty() {
                        zh = format!("（翻译失败：{}）", truncate_chars(active.last_error(), 60));
                    }
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                log_line(&format!(
                    "翻译{}[{:.2}s]：{} -> {}",
                    if job.is_final { "·终" } else { "·中" },
                    started.elapsed().as_secs_f32(),
                    truncate_chars(&job.text, 70),
                    truncate_chars(&zh, 70)
                ));
                if !paused.load(Ordering::SeqCst) {
                    let _ = tx.send(UiEvent::Translation { id: job.id, source: job.text, translation: zh, lang: job.lang, is_final: job.is_final });
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(mut t) = translator.take() {
        t.close();
    }
}

