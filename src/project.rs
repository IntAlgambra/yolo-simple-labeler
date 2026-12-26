//! Project folder layout and SQLite storage.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use eframe::egui::{Rect, pos2};
use rusqlite::{Connection, OptionalExtension, params};

use crate::cut::kept_before;
use crate::editor::{BBox, CropTrack};

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE labels (class_index INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE media (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('photo','video')),
  original_name TEXT NOT NULL,
  stored_name TEXT NOT NULL UNIQUE,
  hash TEXT NOT NULL UNIQUE,
  width INTEGER NOT NULL,
  height INTEGER NOT NULL,
  frame_count INTEGER NOT NULL DEFAULT 1,
  frame_times BLOB,
  added_at INTEGER NOT NULL
);
CREATE TABLE labeled_frames (
  media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
  frame_index INTEGER NOT NULL,
  PRIMARY KEY (media_id, frame_index)
);
CREATE TABLE boxes (
  id INTEGER PRIMARY KEY,
  media_id INTEGER NOT NULL,
  frame_index INTEGER NOT NULL,
  class_index INTEGER NOT NULL REFERENCES labels(class_index),
  x0 REAL NOT NULL, y0 REAL NOT NULL, x1 REAL NOT NULL, y1 REAL NOT NULL,
  FOREIGN KEY (media_id, frame_index) REFERENCES labeled_frames(media_id, frame_index) ON DELETE CASCADE
);
PRAGMA user_version = 3;
";

const SCHEMA_VERSION: i64 = 3;

/// Crop intervals (see `CropTrack`): normalized rectangle, NULL = whole image.
const CROPS_TABLE: &str = "
CREATE TABLE crops (
  media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
  start_frame INTEGER NOT NULL,
  x0 REAL, y0 REAL, x1 REAL, y1 REAL,
  PRIMARY KEY (media_id, start_frame)
);
";

/// v2 kept one crop per media in the media table; it becomes the crop from frame 0.
const MIGRATE_V2_CROPS: &str = "
INSERT INTO crops (media_id, start_frame, x0, y0, x1, y1)
  SELECT id, 0, crop_x0, crop_y0, crop_x1, crop_y1 FROM media WHERE crop_x0 IS NOT NULL;
ALTER TABLE media DROP COLUMN crop_x0;
ALTER TABLE media DROP COLUMN crop_y0;
ALTER TABLE media DROP COLUMN crop_x1;
ALTER TABLE media DROP COLUMN crop_y1;
";

const LABEL_ERROR: &str = "Label name must be non-empty and unique";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Photo,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Photo => "photo",
            MediaKind::Video => "video",
        }
    }
}

#[derive(Clone, Debug)]
pub struct MediaItem {
    pub id: i64,
    pub kind: MediaKind,
    pub original_name: String,
    pub stored_name: String,
    pub hash: String,
    pub width: u32,
    pub height: u32,
    pub frame_count: u32,
    pub labeled_frames: u32,
    /// Part of the image that is exported, per frame interval.
    pub crops: CropTrack,
}

/// New media row to insert.
pub struct NewMedia<'a> {
    pub kind: MediaKind,
    pub original_name: &'a str,
    pub stored_name: &'a str,
    pub hash: &'a str,
    pub width: u32,
    pub height: u32,
    pub frame_times: Option<&'a [f64]>,
}

pub struct Project {
    pub root: PathBuf,
    pub conn: Connection,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub photos: u64,
    pub frames: u64,
    pub negatives: u64,
}

impl Stats {
    pub fn labeled(&self) -> u64 {
        self.photos + self.frames
    }

    /// Percentage of negatives among labeled images; `None` when nothing is labeled.
    pub fn negative_percent(&self) -> Option<f64> {
        let n = self.labeled();
        (n > 0).then(|| self.negatives as f64 * 100.0 / n as f64)
    }
}

pub fn hash16(hash: &str) -> &str {
    &hash[..16]
}

