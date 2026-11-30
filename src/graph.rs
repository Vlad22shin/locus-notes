use crate::vault::{Vault, parent, title};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2,
};
use std::collections::{BTreeMap, BTreeSet};

const MAX_NODES: usize = 240;

pub struct Graph {
    nodes: Vec<Node>,
    edges: Vec<(usize, usize)>,
    total: usize,
    pan: Vec2,
    zoom: f32,
}

struct Node {
    key: String,
    point: Vec2,
    degree: usize,
}

impl Graph {
    pub fn new(vault: &Vault, focus: Option<&str>, local: bool) -> Self {
        let mut keys: Vec<&str> = if local {
            focus
                .and_then(|key| vault.notes.get(key).map(|note| (key, note)))
                .map_or_else(Vec::new, |(key, note)| {
                    let mut keys: BTreeSet<&str> = vault.backlinks(key).into_iter().collect();
                    keys.extend(
                        note.links
                            .iter()
                            .filter_map(|target| vault.resolve(key, target)),
                    );
                    keys.insert(key);
                    keys.into_iter().collect()
                })
        } else {
            vault.notes.keys().map(String::as_str).collect()
        };
        let total = keys.len();
        if let Some(selected) = focus {
            if let Some(index) = keys.iter().position(|key| *key == selected) {
                keys.remove(index);
                keys.insert(0, selected);
            }
        }
        keys.truncate(MAX_NODES);
        let indexes: BTreeMap<_, _> = keys
            .iter()
            .enumerate()
            .map(|(index, key)| (*key, index))
            .collect();
        let mut edges = BTreeSet::new();
        let mut degrees = vec![0; keys.len()];
        for (index, key) in keys.iter().enumerate() {
            for target in &vault.notes[*key].links {
                if let Some(&other) = vault
                    .resolve(key, target)
                    .and_then(|resolved| indexes.get(resolved))
                {
                    if index != other && edges.insert((index.min(other), index.max(other))) {
                        degrees[index] += 1;
                        degrees[other] += 1;
                    }
                }
            }
        }
        let count = keys.len().max(1) as f32;
        let mut nodes: Vec<Node> = keys
            .into_iter()
            .enumerate()
            .map(|(i, key)| {
                let angle = i as f32 * 2.399_963_1;
                let radius = if local && focus == Some(key) {
                    0.0
                } else {
                    55.0 + 225.0 * ((i as f32 + 0.5) / count).sqrt()
                };
                Node {
                    key: key.to_owned(),
                    point: vec2(angle.cos(), angle.sin()) * radius,
                    degree: degrees[i],
                }
            })
            .collect();

        // A bounded relaxation keeps linked notes closer without destabilizing the layout.
        for _ in 0..55 {
            let mut deltas = vec![Vec2::ZERO; nodes.len()];
            for a in 0..nodes.len() {
                for b in a + 1..nodes.len() {
                    let vector = nodes[a].point - nodes[b].point;
                    let distance = vector.length().max(1.0);
                    let repulsion = vector / distance * (185.0 / (distance * distance)).min(4.0);
                    deltas[a] += repulsion;
                    deltas[b] -= repulsion;
                }
            }
            for &(a, b) in &edges {
                let vector = nodes[b].point - nodes[a].point;
                let distance = vector.length().max(1.0);
                let pull = vector / distance * ((distance - 80.0) * 0.013).clamp(-3.0, 3.0);
                deltas[a] += pull;
                deltas[b] -= pull;
            }
            for (node, delta) in nodes.iter_mut().zip(deltas) {
                if !local || focus != Some(node.key.as_str()) {
                    node.point += delta.clamp(vec2(-8.0, -8.0), vec2(8.0, 8.0));
                }
            }
        }
        Self {
            nodes,
            edges: edges.into_iter().collect(),
            total,
            pan: Vec2::ZERO,
            zoom: 1.0,
        }
    }

    pub fn reset(&mut self) {
        self.pan = Vec2::ZERO;
        self.zoom = 1.0;
    }

