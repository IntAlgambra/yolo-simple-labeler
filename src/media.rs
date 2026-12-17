//! Image loading, thumbnails, hashing and file discovery.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use eframe::egui::{Color32, ColorImage};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageReader};

pub const PHOTO_EXTS: &[&str] = &["jpg", "jpeg", "png", "bmp", "webp"];
pub const VIDEO_EXTS: &[&str] = &["mp4"];
pub const THUMB_SIZE: u32 = 256;

/// Lowercase extension of `path`, if any.
pub fn ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

pub fn has_ext(path: &Path, exts: &[&str]) -> bool {
    ext_lower(path).is_some_and(|e| exts.contains(&e.as_str()))
}

/// All files under `dir` (recursive) with one of `exts`, sorted by path.
pub fn collect_files(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() && has_ext(&p, exts) => out.push(p),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Blake3 content hash as lowercase hex.
pub fn hash_file(path: &Path) -> Result<String> {
    let mut h = blake3::Hasher::new();
    h.update_reader(File::open(path)?)?;
    Ok(h.finalize().to_hex().to_string())
}

/// Decode an image and apply its EXIF orientation.
pub fn load_oriented(path: &Path) -> Result<DynamicImage> {
    let mut decoder = ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}

pub fn write_jpeg(img: &DynamicImage, dest: &Path, quality: u8) -> Result<()> {
    let file = File::create(dest).with_context(|| format!("Creating {}", dest.display()))?;
    JpegEncoder::new_with_quality(BufWriter::new(file), quality).encode_image(&img.to_rgb8())?;
    Ok(())
}

/// Grayscale copy (Rec. 601 luma) for showing the cropped-out part of an image.
pub fn grayscale(img: &ColorImage) -> ColorImage {
    let pixels = img
        .pixels()
        .iter()
        .map(|c| {
            let [r, g, b, a] = c.to_array();
            let y = ((77 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
            Color32::from_rgba_premultiplied(y, y, y, a)
        })
        .collect();
    ColorImage::new(img.resolution(), pixels)
}

pub fn write_thumbnail(img: &DynamicImage, dest: &Path) -> Result<()> {
    write_jpeg(&img.thumbnail(THUMB_SIZE, THUMB_SIZE), dest, 85)
}
