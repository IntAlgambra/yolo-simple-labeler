//! Background video frame server backed by an ffmpeg stream and a back cache.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use anyhow::Result;
use eframe::egui::{self, Color32, ColorImage};

use crate::ffmpeg::{Ffmpeg, FrameStream};
use crate::media;

pub enum PlayerMsg {
    /// Ready for upload: decoded and converted on the worker thread, not the UI thread.
    Frame {
        index: usize,
        image: Arc<ColorImage>,
        /// Grayscale copy, present while `Player::set_grayscale(true)`.
        gray: Option<Arc<ColorImage>>,
    },
    Eof {
        frame_count: usize,
    },
    Error(String),
}

pub struct Player {
    tx: Sender<usize>,
    pub rx: Receiver<PlayerMsg>,
    want_gray: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

/// Forward distance served by reading on instead of re-seeking.
const MAX_READ_AHEAD: usize = 120;
/// Frames decoded before a seek target so that stepping back hits the cache.
const BACKFILL: usize = 30;

struct Worker {
    ff: Ffmpeg,
    path: PathBuf,
    times: Arc<Vec<f64>>,
    w: u32,
    h: u32,
    stream: Option<FrameStream>,
    cache: VecDeque<(usize, Arc<ColorImage>)>,
    cap: usize,
    want_gray: Arc<AtomicBool>,
}

impl Worker {
    fn serve(&mut self, p: usize) -> Result<PlayerMsg> {
        if let Some((_, f)) = self.cache.iter().find(|(i, _)| *i == p) {
            return Ok(self.frame_msg(p, f.clone()));
        }
        let reuse = self
            .stream
            .as_ref()
            .is_some_and(|s| s.next_frame <= p && p - s.next_frame <= MAX_READ_AHEAD);
        if !reuse {
            let from = p
                .saturating_sub(BACKFILL.min(self.cap - 1))
                .min(self.times.len() - 1);
            self.stream = Some(FrameStream::start(
                &self.ff,
                &self.path,
                &self.times,
                from,
                self.w,
                self.h,
            )?);
        }
        let s = self.stream.as_mut().unwrap();
        loop {
            let idx = s.next_frame;
            let (w, h) = (self.w as usize, self.h as usize);
            // ffmpeg emits opaque RGBA, which is byte-identical to premultiplied Color32.
            let mut pixels = vec![Color32::TRANSPARENT; w * h];
            if !s.read_into(bytemuck::cast_slice_mut(&mut pixels))? {
                let frame_count = s.next_frame;
                self.stream = None;
                return Ok(PlayerMsg::Eof { frame_count });
            }
            let image = Arc::new(ColorImage::new([w, h], pixels));
            self.cache.retain(|(i, _)| *i != idx);
            if self.cache.len() >= self.cap {
                self.cache.pop_front();
            }
            self.cache.push_back((idx, image.clone()));
            if idx == p {
                return Ok(self.frame_msg(p, image));
            }
        }
    }

    /// The grayscale copy is made per delivered frame and not cached, so the cache budget
    /// stays the same with or without a crop.
    fn frame_msg(&self, index: usize, image: Arc<ColorImage>) -> PlayerMsg {
        let gray = self
            .want_gray
            .load(Ordering::Relaxed)
            .then(|| Arc::new(media::grayscale(&image)));
        PlayerMsg::Frame { index, image, gray }
    }
}

impl Player {
    pub fn spawn(
        ff: Ffmpeg,
        path: PathBuf,
        times: Arc<Vec<f64>>,
        w: u32,
        h: u32,
        ctx: egui::Context,
    ) -> Player {
        let (req_tx, req_rx) = channel::<usize>();
        let (msg_tx, msg_rx) = channel();
        let frame_len = (w as usize * h as usize * 4).max(1);
        let cap = (256 * 1024 * 1024 / frame_len).clamp(4, 120);
        let want_gray = Arc::new(AtomicBool::new(false));
        let worker_gray = want_gray.clone();
        let worker = std::thread::spawn(move || {
            let mut worker = Worker {
                ff,
                path,
                times,
                w,
                h,
                stream: None,
                cache: VecDeque::with_capacity(cap),
                cap,
                want_gray: worker_gray,
            };
            while let Ok(mut p) = req_rx.recv() {
                while let Ok(q) = req_rx.try_recv() {
                    p = q;
                }
                let msg = worker.serve(p).unwrap_or_else(|e| {
                    worker.stream = None;
                    PlayerMsg::Error(format!("{e:#}"))
                });
                if msg_tx.send(msg).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Player {
            tx: req_tx,
            rx: msg_rx,
            want_gray,
            worker,
        }
    }

    /// Stop the worker. The video file is closed when the returned thread has finished.
    pub fn stop(self) -> JoinHandle<()> {
        self.worker
    }

    pub fn request(&self, index: usize) {
        let _ = self.tx.send(index);
    }

    /// Also deliver grayscale copies of frames (shown outside the crop).
    pub fn set_grayscale(&self, on: bool) {
        self.want_gray.store(on, Ordering::Relaxed);
    }
}