    pub fn show(&mut self, ui: &mut Ui, current: Option<&str>) -> Option<String> {
        ui.horizontal(|ui| {
            let display = if self.total > self.nodes.len() {
                format!(
                    "Показано {} из {} · {} связей",
                    self.nodes.len(),
                    self.total,
                    self.edges.len()
                )
            } else {
                format!("{} заметок · {} связей", self.nodes.len(), self.edges.len())
            };
            ui.label(RichText::new(display).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Сбросить вид").clicked() {
                    self.reset();
                }
            });
        });
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let rect = response.rect;
        let accent = ui.visuals().hyperlink_color;
        let border = ui.visuals().widgets.noninteractive.bg_stroke.color;
        painter.rect_filled(rect, 9.0, ui.visuals().faint_bg_color);
        paint_grid(&painter, rect, self.pan, border);
        if self.nodes.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Здесь появятся связанные заметки",
                FontId::proportional(17.0),
                ui.visuals().weak_text_color(),
            );
            return None;
        }
        if response.dragged() {
            self.pan += ui.input(|input| input.pointer.delta());
        }
        let fit = (rect.width().min(rect.height()) / 630.0).clamp(0.35, 1.5);
        let cursor = response.hover_pos();
        if let Some(cursor) = cursor {
            let scroll = ui.input(|input| input.smooth_scroll_delta.y);
            let scale = self.zoom * (scroll * 0.003).exp();
            let next = scale.clamp(0.25, 4.5);
            let ratio = next / self.zoom;
            self.pan = cursor - rect.center() + (rect.center() + self.pan - cursor) * ratio;
            self.zoom = next;
        }
        let screen = |point| rect.center() + self.pan + point * (self.zoom * fit);
        let radius = |node: &Node| 5.0 + (node.degree as f32).sqrt().min(6.0);
        let nearest = cursor.and_then(|cursor| {
            self.nodes
                .iter()
                .enumerate()
                .filter_map(|(i, node)| {
                    let distance = cursor.distance(screen(node.point));
                    (distance < radius(node) + 7.0).then_some((i, distance))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        });
        for &(a, b) in &self.edges {
            let strong = nearest.is_some_and(|index| index == a || index == b);
            painter.line_segment(
                [screen(self.nodes[a].point), screen(self.nodes[b].point)],
                Stroke::new(
                    if strong { 1.7_f32 } else { 1.0_f32 },
                    if strong { accent } else { border },
                ),
            );
        }
        for (i, node) in self.nodes.iter().enumerate() {
            let point = screen(node.point);
            let selected = current == Some(&node.key);
            let hovered = nearest == Some(i);
            let color = if selected {
                ui.visuals().warn_fg_color
            } else {
                accent
            };
            if selected || hovered {
                painter.circle_stroke(point, radius(node) + 4.0, Stroke::new(1.2_f32, color));
            }
            painter.circle_filled(point, radius(node), color);
            if hovered || selected || self.nodes.len() <= 15 || (self.zoom > 2.0 && node.degree > 0)
            {
                let label = if hovered && !parent(&node.key).is_empty() {
                    format!("{} / {}", parent(&node.key), title(&node.key))
                } else {
                    title(&node.key).to_owned()
                };
                painter.text(
                    point + vec2(0.0, radius(node) + 6.0),
                    Align2::CENTER_TOP,
                    label,
                    FontId::proportional(13.0),
                    ui.visuals().text_color(),
                );
            }
        }
        if let Some(index) = nearest {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            if response.clicked() {
                return Some(self.nodes[index].key.clone());
            }
        } else if response.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        None
    }
}

fn paint_grid(painter: &egui::Painter, rect: Rect, pan: Vec2, color: Color32) {
    let step = 24.0;
    let mut x = rect.left() + pan.x.rem_euclid(step);
    let dot = color.gamma_multiply(0.58);
    while x < rect.right() {
        let mut y = rect.top() + pan.y.rem_euclid(step);
        while y < rect.bottom() {
            painter.circle_filled(pos2(x, y), 0.8, dot);
            y += step;
        }
        x += step;
    }
}
