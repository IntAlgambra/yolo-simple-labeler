//! Video labeling: playback controls, timeline, and per-frame box editing while paused.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use anyhow::{Result, bail};
use eframe::egui::{
    self, Color32, ColorImage, Id, Key, Modal, Modifiers, RichText, Sense, Stroke, StrokeKind,
    TextureHandle, TextureOptions, pos2, vec2,
};

use crate::cut::{CutIndex, CutRequest, Removal, add_mark};
use crate::editor::{BBox, BoxEditor, CropEditor, CropTrack};
use crate::export;
use crate::ffmpeg::Ffmpeg;
use crate::project::{MediaItem, Project};
use crate::ui::Status;
use crate::ui::canvas::{self, Picture, View};
use crate::video::{Player, PlayerMsg};

const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];
const CUT_COLOR: Color32 = Color32::from_rgb(220, 60, 60);

/// What to do after drawing the labeler.
pub enum Action {
    Stay,
    /// Return to the manager.
    Back,
    /// Cut the marked parts out of the video file: see `VideoLabeler::into_cut`.
    Cut,
}

/// The cut tool: parts marked on the timeline, removed from the file when applied.
#[derive(Default)]
struct CutTool {
    active: bool,
    /// Where the video can be cut; read from the file when the tool is first used.
    index: Option<CutIndex>,
    loading: Option<Receiver<Result<CutIndex, String>>>,
    selection: Option<Range<u32>>,
    /// Frame where the selection being dragged on the timeline began.
    drag_from: Option<u32>,
    marks: Vec<Range<u32>>,
    /// What can really be removed of `marks`.
    removals: Vec<Removal>,
    confirm: bool,
}

impl CutTool {
    /// Call after changing `marks` or `index`.
    fn update(&mut self) {
        self.removals = self
            .index
            .as_ref()
            .map_or_else(Vec::new, |i| i.plan(&self.marks));
    }

    fn select_start(&mut self, frame: u32) {
        let end = self.selection.as_ref().map_or(0, |s| s.end);
        self.selection = Some(frame..end.max(frame + 1));
    }

    fn select_end(&mut self, frame: u32) {
        let start = self.selection.as_ref().map_or(frame, |s| s.start);
        self.selection = Some(start.min(frame)..frame + 1);
    }

    fn mark_selection(&mut self) {
        if let Some(s) = self.selection.take() {
            add_mark(&mut self.marks, s);
            self.update();
        }
    }
}

pub struct VideoLabeler {
    item: MediaItem,
    ff: Ffmpeg,
    /// Opened for one labeled frame: no playback or stepping until the user asks for
    /// the whole video.
    single_frame: bool,
    times: Arc<Vec<f64>>,
    frame_count: usize,
    player: Player,
    current: usize,
    requested: Option<usize>,
    shown: Option<usize>,
    texture: TextureHandle,
    /// Grayscale copy of frame `gray_frame`, drawn outside the crop.
    gray: Option<TextureHandle>,
    gray_frame: Option<usize>,
    playing: bool,
    speed: f32,
    play_origin: (Instant, usize),
    labeled: BTreeMap<u32, Vec<BBox>>,
    editor: BoxEditor,
    /// Crop of the shown frame; the crops of all frames are `item.crops`.
    crop: CropEditor,
    cut: CutTool,
    view: View,
}

/// Persist the boxes of one video frame and mirror the result into `labeled`.
/// Frames with boxes are always stored. An empty frame is stored as labeled only when
/// `explicit` (Ctrl+S); otherwise it becomes unlabeled (e.g. its last box was deleted).
fn store_frame(
    project: &Project,
    labeled: &mut BTreeMap<u32, Vec<BBox>>,
    media_id: i64,
    frame: u32,
    boxes: &[BBox],
    explicit: bool,
) -> Result<()> {
    if boxes.is_empty() && !explicit {
        if labeled.contains_key(&frame) {
            project.clear_frame(media_id, frame)?;
            labeled.remove(&frame);
        }
    } else {
        project.save_frame(media_id, frame, boxes)?;
        labeled.insert(frame, boxes.to_vec());
    }
    Ok(())
}

