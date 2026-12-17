//! Top-level application state: start screen or open project, plus the status line.

use eframe::egui;

use crate::ffmpeg::Ffmpeg;
use crate::recent::RecentProjects;
use crate::ui::Status;
use crate::ui::manager::ProjectScreen;
use crate::ui::start::StartState;

enum Screen {
    Start(StartState),
    Project(Box<ProjectScreen>),
}

pub struct App {
    screen: Screen,
    ffmpeg: Option<Ffmpeg>,
    recent: RecentProjects,
    status: Status,
}

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let ffmpeg = Ffmpeg::locate();
        App {
            screen: Screen::Start(StartState::default()),
            ffmpeg,
            recent: RecentProjects::load_default(),
            status: Status::default(),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::bottom("status").show(ui, |ui| {
            let color = if self.status.error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().text_color()
            };
            ui.colored_label(color, &self.status.text);
        });
        let next = match &mut self.screen {
            Screen::Start(s) => s
                .ui(
                    ui,
                    self.ffmpeg.is_some(),
                    &mut self.recent,
                    &mut self.status,
                )
                .map(|p| {
                    let recent = self.recent.touch(&p.name, &p.root);
                    let screen = ProjectScreen::new(p, &mut self.status);
                    if let Err(e) = recent {
                        self.status
                            .error(format!("Saving recent projects failed: {e:#}"));
                    }
                    Screen::Project(Box::new(screen))
                }),
            Screen::Project(p) => p
                .ui(ui, self.ffmpeg.as_ref(), &mut self.status)
                .then(|| Screen::Start(StartState::default())),
        };
        if let Some(next) = next {
            self.screen = next;
        }
    }
}
