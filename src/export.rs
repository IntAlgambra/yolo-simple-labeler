//! YOLO dataset export with deterministic train/val split.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context as _, Result, anyhow, bail};
use eframe::egui::{self, Rect};
use image::{DynamicImage, ImageFormat, RgbaImage};

use crate::editor::BBox;
use crate::ffmpeg::{Ffmpeg, FrameStream};
use crate::media;
use crate::project::{MediaItem, MediaKind, Project};

/// Forward distance served by reading on instead of re-seeking.
const MAX_READ_AHEAD: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    Train,
    Val,
    /// Single-item datasets go to both sets.
    Both,
}

impl Split {
    fn dirs(self) -> &'static [&'static str] {
        match self {
            Split::Train => &["train"],
            Split::Val => &["val"],
            Split::Both => &["train", "val"],
        }
    }
}

pub struct ExportSummary {
    pub train: usize,
    pub val: usize,
    pub dir: PathBuf,
    /// Images left out because a box is outside their crop.
    pub skipped: Vec<String>,
}

pub enum ExportMsg {
    Progress { done: usize, total: usize },
    Finished(Result<ExportSummary, String>),
}

pub struct ExportJob {
    pub rx: Receiver<ExportMsg>,
}

/// Uniform value in [0,1) derived from the key.
fn split_unit(key: &str) -> f64 {
    let h = blake3::hash(key.as_bytes());
    let b: [u8; 8] = h.as_bytes()[..8].try_into().unwrap();
    u64::from_le_bytes(b) as f64 / 2f64.powi(64)
}

pub fn assign_splits(keys: &[String], val_percent: u32) -> Vec<Split> {
    if keys.len() == 1 {
        return vec![Split::Both];
    }
    let us: Vec<f64> = keys.iter().map(|k| split_unit(k)).collect();
    let threshold = val_percent as f64 / 100.0;
    let mut out: Vec<Split> = us
        .iter()
        .map(|&u| {
            if u < threshold {
                Split::Val
            } else {
                Split::Train
            }
        })
        .collect();
    let extreme = |want: Split, max: bool| {
        (0..us.len())
            .filter(|&i| out[i] == want)
            .reduce(|a, b| if (us[b] > us[a]) == max { b } else { a })
    };
    if !out.contains(&Split::Val) {
        if let Some(i) = extreme(Split::Train, false) {
            out[i] = Split::Val;
        }
    } else if !out.contains(&Split::Train)
        && let Some(i) = extreme(Split::Val, true)
    {
        out[i] = Split::Train;
    }
    out
}

struct Item {
    media: MediaItem,
    frame: u32,
    boxes: Vec<BBox>,
}

impl Item {
    fn key(&self) -> String {
        match self.media.kind {
            MediaKind::Photo => format!("p:{}", self.media.hash),
            MediaKind::Video => format!("v:{}:{}", self.media.hash, self.frame),
        }
    }

    fn name(&self) -> String {
        match self.media.kind {
            MediaKind::Photo => self.media.original_name.clone(),
            MediaKind::Video => format!("{} (frame {})", self.media.original_name, self.frame + 1),
        }
    }
}

/// Pixel rectangle `[x, y, w, h]` of the normalized `crop` in an `img_w`×`img_h` image:
/// snapped to whole pixels, inside the image, at least 1×1.
pub fn crop_pixels(crop: Rect, img_w: u32, img_h: u32) -> [u32; 4] {
    let snap = |v: f32, n: u32| ((v * n as f32).round().max(0.0) as u32).min(n);
    let x0 = snap(crop.min.x, img_w).min(img_w.saturating_sub(1));
    let y0 = snap(crop.min.y, img_h).min(img_h.saturating_sub(1));
    let x1 = snap(crop.max.x, img_w).max(x0 + 1);
    let y1 = snap(crop.max.y, img_h).max(y0 + 1);
    [x0, y0, x1 - x0, y1 - y0]
}

/// Whether box `b` of an `img_w`×`img_h` image sticks out of the pixel crop `[x, y, w, h]`
/// by more than half a pixel.
fn outside_pixels(b: &BBox, crop: [u32; 4], img_w: u32, img_h: u32) -> bool {
    let (w, h) = (img_w as f32, img_h as f32);
    let [cx, cy, cw, ch] = crop.map(|v| v as f32);
    b.x0 * w < cx - 0.5
        || b.y0 * h < cy - 0.5
        || b.x1 * w > cx + cw + 0.5
        || b.y1 * h > cy + ch + 0.5
}

