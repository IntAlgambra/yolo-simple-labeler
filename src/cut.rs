//! Cutting parts out of an imported video without re-encoding.
//!
//! The compressed packets of the kept frames are copied unchanged, so a kept part can only
//! begin at a key frame, and end where no kept frame is stored behind a removed one.
//! `CutIndex` knows these places; cuts are shrunk to them, never enlarged.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow, bail};
use eframe::egui;

use crate::ffmpeg::{Ffmpeg, Packets};
use crate::media;
use crate::project::{MediaItem, Project, hash16};

/// Largest accepted difference between a planned and an actual frame time, in seconds.
const TIME_TOLERANCE: f64 = 0.001;

/// A place in the file with exactly the frames before `frame` stored in front of it.
#[derive(Clone, Copy, Debug)]
struct CutPoint {
    frame: u32,
    packet: usize,
    /// The video can continue here after a cut: `frame` is a key frame, or the end.
    resume: bool,
}

/// One part to remove: `frames` in presentation order, stored as `packets`.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    pub frames: Range<u32>,
    packets: Range<usize>,
    /// How much earlier (in time base units) the frames after the cut are shown.
    shift: i64,
}

/// Where a video can be cut.
pub struct CutIndex {
    /// Ascending by packet and by frame.
    points: Vec<CutPoint>,
    /// Timestamp of each frame.
    pts: Vec<i64>,
    time_base: (i64, i64),
}

impl CutIndex {
    pub fn new(packets: &Packets) -> Self {
        let list = &packets.list;
        let mut order: Vec<usize> = (0..list.len()).filter(|&i| !list[i].discard).collect();
        order.sort_by_key(|&i| list[i].pts);
        let mut frame_of = vec![None; list.len()];
        for (frame, &i) in order.iter().enumerate() {
            frame_of[i] = Some(frame as u32);
        }
        let mut points = Vec::new();
        // Frames stored so far, and the end of the range they cover.
        let (mut stored, mut covered) = (0, 0);
        for (packet, frame) in frame_of.iter().enumerate() {
            if stored == covered {
                points.push(CutPoint {
                    frame: stored,
                    packet,
                    resume: list[packet].key && *frame == Some(stored),
                });
            }
            if let Some(f) = frame {
                stored += 1;
                covered = covered.max(f + 1);
            }
        }
        points.push(CutPoint {
            frame: stored,
            packet: list.len(),
            resume: true,
        });
        Self {
            points,
            pts: order.iter().map(|&i| list[i].pts).collect(),
            time_base: packets.time_base,
        }
    }

    /// The largest removable part inside each of `marks` (sorted, disjoint). Marks without
    /// a place to resume inside are left out.
    pub fn plan(&self, marks: &[Range<u32>]) -> Vec<Removal> {
        let mut out = Vec::new();
        for mark in marks {
            let from = self.points.partition_point(|p| p.frame < mark.start);
            let to = self.points.partition_point(|p| p.frame <= mark.end);
            let Some(start) = self.points.get(from) else {
                continue;
            };
            let Some(end) = self.points[..to].iter().rfind(|p| p.resume) else {
                continue;
            };
            if start.frame >= end.frame {
                continue;
            }
            let shift = self
                .pts
                .get(end.frame as usize)
                .map_or(0, |t| t - self.pts[start.frame as usize]);
            out.push(Removal {
                frames: start.frame..end.frame,
                packets: start.packet..end.packet,
                shift,
            });
        }
        out
    }

    /// Bitstream filters that drop the removed packets and close the gaps in time.
    fn filter(&self, removals: &[Removal]) -> String {
        let (num, den) = self.time_base;
        let mut drop = String::from("0");
        let mut shift = String::new();
        let mut dropped = 0;
        for r in removals {
            let _ = write!(drop, "+gte(n,{})*lt(n,{})", r.packets.start, r.packets.end);
            // `N` counts the packets left by the first filter.
            let resume = r.packets.start - dropped;
            let _ = write!(shift, "-gte(N,{resume})*{}*{num}/{den}/TB", r.shift);
            dropped += r.packets.len();
        }
        format!("noise=drop='{drop}',setts=pts='PTS{shift}':dts='DTS{shift}'")
    }

