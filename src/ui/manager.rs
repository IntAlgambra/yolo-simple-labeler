//! Project screen: media grid with filters, review tab, import/export jobs, and labeler modes.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use eframe::egui::{
    self, Color32, FontId, Id, Key, Modal, Modifiers, ProgressBar, Rect, Sense, Stroke, StrokeKind,
    TextureHandle, vec2,
};

use crate::export::{self, ExportJob, ExportMsg};
use crate::ffmpeg::Ffmpeg;
use crate::import::{ImportJob, ImportMsg, ImportReport, spawn_import};
use crate::media::{self, PHOTO_EXTS, VIDEO_EXTS};
use crate::project::{MediaItem, MediaKind, Project, Stats};
use crate::ui::Status;
use crate::ui::dialogs::{DialogOutcome, ExportDialog, ExportInfo, LabelsDialog};
use crate::ui::photo_labeler::PhotoLabeler;
use crate::ui::review::Review;
use crate::ui::thumbs::{self, ThumbCache};
use crate::ui::video_labeler::VideoLabeler;

const CELL: egui::Vec2 = vec2(176.0, 200.0);
const THUMB: f32 = 160.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Media(MediaKind),
    /// All labeled photos and video frames.
    Review,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Labeled,
    Unlabeled,
}

impl Filter {
    fn keeps(self, m: &MediaItem) -> bool {
        match self {
            Filter::All => true,
            Filter::Labeled => m.labeled_frames > 0,
            Filter::Unlabeled => m.labeled_frames == 0,
        }
    }
}

enum Mode {
    Manager,
    Photo(Box<PhotoLabeler>),
    Video(Box<VideoLabeler>),
}

enum Dialog {
    ConfirmDelete(MediaItem),
    Report { title: &'static str, text: String },
    Labels(LabelsDialog),
    Export(ExportDialog),
}

struct Running<J, P> {
    job: J,
    progress: P,
}

pub struct ProjectScreen {
    project: Project,
    labels: Vec<String>,
    tab: Tab,
    filter: Filter,
    photos: Vec<MediaItem>,
    videos: Vec<MediaItem>,
    stats: Stats,
    thumbs: ThumbCache,
    review: Review,
    mode: Mode,
    import: Option<Running<ImportJob, (usize, usize, String)>>,
    export: Option<Running<ExportJob, (usize, usize)>>,
    dialog: Option<Dialog>,
}

fn report_text(r: &ImportReport) -> String {
    let mut s = String::new();
    if !r.duplicates.is_empty() {
        s.push_str("Duplicates skipped:\n");
        for d in &r.duplicates {
            let why = if d.in_project {
                "already in project"
            } else {
                "same upload"
            };
            let _ = writeln!(s, "  {} — duplicate of {} ({why})", d.skipped, d.kept);
        }
    }
    if !r.errors.is_empty() {
        s.push_str("Failed:\n");
        for (file, err) in &r.errors {
            let _ = writeln!(s, "  {file}: {err}");
        }
    }
    s
}

fn stats_text(s: &Stats) -> String {
    let negatives = match s.negative_percent() {
        Some(p) => format!("{} ({p:.1}%)", s.negatives),
        None => "0 (—)".to_owned(),
    };
    format!(
        "Labeled images: {} ({} photos, {} video frames)   ·   Negative samples (no boxes): {negatives}",
        s.labeled(),
        s.photos,
        s.frames
    )
}

impl ProjectScreen {
    pub fn new(project: Project, status: &mut Status) -> Self {
        let mut s = Self {
            project,
            labels: Vec::new(),
            tab: Tab::Media(MediaKind::Photo),
            filter: Filter::All,
            photos: Vec::new(),
            videos: Vec::new(),
            stats: Stats::default(),
            thumbs: ThumbCache::default(),
            review: Review::default(),
            mode: Mode::Manager,
            import: None,
            export: None,
            dialog: None,
        };
        s.refresh(status);
        s
    }

