//! Splits a continuous 16 kHz mono stream into utterances using voice activity detection.

use std::collections::VecDeque;

pub const SAMPLE_RATE: u64 = 16_000;
const FRAME: usize = 256; // 16 ms, the frame size earshot expects

const START_FRAMES: usize = 3; // consecutive voiced frames that open an utterance
const PREROLL_FRAMES: usize = 20; // audio kept from before the utterance opened (~320 ms)
const END_SILENCE_FRAMES: usize = 45; // silence that closes an utterance (~720 ms)
const SOFT_MAX_FRAMES: usize = 15 * 1000 / 16; // after 15 s, close on a short pause
const SOFT_END_SILENCE_FRAMES: usize = 12; // ~190 ms
const HARD_MAX_FRAMES: usize = 28 * 1000 / 16; // never exceed 28 s
const MIN_VOICED_FRAMES: usize = 10; // drop blips shorter than ~160 ms of speech

pub struct Utterance {
    /// Position of the first sample in the stream.
    pub start_sample: u64,
    pub samples: Vec<f32>,
}

impl Utterance {
    pub fn start_ms(&self) -> u64 {
        self.start_sample * 1000 / SAMPLE_RATE
    }
    pub fn end_ms(&self) -> u64 {
        (self.start_sample + self.samples.len() as u64) * 1000 / SAMPLE_RATE
    }
}

pub struct Segmenter {
    detector: earshot::Detector,
    pending: Vec<f32>,
    frames_seen: u64,
    preroll: VecDeque<[f32; FRAME]>,
    voiced_run: usize,
    current: Option<Current>,
}

struct Current {
    start_sample: u64,
    samples: Vec<f32>,
    frames: usize,
    voiced_frames: usize,
    silence_run: usize,
}

impl Default for Segmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl Segmenter {
    pub fn new() -> Self {
        Segmenter {
            detector: earshot::Detector::default(),
            pending: Vec::with_capacity(FRAME * 2),
            frames_seen: 0,
            preroll: VecDeque::with_capacity(PREROLL_FRAMES + 1),
            voiced_run: 0,
            current: None,
        }
    }

    pub fn feed(&mut self, samples: &[f32]) -> Vec<Utterance> {
        let mut out = Vec::new();
        self.pending.extend_from_slice(samples);
        let mut offset = 0;
        while self.pending.len() - offset >= FRAME {
            let mut frame = [0f32; FRAME];
            frame.copy_from_slice(&self.pending[offset..offset + FRAME]);
            offset += FRAME;
            if let Some(utterance) = self.push_frame(frame) {
                out.push(utterance);
            }
        }
        self.pending.drain(..offset);
        out
    }

    /// Closes whatever utterance is still open at the end of the stream.
    pub fn flush(&mut self) -> Option<Utterance> {
        self.voiced_run = 0;
        self.preroll.clear();
        self.close()
    }

    fn push_frame(&mut self, frame: [f32; FRAME]) -> Option<Utterance> {
        let voiced = self.detector.predict(&frame[..]).is_voice();
        let frame_start = self.frames_seen * FRAME as u64;
        self.frames_seen += 1;

        let Some(current) = self.current.as_mut() else {
            self.preroll.push_back(frame);
            if self.preroll.len() > PREROLL_FRAMES {
                self.preroll.pop_front();
            }
            self.voiced_run = if voiced { self.voiced_run + 1 } else { 0 };
            if self.voiced_run >= START_FRAMES {
                let buffered = self.preroll.len();
                let mut samples = Vec::with_capacity(FRAME * 256);
                for kept in self.preroll.drain(..) {
                    samples.extend_from_slice(&kept);
                }
                self.current = Some(Current {
                    start_sample: frame_start + FRAME as u64 - (buffered * FRAME) as u64,
                    samples,
                    frames: buffered,
                    voiced_frames: self.voiced_run,
                    silence_run: 0,
                });
                self.voiced_run = 0;
            }
            return None;
        };

        current.samples.extend_from_slice(&frame);
        current.frames += 1;
        if voiced {
            current.voiced_frames += 1;
            current.silence_run = 0;
        } else {
            current.silence_run += 1;
        }

        let done = current.silence_run >= END_SILENCE_FRAMES
            || (current.frames >= SOFT_MAX_FRAMES && current.silence_run >= SOFT_END_SILENCE_FRAMES)
            || current.frames >= HARD_MAX_FRAMES;
        if done { self.close() } else { None }
    }

    fn close(&mut self) -> Option<Utterance> {
        let current = self.current.take()?;
        if current.voiced_frames < MIN_VOICED_FRAMES {
            return None;
        }
        Some(Utterance {
            start_sample: current.start_sample,
            samples: current.samples,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_produces_nothing() {
        let mut segmenter = Segmenter::new();
        assert!(segmenter.feed(&vec![0.0; 16_000 * 5]).is_empty());
        assert!(segmenter.flush().is_none());
    }
}