fn fmt_time(t: f64) -> String {
    let t = t.max(0.0);
    format!("{:02}:{:05.2}", (t / 60.0).floor() as u64, t % 60.0)
}

impl VideoLabeler {
    /// `frame`: open only this frame instead of the whole video.
    pub fn open(
        item: MediaItem,
        frame: Option<u32>,
        project: &Project,
        ff: &Ffmpeg,
        ctx: &egui::Context,
    ) -> Result<Self> {
        let times = Arc::new(project.frame_times(item.id)?);
        if times.is_empty() {
            bail!("No video frames found");
        }
        let labeled = project.boxes_for(item.id)?;
        let player = Player::spawn(
            ff.clone(),
            project.media_path(&item),
            times.clone(),
            item.width,
            item.height,
            ctx.clone(),
        );
        // Allocated at video size once; frames are then written in place (`set_partial`),
        // which avoids re-creating the GPU texture for every frame.
        let texture = ctx.load_texture(
            "video-frame",
            ColorImage::filled([item.width as usize, item.height as usize], Color32::BLACK),
            TextureOptions::LINEAR,
        );
        let editor = BoxEditor::new(Vec::new(), item.width, item.height);
        let current = frame.map_or(0, |f| (f as usize).min(times.len() - 1));
        let crop = CropEditor::new(item.crops.at(current as u32), item.width, item.height);
        player.set_grayscale(!item.crops.is_empty());
        Ok(Self {
            single_frame: frame.is_some(),
            frame_count: times.len(),
            times,
            player,
            current,
            requested: None,
            shown: None,
            texture,
            gray: None,
            gray_frame: None,
            playing: false,
            speed: 1.0,
            play_origin: (Instant::now(), 0),
            labeled,
            editor,
            crop,
            cut: CutTool::default(),
            view: View::default(),
            ff: ff.clone(),
            item,
        })
    }

    /// Close the video to cut the marked parts out. `None` if nothing can be cut.
    pub fn into_cut(self) -> Option<CutRequest> {
        Some(CutRequest {
            index: self.cut.index?,
            removals: self.cut.removals,
            frame: self.current as u32,
            player: self.player.stop(),
            item: self.item,
        })
    }

    pub fn item(&self) -> &MediaItem {
        &self.item
    }

    /// Whether `Del` has a box or crop to act on.
    pub fn uses_delete_key(&self) -> bool {
        self.crop.active || self.editor.selected.is_some()
    }

    /// Delete the boxes of the current frame and mark it unlabeled.
    pub fn clear_frame(&mut self, project: &Project) -> Result<()> {
        let frame = self.current as u32;
        project.clear_frame(self.item.id, frame)?;
        self.labeled.remove(&frame);
        // Until the current frame is decoded, the editor holds the boxes of another one.
        if self.shown == Some(self.current) {
            self.editor.set_boxes(Vec::new());
        }
        Ok(())
    }

    /// The open frame, unless the whole video is open.
    pub fn single_frame(&self) -> Option<u32> {
        self.single_frame.then_some(self.current as u32)
    }

    fn last(&self) -> usize {
        self.frame_count - 1
    }

    pub fn seek(&mut self, frame: usize) {
        self.current = frame.min(self.last());
        self.play_origin = (Instant::now(), self.current);
    }

    fn step(&mut self, delta: isize) {
        self.playing = false;
        self.seek(self.current.saturating_add_signed(delta));
    }

    fn toggle_play(&mut self) {
        if self.playing {
            self.playing = false;
        } else {
            if self.current >= self.last() {
                self.current = 0;
            }
            self.playing = true;
            self.play_origin = (Instant::now(), self.current);
        }
    }