    fn refresh(&mut self, status: &mut Status) {
        let result = (|| -> anyhow::Result<()> {
            self.labels = self.project.labels()?;
            self.photos = self.project.list_media(MediaKind::Photo)?;
            self.videos = self.project.list_media(MediaKind::Video)?;
            self.stats = self.project.stats()?;
            Ok(())
        })();
        if let Err(e) = result {
            status.error(format!("Reading project failed: {e:#}"));
        }
        self.review.invalidate();
        self.thumbs.retry_missing();
    }

    fn busy(&self) -> bool {
        self.import.is_some() || self.export.is_some()
    }

    fn poll_jobs(&mut self, status: &mut Status) {
        self.review.poll(&mut self.thumbs, status);
        let mut imported = None;
        if let Some(run) = &mut self.import {
            loop {
                match run.job.rx.try_recv() {
                    Ok(ImportMsg::Progress { done, total, name }) => {
                        run.progress = (done, total, name)
                    }
                    Ok(ImportMsg::Finished(r)) => imported = Some(r),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        imported.get_or_insert_with(|| ImportReport {
                            errors: vec![("import".into(), "Import stopped unexpectedly".into())],
                            ..Default::default()
                        });
                        break;
                    }
                }
            }
        }
        if let Some(r) = imported {
            self.import = None;
            self.refresh(status);
            status.info(format!("Imported {} file(s)", r.added));
            if !r.duplicates.is_empty() || !r.errors.is_empty() {
                self.dialog = Some(Dialog::Report {
                    title: "Import warnings",
                    text: report_text(&r),
                });
            }
        }

