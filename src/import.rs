//! Background media import with content-hash deduplication.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Result, anyhow};
use eframe::egui;

use crate::ffmpeg::Ffmpeg;
use crate::media;
use crate::project::{MediaKind, NewMedia, Project, hash16};

pub struct Duplicate {
    pub skipped: String,
    pub kept: String,
    /// The kept file was already in the project (vs. earlier in the same upload).
    pub in_project: bool,
}

#[derive(Default)]
pub struct ImportReport {
    pub added: usize,
    pub duplicates: Vec<Duplicate>,
    pub errors: Vec<(String, String)>,
}

pub enum ImportMsg {
    Progress {
        done: usize,
        total: usize,
        name: String,
    },
    Finished(ImportReport),
}

pub struct ImportJob {
    pub rx: Receiver<ImportMsg>,
}

pub fn spawn_import(
    root: PathBuf,
    kind: MediaKind,
    files: Vec<PathBuf>,
    ffmpeg: Option<Ffmpeg>,
    ctx: egui::Context,
) -> ImportJob {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let report = match Project::open(&root) {
            Ok(p) => run_import(&p, kind, &files, ffmpeg.as_ref(), |done, total, name| {
                let _ = tx.send(ImportMsg::Progress {
                    done,
                    total,
                    name: name.to_owned(),
                });
                ctx.request_repaint();
            }),
            Err(e) => ImportReport {
                errors: vec![(root.display().to_string(), e.to_string())],
                ..Default::default()
            },
        };
        let _ = tx.send(ImportMsg::Finished(report));
        ctx.request_repaint();
    });
    ImportJob { rx }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub fn run_import(
    p: &Project,
    kind: MediaKind,
    files: &[PathBuf],
    ff: Option<&Ffmpeg>,
    mut progress: impl FnMut(usize, usize, &str),
) -> ImportReport {
    let mut report = ImportReport::default();
    let mut seen: HashMap<String, String> = HashMap::new();
    for (i, path) in files.iter().enumerate() {
        let name = file_name(path);
        progress(i, files.len(), &name);
        let result = (|| -> Result<()> {
            let hash = media::hash_file(path)?;
            // Files added earlier in this upload are also in the DB; report them as such first.
            if let Some(kept) = seen.get(&hash) {
                report.duplicates.push(Duplicate {
                    skipped: name.clone(),
                    kept: kept.clone(),
                    in_project: false,
                });
            } else if let Some(kept) = p.hash_exists(&hash)? {
                report.duplicates.push(Duplicate {
                    skipped: name.clone(),
                    kept,
                    in_project: true,
                });
            } else {
                import_one(p, kind, path, &name, &hash, ff)?;
                seen.insert(hash, name.clone());
                report.added += 1;
            }
            Ok(())
        })();
        if let Err(e) = result {
            report.errors.push((name, format!("{e:#}")));
        }
    }
    report
}

fn import_one(
    p: &Project,
    kind: MediaKind,
    path: &Path,
    name: &str,
    hash: &str,
    ff: Option<&Ffmpeg>,
) -> Result<()> {
    let ext = media::ext_lower(path).unwrap_or_default();
    let stored = format!("{}.{ext}", hash16(hash));
    let media_path = p.media_dir().join(&stored);
    let thumb_path = p.thumb_path(hash);
    let result = (|| -> Result<()> {
        let (img, times) = match kind {
            MediaKind::Photo => (media::load_oriented(path)?, None),
            MediaKind::Video => {
                let ff = ff.ok_or_else(|| anyhow!("ffmpeg is not available"))?;
                let times = ff.probe_frames(path)?;
                (ff.first_frame(path)?, Some(times))
            }
        };
        media::write_thumbnail(&img, &thumb_path)?;
        std::fs::copy(path, &media_path)?;
        p.insert_media(&NewMedia {
            kind,
            original_name: name,
            stored_name: &stored,
            hash,
            width: img.width(),
            height: img.height(),
            frame_times: times.as_deref(),
        })?;
        Ok(())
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
    use crate::project::tests::labels;

    pub fn png(dir: &Path, name: &str, shade: u8) -> PathBuf {
        let path = dir.join(name);
        image::RgbImage::from_pixel(20, 10, image::Rgb([shade, 0, 0]))
            .save(&path)
            .unwrap();
        path
    }

    #[test]
    fn dedupes_within_batch_and_against_project() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let a = png(dir.path(), "a.png", 10);
        let b = png(dir.path(), "b.png", 10);
        let c = png(dir.path(), "c.png", 200);
        let r = run_import(&p, MediaKind::Photo, &[a.clone(), b, c], None, |_, _, _| {});
        assert_eq!(r.added, 2);
        assert!(r.errors.is_empty());
        assert_eq!(r.duplicates.len(), 1);
        let d = &r.duplicates[0];
        assert_eq!(
            (d.skipped.as_str(), d.kept.as_str(), d.in_project),
            ("b.png", "a.png", false)
        );

        let r = run_import(&p, MediaKind::Photo, &[a], None, |_, _, _| {});
        assert_eq!(r.added, 0);
        let d = &r.duplicates[0];
        assert_eq!((d.kept.as_str(), d.in_project), ("a.png", true));

        let items = p.list_media(MediaKind::Photo).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].width, items[0].height), (20, 10));
        assert!(p.media_path(&items[0]).is_file());
        assert!(p.thumb_path(&items[0].hash).is_file());
    }

    #[test]
    fn broken_file_reported_and_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let bad = dir.path().join("bad.jpg");
        std::fs::write(&bad, b"not an image").unwrap();
        let r = run_import(&p, MediaKind::Photo, &[bad], None, |_, _, _| {});
        assert_eq!((r.added, r.errors.len()), (0, 1));
        assert_eq!(std::fs::read_dir(p.media_dir()).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(p.thumbs_dir()).unwrap().count(), 0);
    }
}