    fn poll_player(&mut self, ctx: &egui::Context, status: &mut Status) {
        let mut upload = None;
        while let Ok(msg) = self.player.rx.try_recv() {
            match msg {
                PlayerMsg::Frame { index, image, gray } => {
                    let newer = self.shown.is_none_or(|s| s < index);
                    if index != self.current && !(self.playing && index < self.current && newer) {
                        continue;
                    }
                    upload = Some((index, image, gray));
                    if self.shown != Some(index) {
                        self.shown = Some(index);
                        let boxes = self
                            .labeled
                            .get(&(index as u32))
                            .cloned()
                            .unwrap_or_default();
                        self.editor.set_boxes(boxes);
                        self.crop.rect = self.item.crops.at(index as u32);
                    }
                }
                PlayerMsg::Eof { frame_count } => {
                    if frame_count == 0 {
                        status.error("Video has no decodable frames");
                        self.playing = false;
                        continue;
                    }
                    self.frame_count = self.frame_count.min(frame_count);
                    if self.current > self.last() {
                        self.current = self.last();
                        self.playing = false;
                    }
                    self.requested = None;
                }
                PlayerMsg::Error(e) => {
                    status.error(format!("Video error: {e}"));
                    self.playing = false;
                }
            }
        }
        // Several frames can arrive between repaints; only the newest is worth uploading.
        if let Some((index, image, gray)) = upload {
            self.texture
                .set_partial([0, 0], image, TextureOptions::LINEAR);
            self.gray_frame = gray.is_some().then_some(index);
            if let Some(g) = gray {
                match &mut self.gray {
                    Some(t) => t.set_partial([0, 0], g, TextureOptions::LINEAR),
                    None => {
                        self.gray = Some(ctx.load_texture("video-gray", g, TextureOptions::LINEAR))
                    }
                }
            }
        }
    }

    /// Change the crop intervals with `f`, store them and show the shown frame's crop.
    /// Frames come with grayscale copies while any frame is cropped.
    fn edit_crops(
        &mut self,
        project: &Project,
        status: &mut Status,
        f: impl FnOnce(&mut CropTrack, u32),
    ) {
        let Some(shown) = self.shown else { return };
        let mut crops = self.item.crops.clone();
        f(&mut crops, shown as u32);
        self.crop.dirty = false;
        if let Err(e) = project.set_crops(self.item.id, &crops) {
            status.error(format!("Saving crop failed: {e:#}"));
        } else {
            self.item.crops = crops;
        }
        self.crop.rect = self.item.crops.at(shown as u32);
        self.player.set_grayscale(!self.item.crops.is_empty());
        // The shown frame may have come without its grayscale copy: fetch it again.
        if self.crop.rect.is_some() && self.gray_frame != Some(shown) {
            self.requested = None;
        }
    }

    /// Labeled frames with a box outside their crop: left out of the export.
    fn frames_outside_crop(&self) -> Vec<u32> {
        let (w, h) = (self.item.width, self.item.height);
        self.labeled
            .iter()
            .filter(|(f, boxes)| {
                self.item
                    .crops
                    .at(**f)
                    .is_some_and(|c| !export::boxes_outside(boxes, c, w, h).is_empty())
            })
            .map(|(f, _)| *f)
            .collect()
    }

