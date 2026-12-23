//! Image canvas: maps pointer/keys to `BoxEditor` operations and draws boxes.

use eframe::egui::{
    self, Color32, CursorIcon, Event, FontId, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, Vec2, pos2, vec2,
};

use crate::editor::{BBox, BoxEditor, CropEditor, Handle};
use crate::export;

/// What the canvas draws: the image, an optional grayscale copy used outside the crop
/// (until it is available the outside is darkened instead), and the image size in pixels.
pub struct Picture<'a> {
    pub color: &'a TextureHandle,
    pub gray: Option<&'a TextureHandle>,
    pub size: [u32; 2],
}

/// Zoom (1.0 = fit) and pan offset in screen points.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub zoom: f32,
    pub pan: Vec2,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }
}

const PALETTE: [Color32; 10] = [
    Color32::from_rgb(255, 64, 64),
    Color32::from_rgb(64, 160, 255),
    Color32::from_rgb(64, 220, 64),
    Color32::from_rgb(255, 200, 0),
    Color32::from_rgb(220, 64, 255),
    Color32::from_rgb(0, 220, 220),
    Color32::from_rgb(255, 128, 0),
    Color32::from_rgb(255, 105, 180),
    Color32::from_rgb(160, 255, 96),
    Color32::from_rgb(170, 140, 255),
];

pub fn class_color(class: u32) -> Color32 {
    PALETTE[class as usize % PALETTE.len()]
}

const DIGITS: [(u32, Key); 10] = [
    (0, Key::Num0),
    (1, Key::Num1),
    (2, Key::Num2),
    (3, Key::Num3),
    (4, Key::Num4),
    (5, Key::Num5),
    (6, Key::Num6),
    (7, Key::Num7),
    (8, Key::Num8),
    (9, Key::Num9),
];

/// Switch between the box tool and the crop tool (not in the middle of a drag).
pub fn toggle_crop(editor: &mut BoxEditor, crop: &mut CropEditor) {
    if editor.is_dragging() || crop.is_dragging() {
        return;
    }
    crop.set_active(!crop.active);
    editor.deselect();
}

/// Consume canvas hotkeys. Call before drawing widgets so focused buttons don't see them.
pub fn handle_keys(
    ui: &mut egui::Ui,
    editor: &mut BoxEditor,
    crop: &mut CropEditor,
    view: &mut View,
    label_count: usize,
    editable: bool,
) {
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::Home) {
            *view = View::default();
        }
        if !editable {
            return;
        }
        if i.consume_key(Modifiers::COMMAND, Key::R) {
            toggle_crop(editor, crop);
        }
        if crop.active {
            if i.consume_key(Modifiers::NONE, Key::Delete) {
                crop.clear();
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                crop.set_active(false);
            }
            return;
        }
        for (d, key) in DIGITS {
            if i.consume_key(Modifiers::NONE, key) {
                editor.digit(d, label_count);
            }
        }
        if i.consume_key(Modifiers::NONE, Key::Delete) {
            editor.delete_selected();
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            editor.deselect();
        }
    });
}

fn image_rect(area: Rect, size: Vec2, view: &View) -> Rect {
    let fit = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center() + view.pan, size * fit * view.zoom)
}

fn handle_cursor(h: Handle) -> CursorIcon {
    match h {
        Handle::N | Handle::S => CursorIcon::ResizeVertical,
        Handle::E | Handle::W => CursorIcon::ResizeHorizontal,
        Handle::NW | Handle::SE => CursorIcon::ResizeNwSe,
        Handle::NE | Handle::SW => CursorIcon::ResizeNeSw,
    }
}

