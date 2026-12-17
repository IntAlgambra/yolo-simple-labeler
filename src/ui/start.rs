//! Start screen: open an existing project or create a new one.

use std::path::Path;

use eframe::egui::{self, Key};

use crate::project::Project;
use crate::recent::RecentProjects;
use crate::ui::Status;

#[derive(Default)]
pub struct StartState {
    show_new: bool,
    name: String,
    location: String,
    labels: Vec<String>,
    new_label: String,
}

impl StartState {
    fn add_label(&mut self) {
        let l = self.new_label.trim();
        if !l.is_empty() && !self.labels.iter().any(|x| x == l) {
            self.labels.push(l.to_owned());
        }
        self.new_label.clear();
    }

    /// Returns the project once one is opened or created.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        has_ffmpeg: bool,
        recent: &mut RecentProjects,
        status: &mut Status,
    ) -> Option<Project> {
        let mut out = None;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Simple Labeler");
            if !has_ffmpeg {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "ffmpeg/ffprobe not found (PATH or next to simple-labeler.exe): video features disabled",
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("New project…").clicked() {
                    self.show_new = !self.show_new;
                }
                if ui.button("Open project…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    match Project::open(&dir) {
                        Ok(p) => out = Some(p),
                        Err(e) => status.error(format!("{e:#}")),
                    }
                }
            });
            if !recent.entries.is_empty() && !self.show_new {
                ui.add_space(12.0);
                ui.heading("Recent projects");
                let mut forget = None;
                egui::Grid::new("recent_projects").num_columns(3).spacing([8.0, 4.0]).show(ui, |ui| {
                    for e in &recent.entries {
                        if ui.button(&e.name).on_hover_text("Open").clicked() {
                            match Project::open(&e.path) {
                                Ok(p) => out = Some(p),
                                Err(err) => status.error(format!(
                                    "Cannot open {}: {err:#} (use ✖ to remove it from the list)",
                                    e.path.display()
                                )),
                            }
                        }
                        ui.weak(e.path.display().to_string());
                        if ui.small_button("✖").on_hover_text("Remove from list (keeps files)").clicked() {
                            forget = Some(e.path.clone());
                        }
                        ui.end_row();
                    }
                });
                if let Some(path) = forget
                    && let Err(e) = recent.remove(&path)
                {
                    status.error(format!("Saving recent projects failed: {e:#}"));
                }
            }
            if !self.show_new {
                return;
            }
            ui.add_space(12.0);
            ui.separator();
            ui.heading("New project");
            egui::Grid::new("new_project").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(300.0));
                ui.end_row();

                ui.label("Location");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.location).desired_width(300.0));
                    if ui.button("Browse…").clicked()
                        && let Some(dir) = rfd::FileDialog::new().pick_folder()
                    {
                        self.location = dir.display().to_string();
                    }
                });
                ui.end_row();

                ui.label("Labels");
                ui.vertical(|ui| {
                    let mut remove = None;
                    for (i, l) in self.labels.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}. {l}", i + 1));
                            if ui.small_button("✖").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove {
                        self.labels.remove(i);
                    }
                    ui.horizontal(|ui| {
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.new_label)
                                .id_salt("new_label")
                                .hint_text("label name")
                                .desired_width(200.0),
                        );
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if ui.button("Add").clicked() || enter {
                            self.add_label();
                            r.request_focus();
                        }
                    });
                });
                ui.end_row();
            });
            ui.add_space(8.0);
            let ready = !self.name.trim().is_empty()
                && !self.location.trim().is_empty()
                && !self.labels.is_empty();
            if ui.add_enabled(ready, egui::Button::new("Create")).clicked() {
                match Project::create(Path::new(self.location.trim()), &self.name, &self.labels) {
                    Ok(p) => out = Some(p),
                    Err(e) => status.error(format!("{e:#}")),
                }
            }
        });
        if let Some(p) = &out {
            status.info(format!("Opened project {}", p.name));
        }
        out
    }
}
