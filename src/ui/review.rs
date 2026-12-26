//! Review tab: every labeled photo and video frame of the project with its boxes.

use std::collections::BTreeMap;
use std::sync::mpsc::TryRecvError;

use anyhow::Result;
use eframe::egui::{
    self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, TextureHandle, vec2,
};

use crate::editor::BBox;
use crate::ffmpeg::Ffmpeg;
use crate::media::THUMB_SIZE;
use crate::previews::{PreviewJob, spawn_previews};
use crate::project::{MediaItem, Project};
use crate::ui::Status;
use crate::ui::canvas;
use crate::ui::thumbs::{self, ThumbCache};

const THUMB: f32 = THUMB_SIZE as f32;
const CELL: egui::Vec2 = vec2(THUMB + 16.0, THUMB + 40.0);

struct Item {
    /// Index in the photo list, or in the video list if `frame` is set.
    media: usize,
    frame: Option<u32>,
    boxes: Vec<BBox>,
}

fn media_of<'a>(item: &Item, photos: &'a [MediaItem], videos: &'a [MediaItem]) -> &'a MediaItem {
    match item.frame {
        None => &photos[item.media],
        Some(_) => &videos[item.media],
    }
}

#[derive(Default)]
pub struct Review {
    /// `None` = to be read from the project when the tab is shown.
    items: Option<Vec<Item>>,
    job: Option<PreviewJob>,
    progress: (usize, usize),
    /// Frames may have been labeled since the last preview job was started.
    previews_due: bool,
}

impl Review {
    /// Labels or media changed.
    pub fn invalidate(&mut self) {
        self.items = None;
    }

    /// Stop making previews, which keeps video files open. Resumes after `invalidate`.
    pub fn stop(&mut self) {
        self.job = None;
    }

    pub fn poll(&mut self, thumbs: &mut ThumbCache, status: &mut Status) {
        let Some(job) = &self.job else { return };
        loop {
            match job.rx.try_recv() {
                Ok(Ok(p)) => {
                    self.progress = (p.done, p.total);
                    match p.error {
                        None => thumbs.forget((p.media_id, Some(p.frame))),
                        Some(e) => status.error(format!("Preview failed: {e}")),
                    }
                }
                Ok(Err(e)) => status.error(format!("Making previews failed: {e}")),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        self.job = None;
    }

    /// Previews made and wanted, while they are being made.
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.job.as_ref().map(|_| self.progress)
    }

    /// Read the labeled images if needed and start making missing frame previews.
    pub fn load(
        &mut self,
        project: &Project,
        photos: &[MediaItem],
        videos: &[MediaItem],
        ff: Option<&Ffmpeg>,
        ctx: &egui::Context,
    ) -> Result<()> {
        if self.items.is_none() {
            // Set first: a failed read is reported once, not on every repaint.
            let items = self.items.insert(Vec::new());
            let mut boxes = project.all_boxes()?;
            for (list, is_video) in [(photos, false), (videos, true)] {
                for (media, m) in list.iter().enumerate() {
                    let frames = boxes.remove(&m.id).unwrap_or_default();
                    items.extend(frames.into_iter().map(|(f, boxes)| Item {
                        media,
                        frame: is_video.then_some(f),
                        boxes,
                    }));
                }
            }
            self.previews_due = items.iter().any(|i| i.frame.is_some());
        }
        if self.previews_due
            && self.job.is_none()
            && let Some(ff) = ff
        {
            self.previews_due = false;
            self.progress = (0, 0);
            self.job = Some(spawn_previews(
                project.root.clone(),
                ff.clone(),
                ctx.clone(),
            ));
        }
        Ok(())
    }

    /// The photo, or video and frame, shown before or after the given one.
    pub fn neighbor<'a>(
        &self,
        photos: &'a [MediaItem],
        videos: &'a [MediaItem],
        (media_id, frame): (i64, Option<u32>),
        forward: bool,
    ) -> Option<(&'a MediaItem, Option<u32>)> {
        let items = self.items.as_deref()?;
        let at = items
            .iter()
            .position(|i| i.frame == frame && media_of(i, photos, videos).id == media_id)?;
        let next = if forward { at + 1 } else { at.checked_sub(1)? };
        items
            .get(next)
            .map(|i| (media_of(i, photos, videos), i.frame))
    }