    /// Labels are moved by frame number, so the new file must have exactly the kept frames.
    fn check(&self, removals: &[Removal], times: &[f64]) -> Result<()> {
        let mut kept = Vec::with_capacity(times.len());
        let (mut from, mut shift) = (0, 0);
        for r in removals {
            let part = &self.pts[from..r.frames.start as usize];
            kept.extend(part.iter().map(|t| t - shift));
            shift += r.shift;
            from = r.frames.end as usize;
        }
        kept.extend(self.pts[from..].iter().map(|t| t - shift));
        let (num, den) = self.time_base;
        let same = kept.len() == times.len()
            && kept.iter().zip(times).all(|(pts, time)| {
                let want = (pts - kept[0]) as f64 * num as f64 / den as f64;
                (time - times[0] - want).abs() < TIME_TOLERANCE
            });
        if !same {
            bail!("this video cannot be cut without re-encoding");
        }
        Ok(())
    }
}

/// Add a part to `marks`, joining it with the parts it touches.
pub fn add_mark(marks: &mut Vec<Range<u32>>, mut new: Range<u32>) {
    marks.retain(|m| {
        let apart = m.end < new.start || new.end < m.start;
        if !apart {
            new = new.start.min(m.start)..new.end.max(m.end);
        }
        apart
    });
    let at = marks.partition_point(|m| m.start < new.start);
    marks.insert(at, new);
}

/// Number of frames before `frame` that are left without the `removed` ones.
pub fn kept_before(removed: &[Range<u32>], frame: u32) -> u32 {
    let gone: u32 = removed
        .iter()
        .take_while(|r| r.start < frame)
        .map(|r| r.end.min(frame) - r.start)
        .sum();
    frame - gone
}

/// Everything needed to cut a video that was open in the labeler.
pub struct CutRequest {
    pub item: MediaItem,
    pub index: CutIndex,
    pub removals: Vec<Removal>,
    /// Frame shown when the cut was requested.
    pub frame: u32,
    /// Keeps the old file open until it finishes.
    pub player: JoinHandle<()>,
}

pub struct CutJob {
    /// `Ok(Some(_))`: the video was cut, but its old file could not be deleted.
    pub rx: Receiver<Result<Option<String>, String>>,
}

pub fn spawn_cut(root: PathBuf, ff: Ffmpeg, req: CutRequest, ctx: egui::Context) -> CutJob {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let result = Project::open(&root).and_then(|p| {
            run_cut(&p, &ff, &req.item, &req.index, &req.removals)?;
            // Windows cannot delete a file that is still open.
            let _ = req.player.join();
            Ok(p.remove_media_files(&req.item.stored_name, &req.item.hash)
                .err()
                .map(|e| format!("{e:#}")))
        });
        let _ = tx.send(result.map_err(|e| format!("{e:#}")));
        ctx.request_repaint();
    });
    CutJob { rx }
}

