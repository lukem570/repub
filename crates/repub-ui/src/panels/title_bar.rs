//! Publisher-style title row.
//!
//! On macOS the native title bar is transparent with the content view extended
//! under it, so this row sits beside the native traffic lights. On the other
//! desktop platforms the window has no native decorations at all, so this row
//! also draws the minimize/maximize/close buttons and [`handle_edge_resize`]
//! resizes the window by its edges.
//!
//! The row holds the Quick Access Toolbar (Save, Undo, Redo) and the centered
//! document title, and behaves like a title bar: drag to move the window,
//! double-click to maximize/zoom.

use egui::{Align2, Color32, Rect, Sense, Vec2};

use crate::app::AppAction;
use crate::icons::Icon;
use crate::state::AppState;
use crate::theme::{colors, fonts, metrics, shortcut, super_tooltip};

/// Inset of the Quick Access Toolbar when there are no traffic lights to clear.
pub const FULLSCREEN_INSET: f32 = 8.0;

/// Left inset of the Quick Access Toolbar. On macOS it clears the traffic
/// lights when windowed; elsewhere (and in full screen) it sits at the far left.
pub fn toolbar_inset(fullscreen: bool) -> f32 {
    #[cfg(target_os = "macos")]
    {
        if fullscreen {
            FULLSCREEN_INSET
        } else {
            metrics::TRAFFIC_LIGHTS_WIDTH
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = fullscreen;
        FULLSCREEN_INSET
    }
}

/// Show the title row and return the Quick Access Toolbar actions clicked this frame.
pub fn show(ui: &mut egui::Ui, state: &AppState, toolbar_inset: f32) -> Vec<AppAction> {
    let mut actions = Vec::new();
    let rect = ui.max_rect();

    // Whole-row drag/double-click behaves like a native title bar. Registered first,
    // so the buttons added afterwards take priority over it.
    let drag = ui.interact(rect, ui.id().with("title_drag"), Sense::click_and_drag());
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }

    // Centered document title
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        state.window_title(),
        fonts::body(),
        colors::text_primary(),
    );

    // Quick Access Toolbar after the traffic lights (or at the far left)
    let mut x = rect.left() + toolbar_inset;
    let has_doc = state.has_document();
    let buttons = [
        (
            Icon::Save,
            "Save",
            Some(shortcut("S")),
            "Save this publication.",
            AppAction::SaveDocument,
            has_doc,
        ),
        (
            Icon::ArrowUndo,
            "Undo",
            Some(shortcut("Z")),
            "Undo the last action.",
            AppAction::Undo,
            state.history.can_undo(),
        ),
        (
            Icon::ArrowRedo,
            "Redo",
            Some(shortcut("Shift+Z")),
            "Redo the last undone action.",
            AppAction::Redo,
            state.history.can_redo(),
        ),
    ];
    for (icon, title, keys, description, action, enabled) in buttons {
        let button_rect =
            Rect::from_center_size(egui::pos2(x + 12.0, rect.center().y), Vec2::splat(24.0));
        let response = ui.interact(
            button_rect,
            ui.id().with(title),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if enabled && response.hovered() {
            ui.painter()
                .rect_filled(button_rect, metrics::ROUNDING, colors::hover());
        }
        let tint = if enabled {
            colors::text_primary()
        } else {
            colors::text_disabled()
        };
        icon.paint(
            ui,
            Rect::from_center_size(button_rect.center(), Vec2::splat(16.0)),
            tint,
        );
        let response = super_tooltip(response, title, keys.as_deref(), description);
        if enabled && response.clicked() {
            actions.push(action);
        }
        x += 26.0;
    }

    // Window controls on platforms without native decorations
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    {
        let fullscreen = ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false));
        if !fullscreen {
            window_controls(ui, rect);
        }
    }

    actions
}

/// A minimize/maximize/close caption button.
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
#[derive(Clone, Copy, PartialEq)]
enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