    /// Crop panel part for videos: the interval of the shown frame and interval tools.
    fn crop_interval_panel(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        status: &mut Status,
        editable: bool,
    ) {
        let cur = self.current as u32;
        let (start, end) = self.item.crops.interval(cur);
        let last = self.last() as u32;
        let end = end.map_or(last, |e| e - 1).min(last);
        ui.add_space(8.0);
        ui.label(match self.item.crops.at(cur) {
            Some(_) => format!("This crop: frames {}–{}", start + 1, end + 1),
            None => "No crop at this frame. A crop drawn here applies from this frame \
                     until the next crop change."
                .to_owned(),
        });
        ui.add_space(4.0);
        let has = self.crop.rect.is_some();
        ui.add_enabled_ui(editable, |ui| {
            if ui
                .add_enabled(has && cur > start, egui::Button::new("Split here"))
                .on_hover_text("Start a new crop interval at this frame, with the same crop")
                .clicked()
            {
                self.edit_crops(project, status, |t, f| t.split(f));
            }
            if ui
                .add_enabled(has && cur < end, egui::Button::new("End after this frame"))
                .on_hover_text("Following frames of this interval are not cropped")
                .clicked()
            {
                self.edit_crops(project, status, |t, f| t.end_after(f));
            }
            if ui
                .add_enabled(has, egui::Button::new("Use for whole video"))
                .on_hover_text("Replace all crop intervals by this crop")
                .clicked()
            {
                let rect = self.crop.rect;
                self.edit_crops(project, status, |t, _| t.set_whole(rect));
            }
        });
        ui.add_space(8.0);
        ui.small(
            "Moving, resizing or removing a crop changes its whole interval.\n\
             Cropped intervals are marked under the timeline.",
        );
    }

    fn advance_playback(&mut self, ctx: &egui::Context) {
        if !self.playing {
            return;
        }
        let (t0, f0) = self.play_origin;
        let elapsed = t0.elapsed().as_secs_f64() * self.speed as f64;
        let base = self.times[f0];
        let q = self.times[..self.frame_count]
            .partition_point(|t| t - base <= elapsed)
            .saturating_sub(1)
            .max(f0);
        self.current = q;
        if q >= self.last() {
            self.playing = false;
        }
        ctx.request_repaint();
    }

    /// Save the editor's boxes for the frame they belong to (`shown`).
    /// `explicit` = Ctrl+S: also marks a frame without boxes as labeled.
    /// Returns whether the frame was saved.
    fn save(&mut self, project: &Project, status: &mut Status, explicit: bool) -> bool {
        let Some(shown) = self.shown else {
            return false;
        };
        let f = shown as u32;
        match store_frame(
            project,
            &mut self.labeled,
            self.item.id,
            f,
            &self.editor.boxes,
            explicit,
        ) {
            Ok(()) => {
                self.editor.dirty = false;
                if explicit {
                    status.info(format!("Frame {} saved", shown + 1));
                }
                true
            }
            Err(e) => {
                status.error(format!("Saving frame failed: {e:#}"));
                false
            }
        }
    }

    fn copy_previous(&mut self, status: &mut Status) {
        match self.labeled.range(..self.current as u32).next_back() {
            Some((_, boxes)) => {
                self.editor.boxes = boxes.clone();
                self.editor.deselect();
                self.editor.dirty = true;
            }
            None => status.info("No earlier labeled frame"),
        }
    }

    fn prev_labeled(&self) -> Option<usize> {
        self.labeled
            .range(..self.current as u32)
            .next_back()
            .map(|(f, _)| *f as usize)
    }

    fn next_labeled(&self) -> Option<usize> {
        self.labeled
            .range(self.current as u32 + 1..)
            .next()
            .map(|(f, _)| *f as usize)
            .filter(|f| *f < self.frame_count)
    }

