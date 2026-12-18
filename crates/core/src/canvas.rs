use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pixmap,
    PixmapPaint, Stroke as SkiaStroke, Transform,
};
use uuid::Uuid;

use crate::model::{CanvasDoc, Layer, Point, Stroke, StrokeTool};

pub const CANVAS_BG_DARK: [u8; 4] = [18, 20, 28, 255];
pub const CANVAS_BG_LIGHT: [u8; 4] = [248, 250, 252, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasTool {
    Pen,
    Highlighter,
    Eraser,
    Pan,
}

#[derive(Debug, Clone)]
enum HistoryOp {
    AddStroke {
        layer_idx: usize,
        stroke: Stroke,
    },
    ClearLayer {
        layer_idx: usize,
        previous: Vec<Stroke>,
    },
    AddLayer {
        layer_idx: usize,
        layer: Layer,
    },
    RemoveLayer {
        layer_idx: usize,
        layer: Layer,
        prev_active: usize,
    },
    ToggleVisibility {
        layer_idx: usize,
    },
}

pub struct CanvasEngine {
    pub doc: CanvasDoc,
    pub tool: CanvasTool,
    pub color: [u8; 4],
    pub stroke_width: f32,
    active_stroke: Option<Stroke>,
    pan_anchor: Option<(f32, f32, f32, f32)>,
    undo_stack: Vec<HistoryOp>,
    redo_stack: Vec<HistoryOp>,
    dirty: bool,
}

impl Default for CanvasEngine {
    fn default() -> Self {
        Self::new(CanvasDoc::default())
    }
}

impl CanvasEngine {
    pub fn new(mut doc: CanvasDoc) -> Self {
        if doc.layers.is_empty() {
            doc.layers.push(Layer::new("Warstwa 1"));
        }
        if doc.active_layer >= doc.layers.len() {
            doc.active_layer = doc.layers.len() - 1;
        }
        if doc.zoom <= 0.05 {
            doc.zoom = 1.0;
        }
        Self {
            doc,
            tool: CanvasTool::Pen,
            color: [241, 245, 249, 255],
            stroke_width: 4.0,
            active_stroke: None,
            pan_anchor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn is_light_background(&self) -> bool {
        let [r, g, b, _] = self.doc.background;
        (r as u16 + g as u16 + b as u16) > 384
    }

    pub fn set_light_background(&mut self, light: bool) {
        self.doc.background = if light {
            CANVAS_BG_LIGHT
        } else {
            CANVAS_BG_DARK
        };
        self.dirty = true;
    }

    pub fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        let z = self.doc.zoom.max(0.1);
        ((sx - self.doc.pan_x) / z, (sy - self.doc.pan_y) / z)
    }

    pub fn pointer_down(&mut self, sx: f32, sy: f32, force_pan: bool) {
        if force_pan || self.tool == CanvasTool::Pan {
            self.pan_anchor = Some((sx, sy, self.doc.pan_x, self.doc.pan_y));
            self.active_stroke = None;
            return;
        }

        let (wx, wy) = self.screen_to_world(sx, sy);
        let stroke_tool = match self.tool {
            CanvasTool::Pen => StrokeTool::Pen,
            CanvasTool::Highlighter => StrokeTool::Highlighter,
            CanvasTool::Eraser => StrokeTool::Eraser,
            CanvasTool::Pan => return,
        };

        self.active_stroke = Some(Stroke {
            id: Uuid::new_v4(),
            tool: stroke_tool,
            color: self.color,
            width: self.stroke_width,
            points: vec![Point {
                x: wx,
                y: wy,
                pressure: 1.0,
            }],
        });
    }

    pub fn pointer_move(&mut self, sx: f32, sy: f32) {
        if let Some((ax, ay, orig_px, orig_py)) = self.pan_anchor {
            self.doc.pan_x = orig_px + (sx - ax);
            self.doc.pan_y = orig_py + (sy - ay);
            return;
        }

        if self.active_stroke.is_some() {
            let (wx, wy) = self.screen_to_world(sx, sy);
            if let Some(stroke) = &mut self.active_stroke {
                if let Some(last) = stroke.points.last() {
                    let dx = wx - last.x;
                    let dy = wy - last.y;
                    if dx * dx + dy * dy < 0.8 {
                        return;
                    }
                }
                stroke.points.push(Point {
                    x: wx,
                    y: wy,
                    pressure: 1.0,
                });
            }
        }
    }

    pub fn pointer_up(&mut self) -> bool {
        if self.pan_anchor.take().is_some() {
            self.dirty = true;
            return true;
        }

        if let Some(stroke) = self.active_stroke.take() {
            if self.doc.layers.is_empty() {
                self.doc.layers.push(Layer::new("Warstwa 1"));
            }
            let layer_idx = self.doc.active_layer.min(self.doc.layers.len().saturating_sub(1));
            if let Some(layer) = self.doc.layers.get_mut(layer_idx) {
                layer.strokes.push(stroke.clone());
                self.undo_stack.push(HistoryOp::AddStroke { layer_idx, stroke });
                self.redo_stack.clear();
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn zoom_at(&mut self, factor: f32, cursor_x: f32, cursor_y: f32) {
        let old_zoom = self.doc.zoom;
        let new_zoom = (old_zoom * factor).clamp(0.25, 6.0);
        let ratio = new_zoom / old_zoom;
        self.doc.pan_x = cursor_x - (cursor_x - self.doc.pan_x) * ratio;
        self.doc.pan_y = cursor_y - (cursor_y - self.doc.pan_y) * ratio;
        self.doc.zoom = new_zoom;
        self.dirty = true;
    }

    pub fn reset_view(&mut self) {
        self.doc.pan_x = 0.0;
        self.doc.pan_y = 0.0;
        self.doc.zoom = 1.0;
        self.dirty = true;
    }

    pub fn add_layer(&mut self) {
        let num = self.doc.layers.len() + 1;
        let layer = Layer::new(format!("Warstwa {num}"));
        let idx = self.doc.layers.len();
        self.doc.layers.push(layer.clone());
        self.doc.active_layer = idx;
        self.undo_stack.push(HistoryOp::AddLayer {
            layer_idx: idx,
            layer,
        });
        self.redo_stack.clear();
        self.dirty = true;
    }

    pub fn remove_layer(&mut self, idx: usize) -> bool {
        if self.doc.layers.len() <= 1 || idx >= self.doc.layers.len() {
            return false;
        }
        let prev_active = self.doc.active_layer;
        let layer = self.doc.layers.remove(idx);
        if self.doc.active_layer >= self.doc.layers.len() {
            self.doc.active_layer = self.doc.layers.len() - 1;
        }
        self.undo_stack.push(HistoryOp::RemoveLayer {
            layer_idx: idx,
            layer,
            prev_active,
        });
        self.redo_stack.clear();
        self.dirty = true;
        true
    }

    pub fn select_layer(&mut self, idx: usize) {
        if idx < self.doc.layers.len() {
            self.doc.active_layer = idx;
        }
    }

    pub fn toggle_layer_visibility(&mut self, idx: usize) {
        if let Some(layer) = self.doc.layers.get_mut(idx) {
            layer.visible = !layer.visible;
            self.undo_stack
                .push(HistoryOp::ToggleVisibility { layer_idx: idx });
            self.redo_stack.clear();
            self.dirty = true;
        }
    }

    pub fn clear_active_layer(&mut self) {
        let idx = self.doc.active_layer;
        if let Some(layer) = self.doc.layers.get_mut(idx) {
            if layer.strokes.is_empty() {
                return;
            }
            let previous = std::mem::take(&mut layer.strokes);
            self.undo_stack.push(HistoryOp::ClearLayer {
                layer_idx: idx,
                previous,
            });
            self.redo_stack.clear();
            self.dirty = true;
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo_stack.pop() else {
            return false;
        };
        match &op {
            HistoryOp::AddStroke { layer_idx, .. } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.strokes.pop();
                }
            }
            HistoryOp::ClearLayer {
                layer_idx,
                previous,
            } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.strokes = previous.clone();
                }
            }
            HistoryOp::AddLayer { layer_idx, .. } => {
                if *layer_idx < self.doc.layers.len() && self.doc.layers.len() > 1 {
                    self.doc.layers.remove(*layer_idx);
                    self.doc.active_layer = self.doc.active_layer.min(self.doc.layers.len() - 1);
                }
            }
            HistoryOp::RemoveLayer {
                layer_idx,
                layer,
                prev_active,
            } => {
                let pos = (*layer_idx).min(self.doc.layers.len());
                self.doc.layers.insert(pos, layer.clone());
                self.doc.active_layer = (*prev_active).min(self.doc.layers.len() - 1);
            }
            HistoryOp::ToggleVisibility { layer_idx } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.visible = !layer.visible;
                }
            }
        }
        self.redo_stack.push(op);
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo_stack.pop() else {
            return false;
        };
        match &op {
            HistoryOp::AddStroke { layer_idx, stroke } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.strokes.push(stroke.clone());
                }
            }
            HistoryOp::ClearLayer { layer_idx, .. } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.strokes.clear();
                }
            }
            HistoryOp::AddLayer { layer_idx, layer } => {
                let pos = (*layer_idx).min(self.doc.layers.len());
                self.doc.layers.insert(pos, layer.clone());
                self.doc.active_layer = pos;
            }
            HistoryOp::RemoveLayer { layer_idx, .. } => {
                if *layer_idx < self.doc.layers.len() && self.doc.layers.len() > 1 {
                    self.doc.layers.remove(*layer_idx);
                    self.doc.active_layer = self.doc.active_layer.min(self.doc.layers.len() - 1);
                }
            }
            HistoryOp::ToggleVisibility { layer_idx } => {
                if let Some(layer) = self.doc.layers.get_mut(*layer_idx) {
                    layer.visible = !layer.visible;
                }
            }
        }
        self.undo_stack.push(op);
        self.dirty = true;
        true
    }

    /// Renders all visible layers + subtle world-space dot grid into premultiplied RGBA8 bytes
    /// suitable for `slint::Image::from_rgba8_premultiplied`.
    pub fn render_rgba(&self, width: u32, height: u32) -> (Vec<u8>, u32, u32) {
        let w = width.clamp(64, 3840);
        let h = height.clamp(64, 2160);
        let Some(mut out) = Pixmap::new(w, h) else {
            return (Vec::new(), 0, 0);
        };

        let [br, bg, bb, ba] = self.doc.background;
        out.fill(Color::from_rgba8(br, bg, bb, ba));

        self.draw_dot_grid(&mut out);

        let transform =
            Transform::from_scale(self.doc.zoom, self.doc.zoom).post_translate(self.doc.pan_x, self.doc.pan_y);

        for (idx, layer) in self.doc.layers.iter().enumerate() {
            if !layer.visible {
                continue;
            }
            let has_active = idx == self.doc.active_layer && self.active_stroke.is_some();
            if layer.strokes.is_empty() && !has_active {
                continue;
            }

            let Some(mut layer_pm) = Pixmap::new(w, h) else {
                continue;
            };

            for stroke in &layer.strokes {
                draw_stroke(&mut layer_pm, stroke, transform);
            }
            if has_active {
                if let Some(active) = &self.active_stroke {
                    draw_stroke(&mut layer_pm, active, transform);
                }
            }

            let paint = PixmapPaint {
                opacity: layer.opacity.clamp(0.0, 1.0),
                blend_mode: BlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            };
            out.draw_pixmap(0, 0, layer_pm.as_ref(), &paint, Transform::identity(), None);
        }

        (out.take(), w, h)
    }

    fn draw_dot_grid(&self, pixmap: &mut Pixmap) {
        let spacing = (32.0 * self.doc.zoom).clamp(14.0, 96.0);
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;

        let start_x = self.doc.pan_x.rem_euclid(spacing);
        let start_y = self.doc.pan_y.rem_euclid(spacing);

        let mut pb = PathBuilder::new();
        let mut y = start_y;
        while y < h {
            let mut x = start_x;
            while x < w {
                pb.push_circle(x, y, 1.15);
                x += spacing;
            }
            y += spacing;
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            if self.is_light_background() {
                paint.set_color_rgba8(148, 163, 184, 115);
            } else {
                paint.set_color_rgba8(71, 85, 105, 75);
            }
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

fn draw_stroke(pixmap: &mut Pixmap, stroke: &Stroke, transform: Transform) {
    if stroke.points.is_empty() {
        return;
    }

    let mut paint = Paint::default();
    paint.anti_alias = true;

    let eff_width = match stroke.tool {
        StrokeTool::Pen => {
            let [r, g, b, a] = stroke.color;
            paint.set_color_rgba8(r, g, b, a);
            stroke.width
        }
        StrokeTool::Highlighter => {
            let [r, g, b, a] = stroke.color;
            paint.set_color_rgba8(r, g, b, ((a as f32) * 0.36) as u8);
            stroke.width * 2.5
        }
        StrokeTool::Eraser => {
            paint.blend_mode = BlendMode::Clear;
            paint.set_color_rgba8(0, 0, 0, 0);
            stroke.width * 2.2
        }
    };

    if stroke.points.len() == 1 {
        let p = stroke.points[0];
        let mut pb = PathBuilder::new();
        pb.push_circle(p.x, p.y, (eff_width * 0.5).max(0.5));
        if let Some(path) = pb.finish() {
            pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
        }
        return;
    }

    let mut pb = PathBuilder::new();
    let p0 = stroke.points[0];
    pb.move_to(p0.x, p0.y);

    if stroke.points.len() == 2 {
        let p1 = stroke.points[1];
        pb.line_to(p1.x, p1.y);
    } else {
        for i in 1..stroke.points.len() - 1 {
            let cur = stroke.points[i];
            let next = stroke.points[i + 1];
            let mid_x = (cur.x + next.x) * 0.5;
            let mid_y = (cur.y + next.y) * 0.5;
            pb.quad_to(cur.x, cur.y, mid_x, mid_y);
        }
        let last = stroke.points[stroke.points.len() - 1];
        pb.line_to(last.x, last.y);
    }

    if let Some(path) = pb.finish() {
        let skia_stroke = SkiaStroke {
            width: eff_width.max(0.5),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..SkiaStroke::default()
        };
        pixmap.stroke_path(&path, &paint, &skia_stroke, transform, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_undo_redo_and_render_rgba() {
        let mut engine = CanvasEngine::default();
        engine.color = [99, 102, 241, 255];
        engine.stroke_width = 6.0;

        engine.pointer_down(20.0, 20.0, false);
        engine.pointer_move(80.0, 60.0);
        engine.pointer_move(140.0, 90.0);
        assert!(engine.pointer_up());
        assert_eq!(engine.doc.layers[0].strokes.len(), 1);

        let (rgba, w, h) = engine.render_rgba(320, 240);
        assert_eq!(rgba.len(), (w * h * 4) as usize);

        assert!(engine.undo());
        assert_eq!(engine.doc.layers[0].strokes.len(), 0);
        assert!(engine.redo());
        assert_eq!(engine.doc.layers[0].strokes.len(), 1);
    }

    #[test]
    fn pan_zoom_and_layers() {
        let mut engine = CanvasEngine::default();
        engine.zoom_at(2.0, 100.0, 100.0);
        assert!((engine.doc.zoom - 2.0).abs() < 1e-4);
        let (wx, wy) = engine.screen_to_world(100.0, 100.0);
        assert!((wx - 100.0).abs() < 1e-3);
        assert!((wy - 100.0).abs() < 1e-3);

        engine.add_layer();
        assert_eq!(engine.doc.layers.len(), 2);
        assert!(engine.remove_layer(1));
        assert_eq!(engine.doc.layers.len(), 1);
        assert!(!engine.remove_layer(0));
    }
}
