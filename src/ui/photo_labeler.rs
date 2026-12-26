//! Photo labeling: a queue of photos (or a single one) edited one at a time.

use std::sync::Arc;

use anyhow::Result;
use eframe::egui::{self, Color32, ColorImage, Key, Modifiers, TextureHandle, TextureOptions};
use image::imageops::FilterType;

use crate::editor::{BoxEditor, CropEditor, CropTrack};
use crate::export;
use crate::media;
use crate::project::{MediaItem, Project};
use crate::ui::Status;
use crate::ui::canvas::{self, Picture, View};

const MAX_TEXTURE_SIDE: u32 = 4096;

pub struct PhotoLabeler {
    queue: Vec<MediaItem>,
    pos: usize,
    single: bool,
    editor: BoxEditor,
    crop: CropEditor,
    view: View,
    texture: TextureHandle,
    /// Pixels of `texture`, kept to build `gray` once a crop is drawn.
    pixels: Arc<ColorImage>,
    /// Grayscale copy of the photo for the cropped-out part; made on first need.
    gray: Option<TextureHandle>,
    img_size: [u32; 2],
}

impl PhotoLabeler {
    /// Open the first loadable photo of `queue`; `None` if none could be loaded.
    pub fn open(
        queue: Vec<MediaItem>,
        single: bool,
        project: &Project,
        ctx: &egui::Context,
        status: &mut Status,
    ) -> Option<Self> {
        Self::open_at(queue, 0, single, project, ctx, status)
    }

    fn open_at(
        queue: Vec<MediaItem>,
        mut pos: usize,
        single: bool,
        project: &Project,
        ctx: &egui::Context,
        status: &mut Status,
    ) -> Option<Self> {
        while let Some(item) = queue.get(pos) {
            match load(project, item, ctx) {
                Ok((texture, pixels, img_size, editor)) => {
                    let crop = CropEditor::new(item.crops.at(0), img_size[0], img_size[1]);
                    return Some(Self {
                        queue,
                        pos,
                        single,
                        editor,
                        crop,
                        view: View::default(),
                        texture,
                        pixels,
                        gray: None,
                        img_size,
                    });
                }
                Err(e) => {
                    status.error(format!("{}: {e:#}", item.original_name));
                    if single {
                        return None;
                    }
                    pos += 1;
                }
            }
        }
        None
    }

    pub fn item(&self) -> &MediaItem {
        &self.queue[self.pos]
    }

    /// Whether `Del` has a box or crop to act on.
    pub fn uses_delete_key(&self) -> bool {
        self.crop.active || self.editor.selected.is_some()
    }

    /// Save the boxes if they were changed. Returns `false` if that failed.
    pub fn save_changes(&mut self, project: &Project, status: &mut Status) -> bool {
        !self.editor.dirty || self.save(project, status)
    }

    /// Save the boxes and mark the photo as labeled. Returns whether it was saved.
    fn save(&mut self, project: &Project, status: &mut Status) -> bool {
        let item = &self.queue[self.pos];
        if let Err(e) = project.save_frame(item.id, 0, &self.editor.boxes) {
            status.error(format!("Saving {} failed: {e:#}", item.original_name));
            return false;
        }
        self.editor.dirty = false;
        let outside = self.crop.rect.map_or(0, |c| {
            export::boxes_outside(&self.editor.boxes, c, self.img_size[0], self.img_size[1]).len()
        });
        if outside > 0 {
            status.error(format!(
                "Saved {}, but {outside} box(es) are outside the crop: it will not be exported",
                item.original_name
            ));
        } else {
            status.info(format!("Saved {}", item.original_name));
        }
        true
    }

    /// Returns `Some(next)` to stay in the labeler, `None` to go back to the manager.
    pub fn ui(
        mut self,
        ui: &mut egui::Ui,
        project: &Project,
        labels: &[String],
        status: &mut Status,
    ) -> Option<Self> {
        canvas::handle_keys(
            ui,
            &mut self.editor,
            &mut self.crop,
            &mut self.view,
            labels.len(),
            true,
        );
        let save = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        let mut back = false;
        let item = &self.queue[self.pos];

        egui::Panel::top("photo_top").show(ui, |ui| {
            ui.horizontal(|ui| {
                back = ui.button("⬅ Back").clicked();
                ui.separator();
                ui.strong(format!(
                    "{} ({}/{})",
                    item.original_name,
                    self.pos + 1,
                    self.queue.len()
                ));
                if self.editor.dirty {
                    ui.colored_label(Color32::ORANGE, "● unsaved");
                }
                ui.separator();
                if ui.button("Fit").clicked() {
                    self.view = View::default();
                }
                ui.separator();
                canvas::crop_buttons(ui, &mut self.editor, &mut self.crop, true);
                canvas::outside_warning(ui, &self.editor.boxes, self.crop.rect, self.img_size);
            });
        });
        egui::Panel::right("photo_labels")
            .resizable(false)
            .default_size(220.0)
            .show(ui, |ui| {
                canvas::label_panel(ui, &mut self.editor, &self.crop, labels, true)
            });
        if self.gray.is_none() && self.crop.display_rect().is_some() {
            self.gray = Some(ui.ctx().load_texture(
                format!("photo-gray-{}", item.id),
                media::grayscale(&self.pixels),
                TextureOptions::LINEAR,
            ));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| {
            canvas::show(
                ui,
                &mut self.editor,
                &mut self.crop,
                &mut self.view,
                Picture {
                    color: &self.texture,
                    gray: self.gray.as_ref(),
                    size: self.img_size,
                },
                labels,
                true,
            );
        });
        // The crop belongs to the photo, not to its labels: stored as soon as it is edited.
        if self.crop.dirty && !self.crop.is_dragging() {
            let mut crops = CropTrack::default();
            crops.set(0, self.crop.rect);
            match project.set_crops(item.id, &crops) {
                Ok(()) => {
                    self.crop.dirty = false;
                    self.queue[self.pos].crops = crops;
                }
                Err(e) => status.error(format!("Saving crop failed: {e:#}")),
            }
        }

        if back {
            return None;
        }
        if !save || !self.save(project, status) {
            return Some(self);
        }
        if self.single {
            return None;
        }
        let ctx = ui.ctx().clone();
        let next = Self::open_at(self.queue, self.pos + 1, false, project, &ctx, status);
        if next.is_none() && !status.error {
            status.info("All photos labeled");
        }
        next
    }
}

fn load(
    project: &Project,
    item: &MediaItem,
    ctx: &egui::Context,
) -> Result<(TextureHandle, Arc<ColorImage>, [u32; 2], BoxEditor)> {
    let img = media::load_oriented(&project.media_path(item))?;
    let (w, h) = (img.width(), img.height());
    let img = if w.max(h) > MAX_TEXTURE_SIDE {
        img.resize(MAX_TEXTURE_SIDE, MAX_TEXTURE_SIDE, FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let color = Arc::new(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ));
    let texture = ctx.load_texture(
        format!("photo-{}", item.id),
        color.clone(),
        TextureOptions::LINEAR,
    );
    let boxes = project.boxes_for(item.id)?.remove(&0).unwrap_or_default();
    Ok((texture, color, [w, h], BoxEditor::new(boxes, w, h)))
}
