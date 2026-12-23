//! Background thumbnails of labeled video frames, shown on the Review tab.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;

use anyhow::Result;
use eframe::egui;

use crate::ffmpeg::{Ffmpeg, FrameReader};
use crate::media;
use crate::project::{MediaKind, Project};

/// One processed frame.
pub struct Preview {
    pub media_id: i64,
    pub frame: u32,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
}

/// Dropping the job stops the worker and waits for it, so that no media file stays open.
pub struct PreviewJob {
    /// `Err` = the whole job failed. Disconnects when the job is finished.
    pub rx: Receiver<Result<Preview, String>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for PreviewJob {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

pub fn spawn_previews(root: PathBuf, ff: Ffmpeg, ctx: egui::Context) -> PreviewJob {
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let worker = std::thread::spawn(move || {
        let result = Project::open(&root).and_then(|p| {
            run_previews(&p, &ff, &stopped, |preview| {
                let _ = tx.send(Ok(preview));
                ctx.request_repaint();
            })
        });
        if let Err(e) = result {
            let _ = tx.send(Err(format!("{e:#}")));
        }
        drop(tx);
        ctx.request_repaint();
    });
    PreviewJob {
        rx,
        stop,
        worker: Some(worker),
    }
}

/// Write the missing thumbnails of all labeled video frames. A frame that cannot be decoded
/// is reported and skipped.
fn run_previews(
    p: &Project,
    ff: &Ffmpeg,
    stop: &AtomicBool,
    mut report: impl FnMut(Preview),
) -> Result<()> {
    let mut labeled = p.all_boxes()?;
    let mut missing = Vec::new();
    for m in p.list_media(MediaKind::Video)? {
        let mut frames: Vec<u32> = labeled
            .remove(&m.id)
            .unwrap_or_default()
            .into_keys()
            .collect();
        frames.retain(|f| !p.frame_thumb_path(&m.hash, *f).is_file());
        if !frames.is_empty() {
            missing.push((m, frames));
        }
    }
    let total = missing.iter().map(|(_, frames)| frames.len()).sum();
    let mut done = 0;
    for (m, frames) in missing {
        let times = p.frame_times(m.id)?;
        let mut reader = FrameReader::new(ff.clone(), p.media_path(&m), times, m.width, m.height);
        for frame in frames {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let dest = p.frame_thumb_path(&m.hash, frame);
            let error = write_preview(&mut reader, frame, &dest)
                .err()
                .map(|e| format!("{} (frame {}): {e:#}", m.original_name, frame + 1));
            done += 1;
            report(Preview {
                media_id: m.id,
                frame,
                done,
                total,
                error,
            });
        }
    }
    Ok(())
}

/// Renamed into place, so an interrupted write never leaves a broken thumbnail behind.
fn write_preview(reader: &mut FrameReader, frame: u32, dest: &Path) -> Result<()> {
    let tmp = dest.with_extension("tmp");
    media::write_thumbnail(reader.read(frame as usize)?, &tmp)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::run_import;
    use crate::project::tests::labels;

    #[test]
    fn previews_only_missing_labeled_frames_and_are_deleted_with_the_video() {
        let Some(ff) = Ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let clip = crate::ffmpeg::tests::ramp_fixture(&ff, dir.path());
        run_import(&p, MediaKind::Video, &[clip], Some(&ff), |_, _, _| {});
        let v = &p.list_media(MediaKind::Video).unwrap()[0];
        let run = || {
            let mut out = Vec::new();
            run_previews(&p, &ff, &AtomicBool::new(false), |r| {
                out.push((r.frame, r.done, r.total, r.error.is_some()));
            })
            .unwrap();
            out
        };
        assert!(run().is_empty());

        // frame 99 does not exist: reported, and the other frames are still made
        for f in [3, 25, 99] {
            p.save_frame(v.id, f, &[]).unwrap();
        }
        assert_eq!(
            run(),
            vec![(3, 1, 3, false), (25, 2, 3, false), (99, 3, 3, true)]
        );
        let mean = |f: u32| -> f64 {
            let img = image::open(p.frame_thumb_path(&v.hash, f))
                .unwrap()
                .to_luma8();
            img.pixels().map(|p| p.0[0] as f64).sum::<f64>() / img.len() as f64
        };
        // brightness of frame n is about 7n, see `ramp_fixture`
        assert!(mean(25) - mean(3) > 100.0, "{} {}", mean(3), mean(25));

        // existing previews are not made again
        p.clear_frame(v.id, 99).unwrap();
        p.save_frame(v.id, 5, &[]).unwrap();
        assert_eq!(run(), vec![(5, 1, 1, false)]);

        p.delete_media(v.id).unwrap();
        assert_eq!(std::fs::read_dir(p.thumbs_dir()).unwrap().count(), 0);
    }
}
