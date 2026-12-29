//! 流式 VAD 分句：整句持续累积，说话中每约 1.2 秒输出 partial 快照，句尾静音 300ms 输出 final。
use std::collections::VecDeque;

pub const SAMPLE_RATE: usize = 16000;

#[derive(Clone, Debug, PartialEq)]
pub enum VadKind {
    Partial,
    Final,
}

#[derive(Clone)]
pub struct VadEvent {
    pub utt_id: u64,
    pub kind: VadKind,
    pub samples: Vec<f32>,
}

pub struct SpeechSegmenter {
    buf: Vec<f32>,
    preroll: VecDeque<f32>,
    preroll_cap: usize,
    in_speech: bool,
    utt_id: u64,
    silence_ms: u32,
    voiced_ms: u32,
    since_partial_ms: u32,
    noise_floor: f32,
    silence_limit_ms: u32,
    min_speech_ms: u32,
    tail_keep_ms: u32,
    partial_min_ms: u32,
    partial_interval_ms: u32,
    max_speech_ms: u32,
}

impl Default for SpeechSegmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechSegmenter {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(SAMPLE_RATE * 11),
            preroll: VecDeque::with_capacity(3200),
            preroll_cap: SAMPLE_RATE / 10, // 100ms
            in_speech: false,
            utt_id: 0,
            silence_ms: 0,
            voiced_ms: 0,
            since_partial_ms: 0,
            noise_floor: 0.004,
            silence_limit_ms: 480,
            min_speech_ms: 260,
            tail_keep_ms: 120,
            partial_min_ms: 1600,
            partial_interval_ms: 1200,
            max_speech_ms: 5_000,
        }
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.preroll.clear();
        self.in_speech = false;
        self.silence_ms = 0;
        self.voiced_ms = 0;
        self.since_partial_ms = 0;
        self.noise_floor = 0.004;
    }

    fn rms(chunk: &[f32]) -> f32 {
        if chunk.is_empty() {
            return 0.0;
        }
        let s: f32 = chunk.iter().map(|x| x * x).sum();
        (s / chunk.len() as f32).sqrt()
    }

    /// 进入语音的阈值：相对底噪留出 SNR 余量，同时限制上限，避免底噪升高后把正常说话声（RMS 通常 0.02~0.05）淹掉
    fn threshold_on(&self) -> f32 {
        (self.noise_floor * 1.7 + 0.0025).clamp(0.006, 0.0165)
    }

    /// 说话过程中的保持阈值：稍高于底噪，低于它的片段视为停顿；背景音乐持续时不会把整段切成碎片
    fn threshold_hold(&self) -> f32 {
        (self.noise_floor * 1.05 + 0.001).clamp(0.0035, 0.0095)
    }

    pub fn feed(&mut self, chunk: &[f32]) -> Vec<VadEvent> {
        let mut ev = Vec::new();
        if chunk.is_empty() {
            return ev;
        }
        let ms = ((chunk.len() as u32) * 1000 / SAMPLE_RATE as u32).max(1);
        let energy = Self::rms(chunk);

        if !self.in_speech {
            for &s in chunk {
                if self.preroll.len() >= self.preroll_cap {
                    self.preroll.pop_front();
                }
                self.preroll.push_back(s);
            }
            // 更新底噪：下降快、上升慢，且上限封顶 0.008（即使一直有背景音乐/视频声，阈值也不会高到听不见人声）
            if energy < self.noise_floor {
                self.noise_floor = 0.80 * self.noise_floor + 0.20 * energy.max(0.0005);
            } else {
                self.noise_floor = (0.99 * self.noise_floor + 0.01 * energy.min(0.008)).min(0.008);
            }
            if energy >= self.threshold_on() {
                self.in_speech = true;
                self.utt_id += 1;
                self.buf.clear();
                self.buf.extend(self.preroll.drain(..));
                self.silence_ms = 0;
                self.voiced_ms = ms;
                self.since_partial_ms = 0;
            }
            return ev;
        }

        let hold = self.threshold_hold();
        self.buf.extend_from_slice(chunk);
        if energy >= hold {
            self.silence_ms = 0;
            self.voiced_ms += ms;
        } else {
            self.silence_ms += ms;
        }
        self.since_partial_ms += ms;
        let buf_ms = (self.buf.len() as u32) * 1000 / SAMPLE_RATE as u32;

        if self.silence_ms >= self.silence_limit_ms {
            let remove = ((self.silence_ms.saturating_sub(self.tail_keep_ms)) as usize * SAMPLE_RATE / 1000).min(self.buf.len());
            let new_len = self.buf.len() - remove;
            self.buf.truncate(new_len);
            if self.voiced_ms >= self.min_speech_ms && self.buf.len() >= SAMPLE_RATE as usize * 300 / 1000 {
                ev.push(VadEvent { utt_id: self.utt_id, kind: VadKind::Final, samples: std::mem::take(&mut self.buf) });
            } else {
                self.buf.clear();
            }
            self.in_speech = false;
            self.silence_ms = 0;
            self.voiced_ms = 0;
            self.since_partial_ms = 0;
            self.preroll.clear();
            return ev;
        }

        if buf_ms >= self.max_speech_ms {
            ev.push(VadEvent { utt_id: self.utt_id, kind: VadKind::Final, samples: std::mem::take(&mut self.buf) });
            self.in_speech = false;
            self.silence_ms = 0;
            self.voiced_ms = 0;
            self.since_partial_ms = 0;
            self.preroll.clear();
            return ev;
        }

        if buf_ms >= self.partial_min_ms && self.since_partial_ms >= self.partial_interval_ms && self.silence_ms < 120 {
            ev.push(VadEvent { utt_id: self.utt_id, kind: VadKind::Partial, samples: self.buf.clone() });
            self.since_partial_ms = 0;
        }
        ev
    }

    pub fn flush(&mut self) -> Option<VadEvent> {
        if !self.in_speech || self.buf.is_empty() {
            self.reset();
            return None;
        }
        let samples = std::mem::take(&mut self.buf);
        let id = self.utt_id;
        self.in_speech = false;
        self.silence_ms = 0;
        self.voiced_ms = 0;
        self.since_partial_ms = 0;
        self.preroll.clear();
        if samples.len() < SAMPLE_RATE as usize * 300 / 1000 {
            None
        } else {
            Some(VadEvent { utt_id: id, kind: VadKind::Final, samples })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, amp: f32) -> Vec<f32> {
        let n = SAMPLE_RATE * ms / 1000;
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SAMPLE_RATE as f32).sin()).collect()
    }

    #[test]
    fn short_sentence_final_only() {
        let mut seg = SpeechSegmenter::new();
        let mut ev = Vec::new();
        for chunk in tone(800, 0.12).chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        for _ in 0..35 {
            ev.extend(seg.feed(&vec![0.0; 320]));
        }
        assert!(ev.iter().all(|e| e.kind == VadKind::Final));
        assert_eq!(ev.len(), 1);
        assert!(ev[0].samples.len() > 8000);
    }

    #[test]
    fn steady_music_bed_does_not_trigger_speech() {
        let mut seg = SpeechSegmenter::new();
        let n = SAMPLE_RATE * 3000 / 1000;
        let bed: Vec<f32> = (0..n)
            .map(|i| 0.012 * (2.0 * std::f32::consts::PI * 110.0 * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        let mut ev = Vec::new();
        for chunk in bed.chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        assert!(ev.is_empty(), "持续背景音乐不应触发说话片段: {:?}", ev.len());
    }

#[test]
    fn quiet_speech_over_music_bed_is_detected() {
        let mut seg = SpeechSegmenter::new();
        let mut ev = Vec::new();
        let bed = |ms: usize| -> Vec<f32> {
            let n = SAMPLE_RATE * ms / 1000;
            (0..n).map(|i| 0.012 * (2.0 * std::f32::consts::PI * 110.0 * i as f32 / SAMPLE_RATE as f32).sin()).collect::<Vec<_>>()
        };
        // 先让底噪适应 8 秒较轻的背景音乐
        for chunk in bed(8000).chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        // 叠加比背景音乐响的说话声
        let n = SAMPLE_RATE * 2200 / 1000;
        let speech: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                0.012 * (2.0 * std::f32::consts::PI * 110.0 * t).sin()
                    + 0.05 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
            })
            .collect();
        for chunk in speech.chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        // 回到背景音乐，应当停顿并收尾
        for chunk in bed(1000).chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        assert!(ev.iter().any(|e| e.kind == VadKind::Partial), "应产生中间快照");
        assert!(ev.iter().any(|e| e.kind == VadKind::Final), "应在停顿后定稿");
    }

    #[test]
    fn long_sentence_partials_then_final() {
        let mut seg = SpeechSegmenter::new();
        let mut ev = Vec::new();
        let audio = tone(5000, 0.12);
        for chunk in audio.chunks(320) {
            ev.extend(seg.feed(chunk));
        }
        for _ in 0..35 {
            ev.extend(seg.feed(&vec![0.0; 320]));
        }
        let partials: Vec<_> = ev.iter().filter(|e| e.kind == VadKind::Partial).collect();
        let finals: Vec<_> = ev.iter().filter(|e| e.kind == VadKind::Final).collect();
        assert!(partials.len() >= 3, "partials={}", partials.len());
        assert_eq!(finals.len(), 1);
        assert!(partials.iter().all(|p| p.samples.len() < finals[0].samples.len() + 1280));
    }
}