/// Indices of the boxes that are (partly) outside the normalized `crop`; such images are
/// not exported.
pub fn boxes_outside(boxes: &[BBox], crop: Rect, img_w: u32, img_h: u32) -> Vec<usize> {
    let c = crop_pixels(crop, img_w, img_h);
    (0..boxes.len())
        .filter(|&i| outside_pixels(&boxes[i], c, img_w, img_h))
        .collect()
}

/// Boxes inside the crop `[x, y, w, h]` (pixels) of an `img_w`×`img_h` image,
/// expressed relative to the crop.
fn relative_boxes(boxes: &[BBox], crop: [u32; 4], img_w: u32, img_h: u32) -> Vec<BBox> {
    let (w, h) = (img_w as f32, img_h as f32);
    let [cx, cy, cw, ch] = crop.map(|v| v as f32);
    let x = |v: f32| ((v * w - cx) / cw).clamp(0.0, 1.0);
    let y = |v: f32| ((v * h - cy) / ch).clamp(0.0, 1.0);
    boxes
        .iter()
        .map(|b| BBox {
            class: b.class,
            x0: x(b.x0),
            y0: y(b.y0),
            x1: x(b.x1),
            y1: y(b.y1),
        })
        .collect()
}

fn label_text(boxes: &[BBox]) -> String {
    let mut s = String::new();
    for b in boxes {
        let _ = writeln!(
            s,
            "{} {:.6} {:.6} {:.6} {:.6}",
            b.class,
            (b.x0 + b.x1) / 2.0,
            (b.y0 + b.y1) / 2.0,
            b.x1 - b.x0,
            b.y1 - b.y0
        );
    }
    s
}

fn yaml_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn data_yaml(dir: &Path, labels: &[String]) -> Result<String> {
    let abs = std::path::absolute(dir)?;
    let mut s = format!(
        "path: {}\ntrain: images/train\nval: images/val\nnc: {}\nnames:\n",
        yaml_quote(&abs.to_string_lossy().replace('\\', "/")),
        labels.len()
    );
    for (i, l) in labels.iter().enumerate() {
        let _ = writeln!(s, "  {i}: {}", yaml_quote(l));
    }
    Ok(s)
}

/// Total labeled photos plus labeled video frames, and whether any video frames are labeled.
pub fn count_exportable(photos: &[MediaItem], videos: &[MediaItem]) -> (usize, bool) {
    let p: usize = photos.iter().map(|m| m.labeled_frames as usize).sum();
    let v: usize = videos.iter().map(|m| m.labeled_frames as usize).sum();
    (p + v, v > 0)
}

pub fn spawn_export(
    root: PathBuf,
    val_percent: u32,
    ffmpeg: Option<Ffmpeg>,
    ctx: egui::Context,
) -> ExportJob {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let result = Project::open(&root)
            .and_then(|p| {
                run_export(&p, val_percent, ffmpeg.as_ref(), |done, total| {
                    let _ = tx.send(ExportMsg::Progress { done, total });
                    ctx.request_repaint();
                })
            })
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(ExportMsg::Finished(result));
        ctx.request_repaint();
    });
    ExportJob { rx }
}