pub fn show(
    ui: &mut egui::Ui,
    editor: &mut BoxEditor,
    crop: &mut CropEditor,
    view: &mut View,
    pic: Picture,
    labels: &[String],
    editable: bool,
) {
    let (area, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    painter.rect_filled(area, 0.0, Color32::from_gray(24));
    let size = vec2(pic.size[0].max(1) as f32, pic.size[1].max(1) as f32);

    // Zoom around the cursor.
    if resp.hovered()
        && let Some(cursor) = resp.hover_pos()
    {
        let steps: f32 = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    Event::MouseWheel { unit, delta, .. } => Some(match unit {
                        MouseWheelUnit::Line => delta.y,
                        MouseWheelUnit::Point => delta.y / 50.0,
                        MouseWheelUnit::Page => delta.y * 10.0,
                    }),
                    _ => None,
                })
                .sum()
        });
        if steps != 0.0 {
            let before = image_rect(area, size, view);
            let n = (cursor - before.min) / before.size();
            view.zoom = (view.zoom * 1.1f32.powf(steps)).clamp(1.0, 20.0);
            let after = image_rect(
                area,
                size,
                &View {
                    pan: Vec2::ZERO,
                    ..*view
                },
            );
            let min = cursor - n * after.size();
            view.pan = (min + after.size() / 2.0) - area.center();
        }
    }
    if resp.dragged_by(PointerButton::Middle) {
        view.pan += resp.drag_delta();
    }

    let img = image_rect(area, size, view);
    let to_screen = |p: Pos2| img.min + p.to_vec2() * img.size();
    let to_norm = |p: Pos2| ((p - img.min) / img.size()).to_pos2();
    let px = Vec2::splat(1.0) / img.size();

    if editable && crop.active {
        // Either button: drag a handle to resize, the inside to move, elsewhere to draw anew.
        let (pos, pressed, down, released) = ui.input(|i| {
            let p = &i.pointer;
            let any = |f: &dyn Fn(PointerButton) -> bool| {
                f(PointerButton::Primary) || f(PointerButton::Secondary)
            };
            (
                p.interact_pos(),
                any(&|b| p.button_pressed(b)),
                any(&|b| p.button_down(b)),
                any(&|b| p.button_released(b)),
            )
        });
        if let Some(pos) = pos {
            let n = to_norm(pos);
            if pressed && resp.hovered() {
                crop.press(n, px * 6.0);
            }
            if down || released {
                crop.drag_to(n);
            }
            if resp.hovered() && !crop.is_dragging() {
                ui.ctx().set_cursor_icon(match crop.handle_at(n, px * 6.0) {
                    Some(h) => handle_cursor(h),
                    None if crop.contains(n) => CursorIcon::Move,
                    None => CursorIcon::Crosshair,
                });
            }
        }
        if released {
            crop.release(px * 4.0);
        }
    } else if editable {
        let (pos, press_p, press_s, down_s, rel_p, rel_s) = ui.input(|i| {
            let p = &i.pointer;
            (
                p.interact_pos(),
                p.button_pressed(PointerButton::Primary),
                p.button_pressed(PointerButton::Secondary),
                p.button_down(PointerButton::Secondary),
                p.button_released(PointerButton::Primary),
                p.button_released(PointerButton::Secondary),
            )
        });
        if let Some(pos) = pos {
            let n = to_norm(pos);
            if press_s && resp.hovered() {
                editor.press_secondary(n);
            }
            if down_s || rel_s {
                editor.drag_secondary(n);
            }
            if press_p && resp.hovered() {
                editor.press_primary(n, px * 6.0);
            }
            if resp.dragged_by(PointerButton::Primary) {
                editor.drag_primary(n);
            }
            if resp.hovered() && !editor.is_dragging() {
                if let Some(h) = editor.handle_at(n, px * 6.0) {
                    ui.ctx().set_cursor_icon(handle_cursor(h));
                } else if editor.hit_test(n).is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::Move);
                }
            }
        }
        if rel_s {
            editor.release_secondary(px * 4.0);
        }
        if rel_p {
            editor.release_primary();
        }
    }

    let full_uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    let crop_rect = crop.display_rect();
    match (crop_rect, pic.gray) {
        (Some(c), Some(gray)) => {
            painter.image(gray.id(), img, full_uv, Color32::WHITE);
            let screen = Rect::from_min_max(to_screen(c.min), to_screen(c.max));
            painter.image(pic.color.id(), screen, c, Color32::WHITE);
        }
        (Some(c), None) => {
            painter.image(pic.color.id(), img, full_uv, Color32::WHITE);
            let screen = Rect::from_min_max(to_screen(c.min), to_screen(c.max));
            shade_outside(&painter, img, screen);
        }
        (None, _) => {
            painter.image(pic.color.id(), img, full_uv, Color32::WHITE);
        }
    }

    let font = FontId::proportional(13.0);
    let outside = crop_rect.map_or_else(Vec::new, |c| {
        export::boxes_outside(&editor.boxes, c, pic.size[0], pic.size[1])
    });
    for (i, b) in editor.boxes.iter().enumerate() {
        let r = Rect::from_min_max(to_screen(b.min()), to_screen(b.max()));
        let color = class_color(b.class);
        let selected = editable && editor.selected == Some(i);
        let is_outside = outside.contains(&i);
        if is_outside {
            painter.rect_stroke(
                r.expand(3.0),
                0.0,
                Stroke::new(2.0, Color32::RED),
                StrokeKind::Outside,
            );
        }
        painter.rect_stroke(
            r,
            0.0,
            Stroke::new(if selected { 3.0 } else { 2.0 }, color),
            StrokeKind::Outside,
        );
        let name = labels.get(b.class as usize).map_or("?", String::as_str);
        let name = if is_outside {
            format!("⚠ {name}")
        } else {
            name.to_owned()
        };
        let galley = painter.layout_no_wrap(name, font.clone(), Color32::BLACK);
        let tag_size = galley.size() + vec2(6.0, 2.0);
        let mut tag = Rect::from_min_size(r.left_top() - vec2(0.0, tag_size.y), tag_size);
        if tag.top() < area.top() {
            tag = tag.translate(vec2(0.0, tag_size.y));
        }
        painter.rect_filled(tag, 2.0, color);
        painter.galley(tag.min + vec2(3.0, 1.0), galley, Color32::BLACK);
        if selected {
            for h in Handle::ALL {
                let hr = Rect::from_center_size(to_screen(h.pos(b)), vec2(8.0, 8.0));
                painter.rect_filled(hr, 0.0, color);
                painter.rect_stroke(
                    hr,
                    0.0,
                    Stroke::new(1.0, Color32::WHITE),
                    StrokeKind::Inside,
                );
            }
        }
    }
    if let Some((a, b)) = editor.creating_rect() {
        let color = class_color(editor.pending_class.unwrap_or(0));
        painter.rect_stroke(
            Rect::from_min_max(to_screen(a), to_screen(b)),
            0.0,
            Stroke::new(1.5, color),
            StrokeKind::Outside,
        );
    }

    if let Some(c) = crop_rect {
        let screen = Rect::from_min_max(to_screen(c.min), to_screen(c.max));
        painter.rect_stroke(
            screen,
            0.0,
            Stroke::new(3.0, Color32::BLACK),
            StrokeKind::Outside,
        );
        painter.rect_stroke(
            screen,
            0.0,
            Stroke::new(1.5, Color32::WHITE),
            StrokeKind::Outside,
        );
        if crop.active && !crop.is_dragging() {
            let b = BBox::from_rect(0, c);
            for h in Handle::ALL {
                let hr = Rect::from_center_size(to_screen(h.pos(&b)), vec2(9.0, 9.0));
                painter.rect_filled(hr, 0.0, Color32::WHITE);
                painter.rect_stroke(
                    hr,
                    0.0,
                    Stroke::new(1.0, Color32::BLACK),
                    StrokeKind::Inside,
                );
            }
        }
    }
}