/// Draw the minimize/maximize/close buttons right-aligned in `rect`.
///
/// Glyphs are 1px painter strokes aligned to pixel centers so they stay crisp
/// at 100% scale, where the SVG icons would go soft.
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
fn window_controls(ui: &mut egui::Ui, rect: Rect) {
    use egui::{pos2, vec2, Stroke, ViewportCommand};

    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    let size = vec2(metrics::WINDOW_BUTTON_WIDTH, rect.height());

    let order = [
        WindowButton::Close,
        WindowButton::Maximize,
        WindowButton::Minimize,
    ];
    for (i, button) in order.into_iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(rect.right() - size.x * (i as f32 + 1.0), rect.top()),
            size,
        );
        let response = ui.interact(r, ui.id().with(("window_control", i)), Sense::click());
        let hovered = response.hovered() || response.is_pointer_button_down_on();
        if hovered {
            let fill = match button {
                // Windows-style red close button
                WindowButton::Close => Color32::from_rgb(0xC4, 0x2B, 0x1C),
                _ => colors::hover(),
            };
            ui.painter().rect_filled(r, 0.0, fill);
        }
        let fg = if button == WindowButton::Close && hovered {
            Color32::WHITE
        } else {
            colors::text_primary()
        };

        let p = ui.painter();
        let stroke = Stroke::new(1.0, fg);
        // Pixel-center alignment keeps the 1px strokes from landing between pixels
        use egui::emath::GuiRounding as _;
        let c = r.center().round_to_pixel_center(p.pixels_per_point());
        match button {
            WindowButton::Minimize => {
                p.line_segment([pos2(c.x - 5.0, c.y), pos2(c.x + 5.0, c.y)], stroke);
            }
            WindowButton::Maximize if !maximized => {
                p.rect_stroke(
                    Rect::from_center_size(c, Vec2::splat(10.0)),
                    1.0,
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
            WindowButton::Maximize => {
                // Restore: front square with the top-right "L" of the one behind
                let front = Rect::from_center_size(pos2(c.x - 1.0, c.y + 1.0), Vec2::splat(8.0));
                p.rect_stroke(front, 1.0, stroke, egui::StrokeKind::Middle);
                let top_left = pos2(front.left() + 3.0, front.top() - 3.0);
                let top_right = pos2(front.right() + 3.0, front.top() - 3.0);
                let bottom_right = pos2(front.right() + 3.0, front.bottom() - 3.0);
                p.line_segment([top_left, top_right], stroke);
                p.line_segment([top_right, bottom_right], stroke);
            }
            WindowButton::Close => {
                p.line_segment([c + vec2(-4.5, -4.5), c + vec2(4.5, 4.5)], stroke);
                p.line_segment([c + vec2(-4.5, 4.5), c + vec2(4.5, -4.5)], stroke);
            }
        }

        if response.clicked() {
            let cmd = match button {
                WindowButton::Minimize => ViewportCommand::Minimized(true),
                WindowButton::Maximize => ViewportCommand::Maximized(!maximized),
                WindowButton::Close => ViewportCommand::Close,
            };
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}

/// Resize the undecorated window by dragging its edges.
///
/// Call at the end of the frame so the resize cursor wins over widget hover
/// cursors in the edge band.
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
pub fn handle_edge_resize(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection;
    use egui::{CursorIcon, ViewportCommand};

    let (maximized, fullscreen) = ctx.input(|i| {
        let v = i.viewport();
        (v.maximized.unwrap_or(false), v.fullscreen.unwrap_or(false))
    });
    if maximized || fullscreen {
        return;
    }
    let Some(pos) = ctx.pointer_latest_pos() else {
        return;
    };

    /// Width of the resize band inside each window edge, in points.
    const MARGIN: f32 = 6.0;
    let rect = ctx.content_rect();
    let north = pos.y - rect.top() <= MARGIN;
    let south = rect.bottom() - pos.y <= MARGIN;
    let west = pos.x - rect.left() <= MARGIN;
    let east = rect.right() - pos.x <= MARGIN;
    let direction = match (north, south, west, east) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (true, _, _, true) => ResizeDirection::NorthEast,
        (_, true, true, _) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::North,
        (_, true, ..) => ResizeDirection::South,
        (_, _, true, _) => ResizeDirection::West,
        (_, _, _, true) => ResizeDirection::East,
        _ => return,
    };
    let cursor = match direction {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
    };
    ctx.output_mut(|o| o.cursor_icon = cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn toolbar_clears_the_traffic_lights_when_windowed() {
        assert_eq!(toolbar_inset(false), metrics::TRAFFIC_LIGHTS_WIDTH);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn toolbar_sits_at_the_far_left_in_full_screen() {
        assert_eq!(toolbar_inset(true), FULLSCREEN_INSET);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn toolbar_sits_at_the_far_left() {
        assert_eq!(toolbar_inset(false), FULLSCREEN_INSET);
        assert_eq!(toolbar_inset(true), FULLSCREEN_INSET);
    }
}