pub fn open_conn(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

fn validate_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
    {
        bail!("Invalid project name: must be non-empty and not contain <>:\"/\\|?*");
    }
    Ok(name)
}

/// Trimmed labels; errors on empty or duplicate names.
fn validate_labels(labels: &[String]) -> Result<Vec<String>> {
    let out: Vec<String> = labels.iter().map(|l| l.trim().to_owned()).collect();
    let unique: HashSet<&str> = out.iter().map(String::as_str).collect();
    if out.iter().any(String::is_empty) || unique.len() != out.len() {
        bail!(LABEL_ERROR);
    }
    Ok(out)
}

fn f64s_to_bytes(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|t| t.to_le_bytes()).collect()
}

fn bytes_to_f64s(b: &[u8]) -> Vec<f64> {
    b.as_chunks::<8>()
        .0
        .iter()
        .map(|c| f64::from_le_bytes(*c))
        .collect()
}

/// Row of `frame_index, class_index, x0, y0, x1, y1`.
fn frame_box(r: &rusqlite::Row) -> rusqlite::Result<(u32, BBox)> {
    Ok((
        r.get(0)?,
        BBox {
            class: r.get(1)?,
            x0: r.get(2)?,
            y0: r.get(3)?,
            x1: r.get(4)?,
            y1: r.get(5)?,
        },
    ))
}

/// Mark a frame labeled and replace its boxes; call inside a transaction.
fn write_frame(conn: &Connection, media_id: i64, frame_index: u32, boxes: &[BBox]) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO labeled_frames (media_id, frame_index) VALUES (?1, ?2)",
        params![media_id, frame_index],
    )?;
    conn.execute(
        "DELETE FROM boxes WHERE media_id = ?1 AND frame_index = ?2",
        params![media_id, frame_index],
    )?;
    let mut st = conn.prepare(
        "INSERT INTO boxes (media_id, frame_index, class_index, x0, y0, x1, y1)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for b in boxes {
        st.execute(params![
            media_id,
            frame_index,
            b.class,
            b.x0,
            b.y0,
            b.x1,
            b.y1
        ])?;
    }
    Ok(())
}