        let mut exported = None;
        if let Some(run) = &mut self.export {
            loop {
                match run.job.rx.try_recv() {
                    Ok(ExportMsg::Progress { done, total }) => run.progress = (done, total),
                    Ok(ExportMsg::Finished(r)) => exported = Some(r),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        exported.get_or_insert(Err("Export stopped unexpectedly".into()));
                        break;
                    }
                }
            }
        }
        if let Some(r) = exported {
            self.export = None;
            match r {
                Ok(s) if s.skipped.is_empty() => status.info(format!(
                    "Exported {} train / {} val images to {}",
                    s.train,
                    s.val,
                    s.dir.display()
                )),
                Ok(s) => {
                    status.error(format!(
                        "Exported {} train / {} val images to {}; {} image(s) skipped: \
                         boxes outside the crop",
                        s.train,
                        s.val,
                        s.dir.display(),
                        s.skipped.len()
                    ));
                    self.dialog = Some(Dialog::Report {
                        title: "Images not exported",
                        text: format!(
                            "These images have boxes outside their crop and were left out \
                             of the export. Fix the boxes or the crop, then export again.\n\n{}",
                            s.skipped.join("\n")
                        ),
                    });
                }
                Err(e) => status.error(format!("Export failed: {e}")),
            }
        }
    }

    /// Returns `true` when the project should be closed.
    pub fn ui(&mut self, ui: &mut egui::Ui, ff: Option<&Ffmpeg>, status: &mut Status) -> bool {
        self.poll_jobs(status);
        // The tab stays selected while labeling: Review means the labeler was opened from it.
        if self.tab == Tab::Review
            && !matches!(self.mode, Mode::Manager)
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace))
        {
            self.mode = Mode::Manager;
            self.refresh(status);
        }
        match std::mem::replace(&mut self.mode, Mode::Manager) {
            Mode::Manager => {}
            Mode::Photo(l) => {
                match l.ui(ui, &self.project, &self.labels, status) {
                    Some(l) => self.mode = Mode::Photo(Box::new(l)),
                    None => self.refresh(status),
                }
                return false;
            }
            Mode::Video(mut l) => {
                if l.ui(ui, &self.project, &self.labels, status) {
                    self.mode = Mode::Video(l);
                } else {
                    self.refresh(status);
                }
                return false;
            }
        }

        let ctx = ui.ctx().clone();
        let mut close = false;
        egui::Panel::top("manager_top").show(ui, |ui| {
            ui.add_space(4.0);
            ui.add_enabled_ui(!self.busy(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    close = self.top_bar(ui, ff, status);
                });
            });
            ui.add_space(2.0);
            ui.label(stats_text(&self.stats));
            ui.add_space(4.0);
        });
        let mut open = None;
        let mut delete = None;
        self.thumbs.begin_frame();
        egui::CentralPanel::default().show(ui, |ui| {
            let list = match self.tab {
                Tab::Media(MediaKind::Photo) => &self.photos,
                Tab::Media(MediaKind::Video) => &self.videos,
                Tab::Review => {
                    let (photos, videos) = (&self.photos, &self.videos);
                    if let Err(e) = self.review.load(&self.project, photos, videos, ff, &ctx) {
                        status.error(format!("Reading labels failed: {e:#}"));
                    }
                    open = self.review.ui(
                        ui,
                        &self.project,
                        photos,
                        videos,
                        &self.labels,
                        &mut self.thumbs,
                    );
                    return;
                }
            };
            let items: Vec<&MediaItem> = list.iter().filter(|m| self.filter.keeps(m)).collect();
            if items.is_empty() {
                ui.label(if list.is_empty() {
                    "No media yet: use the Add buttons above."
                } else {
                    "Nothing matches this filter."
                });
                return;
            }
            thumbs::grid(ui, "media_grid", CELL, items.len(), |ui, i| {
                let item = items[i];
                let tex = self.thumbs.get(ui.ctx(), &self.project, item, None);
                let resp = cell(ui, item, tex.as_ref());
                if resp.double_clicked() {
                    open = Some((item.clone(), None));
                }
                resp.context_menu(|ui| {
                    if ui.button("Delete from project").clicked() {
                        delete = Some(item.clone());
                        ui.close();
                    }
                });
            });
        });

        if let Some(item) = delete {
            self.dialog = Some(Dialog::ConfirmDelete(item));
        }
        if let Some((item, frame)) = open {
            self.open_item(item, frame, ff, &ctx, status);
        }
        self.dialogs(&ctx, ff, status);
        self.progress(&ctx);
        close
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, ff: Option<&Ffmpeg>, status: &mut Status) -> bool {
        ui.strong(&self.project.name);
        ui.separator();
        ui.selectable_value(
            &mut self.tab,
            Tab::Media(MediaKind::Photo),
            format!("Photos ({})", self.photos.len()),
        );
        ui.selectable_value(
            &mut self.tab,
            Tab::Media(MediaKind::Video),
            format!("Videos ({})", self.videos.len()),
        );
        ui.selectable_value(
            &mut self.tab,
            Tab::Review,
            format!("Review ({})", self.stats.labeled()),
        );
        ui.separator();
        match self.tab {
            Tab::Media(kind) => {
                self.media_tools(ui, kind, ff, status);
                ui.separator();
            }
            Tab::Review => {
                if let Some((done, total)) = self.review.progress() {
                    ui.label(format!("Preparing previews: {done} / {total}"));
                    ui.separator();
                }
            }
        }
        if ui.button("Labels…").clicked() {
            self.dialog = Some(Dialog::Labels(LabelsDialog::new(self.labels.clone())));
        }
        if ui.button("Export…").clicked() {
            self.dialog = Some(Dialog::Export(ExportDialog::default()));
        }
        ui.button("Close project").clicked()
    }

    /// Filters, import buttons and "Start labeling" of the Photos and Videos tabs.
    fn media_tools(
        &mut self,
        ui: &mut egui::Ui,
        kind: MediaKind,
        ff: Option<&Ffmpeg>,
        status: &mut Status,
    ) {
        let list = match kind {
            MediaKind::Photo => &self.photos,
            MediaKind::Video => &self.videos,
        };
        let labeled = list.iter().filter(|m| m.labeled_frames > 0).count();
        let unlabeled = list.len() - labeled;
        ui.radio_value(
            &mut self.filter,
            Filter::All,
            format!("All ({})", list.len()),
        );
        ui.radio_value(
            &mut self.filter,
            Filter::Labeled,
            format!("Labeled ({labeled})"),
        );
        ui.radio_value(
            &mut self.filter,
            Filter::Unlabeled,
            format!("Unlabeled ({unlabeled})"),
        );
        ui.separator();

        let mut files: Option<Vec<PathBuf>> = None;
        match kind {
            MediaKind::Photo => {
                if ui.button("Add photos…").clicked() {
                    files = rfd::FileDialog::new()
                        .add_filter("Images", PHOTO_EXTS)
                        .pick_files();
                }
                if ui.button("Add photo folder…").clicked() {
                    files = rfd::FileDialog::new()
                        .pick_folder()
                        .map(|d| media::collect_files(&d, PHOTO_EXTS));
                }
                if ui
                    .add_enabled(unlabeled > 0, egui::Button::new("Start labeling"))
                    .clicked()
                {
                    let queue: Vec<MediaItem> = self
                        .photos
                        .iter()
                        .filter(|m| m.labeled_frames == 0)
                        .cloned()
                        .collect();
                    if let Some(l) =
                        PhotoLabeler::open(queue, false, &self.project, ui.ctx(), status)
                    {
                        self.mode = Mode::Photo(Box::new(l));
                    }
                }
            }
            MediaKind::Video => {
                let tip = "ffmpeg/ffprobe not found";
                if ui
                    .add_enabled(ff.is_some(), egui::Button::new("Add videos…"))
                    .on_disabled_hover_text(tip)
                    .clicked()
                {
                    files = rfd::FileDialog::new()
                        .add_filter("MP4 video", VIDEO_EXTS)
                        .pick_files();
                }
                if ui
                    .add_enabled(ff.is_some(), egui::Button::new("Add video folder…"))
                    .on_disabled_hover_text(tip)
                    .clicked()
                {
                    files = rfd::FileDialog::new()
                        .pick_folder()
                        .map(|d| media::collect_files(&d, VIDEO_EXTS));
                }
            }
        }
        if let Some(files) = files {
            if files.is_empty() {
                status.info("No matching files found");
            } else {
                self.import = Some(Running {
                    job: spawn_import(
                        self.project.root.clone(),
                        kind,
                        files,
                        ff.cloned(),
                        ui.ctx().clone(),
                    ),
                    progress: (0, 0, String::new()),
                });
            }
        }
    }

    /// `frame`: for videos, open only this frame instead of the whole video.
    fn open_item(
        &mut self,
        item: MediaItem,
        frame: Option<u32>,
        ff: Option<&Ffmpeg>,
        ctx: &egui::Context,
        status: &mut Status,
    ) {
        match item.kind {
            MediaKind::Photo => {
                if let Some(l) = PhotoLabeler::open(vec![item], true, &self.project, ctx, status) {
                    self.mode = Mode::Photo(Box::new(l));
                }
            }
            MediaKind::Video => {
                let Some(ff) = ff else {
                    status.error("ffmpeg/ffprobe not found: videos cannot be opened");
                    return;
                };
                match VideoLabeler::open(item, frame, &self.project, ff, ctx) {
                    Ok(l) => self.mode = Mode::Video(Box::new(l)),
                    Err(e) => status.error(format!("Opening video failed: {e:#}")),
                }
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, ff: Option<&Ffmpeg>, status: &mut Status) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        match dialog {
            Dialog::ConfirmDelete(item) => {
                let mut confirmed = false;
                let resp = Modal::new(Id::unique("confirm_delete")).show(ctx, |ui| {
                    ui.label(format!(
                        "Delete {} and its labels from the project?",
                        item.original_name
                    ));
                    ui.separator();
                    ui.horizontal(|ui| {
                        confirmed = ui.button("Delete").clicked();
                        close = ui.button("Cancel").clicked();
                    });
                });
                close |= resp.should_close();
                if confirmed {
                    close = true;
                    self.review.stop();
                    match self.project.delete_media(item.id) {
                        Ok(()) => status.info(format!("Deleted {}", item.original_name)),
                        Err(e) => status.error(format!("Delete failed: {e:#}")),
                    }
                    self.thumbs.forget_media(item.id);
                }
            }
            Dialog::Report { title, text } => {
                let resp = Modal::new(Id::unique("report")).show(ctx, |ui| {
                    ui.heading(*title);
                    egui::ScrollArea::vertical()
                        .max_height(400.0)
                        .show(ui, |ui| {
                            ui.label(text.as_str());
                        });
                    ui.separator();
                    close = ui.button("OK").clicked();
                });
                close |= resp.should_close();
            }
            Dialog::Labels(d) => match d.show(ctx, &self.project) {
                DialogOutcome::Open => {}
                DialogOutcome::Cancel => close = true,
                DialogOutcome::Done(()) => {
                    close = true;
                    status.info("Labels saved");
                }
            },
            Dialog::Export(d) => {
                let (count, has_video_frames) =
                    export::count_exportable(&self.photos, &self.videos);
                let info = ExportInfo {
                    count,
                    has_video_frames,
                    has_ffmpeg: ff.is_some(),
                    root: &self.project.root,
                };
                match d.show(ctx, &info) {
                    DialogOutcome::Open => {}
                    DialogOutcome::Cancel => close = true,
                    DialogOutcome::Done(val_percent) => {
                        close = true;
                        self.export = Some(Running {
                            job: export::spawn_export(
                                self.project.root.clone(),
                                val_percent,
                                ff.cloned(),
                                ctx.clone(),
                            ),
                            progress: (0, 0),
                        });
                    }
                }
            }
        }
        if close {
            self.dialog = None;
            self.refresh(status);
        }
    }

    fn progress(&self, ctx: &egui::Context) {
        let (title, done, total, name) = if let Some(r) = &self.import {
            (
                "Importing…",
                r.progress.0,
                r.progress.1,
                r.progress.2.as_str(),
            )
        } else if let Some(r) = &self.export {
            ("Exporting…", r.progress.0, r.progress.1, "")
        } else {
            return;
        };
        Modal::new(Id::unique("job_progress")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(title);
            let frac = if total == 0 {
                0.0
            } else {
                done as f32 / total as f32
            };
            ui.add(ProgressBar::new(frac).text(format!("{done} / {total}")));
            if !name.is_empty() {
                ui.label(name);
            }
        });
    }
}