/// Darken the part of the image drawn at `img` that is outside `crop` (screen rectangles).
pub fn shade_outside(painter: &egui::Painter, img: Rect, crop: Rect) {
    let shade = Color32::from_black_alpha(170);
    for r in [
        Rect::from_x_y_ranges(img.x_range(), img.top()..=crop.top()),
        Rect::from_x_y_ranges(img.x_range(), crop.bottom()..=img.bottom()),
        Rect::from_x_y_ranges(img.left()..=crop.left(), crop.y_range()),
        Rect::from_x_y_ranges(crop.right()..=img.right(), crop.y_range()),
    ] {
        painter.rect_filled(r, 0.0, shade);
    }
}

/// Red toolbar warning about boxes sticking out of the crop of the current image.
pub fn outside_warning(ui: &mut egui::Ui, boxes: &[BBox], crop: Option<Rect>, size: [u32; 2]) {
    let n = crop.map_or(0, |c| {
        export::boxes_outside(boxes, c, size[0], size[1]).len()
    });
    if n > 0 {
        ui.colored_label(Color32::RED, format!("⚠ {n} box(es) outside the crop"))
            .on_hover_text("Images with a box outside the crop are not exported");
    }
}

/// Toolbar buttons for the crop tool.
pub fn crop_buttons(
    ui: &mut egui::Ui,
    editor: &mut BoxEditor,
    crop: &mut CropEditor,
    editable: bool,
) {
    ui.add_enabled_ui(editable, |ui| {
        if ui
            .selectable_label(crop.active, "✂ Crop")
            .on_hover_text("Crop tool (Ctrl+R): only the selected part of the image is exported")
            .clicked()
        {
            toggle_crop(editor, crop);
        }
        if crop.rect.is_some() && ui.button("Clear crop").clicked() {
            crop.clear();
        }
    });
}

/// Numbered label list; clicking a label acts like its digit key.
pub fn label_panel(
    ui: &mut egui::Ui,
    editor: &mut BoxEditor,
    crop: &CropEditor,
    labels: &[String],
    editable: bool,
) {
    if crop.active {
        ui.heading("Crop");
        ui.label(
            "Only the selected part is exported, with boxes relative to it. \
             Images with a box outside the crop are not exported. \
             The cropped-out part is shown in black and white.",
        );
        ui.add_space(8.0);
        ui.separator();
        ui.small(
            "Drag: select area\n\
             Drag inside: move   Drag handles: resize\n\
             Del: remove crop\n\
             Esc / Ctrl+R: back to boxes\n\
             Wheel: zoom   MMB drag: pan   Home: fit",
        );
        return;
    }
    ui.heading("Labels");
    let active = editor
        .selected
        .map(|s| editor.boxes[s].class)
        .or(editor.pending_class);
    ui.add_enabled_ui(editable, |ui| {
        for (i, l) in labels.iter().enumerate() {
            let class = i as u32;
            let text = RichText::new(format!("{}. {l}", i + 1)).color(class_color(class));
            if ui.selectable_label(active == Some(class), text).clicked() {
                editor.choose_class(class, labels.len());
            }
        }
    });
    ui.add_space(8.0);
    let next = editor.pending_class.unwrap_or(0) as usize;
    ui.label(format!(
        "Next box: {}",
        labels.get(next).map_or("?", String::as_str)
    ));
    ui.add_space(8.0);
    ui.separator();
    ui.small(
        "1-9, 0: label for next box / selected box\n\
         RMB drag: new box\n\
         LMB: select, move; drag handles to resize\n\
         Del: delete box   Esc: deselect\n\
         Wheel: zoom   MMB drag: pan   Home: fit\n\
         Ctrl+R: crop tool\n\
         Ctrl+S: save",
    );
}