pub fn run_export(
    p: &Project,
    val_percent: u32,
    ff: Option<&Ffmpeg>,
    mut progress: impl FnMut(usize, usize),
) -> Result<ExportSummary> {
    let labels = p.labels()?;
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    for kind in [MediaKind::Photo, MediaKind::Video] {
        for m in p.list_media(kind)? {
            if m.labeled_frames == 0 {
                continue;
            }
            for (frame, boxes) in p.boxes_for(m.id)? {
                let item = Item {
                    media: m.clone(),
                    frame,
                    boxes,
                };
                let outside = m
                    .crops
                    .at(frame)
                    .is_some_and(|c| !boxes_outside(&item.boxes, c, m.width, m.height).is_empty());
                if outside {
                    skipped.push(item.name());
                } else {
                    items.push(item);
                }
            }
        }
    }
    if items.is_empty() {
        if skipped.is_empty() {
            bail!("Nothing to export: no labeled photos or frames");
        }
        bail!(
            "Nothing to export: every labeled image has boxes outside its crop ({})",
            skipped.join(", ")
        );
    }
    let has_video = items.iter().any(|i| i.media.kind == MediaKind::Video);
    if has_video && ff.is_none() {
        bail!("ffmpeg is required to export video frames");
    }
    let keys: Vec<String> = items.iter().map(Item::key).collect();
    let splits = assign_splits(&keys, val_percent);

    let dir = p.export_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("Removing {}", dir.display()))?;
    }
    for sub in ["images/train", "images/val", "labels/train", "labels/val"] {
        std::fs::create_dir_all(dir.join(sub))?;
    }

    let total = items.len();
    let mut summary = ExportSummary {
        train: 0,
        val: 0,
        dir: dir.clone(),
        skipped,
    };
    let mut stream: Option<(i64, FrameStream)> = None;
    let mut buf = Vec::new();
    for (n, (item, split)) in items.iter().zip(&splits).enumerate() {
        progress(n, total);
        let m = &item.media;
        let crop = m
            .crops
            .at(item.frame)
            .map(|c| crop_pixels(c, m.width, m.height));
        let stem = match m.kind {
            MediaKind::Photo => {
                let stem = format!("img_{:06}", m.id);
                let ext = media::ext_lower(Path::new(&m.stored_name)).unwrap_or_default();
                match crop {
                    None => {
                        let name = format!("{stem}.{ext}");
                        for d in split.dirs() {
                            std::fs::copy(p.media_path(m), dir.join("images").join(d).join(&name))
                                .with_context(|| format!("Copying {}", m.original_name))?;
                        }
                    }
                    Some([x, y, w, h]) => {
                        // Decoded with EXIF orientation applied, matching the labeled coordinates.
                        let img = media::load_oriented(&p.media_path(m))
                            .with_context(|| format!("Loading {}", m.original_name))?
                            .crop_imm(x, y, w, h);
                        let png = ext == "png";
                        let name = format!("{stem}.{}", if png { "png" } else { "jpg" });
                        for d in split.dirs() {
                            let dest = dir.join("images").join(d).join(&name);
                            if png {
                                img.save_with_format(&dest, ImageFormat::Png)
                                    .with_context(|| format!("Writing {}", dest.display()))?;
                            } else {
                                media::write_jpeg(&img, &dest, 95)?;
                            }
                        }
                    }
                }
                stem
            }
            MediaKind::Video => {
                let target = item.frame as usize;
                let reuse = stream.as_ref().is_some_and(|(id, s)| {
                    *id == m.id && s.next_frame <= target && target - s.next_frame <= MAX_READ_AHEAD
                });
                if !reuse {
                    let times = p.frame_times(m.id)?;
                    if target >= times.len() {
                        bail!("Frame {target} of {} is out of range", m.original_name);
                    }
                    let s = FrameStream::start(
                        ff.unwrap(),
                        &p.media_path(m),
                        &times,
                        target,
                        m.width,
                        m.height,
                    )?;
                    stream = Some((m.id, s));
                }
                let s = &mut stream.as_mut().unwrap().1;
                while s.next_frame <= target {
                    if !s.read_next(&mut buf)? {
                        bail!("Frame {target} of {} could not be decoded", m.original_name);
                    }
                }
                let rgba = RgbaImage::from_raw(m.width, m.height, std::mem::take(&mut buf))
                    .ok_or_else(|| anyhow!("Bad frame size in {}", m.original_name))?;
                let img = DynamicImage::ImageRgba8(rgba);
                let cropped = crop.map(|[x, y, w, h]| img.crop_imm(x, y, w, h));
                let stem = format!("vid_{:06}_f{:07}", m.id, item.frame);
                let name = format!("{stem}.jpg");
                for d in split.dirs() {
                    media::write_jpeg(
                        cropped.as_ref().unwrap_or(&img),
                        &dir.join("images").join(d).join(&name),
                        95,
                    )?;
                }
                buf = img.into_bytes();
                stem
            }
        };
        let text = match crop {
            Some(c) => label_text(&relative_boxes(&item.boxes, c, m.width, m.height)),
            None => label_text(&item.boxes),
        };
        for d in split.dirs() {
            std::fs::write(
                dir.join("labels").join(d).join(format!("{stem}.txt")),
                &text,
            )?;
            if *d == "train" {
                summary.train += 1;
            } else {
                summary.val += 1;
            }
        }
    }
    drop(stream);
    std::fs::write(dir.join("data.yaml"), data_yaml(&dir, &labels)?)?;
    progress(total, total);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::CropTrack;
    use crate::import::run_import;
    use crate::project::tests::labels;

    fn keys(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("p:{i}")).collect()
    }

    #[test]
    fn split_is_deterministic_and_roughly_proportional() {
        let k = keys(1000);
        let a = assign_splits(&k, 20);
        assert_eq!(a, assign_splits(&k, 20));
        let val = a.iter().filter(|s| **s == Split::Val).count();
        assert!((150..250).contains(&val), "val = {val}");
    }

    #[test]
    fn split_fixups() {
        assert_eq!(assign_splits(&keys(1), 20), vec![Split::Both]);
        for pct in [0, 100] {
            let s = assign_splits(&keys(3), pct);
            assert!(
                s.contains(&Split::Train) && s.contains(&Split::Val),
                "{pct}: {s:?}"
            );
        }
    }

    #[test]
    fn exports_labeled_photos() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["car", "o'neil"])).unwrap();
        let files: Vec<PathBuf> = (0..3u8)
            .map(|i| {
                let path = dir.path().join(format!("{i}.png"));
                image::RgbImage::from_pixel(8, 8, image::Rgb([i * 50, 0, 0]))
                    .save(&path)
                    .unwrap();
                path
            })
            .collect();
        assert_eq!(
            run_import(&p, MediaKind::Photo, &files, None, |_, _, _| {}).added,
            3
        );
        let items = p.list_media(MediaKind::Photo).unwrap();
        let b = |class, x0, y0, x1, y1| BBox {
            class,
            x0,
            y0,
            x1,
            y1,
        };
        p.save_frame(
            items[0].id,
            0,
            &[b(1, 0.1, 0.2, 0.5, 0.6), b(0, 0.0, 0.0, 1.0, 1.0)],
        )
        .unwrap();
        p.save_frame(items[1].id, 0, &[]).unwrap();

        let s = run_export(&p, 20, None, |_, _| {}).unwrap();
        assert_eq!(s.train + s.val, 2);
        assert!(s.train >= 1 && s.val >= 1);

        let find = |stem: &str| -> String {
            ["train", "val"]
                .iter()
                .map(|d| s.dir.join("labels").join(d).join(format!("{stem}.txt")))
                .find(|f| f.is_file())
                .map(|f| std::fs::read_to_string(f).unwrap())
                .unwrap_or_else(|| panic!("{stem} missing"))
        };
        assert_eq!(
            find(&format!("img_{:06}", items[0].id)),
            "1 0.300000 0.400000 0.400000 0.400000\n0 0.500000 0.500000 1.000000 1.000000\n"
        );
        assert_eq!(find(&format!("img_{:06}", items[1].id)), "");
        let unlabeled = format!("img_{:06}.png", items[2].id);
        for d in ["train", "val"] {
            assert!(!s.dir.join("images").join(d).join(&unlabeled).exists());
        }
        let n_images: usize = ["train", "val"]
            .iter()
            .map(|d| {
                std::fs::read_dir(s.dir.join("images").join(d))
                    .unwrap()
                    .count()
            })
            .sum();
        assert_eq!(n_images, 2);
        let yaml = std::fs::read_to_string(s.dir.join("data.yaml")).unwrap();
        assert!(yaml.contains("nc: 2\n"));
        assert!(yaml.contains("  1: 'o''neil'\n"));
        assert!(!yaml.contains('\\'));
    }

    #[test]
    fn crop_pixels_snaps_and_stays_inside() {
        let r = |x0, y0, x1, y1| Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
        assert_eq!(
            crop_pixels(r(0.5, 0.0, 1.0, 1.0), 1920, 1080),
            [960, 0, 960, 1080]
        );
        assert_eq!(
            crop_pixels(r(0.3333, 0.25, 0.6667, 0.75), 10, 8),
            [3, 2, 4, 4]
        );
        // degenerate crops still give at least one pixel inside the image
        assert_eq!(crop_pixels(r(1.0, 1.0, 1.0, 1.0), 10, 8), [9, 7, 1, 1]);
    }

    #[test]
    fn boxes_outside_and_relative() {
        let b = |class, x0, y0, x1, y1| BBox {
            class,
            x0,
            y0,
            x1,
            y1,
        };
        // right half of a 200x100 image
        let crop = Rect::from_min_max(egui::pos2(0.5, 0.0), egui::pos2(1.0, 1.0));
        let boxes = [
            b(0, 0.6, 0.2, 0.8, 0.4),   // inside
            b(1, 0.4, 0.5, 0.7, 0.9),   // straddles the left edge
            b(2, 0.1, 0.1, 0.3, 0.3),   // fully outside
            b(3, 0.498, 0.0, 1.0, 1.0), // 0.4 px over the edge: tolerated
        ];
        assert_eq!(boxes_outside(&boxes, crop, 200, 100), vec![1, 2]);
        let out = relative_boxes(&[boxes[0], boxes[3]], [100, 0, 100, 100], 200, 100);
        let close = |a: BBox, e: BBox| {
            a.class == e.class
                && [a.x0 - e.x0, a.y0 - e.y0, a.x1 - e.x1, a.y1 - e.y1]
                    .iter()
                    .all(|d| d.abs() < 1e-5)
        };
        assert!(close(out[0], b(0, 0.2, 0.2, 0.6, 0.4)), "{:?}", out[0]);
        assert!(close(out[1], b(3, 0.0, 0.0, 1.0, 1.0)), "{:?}", out[1]);
    }

    #[test]
    fn exports_cropped_photo() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        // left half black, right half white
        let src = dir.path().join("pair.png");
        image::RgbImage::from_fn(40, 20, |x, _| image::Rgb([if x < 20 { 0 } else { 255 }; 3]))
            .save(&src)
            .unwrap();
        let src2 = dir.path().join("other.png");
        image::RgbImage::from_pixel(40, 20, image::Rgb([9, 9, 9]))
            .save(&src2)
            .unwrap();
        run_import(&p, MediaKind::Photo, &[src, src2], None, |_, _, _| {});
        let items = p.list_media(MediaKind::Photo).unwrap();
        let by_name = |n: &str| items.iter().find(|i| i.original_name == n).unwrap();
        let (m, bad) = (by_name("pair.png"), by_name("other.png"));
        let mut crop = CropTrack::default();
        crop.set(
            0,
            Some(Rect::from_min_max(
                egui::pos2(0.5, 0.0),
                egui::pos2(1.0, 1.0),
            )),
        );
        p.set_crops(m.id, &crop).unwrap();
        // a box outside the crop: the whole image is left out
        p.set_crops(bad.id, &crop).unwrap();
        p.save_frame(
            bad.id,
            0,
            &[BBox {
                class: 0,
                x0: 0.1,
                y0: 0.1,
                x1: 0.6,
                y1: 0.5,
            }],
        )
        .unwrap();
        p.save_frame(
            m.id,
            0,
            &[BBox {
                class: 0,
                x0: 0.75,
                y0: 0.25,
                x1: 1.0,
                y1: 0.75,
            }],
        )
        .unwrap();
        let s = run_export(&p, 20, None, |_, _| {}).unwrap();
        assert_eq!(s.skipped, vec!["other.png".to_string()]);
        for d in ["train", "val"] {
            assert!(
                !s.dir
                    .join(format!("labels/{d}/img_{:06}.txt", bad.id))
                    .exists()
            );
        }
        // single item goes to both sets
        let img = image::open(s.dir.join(format!("images/train/img_{:06}.png", m.id)))
            .unwrap()
            .to_luma8();
        assert_eq!(img.dimensions(), (20, 20));
        assert!(img.pixels().all(|p| p.0[0] == 255));
        assert_eq!(
            std::fs::read_to_string(s.dir.join(format!("labels/val/img_{:06}.txt", m.id))).unwrap(),
            "0 0.750000 0.500000 0.500000 0.500000\n"
        );
    }

    #[test]
    fn exports_video_frames() {
        let Some(ff) = Ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let clip = crate::ffmpeg::tests::ramp_fixture(&ff, dir.path());
        assert_eq!(
            run_import(&p, MediaKind::Video, &[clip], Some(&ff), |_, _, _| {}).added,
            1
        );
        let v = &p.list_media(MediaKind::Video).unwrap()[0];
        assert_eq!((v.frame_count, v.width, v.height), (30, 64, 48));
        for f in [3, 5, 25] {
            p.save_frame(v.id, f, &[]).unwrap();
        }
        let s = run_export(&p, 50, Some(&ff), |_, _| {}).unwrap();
        assert_eq!(s.train + s.val, 3);
        // brightness ramps with the frame index, so frame 25 is brighter than frame 3
        let mean = |f: u32| -> f64 {
            let name = format!("vid_{:06}_f{f:07}.jpg", v.id);
            let path = ["train", "val"]
                .iter()
                .map(|d| s.dir.join("images").join(d).join(&name))
                .find(|p| p.is_file())
                .unwrap();
            let img = image::open(path).unwrap().to_luma8();
            img.pixels().map(|p| p.0[0] as f64).sum::<f64>() / img.len() as f64
        };
        let (m3, m5, m25) = (mean(3), mean(5), mean(25));
        assert!(m3 < m5 && m5 < m25, "{m3} {m5} {m25}");
    }
}
