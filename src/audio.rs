//! 系统声音捕获：WASAPI Loopback（捕获播放设备的声音，无需虚拟声卡），48k 立体声 → 16k 单声道。
use crossbeam_channel::Sender;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wasapi::*;
use crate::config::log_line;

pub fn list_render_devices() -> Vec<(i32, String)> {
    let _ = initialize_mta();
    let mut out = Vec::new();
    if let Ok(coll) = DeviceCollection::new(&Direction::Render) {
        for (i, d) in coll.into_iter().enumerate() {
            if let Ok(dev) = d {
                if let Ok(name) = dev.get_friendlyname() {
                    out.push((i as i32, format!("{} [Loopback]", name)));
                }
            }
        }
    }
    out
}

pub struct CaptureHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    pub device_name: String,
}

impl CaptureHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Setup {
    _device: Device,
    audio_client: AudioClient,
    capture_client: AudioCaptureClient,
    h_event: Handle,
    device_name: String,
}

fn pick_device(device_index: i32) -> Result<Device, String> {
    if device_index >= 0 {
        let coll = DeviceCollection::new(&Direction::Render).map_err(|e| format!("枚举播放设备失败：{e}"))?;
        if let Some(Ok(dev)) = coll.into_iter().nth(device_index as usize) {
            return Ok(dev);
        }
    }
    get_default_device(&Direction::Render).map_err(|e| format!("打开默认播放设备失败：{e}"))
}

fn setup(device_index: i32) -> Result<Setup, String> {
    let _ = initialize_mta();
    let device = pick_device(device_index)?;
    let device_name = device.get_friendlyname().unwrap_or_else(|_| "系统默认播放设备".into());
    let mut audio_client = device.get_iaudioclient().map_err(|e| format!("获取音频客户端失败：{e}"))?;
    let desired_format = WaveFormat::new(32, 32, &SampleType::Float, 48000, 2, None);
    let (_def_time, min_time) = audio_client.get_device_period().map_err(|e| format!("获取音频周期失败：{e}"))?;
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: min_time };
    // 播放设备 + Direction::Capture = WASAPI Loopback 环回捕获
    audio_client
        .initialize_client(&desired_format, &Direction::Capture, &mode)
        .map_err(|e| format!("初始化系统声音回环捕获失败：{e}"))?;
    let h_event = audio_client.set_get_eventhandle().map_err(|e| format!("设置音频事件失败：{e}"))?;
    let capture_client = audio_client.get_audiocaptureclient().map_err(|e| format!("获取捕获客户端失败：{e}"))?;
    audio_client.start_stream().map_err(|e| format!("启动声音捕获失败：{e}"))?;
    Ok(Setup { _device: device, audio_client, capture_client, h_event, device_name })
}

pub fn start_capture(device_index: i32, tx: Sender<Vec<f32>>) -> Result<CaptureHandle, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let join = thread::Builder::new()
        .name("rt-capture".into())
        .spawn(move || {
            let s = match setup(device_index) {
                Ok(s) => s,
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            let _ = init_tx.send(Ok(s.device_name.clone()));
            let mut deque: VecDeque<u8> = VecDeque::with_capacity(1 << 18);
            let mut mono48: Vec<f32> = Vec::with_capacity(4096);
            let mut out: Vec<f32> = Vec::with_capacity(640);
            while !stop2.load(Ordering::Relaxed) {
                let _ = s.capture_client.read_from_device_to_deque(&mut deque);
                while deque.len() >= 8 {
                    let mut b = [0u8; 8];
                    for x in b.iter_mut() {
                        *x = deque.pop_front().unwrap_or(0);
                    }
                    let l = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    let r = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                    if l.is_finite() && r.is_finite() {
                        mono48.push((l + r) * 0.5);
                    } else {
                        mono48.push(0.0);
                    }
                }
                // 48k → 16k：每 3 个采样取平均（音频引擎 autoconvert 保证输入为 48k 立体声 32bit float）
                let mut i = 0usize;
                while i + 3 <= mono48.len() {
                    out.push((mono48[i] + mono48[i + 1] + mono48[i + 2]) / 3.0);
                    i += 3;
                    if out.len() >= 320 {
                        let _ = tx.try_send(std::mem::replace(&mut out, Vec::with_capacity(640)));
                    }
                }
                if i > 0 {
                    mono48.drain(0..i);
                }
                // 等待音频事件（最多 50ms），没有声音时避免忙等
                let _ = s.h_event.wait_for_event(50);
            }
            let _ = s.audio_client.stop_stream();
        })
        .map_err(|e| format!("创建音频捕获线程失败：{e}"))?;
    match init_rx.recv_timeout(Duration::from_secs(4)) {
        Ok(Ok(name)) => {
            log_line(&format!("系统声音捕获已启动：{}", name));
            Ok(CaptureHandle { stop, join: Some(join), device_name: name })
        }
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err("启动系统声音捕获超时".into()),
    }
}