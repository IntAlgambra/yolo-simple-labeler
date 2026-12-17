//! Modal dialogs: labels editor and export settings.

use std::path::Path;

use eframe::egui::{self, Id, Key, Modal};

use crate::project::Project;

/// Rename existing labels and add new ones. Labels cannot be deleted or reordered
/// because stored boxes reference them by class index.
pub struct LabelsDialog {
    names: Vec<String>,
    new_label: String,
    error: Option<String>,
}

pub enum DialogOutcome<T> {
    Open,
    Cancel,
    Done(T),
}

impl LabelsDialog {
    pub fn new(labels: Vec<String>) -> Self {
        Self {
            names: labels,
            new_label: String::new(),
            error: None,
        }
    }

    /// `Done(())` after the labels were saved.
    pub fn show(&mut self, ctx: &egui::Context, project: &Project) -> DialogOutcome<()> {
        let mut outcome = DialogOutcome::Open;
        let resp = Modal::new(Id::unique("labels_dialog")).show(ctx, |ui| {
            ui.set_min_width(320.0);
            ui.heading("Labels");
            egui::ScrollArea::vertical()
                .max_height(400.0)
                .show(ui, |ui| {
                    egui::Grid::new("labels_grid")
                        .num_columns(2)
                        .show(ui, |ui| {
                            for (i, name) in self.names.iter_mut().enumerate() {
                                ui.label(format!("{}.", i + 1));
                                ui.add(egui::TextEdit::singleline(name).id_salt(("label_name", i)));
                                ui.end_row();
                            }
                        });
                });
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.new_label)
                        .id_salt("new_label")
                        .hint_text("new label"),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.button("Add label").clicked() || enter) && !self.new_label.trim().is_empty()
                {
                    self.names.push(std::mem::take(&mut self.new_label));
                    r.request_focus();
                }
            });
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    match project.update_labels(&self.names) {
                        Ok(()) => outcome = DialogOutcome::Done(()),
                        Err(e) => self.error = Some(format!("{e:#}")),
                    }
                }
                if ui.button("Cancel").clicked() {
                    outcome = DialogOutcome::Cancel;
                }
            });
        });
        if resp.should_close() && matches!(outcome, DialogOutcome::Open) {
            outcome = DialogOutcome::Cancel;
        }
        outcome
    }
}

pub struct ExportDialog {
    val_percent: u32,
}

impl Default for ExportDialog {
    fn default() -> Self {
        Self { val_percent: 20 }
    }
}

pub struct ExportInfo<'a> {
    pub count: usize,
    pub has_video_frames: bool,
    pub has_ffmpeg: bool,
    pub root: &'a Path,
}

impl ExportDialog {
    /// `Done(val_percent)` when the user starts the export.
    pub fn show(&mut self, ctx: &egui::Context, info: &ExportInfo) -> DialogOutcome<u32> {
        let mut outcome = DialogOutcome::Open;
        let resp = Modal::new(Id::unique("export_dialog")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.heading("Export YOLO dataset");
            ui.add(egui::Slider::new(&mut self.val_percent, 5..=50).text("Validation %"));
            ui.label(format!(
                "{} labeled photos/frames will be exported to {} (existing folder is replaced). \
                 Images with a box outside their crop are skipped.",
                info.count,
                info.root.join("export").display()
            ));
            let blocked = info.has_video_frames && !info.has_ffmpeg;
            if blocked {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "Labeled video frames need ffmpeg/ffprobe to export.",
                );
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(info.count > 0 && !blocked, egui::Button::new("Export"))
                    .clicked()
                {
                    outcome = DialogOutcome::Done(self.val_percent);
                }
                if ui.button("Cancel").clicked() {
                    outcome = DialogOutcome::Cancel;
                }
            });
        });
        if resp.should_close() && matches!(outcome, DialogOutcome::Open) {
            outcome = DialogOutcome::Cancel;
        }
        outcome
    }
}