/// Replace the crop intervals of a media item; call inside a transaction.
fn write_crops(conn: &Connection, media_id: i64, crops: &CropTrack) -> Result<()> {
    conn.execute("DELETE FROM crops WHERE media_id = ?1", params![media_id])?;
    let mut st = conn.prepare(
        "INSERT INTO crops (media_id, start_frame, x0, y0, x1, y1)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (start, rect) in crops.keys() {
        st.execute(params![
            media_id,
            start,
            rect.map(|r| r.min.x),
            rect.map(|r| r.min.y),
            rect.map(|r| r.max.x),
            rect.map(|r| r.max.y)
        ])?;
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

impl Project {
    pub fn create(location: &Path, name: &str, labels: &[String]) -> Result<Project> {
        let name = validate_name(name)?;
        let labels = validate_labels(labels)?;
        if labels.is_empty() {
            bail!("At least one label is required");
        }
        let root = location.join(name);
        if root.exists() {
            bail!("Folder already exists: {}", root.display());
        }
        std::fs::create_dir_all(root.join("media"))
            .with_context(|| format!("Creating {}", root.display()))?;
        std::fs::create_dir_all(root.join("thumbs"))?;
        let conn = open_conn(&root.join("project.sqlite"))?;
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(CROPS_TABLE)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('name', ?1)",
            params![name],
        )?;
        for (i, l) in labels.iter().enumerate() {
            tx.execute(
                "INSERT INTO labels (class_index, name) VALUES (?1, ?2)",
                params![i as i64, l],
            )?;
        }
        tx.commit()?;
        Ok(Project {
            root,
            conn,
            name: name.to_owned(),
        })
    }

    pub fn open(root: &Path) -> Result<Project> {
        let db = root.join("project.sqlite");
        if !db.is_file() {
            bail!("Not a Simple Labeler project (project.sqlite missing)");
        }
        let conn = open_conn(&db)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            SCHEMA_VERSION => {}
            1 | 2 => {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(CROPS_TABLE)?;
                if version == 2 {
                    tx.execute_batch(MIGRATE_V2_CROPS)?;
                }
                tx.execute_batch("PRAGMA user_version = 3;")?;
                tx.commit()?;
            }
            _ => bail!("Unsupported project version"),
        }
        let name: String =
            conn.query_row("SELECT value FROM meta WHERE key = 'name'", [], |r| {
                r.get(0)
            })?;
        Ok(Project {
            root: root.to_path_buf(),
            conn,
            name,
        })
    }

    pub fn media_dir(&self) -> PathBuf {
        self.root.join("media")
    }
    pub fn thumbs_dir(&self) -> PathBuf {
        self.root.join("thumbs")
    }
    pub fn export_dir(&self) -> PathBuf {
        self.root.join("export")
    }
    pub fn thumb_path(&self, hash: &str) -> PathBuf {
        self.thumbs_dir().join(format!("{}.jpg", hash16(hash)))
    }
    /// Preview of a labeled video frame.
    pub fn frame_thumb_path(&self, hash: &str, frame: u32) -> PathBuf {
        self.thumbs_dir()
            .join(format!("{}_f{frame:07}.jpg", hash16(hash)))
    }
    pub fn media_path(&self, item: &MediaItem) -> PathBuf {
        self.media_dir().join(&item.stored_name)
    }

    pub fn labels(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT name FROM labels ORDER BY class_index")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Rename existing labels and append new ones in one transaction.
    /// `names` must start with the current labels (in class order, possibly renamed),
    /// followed by any additions.
    pub fn update_labels(&self, names: &[String]) -> Result<()> {
        let names = validate_labels(names)?;
        let current = self.labels()?;
        if names.len() < current.len() {
            bail!("Labels cannot be removed");
        }
        let tx = self.conn.unchecked_transaction()?;
        // Two passes so that swapping names does not trip the UNIQUE constraint.
        for (i, (old, new)) in current.iter().zip(&names).enumerate() {
            if old != new {
                tx.execute(
                    "UPDATE labels SET name = ?1 WHERE class_index = ?2",
                    params![format!("\u{1}tmp{i}"), i as i64],
                )?;
            }
        }
        for (i, (old, new)) in current.iter().zip(&names).enumerate() {
            if old != new {
                tx.execute(
                    "UPDATE labels SET name = ?1 WHERE class_index = ?2",
                    params![new, i as i64],
                )?;
            }
        }
        for (i, new) in names.iter().enumerate().skip(current.len()) {
            tx.execute(
                "INSERT INTO labels (class_index, name) VALUES (?1, ?2)",
                params![i as i64, new],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_media(&self, kind: MediaKind) -> Result<Vec<MediaItem>> {
        let mut crops: HashMap<i64, Vec<(u32, Option<Rect>)>> = HashMap::new();
        let mut st = self.conn.prepare(
            "SELECT c.media_id, c.start_frame, c.x0, c.y0, c.x1, c.y1
             FROM crops c JOIN media m ON m.id = c.media_id WHERE m.kind = ?1",
        )?;
        let rows = st.query_map(params![kind.as_str()], |r| {
            let c: [Option<f32>; 4] = [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?];
            let rect = match c {
                [Some(x0), Some(y0), Some(x1), Some(y1)] => {
                    Some(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)))
                }
                _ => None,
            };
            Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?, rect))
        })?;
        for row in rows {
            let (id, start, rect) = row?;
            crops.entry(id).or_default().push((start, rect));
        }

        let mut st = self.conn.prepare(
            "SELECT id, original_name, stored_name, hash, width, height, frame_count,
               (SELECT COUNT(*) FROM labeled_frames lf WHERE lf.media_id = m.id)
             FROM media m WHERE kind = ?1 ORDER BY id",
        )?;
        let rows = st.query_map(params![kind.as_str()], |r| {
            let id: i64 = r.get(0)?;
            Ok(MediaItem {
                id: r.get(0)?,
                kind,
                original_name: r.get(1)?,
                stored_name: r.get(2)?,
                hash: r.get(3)?,
                width: r.get(4)?,
                height: r.get(5)?,
                frame_count: r.get(6)?,
                labeled_frames: r.get(7)?,
                crops: CropTrack::from_keys(crops.remove(&id).unwrap_or_default()),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replace the crop intervals of a media item.
    pub fn set_crops(&self, media_id: i64, crops: &CropTrack) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        write_crops(&tx, media_id, crops)?;
        tx.commit()?;
        Ok(())
    }

    /// Point a video at a new file without the `removed` frames (sorted, disjoint).
    /// Labels and crops of the other frames move along; those of removed frames are deleted.
    pub fn replace_video(
        &self,
        item: &MediaItem,
        stored_name: &str,
        hash: &str,
        frame_times: &[f64],
        removed: &[Range<u32>],
    ) -> Result<()> {
        let labeled = self.boxes_for(item.id)?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE media SET stored_name = ?2, hash = ?3, frame_count = ?4, frame_times = ?5
             WHERE id = ?1",
            params![
                item.id,
                stored_name,
                hash,
                frame_times.len() as i64,
                f64s_to_bytes(frame_times)
            ],
        )?;
        tx.execute(
            "DELETE FROM labeled_frames WHERE media_id = ?1",
            params![item.id],
        )?;
        for (frame, boxes) in &labeled {
            if !removed.iter().any(|r| r.contains(frame)) {
                write_frame(&tx, item.id, kept_before(removed, *frame), boxes)?;
            }
        }
        write_crops(&tx, item.id, &item.crops.without(removed, item.frame_count))?;
        tx.commit()?;
        Ok(())
    }

    pub fn frame_times(&self, media_id: i64) -> Result<Vec<f64>> {
        let blob: Option<Vec<u8>> = self.conn.query_row(
            "SELECT frame_times FROM media WHERE id = ?1",
            params![media_id],
            |r| r.get(0),
        )?;
        Ok(blob.map(|b| bytes_to_f64s(&b)).unwrap_or_default())
    }

    /// Boxes per labeled frame; labeled frames without boxes map to empty vecs.
    pub fn boxes_for(&self, media_id: i64) -> Result<BTreeMap<u32, Vec<BBox>>> {
        let mut out = BTreeMap::new();
        let mut st = self
            .conn
            .prepare("SELECT frame_index FROM labeled_frames WHERE media_id = ?1")?;
        for f in st.query_map(params![media_id], |r| r.get::<_, u32>(0))? {
            out.insert(f?, Vec::new());
        }
        let mut st = self.conn.prepare(
            "SELECT frame_index, class_index, x0, y0, x1, y1 FROM boxes
             WHERE media_id = ?1 ORDER BY id",
        )?;
        for row in st.query_map(params![media_id], frame_box)? {
            let (f, b) = row?;
            out.entry(f).or_default().push(b);
        }
        Ok(out)
    }

    /// `boxes_for` of every media item with labeled frames, by media id.
    pub fn all_boxes(&self) -> Result<HashMap<i64, BTreeMap<u32, Vec<BBox>>>> {
        let mut out: HashMap<i64, BTreeMap<u32, Vec<BBox>>> = HashMap::new();
        let mut st = self
            .conn
            .prepare("SELECT media_id, frame_index FROM labeled_frames")?;
        for row in st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (id, f) = row?;
            out.entry(id).or_default().insert(f, Vec::new());
        }
        let mut st = self.conn.prepare(
            "SELECT frame_index, class_index, x0, y0, x1, y1, media_id FROM boxes ORDER BY id",
        )?;
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(6)?, frame_box(r)?)))? {
            let (id, (f, b)) = row?;
            out.entry(id).or_default().entry(f).or_default().push(b);
        }
        Ok(out)
    }

    /// Mark a frame labeled and replace its boxes.
    pub fn save_frame(&self, media_id: i64, frame_index: u32, boxes: &[BBox]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        write_frame(&tx, media_id, frame_index, boxes)?;
        tx.commit()?;
        Ok(())
    }

    /// Counts of exportable images: labeled photos and labeled video frames,
    /// and how many of them are negatives (labeled with no boxes).
    pub fn stats(&self) -> Result<Stats> {
        let mut st = self.conn.prepare(
            "SELECT m.kind, COUNT(*),
                    COALESCE(SUM((lf.media_id, lf.frame_index) NOT IN
                                 (SELECT media_id, frame_index FROM boxes)), 0)
             FROM labeled_frames lf JOIN media m ON m.id = lf.media_id
             GROUP BY m.kind",
        )?;
        let mut s = Stats::default();
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (kind, n, neg): (String, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let (n, neg) = (n as u64, neg as u64);
            match kind.as_str() {
                "photo" => s.photos = n,
                _ => s.frames = n,
            }
            s.negatives += neg;
        }
        Ok(s)
    }

    /// Mark a frame unlabeled; its boxes go with it (cascade). No-op if it was not labeled.
    pub fn clear_frame(&self, media_id: i64, frame_index: u32) -> Result<()> {
        self.conn.execute(
            "DELETE FROM labeled_frames WHERE media_id = ?1 AND frame_index = ?2",
            params![media_id, frame_index],
        )?;
        Ok(())
    }

    pub fn delete_media(&self, id: i64) -> Result<()> {
        let (stored, hash): (String, String) = self.conn.query_row(
            "SELECT stored_name, hash FROM media WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        self.conn
            .execute("DELETE FROM media WHERE id = ?1", params![id])?;
        self.remove_media_files(&stored, &hash)
    }

    /// Delete the file, thumbnail and frame previews of media no longer in the database.
    pub fn remove_media_files(&self, stored_name: &str, hash: &str) -> Result<()> {
        remove_if_exists(&self.media_dir().join(stored_name))?;
        remove_if_exists(&self.thumb_path(hash))?;
        // Previews can outlive the label of their frame, so they are found by name.
        let previews = format!("{}_f", hash16(hash));
        for e in std::fs::read_dir(self.thumbs_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            if e.file_name().to_string_lossy().starts_with(&previews) {
                remove_if_exists(&e.path())?;
            }
        }
        Ok(())
    }

    /// Original name of the media with this content hash, if any.
    pub fn hash_exists(&self, hash: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT original_name FROM media WHERE hash = ?1",
                params![hash],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn insert_media(&self, m: &NewMedia) -> Result<i64> {
        let added_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO media (kind, original_name, stored_name, hash, width, height,
               frame_count, frame_times, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                m.kind.as_str(),
                m.original_name,
                m.stored_name,
                m.hash,
                m.width,
                m.height,
                m.frame_times.map_or(1, |t| t.len() as i64),
                m.frame_times.map(f64s_to_bytes),
                added_at
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    pub fn insert_dummy(p: &Project, kind: MediaKind, n: u8) -> i64 {
        let hash = format!("{n:016x}{:048x}", 0);
        p.insert_media(&NewMedia {
            kind,
            original_name: &format!("file{n}"),
            stored_name: &format!("{}.png", hash16(&hash)),
            hash: &hash,
            width: 10,
            height: 10,
            frame_times: (kind == MediaKind::Video).then_some(&[0.0, 0.1, 0.2][..]),
        })
        .unwrap()
    }

    fn b(class: u32) -> BBox {
        BBox {
            class,
            x0: 0.1,
            y0: 0.2,
            x1: 0.3,
            y1: 0.4,
        }
    }

    #[test]
    fn create_open_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        Project::create(dir.path(), " demo ", &labels(&["car", "person"])).unwrap();
        let p = Project::open(&dir.path().join("demo")).unwrap();
        assert_eq!(p.name, "demo");
        assert_eq!(p.labels().unwrap(), labels(&["car", "person"]));
        assert!(p.media_dir().is_dir() && p.thumbs_dir().is_dir());
    }

    #[test]
    fn create_rejects_existing_folder_and_bad_labels() {
        let dir = tempfile::tempdir().unwrap();
        Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let e = Project::create(dir.path(), "demo", &labels(&["a"]))
            .err()
            .unwrap();
        assert!(e.to_string().starts_with("Folder already exists"));
        assert!(Project::create(dir.path(), "x", &[]).is_err());
        assert!(Project::create(dir.path(), "y", &labels(&["a", " a"])).is_err());
        assert!(Project::create(dir.path(), "a/b", &labels(&["a"])).is_err());
        assert!(!dir.path().join("x").exists());
    }

    #[test]
    fn open_rejects_non_project() {
        let dir = tempfile::tempdir().unwrap();
        let e = Project::open(dir.path()).err().unwrap();
        assert_eq!(
            e.to_string(),
            "Not a Simple Labeler project (project.sqlite missing)"
        );
    }

    #[test]
    fn save_frame_replaces_and_empty_marks_labeled() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a", "b"])).unwrap();
        let id = insert_dummy(&p, MediaKind::Photo, 1);
        assert!(p.boxes_for(id).unwrap().is_empty());
        p.save_frame(id, 0, &[b(0), b(1)]).unwrap();
        p.save_frame(id, 0, &[b(1)]).unwrap();
        assert_eq!(p.boxes_for(id).unwrap()[&0], vec![b(1)]);

        let v = insert_dummy(&p, MediaKind::Video, 2);
        p.save_frame(v, 2, &[]).unwrap();
        let m = p.boxes_for(v).unwrap();
        assert_eq!(m.len(), 1);
        assert!(m[&2].is_empty());
        insert_dummy(&p, MediaKind::Photo, 3); // unlabeled: not listed
        let all = p.all_boxes().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!((&all[&id], &all[&v]), (&p.boxes_for(id).unwrap(), &m));
        let vids = p.list_media(MediaKind::Video).unwrap();
        assert_eq!((vids[0].labeled_frames, vids[0].frame_count), (1, 3));
        assert_eq!(p.frame_times(v).unwrap(), vec![0.0, 0.1, 0.2]);
    }

    #[test]
    fn stats_counts_labeled_images_and_negatives() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        assert_eq!(p.stats().unwrap(), Stats::default());
        assert_eq!(Stats::default().negative_percent(), None);

        let ph1 = insert_dummy(&p, MediaKind::Photo, 1);
        let ph2 = insert_dummy(&p, MediaKind::Photo, 2);
        insert_dummy(&p, MediaKind::Photo, 3); // unlabeled: not counted
        let v = insert_dummy(&p, MediaKind::Video, 4);
        p.save_frame(ph1, 0, &[b(0), b(0)]).unwrap();
        p.save_frame(ph2, 0, &[]).unwrap();
        p.save_frame(v, 0, &[b(0)]).unwrap();
        p.save_frame(v, 2, &[]).unwrap();

        let s = p.stats().unwrap();
        assert_eq!(
            s,
            Stats {
                photos: 2,
                frames: 2,
                negatives: 2
            }
        );
        assert_eq!(s.labeled(), 4);
        assert_eq!(s.negative_percent(), Some(50.0));
    }

    #[test]
    fn crops_round_trip_and_cascade() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let v = insert_dummy(&p, MediaKind::Video, 1);
        let crops = |p: &Project| p.list_media(MediaKind::Video).unwrap()[0].crops.clone();
        assert!(crops(&p).is_empty());
        let r = Rect::from_min_max(pos2(0.5, 0.0), pos2(1.0, 0.75));
        let mut t = CropTrack::default();
        t.set(10, Some(r));
        t.end_after(20);
        p.set_crops(v, &t).unwrap();
        assert_eq!(crops(&p), t);
        p.set_crops(v, &CropTrack::default()).unwrap();
        assert!(crops(&p).is_empty());
        p.set_crops(v, &t).unwrap();
        p.delete_media(v).unwrap();
        let n: i64 = p
            .conn
            .query_row("SELECT COUNT(*) FROM crops", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    /// Turn a current project back into the v1 (no crops) or v2 (crop columns) layout.
    fn downgrade(p: &Project, version: i64, crop: Option<(i64, Rect)>) {
        p.conn.execute_batch("DROP TABLE crops;").unwrap();
        if version == 2 {
            p.conn
                .execute_batch(
                    "ALTER TABLE media ADD COLUMN crop_x0 REAL; ALTER TABLE media ADD COLUMN crop_y0 REAL;
                     ALTER TABLE media ADD COLUMN crop_x1 REAL; ALTER TABLE media ADD COLUMN crop_y1 REAL;",
                )
                .unwrap();
            if let Some((id, r)) = crop {
                p.conn
                    .execute(
                        "UPDATE media SET crop_x0 = ?2, crop_y0 = ?3, crop_x1 = ?4, crop_y1 = ?5 WHERE id = ?1",
                        params![id, r.min.x, r.min.y, r.max.x, r.max.y],
                    )
                    .unwrap();
            }
        }
        p.conn
            .execute_batch(&format!("PRAGMA user_version = {version};"))
            .unwrap();
    }

    #[test]
    fn older_projects_are_upgraded() {
        let r = Rect::from_min_max(pos2(0.5, 0.0), pos2(1.0, 0.75));
        for version in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
            let id = insert_dummy(&p, MediaKind::Photo, 1);
            insert_dummy(&p, MediaKind::Photo, 2);
            downgrade(&p, version, Some((id, r)));
            drop(p);
            let p = Project::open(&dir.path().join("demo")).unwrap();
            let items = p.list_media(MediaKind::Photo).unwrap();
            let want = (version == 2).then_some(r);
            assert_eq!((items[0].crops.at(0), items[1].crops.at(0)), (want, None));
            let mut t = CropTrack::default();
            t.set(0, Some(r));
            p.set_crops(items[1].id, &t).unwrap();
            drop(p);
            let p = Project::open(&dir.path().join("demo")).unwrap();
            assert_eq!(p.list_media(MediaKind::Photo).unwrap()[1].crops, t);
        }
    }

    #[test]
    fn delete_media_cascades() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let id = insert_dummy(&p, MediaKind::Photo, 1);
        std::fs::write(
            p.media_dir()
                .join(&p.list_media(MediaKind::Photo).unwrap()[0].stored_name),
            b"x",
        )
        .unwrap();
        p.save_frame(id, 0, &[b(0)]).unwrap();
        p.delete_media(id).unwrap();
        let count = |t: &str| -> i64 {
            p.conn
                .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(
            (count("media"), count("labeled_frames"), count("boxes")),
            (0, 0, 0)
        );
        assert_eq!(std::fs::read_dir(p.media_dir()).unwrap().count(), 0);
    }

    #[test]
    fn update_labels_renames_swaps_and_adds() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a", "b"])).unwrap();
        p.update_labels(&labels(&["b", "a", "c"])).unwrap();
        assert_eq!(p.labels().unwrap(), labels(&["b", "a", "c"]));
        assert!(p.update_labels(&labels(&["b", "b", "c"])).is_err());
        assert!(p.update_labels(&labels(&["b"])).is_err());
        assert!(p.update_labels(&labels(&["b", "a", ""])).is_err());
    }
}