    /// Drop a deleted photo or frame, without reading the project again.
    pub fn remove(
        &mut self,
        photos: &[MediaItem],
        videos: &[MediaItem],
        (media_id, frame): (i64, Option<u32>),
    ) {
        if let Some(items) = &mut self.items {
            items.retain(|i| i.frame != frame || media_of(i, photos, videos).id != media_id);
        }
    }

    /// Returns the double-clicked photo, or video and frame.
    pub fn ui(
        &self,
        ui: &mut egui::Ui,
        project: &Project,
        photos: &[MediaItem],
        videos: &[MediaItem],
        labels: &[String],
        thumbs: &mut ThumbCache,
    ) -> Option<(MediaItem, Option<u32>)> {
        let items = self.items.as_deref().unwrap_or_default();
        if items.is_empty() {
            ui.label("Nothing labeled yet.");
            return None;
        }
        let placeholder = if self.job.is_some() {
            "Loading…"
        } else {
            "No preview"
        };
        let mut open = None;
        let visible = thumbs::grid(ui, "review_grid", CELL, items.len(), |ui, i| {
            let item = &items[i];
            let media = media_of(item, photos, videos);
            let tex = thumbs.get(ui.ctx(), project, media, item.frame);
            if cell(ui, item, media, labels, tex.as_ref(), placeholder).double_clicked() {
                open = Some((media.clone(), item.frame));
            }
        });
        thumbs.trim(|key| {
            items[visible.clone()]
                .iter()
                .any(|i| (media_of(i, photos, videos).id, i.frame) == key)
        });
        open
    }
}

fn cell(
    ui: &mut egui::Ui,
    item: &Item,
    media: &MediaItem,
    labels: &[String],
    tex: Option<&TextureHandle>,
    placeholder: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(CELL, Sense::click());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    if resp.hovered() {
        painter.rect_filled(rect.shrink(2.0), 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let area = Rect::from_min_size(rect.min + vec2(8.0, 8.0), vec2(THUMB, THUMB));
    let img = thumbs::paint_thumb(&painter, area, [media.width, media.height], tex);
    if tex.is_none() {
        painter.text(
            img.center(),
            Align2::CENTER_CENTER,
            placeholder,
            FontId::proportional(13.0),
            Color32::from_gray(200),
        );
    }
    let to_screen = |r: Rect| {
        Rect::from_min_max(
            img.min + r.min.to_vec2() * img.size(),
            img.min + r.max.to_vec2() * img.size(),
        )
    };
    if let Some(c) = media.crops.at(item.frame.unwrap_or(0)) {
        canvas::shade_outside(&painter, img, to_screen(c));
    }
    for b in &item.boxes {
        painter.rect_stroke(
            to_screen(b.rect()),
            0.0,
            Stroke::new(2.0, canvas::class_color(b.class)),
            StrokeKind::Middle,
        );
    }
    let caption = match item.frame {
        None => media.original_name.clone(),
        Some(f) => format!("Frame {} · {}", f + 1, media.original_name),
    };
    thumbs::paint_caption(
        &painter,
        rect,
        area.bottom() + 8.0,
        caption,
        visuals.text_color(),
    );
    resp.on_hover_ui(|ui| {
        ui.label(&media.original_name);
        if let Some(f) = item.frame {
            ui.label(format!("Frame {} / {}", f + 1, media.frame_count));
        }
        if item.boxes.is_empty() {
            ui.label("No boxes (negative sample)");
        }
        let mut counts = BTreeMap::new();
        for b in &item.boxes {
            *counts.entry(b.class).or_insert(0) += 1;
        }
        for (class, n) in counts {
            let name = labels.get(class as usize).map_or("?", String::as_str);
            ui.colored_label(canvas::class_color(class), format!("{name} × {n}"));
        }
    })
}
