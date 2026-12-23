//! Thumbnail textures and the scrolling grid shared by the media and review tabs.

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::{
    self, Color32, ColorImage, FontId, Painter, Pos2, Rect, TextureHandle, TextureOptions, Vec2,
    pos2, text::LayoutJob, text::TextWrapping,
};

use crate::project::{MediaItem, Project};

/// Thumbnails decoded per frame, to keep scrolling responsive.
const LOADS_PER_FRAME: usize = 16;
/// Textures kept before `trim` drops the ones that are not visible.
const MAX_TEXTURES: usize = 1024;

/// Media id, and the frame for thumbnails of labeled video frames.
pub type ThumbKey = (i64, Option<u32>);

#[derive(Default)]
pub struct ThumbCache {
    /// `None` = thumbnail file missing or unreadable.
    textures: HashMap<ThumbKey, Option<TextureHandle>>,
    budget: usize,
}

impl ThumbCache {
    pub fn begin_frame(&mut self) {
        self.budget = LOADS_PER_FRAME;
    }

    /// Thumbnail of a media item, or of one labeled frame of a video.
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        item: &MediaItem,
        frame: Option<u32>,
    ) -> Option<TextureHandle> {
        let key = (item.id, frame);
        if let Some(t) = self.textures.get(&key) {
            return t.clone();
        }
        if self.budget == 0 {
            ctx.request_repaint();
            return None;
        }
        self.budget -= 1;
        let path = match frame {
            None => project.thumb_path(&item.hash),
            Some(f) => project.frame_thumb_path(&item.hash, f),
        };
        let tex = image::open(path).ok().map(|img| {
            let img = img.to_rgba8();
            let color = ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            );
            ctx.load_texture(format!("thumb-{key:?}"), color, TextureOptions::LINEAR)
        });
        self.textures.insert(key, tex.clone());
        tex
    }

    pub fn forget(&mut self, key: ThumbKey) {
        self.textures.remove(&key);
    }

    pub fn forget_media(&mut self, id: i64) {
        self.textures.retain(|(media, _), _| *media != id);
    }

    /// Look again for thumbnail files that were missing.
    pub fn retry_missing(&mut self) {
        self.textures.retain(|_, t| t.is_some());
    }

    /// Limit texture memory: with too many textures, only those with `visible` keys stay.
    pub fn trim(&mut self, visible: impl Fn(ThumbKey) -> bool) {
        if self.textures.len() > MAX_TEXTURES {
            self.textures.retain(|key, _| visible(*key));
        }
    }
}

/// Scrolling grid of `count` cells, drawn by `add`. Returns the range of drawn cells.
pub fn grid(
    ui: &mut egui::Ui,
    id: &'static str,
    cell: Vec2,
    count: usize,
    mut add: impl FnMut(&mut egui::Ui, usize),
) -> Range<usize> {
    let cols = ((ui.available_width() / cell.x).floor() as usize).max(1);
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show_rows(ui, cell.y, count.div_ceil(cols), |ui, rows| {
            let drawn = rows.start * cols..(rows.end * cols).min(count);
            for row in rows {
                ui.horizontal(|ui| {
                    for i in row * cols..((row + 1) * cols).min(count) {
                        add(ui, i);
                    }
                });
            }
            drawn
        })
        .inner
}

/// Draw a thumbnail (gray while there is none) of an image of `size` pixels, centered in
/// `area`. Returns the rectangle covered by the image.
pub fn paint_thumb(
    painter: &Painter,
    area: Rect,
    size: [u32; 2],
    tex: Option<&TextureHandle>,
) -> Rect {
    let size = Vec2::from(size.map(|v| v.max(1) as f32));
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let rect = Rect::from_center_size(area.center(), size * scale);
    match tex {
        Some(t) => {
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            painter.image(t.id(), rect, uv, Color32::WHITE);
        }
        None => {
            painter.rect_filled(rect, 2.0, Color32::from_gray(70));
        }
    }
    rect
}

/// One centered line below the thumbnail, truncated to the cell width.
pub fn paint_caption(painter: &Painter, cell: Rect, top: f32, text: String, color: Color32) {
    let mut job = LayoutJob::simple_singleline(text, FontId::proportional(13.0), color);
    job.wrap = TextWrapping::truncate_at_width(cell.width() - 12.0);
    let galley = painter.layout_job(job);
    let pos = pos2(cell.center().x - galley.size().x / 2.0, top);
    painter.galley(pos, galley, color);
}