fn cell(ui: &mut egui::Ui, item: &MediaItem, tex: Option<&TextureHandle>) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(CELL, Sense::click());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    if resp.hovered() {
        painter.rect_filled(rect.shrink(2.0), 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let thumb_area = Rect::from_min_size(
        rect.min + vec2((CELL.x - THUMB) / 2.0, 8.0),
        vec2(THUMB, THUMB),
    );
    thumbs::paint_thumb(&painter, thumb_area, [item.width, item.height], tex);
    if item.labeled_frames > 0 {
        painter.rect_stroke(
            thumb_area,
            2.0,
            Stroke::new(2.0, Color32::GREEN),
            StrokeKind::Outside,
        );
        let badge = match item.kind {
            MediaKind::Photo => "✔ labeled".to_owned(),
            MediaKind::Video => format!("✔ {} labeled frame(s)", item.labeled_frames),
        };
        let galley = painter.layout_no_wrap(badge, FontId::proportional(12.0), Color32::BLACK);
        let br = Rect::from_min_size(
            thumb_area.min + vec2(4.0, 4.0),
            galley.size() + vec2(6.0, 2.0),
        );
        painter.rect_filled(br, 3.0, Color32::from_rgb(80, 220, 100));
        painter.galley(br.min + vec2(3.0, 1.0), galley, Color32::BLACK);
    }
    thumbs::paint_caption(
        &painter,
        rect,
        thumb_area.bottom() + 8.0,
        item.original_name.clone(),
        visuals.text_color(),
    );
    let details = match item.kind {
        MediaKind::Photo => format!("{}×{}", item.width, item.height),
        MediaKind::Video => format!(
            "{}×{}, {} frames",
            item.width, item.height, item.frame_count
        ),
    };
    resp.on_hover_text(format!("{}\n{details}", item.original_name))
}