/// Write the video without `removals` and make the project use it, with its labels and
/// crops moved. The old file is left in place; on error nothing else is.
fn run_cut(
    p: &Project,
    ff: &Ffmpeg,
    item: &MediaItem,
    index: &CutIndex,
    removals: &[Removal],
) -> Result<()> {
    let tmp = p
        .media_dir()
        .join(format!("{}.cut.mp4", hash16(&item.hash)));
    let result = ff
        .copy_video(&p.media_path(item), &tmp, &index.filter(removals))
        .and_then(|()| adopt(p, ff, item, index, removals, &tmp));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Check the cut video `tmp` and move it into the project in place of the file of `item`.
fn adopt(
    p: &Project,
    ff: &Ffmpeg,
    item: &MediaItem,
    index: &CutIndex,
    removals: &[Removal],
    tmp: &Path,
) -> Result<()> {
    let times = ff.probe_frames(tmp)?;
    index.check(removals, &times)?;
    let hash = media::hash_file(tmp)?;
    if let Some(name) = p.hash_exists(&hash)? {
        return Err(anyhow!(
            "the result is identical to {name}, which is already in the project"
        ));
    }
    let stored = format!("{}.mp4", hash16(&hash));
    let media_path = p.media_dir().join(&stored);
    let thumb_path = p.thumb_path(&hash);
    let result = (|| -> Result<()> {
        media::write_thumbnail(&ff.first_frame(tmp)?, &thumb_path)?;
        std::fs::rename(tmp, &media_path)?;
        let removed: Vec<Range<u32>> = removals.iter().map(|r| r.frames.clone()).collect();
        p.replace_video(item, &stored, &hash, &times, &removed)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&media_path);
        let _ = std::fs::remove_file(&thumb_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{BBox, CropTrack};
    use crate::ffmpeg::{FrameReader, Packet, tests as fixtures};
    use crate::import::run_import;
    use crate::project::MediaKind;
    use crate::project::tests::labels;
    use eframe::egui::{Rect, pos2};

    /// Packets in storage order, given as frame numbers; `keys` are the key frames.
    fn index(order: &[i64], keys: &[i64]) -> CutIndex {
        CutIndex::new(&Packets {
            list: order
                .iter()
                .map(|f| Packet {
                    pts: f * 10,
                    key: keys.contains(f),
                    discard: false,
                })
                .collect(),
            time_base: (1, 100),
            start: 0.0,
        })
    }

    fn frames(index: &CutIndex, marks: &[Range<u32>]) -> Vec<Range<u32>> {
        index.plan(marks).into_iter().map(|r| r.frames).collect()
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn cuts_shrink_to_places_where_the_video_can_be_joined() {
        // key frames 0, 5 and 10; frames 1-2 and 6-7 are stored behind 3 and 8
        let i = index(&[0, 3, 1, 2, 4, 5, 8, 6, 7, 9, 10, 11], &[0, 5, 10]);
        assert_eq!(frames(&i, &[4..10]), vec![4..10]);
        // frame 3 is stored before 1 and 2, so no part can end at 2; 9 is not a key frame
        assert_eq!(frames(&i, &[2..9]), vec![4..5]);
        // up to the start and the end of the video
        assert_eq!(frames(&i, &[0..6, 11..12]), vec![0..5, 11..12]);
        // no key frame inside
        assert_eq!(frames(&i, &[6..9]), vec![]);

        // open GOP: frame 3 is stored behind key frame 4 but needs earlier frames
        let i = index(&[0, 2, 1, 4, 3, 5, 6, 7], &[0, 4, 6]);
        assert_eq!(frames(&i, &[2..5]), vec![]);
        assert_eq!(frames(&i, &[2..7]), vec![3..6]);
    }

    #[test]
    fn marks_are_sorted_and_joined() {
        let mut m = Vec::new();
        for r in [10..20, 40..50, 0..5, 18..30, 30..35] {
            add_mark(&mut m, r);
        }
        assert_eq!(m, vec![0..5, 10..35, 40..50]);
        add_mark(&mut m, 3..45);
        assert_eq!(m, vec![0..50]);
    }

    /// Cut `marks` out of the video at `clip` and compare every remaining frame, its label
    /// and its crop with the original.
    fn check_cut(ff: &Ffmpeg, clip: PathBuf, marks: &[Range<u32>], expect: &[Range<u32>]) {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let r = run_import(&p, MediaKind::Video, &[clip], Some(ff), |_, _, _| {});
        assert_eq!(r.added, 1);
        let video = || p.list_media(MediaKind::Video).unwrap().remove(0);
        let read_all = |m: &MediaItem| -> Vec<Vec<u8>> {
            let times = p.frame_times(m.id).unwrap();
            let n = times.len();
            let mut r = FrameReader::new(ff.clone(), p.media_path(m), times, m.width, m.height);
            (0..n)
                .map(|f| r.read(f).unwrap().as_bytes().to_vec())
                .collect()
        };
        let boxed = |f: u32| BBox {
            class: 0,
            x0: 0.0,
            y0: 0.0,
            x1: (f + 1) as f32 / 64.0,
            y1: 1.0,
        };
        let mut old = video();
        for f in 0..old.frame_count {
            p.save_frame(old.id, f, &[boxed(f)]).unwrap();
        }
        let crop = Rect::from_min_max(pos2(0.0, 0.0), pos2(0.5, 1.0));
        old.crops = CropTrack::from_keys([(7, Some(crop)), (22, None)]);
        p.set_crops(old.id, &old.crops).unwrap();
        let old_frames = read_all(&old);

        let index = CutIndex::new(&ff.probe_packets(&p.media_path(&old)).unwrap());
        let removals = index.plan(marks);
        let removed: Vec<_> = removals.iter().map(|r| r.frames.clone()).collect();
        assert_eq!(removed, expect);
        run_cut(&p, ff, &old, &index, &removals).unwrap();
        p.remove_media_files(&old.stored_name, &old.hash).unwrap();

        let new = video();
        let kept: Vec<u32> = (0..old.frame_count)
            .filter(|f| !removed.iter().any(|r| r.contains(f)))
            .collect();
        assert_eq!((new.id, new.frame_count as usize), (old.id, kept.len()));
        let new_frames = read_all(&new);
        let boxes = p.boxes_for(new.id).unwrap();
        assert_eq!(boxes.len(), kept.len());
        for (i, &f) in kept.iter().enumerate() {
            assert!(new_frames[i] == old_frames[f as usize], "frame {f} -> {i}");
            assert_eq!(boxes[&(i as u32)], vec![boxed(f)]);
            assert_eq!(new.crops.at(i as u32), old.crops.at(f), "crop {f} -> {i}");
        }
        assert_eq!(std::fs::read_dir(p.media_dir()).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(p.thumbs_dir()).unwrap().count(), 1);
        assert!(p.media_path(&new).is_file() && p.thumb_path(&new.hash).is_file());
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn cut_keeps_exact_frames_with_their_labels_and_crops() {
        let Some(ff) = Ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        // 30 frames, key frames 0, 10 and 20
        let clip = fixtures::ramp_fixture(&ff, dir.path());
        check_cut(&ff, clip.clone(), &[10..20], &[10..20]);
        check_cut(&ff, clip.clone(), &[0..15], &[0..10]);
        check_cut(&ff, clip.clone(), &[20..30], &[20..30]);
        check_cut(&ff, clip.clone(), &[0..10, 20..30], &[0..10, 20..30]);

        // With sound, and with hidden frames before the first one, as left by other
        // lossless cutters: 24 frames, key frames 4 and 14.
        let clip = fixtures::trimmed_fixture(&ff, &clip, dir.path());
        check_cut(&ff, clip.clone(), &[4..15], &[4..14]);
        check_cut(&ff, clip, &[0..6], &[0..4]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn failed_cut_leaves_the_project_unchanged() {
        let Some(ff) = Ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let clip = fixtures::ramp_fixture(&ff, dir.path());
        run_import(&p, MediaKind::Video, &[clip], Some(&ff), |_, _, _| {});
        let m = p.list_media(MediaKind::Video).unwrap().remove(0);
        p.save_frame(m.id, 25, &[]).unwrap();
        let index = CutIndex::new(&ff.probe_packets(&p.media_path(&m)).unwrap());
        // packets that do not match the frames, as if the file was read wrongly
        let mut removals = index.plan(&[10..20]);
        removals[0].packets.end -= 1;
        assert!(run_cut(&p, &ff, &m, &index, &removals).is_err());
        let after = p.list_media(MediaKind::Video).unwrap().remove(0);
        assert_eq!((after.hash, after.frame_count), (m.hash.clone(), 30));
        assert!(p.boxes_for(m.id).unwrap().contains_key(&25));
        assert_eq!(std::fs::read_dir(p.media_dir()).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(p.thumbs_dir()).unwrap().count(), 1);
    }
}