    /// Read where the video can be cut, in the background, when the cut tool is first used.
    fn load_cut_index(&mut self, ctx: &egui::Context, project: &Project, status: &mut Status) {
        if !self.cut.active || self.cut.index.is_some() {
            return;
        }
        let Some(rx) = &self.cut.loading else {
            let (tx, rx) = channel();
            let (ff, path, ctx) = (self.ff.clone(), project.media_path(&self.item), ctx.clone());
            std::thread::spawn(move || {
                let index = ff.probe_packets(&path).map(|p| CutIndex::new(&p));
                let _ = tx.send(index.map_err(|e| format!("{e:#}")));
                ctx.request_repaint();
            });
            self.cut.loading = Some(rx);
            return;
        };
        let error = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(index)) => {
                self.cut.index = Some(index);
                self.cut.update();
                None
            }
            Ok(Err(e)) => Some(e),
            Err(TryRecvError::Disconnected) => Some("stopped unexpectedly".to_owned()),
        };
        self.cut.loading = None;
        if let Some(e) = error {
            self.cut.active = false;
            status.error(format!("Reading video failed: {e}"));
        }
    }

    /// Duration of the frames in seconds.
    fn duration(&self, frames: &Range<u32>) -> f64 {
        let time = |f: u32| self.times[(f as usize).min(self.times.len() - 1)];
        time(frames.end) - time(frames.start)
    }

    /// Second row of the controls while the cut tool is on.
    fn cut_controls(&mut self, ui: &mut egui::Ui) {
        let cur = self.current as u32;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("[ Start here")
                .on_hover_text("Start the selection at this frame ([)")
                .clicked()
            {
                self.cut.select_start(cur);
            }
            if ui
                .button("End here ]")
                .on_hover_text("End the selection with this frame (])")
                .clicked()
            {
                self.cut.select_end(cur);
            }
            match &self.cut.selection {
                Some(s) => ui.label(format!(
                    "Selected: {} – {}",
                    fmt_time(self.times[s.start as usize]),
                    fmt_time(self.times[s.end as usize - 1])
                )),
                None => ui.weak("Drag on the timeline to select a part"),
            };
            if ui
                .add_enabled(self.cut.selection.is_some(), egui::Button::new("Cut out"))
                .on_hover_text("Mark the selected part for removal (X)")
                .clicked()
            {
                self.cut.mark_selection();
            }
            if self.cut.marks.is_empty() {
                return;
            }
            ui.separator();
            if let Some(i) = self.cut.marks.iter().position(|m| m.contains(&cur))
                && ui
                    .button("Keep this part")
                    .on_hover_text("Do not cut out the marked part at the current frame")
                    .clicked()
            {
                self.cut.marks.remove(i);
                self.cut.update();
            }
            if ui.button("Keep all").clicked() {
                self.cut.marks.clear();
                self.cut.update();
            }
            if self.cut.index.is_none() {
                ui.spinner();
                ui.label("Reading video…");
                return;
            }
            let removals = &self.cut.removals;
            let frames: usize = removals.iter().map(|r| r.frames.len()).sum();
            let seconds: f64 = removals.iter().map(|r| self.duration(&r.frames)).sum();
            ui.label(format!(
                "{} part(s) to remove: {}",
                removals.len(),
                fmt_time(seconds)
            ))
            .on_hover_text(
                "Video is copied without quality loss, so it can only continue at a key frame. \
                 The light red parts of the timeline stay in the video.",
            );
            let short = self.cut.marks.len() - removals.len();
            if short > 0 {
                ui.colored_label(Color32::ORANGE, format!("⚠ {short} part(s) too short"))
                    .on_hover_text("There is no key frame inside: select a longer part");
            }
            let all = frames == self.times.len();
            if ui
                .add_enabled(frames > 0 && !all, egui::Button::new("Apply cuts…"))
                .on_disabled_hover_text(if all {
                    "Nothing would be left of the video"
                } else {
                    "Nothing to remove"
                })
                .clicked()
            {
                self.playing = false;
                self.cut.confirm = true;
            }
        });
    }

    /// Returns `true` when the user confirms the cuts.
    fn confirm_cut(&mut self, ctx: &egui::Context) -> bool {
        let removals = &self.cut.removals;
        let seconds: f64 = removals.iter().map(|r| self.duration(&r.frames)).sum();
        let labeled = self
            .labeled
            .keys()
            .filter(|f| removals.iter().any(|r| r.frames.contains(f)))
            .count();
        let (mut confirmed, mut close) = (false, false);
        let resp = Modal::new(Id::unique("confirm_cut")).show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.heading("Cut video");
            ui.label(format!(
                "Remove {} part(s), {} in total, from {}?",
                removals.len(),
                fmt_time(seconds),
                self.item.original_name
            ));
            if labeled > 0 {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("{labeled} labeled frame(s) in these parts will be deleted."),
                );
            }
            ui.label(
                "This cannot be undone: the video in the project is replaced by the cut one, \
                 without sound. The file you imported it from is not changed.",
            );
            ui.separator();
            ui.horizontal(|ui| {
                confirmed = ui.button("Cut video").clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if confirmed || close || resp.should_close() {
            self.cut.confirm = false;
        }
        confirmed
    }

    /// Draw the labeler and handle its input.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        labels: &[String],
        status: &mut Status,
    ) -> Action {
        let ctx = ui.ctx().clone();
        self.poll_player(&ctx, status);
        self.advance_playback(&ctx);
        self.load_cut_index(&ctx, project, status);

        let (space, left, right, save, copy) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Space),
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::COMMAND, Key::S),
                i.consume_key(Modifiers::NONE, Key::C),
            )
        });
        if self.cut.active && !self.cut.confirm {
            let (start, end, cut) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::OpenBracket),
                    i.consume_key(Modifiers::NONE, Key::CloseBracket),
                    i.consume_key(Modifiers::NONE, Key::X),
                )
            });
            if start {
                self.cut.select_start(self.current as u32);
            }
            if end {
                self.cut.select_end(self.current as u32);
            }
            if cut {
                self.cut.mark_selection();
            }
        }
        if !self.single_frame && !self.cut.confirm {
            if space {
                self.toggle_play();
            }
            if left {
                self.step(-1);
            }
            if right {
                self.step(1);
            }
        }
        let editable = !self.playing && self.shown == Some(self.current) && !self.cut.confirm;
        canvas::handle_keys(
            ui,
            &mut self.editor,
            &mut self.crop,
            &mut self.view,
            labels.len(),
            editable,
        );
        if editable && copy {
            self.copy_previous(status);
        }
        let mut back = false;
        if editable && save {
            // Like a single photo: save and go back.
            back = self.save(project, status, true) && self.single_frame;
        }
        egui::Panel::top("video_top").show(ui, |ui| {
            ui.horizontal(|ui| {
                back |= ui.button("⬅ Back").clicked();
                if self.single_frame
                    && ui
                        .button("Jump to video file")
                        .on_hover_text("Label the whole video, starting at this frame")
                        .clicked()
                {
                    self.single_frame = false;
                }
                ui.separator();
                ui.strong(&self.item.original_name);
                ui.separator();
                ui.label(format!(
                    "Frame {} / {}  {}",
                    self.current + 1,
                    self.frame_count,
                    fmt_time(self.times[self.current])
                ));
                if self.labeled.contains_key(&(self.current as u32)) {
                    ui.colored_label(Color32::GREEN, "✔ labeled");
                }
                if self.editor.dirty {
                    ui.colored_label(Color32::ORANGE, "● unsaved");
                }
                ui.separator();
                if ui.button("Fit").clicked() {
                    self.view = View::default();
                }
                ui.separator();
                canvas::crop_buttons(ui, &mut self.editor, &mut self.crop, editable);
                let size = [self.item.width, self.item.height];
                canvas::outside_warning(ui, &self.editor.boxes, self.crop.rect, size);
                let bad = self.frames_outside_crop();
                if !bad.is_empty() && !self.single_frame {
                    let cur = self.current as u32;
                    let next = bad.iter().find(|f| **f > cur).unwrap_or(&bad[0]);
                    if ui
                        .button(
                            RichText::new(format!("⚠ {} frame(s) not exported ⏭", bad.len()))
                                .color(Color32::RED),
                        )
                        .on_hover_text(
                            "Labeled frames with boxes outside the crop are not exported. \
                             Click to go to the next one.",
                        )
                        .clicked()
                    {
                        self.playing = false;
                        self.seek(*next as usize);
                    }
                }
            });
        });
        if !self.single_frame {
            egui::Panel::bottom("video_controls").show(ui, |ui| self.controls(ui));
        }
        egui::Panel::right("video_labels")
            .resizable(false)
            .default_size(220.0)
            .show(ui, |ui| {
                canvas::label_panel(ui, &mut self.editor, &self.crop, labels, editable);
                if self.crop.active {
                    self.crop_interval_panel(ui, project, status, editable);
                } else if self.single_frame {
                    ui.small(
                        "←/→: previous/next labeled image\n\
                         Del (no box selected): delete this frame\n\
                         C: copy boxes from previous labeled frame\n\
                         Box changes are saved automatically.\n\
                         Ctrl+S: save (also with no boxes) and go back\n\
                         Backspace: back to review",
                    );
                } else {
                    ui.small(
                        "Space: play/pause   ←/→: step\n\
                         C: copy boxes from previous labeled frame\n\
                         Box changes are saved automatically.\n\
                         Ctrl+S: mark frame labeled (also with no boxes)\n\
                         Editing is available while paused.",
                    );
                }
            });
        let gray_current = self.gray_frame.is_some() && self.gray_frame == self.shown;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            canvas::show(
                ui,
                &mut self.editor,
                &mut self.crop,
                &mut self.view,
                Picture {
                    color: &self.texture,
                    gray: self.gray.as_ref().filter(|_| gray_current),
                    size: [self.item.width, self.item.height],
                },
                labels,
                editable,
            );
        });
        if self.crop.dirty && !self.crop.is_dragging() {
            let rect = self.crop.rect;
            self.edit_crops(project, status, |t, f| t.set(f, rect));
        }
        // Box edits are stored as soon as they are finished; Ctrl+S is only needed
        // to mark a frame without objects as labeled.
        if self.editor.dirty && !self.editor.is_dragging() {
            self.save(project, status, false);
        }

        if self.requested != Some(self.current) {
            self.player.request(self.current);
            self.requested = Some(self.current);
        }
        if self.cut.confirm && self.confirm_cut(&ctx) {
            Action::Cut
        } else if back {
            Action::Back
        } else {
            Action::Stay
        }
    }

    /// Timeline and playback buttons.
    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        self.timeline(ui);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.prev_labeled().is_some(),
                    egui::Button::new("⏮ prev labeled"),
                )
                .clicked()
                && let Some(f) = self.prev_labeled()
            {
                self.playing = false;
                self.seek(f);
            }
            if ui.button("◀").on_hover_text("Previous frame (←)").clicked() {
                self.step(-1);
            }
            let play = if self.playing {
                "⏸ Pause"
            } else {
                "▶ Play"
            };
            if ui.button(play).on_hover_text("Space").clicked() {
                self.toggle_play();
            }
            if ui.button("▶").on_hover_text("Next frame (→)").clicked() {
                self.step(1);
            }
            if ui
                .add_enabled(
                    self.next_labeled().is_some(),
                    egui::Button::new("next labeled ⏭"),
                )
                .clicked()
                && let Some(f) = self.next_labeled()
            {
                self.playing = false;
                self.seek(f);
            }
            ui.separator();
            let before = self.speed;
            egui::ComboBox::from_id_salt("speed")
                .selected_text(format!("{}×", self.speed))
                .show_ui(ui, |ui| {
                    for s in SPEEDS {
                        ui.selectable_value(&mut self.speed, s, format!("{s}×"));
                    }
                });
            if self.speed != before {
                self.play_origin = (Instant::now(), self.current);
            }
            ui.separator();
            ui.toggle_value(&mut self.cut.active, "Cut video")
                .on_hover_text("Remove parts you don't need from the video file");
        });
        if self.cut.active {
            self.cut_controls(ui);
        }
        ui.add_space(4.0);
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
        let span = self.last().max(1) as f32;
        let x_of = |f: usize| rect.left() + f as f32 / span * rect.width();
        let accent = ui.visuals().selection.bg_fill;
        for (start, end) in self.item.crops.cropped_intervals() {
            let from = (start as usize).min(self.last());
            let to = end.map_or(self.last(), |e| (e as usize).min(self.last()));
            let band = egui::Rect::from_x_y_ranges(
                x_of(from)..=x_of(to).max(x_of(from) + 2.0),
                rect.bottom() - 4.0..=rect.bottom(),
            );
            painter.rect_filled(band, 0.0, Color32::from_rgb(230, 150, 30));
        }
        let part = |r: &Range<u32>| {
            let from = x_of(r.start as usize);
            let to = x_of((r.end as usize).min(self.last())).max(from + 2.0);
            egui::Rect::from_x_y_ranges(from..=to, rect.y_range())
        };
        for m in &self.cut.marks {
            painter.rect_filled(part(m), 0.0, CUT_COLOR.gamma_multiply(0.3));
        }
        for r in &self.cut.removals {
            painter.rect_filled(part(&r.frames), 0.0, CUT_COLOR.gamma_multiply(0.7));
        }
        if let Some(s) = self.cut.selection.as_ref().filter(|_| self.cut.active) {
            painter.rect_filled(part(s), 0.0, accent.gamma_multiply(0.4));
            painter.rect_stroke(part(s), 0.0, Stroke::new(1.5, accent), StrokeKind::Inside);
        }
        for f in self.labeled.keys() {
            let x = x_of(*f as usize);
            painter.line_segment(
                [pos2(x, rect.top() + 3.0), pos2(x, rect.bottom() - 3.0)],
                Stroke::new(2.0, accent),
            );
        }
        let x = x_of(self.current);
        painter.line_segment(
            [pos2(x, rect.top()), pos2(x, rect.bottom())],
            Stroke::new(2.0, ui.visuals().strong_text_color()),
        );
        let frame_at = |x: f32| {
            let t = ((x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            (t * span).round() as usize
        };
        if (resp.clicked() || resp.dragged())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let frame = frame_at(p.x);
            if self.cut.active && resp.dragged() {
                if resp.drag_started() {
                    let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
                    self.cut.drag_from = Some(frame_at(origin.x) as u32);
                }
                if let Some(from) = self.cut.drag_from {
                    let to = frame as u32;
                    self.cut.selection = Some(from.min(to)..from.max(to) + 1);
                }
                self.playing = false;
            }
            self.seek(frame);
        }
        if !resp.dragged() {
            self.cut.drag_from = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::MediaKind;
    use crate::project::tests::{insert_dummy, labels};

    fn bx() -> BBox {
        BBox {
            class: 0,
            x0: 0.1,
            y0: 0.1,
            x1: 0.5,
            y1: 0.5,
        }
    }

    #[test]
    fn store_frame_autosave_and_explicit_empty() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo", &labels(&["a"])).unwrap();
        let v = insert_dummy(&p, MediaKind::Video, 1);
        let mut labeled = BTreeMap::new();

        // a box marks the frame labeled without Ctrl+S
        store_frame(&p, &mut labeled, v, 1, &[bx()], false).unwrap();
        assert_eq!(p.boxes_for(v).unwrap()[&1], vec![bx()]);
        assert_eq!(p.list_media(MediaKind::Video).unwrap()[0].labeled_frames, 1);

        // deleting the last box (autosave) unlabels it
        store_frame(&p, &mut labeled, v, 1, &[], false).unwrap();
        assert!(p.boxes_for(v).unwrap().is_empty());
        assert!(labeled.is_empty());

        // autosave of an empty, never-labeled frame stays unlabeled
        store_frame(&p, &mut labeled, v, 2, &[], false).unwrap();
        assert!(p.boxes_for(v).unwrap().is_empty());

        // Ctrl+S on an empty frame marks it labeled with no objects
        store_frame(&p, &mut labeled, v, 2, &[], true).unwrap();
        assert!(p.boxes_for(v).unwrap()[&2].is_empty());
        assert_eq!(labeled.keys().copied().collect::<Vec<_>>(), vec![2]);
    }
}
