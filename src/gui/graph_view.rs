//! The graph is a view of the engine's send switches. Only a pending endpoint
//! lives in the UI, so changing tabs never needs a routing synchronization pass.
use super::*;

fn connect(graph: &Graph, a: &Channel, b: &Channel, drag: bool) {
    let (src, dst) = if a.port.kind.input() { (a, b) } else { (b, a) };
    if src.port.kind.input() && !dst.port.kind.input() {
        let edge = graph.edge(src, dst);
        if drag {
            edge.store(true, Relaxed);
        } else {
            edge.fetch_xor(true, Relaxed);
        }
    }
}

fn cable(a: Pos2, b: Pos2) -> Vec<Pos2> {
    (0..=40)
        .map(|i| {
            let t = i as f32 / 40.;
            let u = 1. - t;
            Pos2::new(
                a.x + (b.x - a.x) * (1.5 * t * u + t * t * t),
                a.y + (b.y - a.y) * t * t * (3. - 2. * t),
            )
        })
        .collect()
}

fn distance(line: &[Pos2], point: Pos2) -> f32 {
    line.windows(2)
        .map(|p| {
            let v = p[1] - p[0];
            let t = ((point - p[0]).dot(v) / v.length_sq().max(0.001)).clamp(0., 1.);
            (p[0] + v * t).distance(point)
        })
        .fold(f32::INFINITY, f32::min)
}

fn graph_meter(p: &egui::Painter, rect: Rect, strip: &Strip, now: u64) {
    let muted = strip.ch.muted.load(Relaxed);
    let active = strip.ch.active_within(now, 250_000_000);
    let level = if active && !muted {
        strip.level_db
    } else {
        METER_FLOOR_DB
    };
    let bar = Rect::from_min_max(
        Pos2::new(rect.left() + 16., rect.bottom() - 14.),
        Pos2::new(rect.right() - 16., rect.bottom() - 8.),
    );
    let x = |db| bar.left() + bar.width() * db_to_frac(db);
    p.rect_filled(bar, 2., METER_BG);
    for (min, max, tint) in METER_BANDS {
        if level > min {
            p.rect_filled(
                Rect::from_x_y_ranges(x(min)..=x(level.min(max)), bar.y_range()),
                0.,
                tint,
            );
        }
    }
    let tick = |db, col, width| {
        p.line_segment(
            [
                Pos2::new(x(db), bar.top() - 1.),
                Pos2::new(x(db), bar.bottom() + 1.),
            ],
            Stroke::new(width, col),
        );
    };
    tick(0., Color32::from_white_alpha(95), 1.);
    if !muted && active && strip.hold_db > METER_FLOOR_DB {
        tick(strip.hold_db, TEXT, 2.);
    }
    let (value, col) = if muted {
        ("Muted".to_owned(), RED)
    } else if !active {
        ("Idle".to_owned(), DIM)
    } else if level <= METER_FLOOR_DB {
        ("≤ −60 dB".to_owned(), DIM)
    } else {
        (
            format!("{level:.1} dB"),
            if level >= 0. {
                RED
            } else if level > -3. {
                YELLOW
            } else {
                TEXT
            },
        )
    };
    p.text(
        Pos2::new(bar.right(), bar.top() - 11.),
        Align2::RIGHT_CENTER,
        value,
        FontId::monospace(11.),
        col,
    );
}

pub(super) fn show(ui: &mut egui::Ui, gui: &mut Gui) {
    let graph = gui.shared.graph.lock().unwrap().clone();
    let (inputs, outputs): (Vec<_>, Vec<_>) = graph.active().partition(|ch| ch.port.kind.input());
    let selected = gui
        .graph_selection
        .as_ref()
        .and_then(|id| graph.active().find(|ch| &ch.node_name == id));
    if selected.is_none() {
        gui.graph_selection = None;
    }
    ui.horizontal_wrapped(|ui|{
        ui.heading("Signal graph");
        if ui.button("Auto arrange").clicked(){for ch in graph.active(){*ch.position.lock().unwrap()=None;}}
        ui.add_space(12.);
        if let Some(ch)=selected {
            ui.colored_label(color(ch.port.kind),&ch.name);
            strip_picker(ui,ch,&gui.shared,&gui.tx,165.);
            if ui.button("Effects…").clicked(){gui.fx_panel=Some(ch.node_name.clone());}
            ui.weak(if ch.port.kind.input(){"Choose an output"}else{"Choose an input"});
            if ui.button("Cancel").clicked() {gui.graph_selection=None;}
        }else{
            ui.weak("Drag cards to move. Drag sockets to connect. Click a card to edit or a cable to disconnect.");
        }
    });
    if inputs.is_empty() && outputs.is_empty() {
        ui.label("Add at least one input and one output to create a route.");
        if ui.button("Open mixer").clicked() {
            gui.view = View::Mixer;
        }
        return;
    }
    ui.add_space(10.);
    let width = ui.available_width() - 16.;
    let node_width = (width * 0.28).clamp(198., 330.);
    let height = ui.available_height() - 38.;
    let rows = inputs.len().max(outputs.len());
    let step = (height / rows as f32).clamp(66., 108.);
    let h = (step - 12.).min(78.);
    ui.horizontal(|ui| {
        ui.strong(format!("Inputs  ·  {}", inputs.len()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(16.);
            ui.strong(format!("Outputs  ·  {}", outputs.len()));
        });
    });
    egui::ScrollArea::vertical()
        .id_salt("signal-graph")
        .show(ui, |ui| {
            let (bounds, bg) = ui.allocate_exact_size(
                Vec2::new(width, height.max(step * rows as f32)),
                Sense::click(),
            );
            let pointer = ui
                .ctx()
                .pointer_hover_pos()
                .filter(|p| ui.clip_rect().contains(*p));
            let painter = ui.painter();
            let mut cards = Vec::new();
            let mut hover = None;
            let mut drag = None;
            let mut click = None;
            let mut released = None;
            for side in [&inputs, &outputs] {
                let top = bounds.center().y - step * side.len() as f32 * 0.5;
                for (index, &ch) in side.iter().enumerate() {
                    let left = ch.port.kind.input();
                    let x = if left {
                        bounds.left()
                    } else {
                        bounds.right() - node_width
                    };
                    let mut rect = Rect::from_min_size(
                        Pos2::new(x, top + (index as f32 + 0.5) * step - h * 0.5),
                        Vec2::new(node_width, h),
                    );
                    let span = (bounds.size() - rect.size()).max(Vec2::splat(1.));
                    let mut position = ch.position.lock().unwrap();
                    if let Some([x, y]) = *position {
                        rect = Rect::from_min_size(
                            bounds.min + span * Vec2::new(x.clamp(0., 1.), y.clamp(0., 1.)),
                            rect.size(),
                        );
                    }
                    let id = ui.scope_id().with(&ch.node_name);
                    let mut body = rect;
                    if left {
                        body.max.x -= 13.;
                    } else {
                        body.min.x += 13.;
                    }
                    let r = ui
                        .interact(body, id, Sense::click_and_drag())
                        .on_hover_cursor(egui::CursorIcon::Grab);
                    if r.dragged() {
                        let v = (rect.min - bounds.min + r.drag_delta())
                            .max(Vec2::ZERO)
                            .min(span);
                        rect = Rect::from_min_size(bounds.min + v, rect.size());
                        *position = Some([v.x / span.x, v.y / span.y]);
                    }
                    drop(position);
                    let socket = if left {
                        rect.right_center()
                    } else {
                        rect.left_center()
                    };
                    let pin = ui
                        .interact(
                            Rect::from_center_size(socket, Vec2::splat(26.)),
                            id.with("pin"),
                            Sense::click_and_drag(),
                        )
                        .on_hover_cursor(egui::CursorIcon::Crosshair);
                    if pointer.is_some_and(|p| rect.expand(7.).contains(p)) {
                        hover = Some(ch);
                    }
                    if r.clicked() || pin.clicked() {
                        click = Some(ch);
                    }
                    if pin.dragged() {
                        drag = Some(ch);
                    }
                    if pin.drag_stopped() {
                        released = Some(ch);
                    }
                    r.context_menu(|ui| {
                        strip_picker(ui, ch, &gui.shared, &gui.tx, 190.);
                        if ui.button("Effects…").clicked() {
                            gui.fx_panel = Some(ch.node_name.clone());
                            ui.close();
                        }
                        if ui.button("Reset position").clicked() {
                            *ch.position.lock().unwrap() = None;
                            ui.close();
                        }
                    });
                    r.on_hover_ui(|ui| {
                        ui.strong(&ch.name);
                        ui.label(peers(ch, &gui.shared));
                        let fx = ch.fx.load();
                        if fx.enabled() {
                            ui.label(fx.labels().join(" → "));
                        }
                    });
                    cards.push((ch, rect, socket));
                }
            }
            let mut wires = Vec::new();
            let mut nearest = None;
            let mut best = 7.;
            let mut hits = 0;
            for &(a, _, from) in &cards[..inputs.len()] {
                for &(b, _, to) in &cards[inputs.len()..] {
                    if !graph.edge(a, b).load(Relaxed) {
                        continue;
                    }
                    let line = cable(from, to);
                    if let Some(p) = pointer.filter(|_| hover.is_none() && drag.is_none()) {
                        let d = distance(&line, p);
                        if d < 7. {
                            hits += 1;
                        }
                        if d < best {
                            best = d;
                            nearest = Some(wires.len());
                        }
                    }
                    wires.push((a, b, line));
                }
            }
            if hits > 1 {
                nearest = None;
                bg.clone().on_hover_text(
                    "Cables overlap here. Move along a cable or click its two channels.",
                );
            }
            let focus = drag.or(hover).or(selected);
            let mut lit = std::collections::BTreeSet::new();
            let mut counts = std::collections::BTreeMap::new();
            for (i, (a, b, line)) in wires.into_iter().enumerate() {
                *counts.entry(&a.node_name).or_insert(0) += 1;
                *counts.entry(&b.node_name).or_insert(0) += 1;
                let hot = nearest.map_or_else(
                    || focus.is_some_and(|n| Arc::ptr_eq(n, a) || Arc::ptr_eq(n, b)),
                    |idx| i == idx,
                );
                if hot {
                    lit.insert(&a.node_name);
                    lit.insert(&b.node_name);
                }
                let tint = color(b.port.kind);
                let alpha = if hot {
                    1.
                } else if focus.is_some() || nearest.is_some() {
                    0.17
                } else {
                    0.72
                };
                painter.add(egui::Shape::line(
                    line,
                    Stroke::new(if hot { 4. } else { 2.5 }, tint.gamma_multiply(alpha)),
                ));
                if nearest == Some(i) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    bg.clone()
                        .on_hover_text(format!("Disconnect {} → {}", a.name, b.name));
                    if bg.clicked() {
                        graph.edge(a, b).store(false, Relaxed);
                    }
                }
            }
            if let (Some(src), Some(p)) = (drag, pointer) {
                if let Some((_, _, socket)) = cards.iter().find(|(ch, _, _)| Arc::ptr_eq(ch, src)) {
                    painter.add(egui::Shape::line(
                        cable(*socket, p),
                        Stroke::new(3., color(src.port.kind)),
                    ));
                }
            }
            let now = gui.shared.now_ns();
            for (ch, rect, socket) in cards {
                let tint = color(ch.port.kind);
                let hot = lit.contains(&ch.node_name)
                    || [selected, hover, drag]
                        .into_iter()
                        .flatten()
                        .any(|n| Arc::ptr_eq(n, ch));
                let count = counts.get(&ch.node_name).copied().unwrap_or(0);
                painter.rect_filled(rect, 8., PANEL);
                if hot {
                    painter.rect_filled(rect, 8., tint.gamma_multiply(0.10));
                }
                painter.rect_stroke(
                    rect,
                    8.,
                    Stroke::new(if hot { 2. } else { 1. }, if hot { tint } else { CONTROL }),
                    egui::StrokeKind::Inside,
                );
                let title = painter.layout(
                    if ch.fx.load().enabled() {
                        format!("FX · {}", ch.name)
                    } else {
                        ch.name.clone()
                    },
                    FontId::proportional(16.),
                    TEXT,
                    rect.width() - 32.,
                );
                let title_rect = Rect::from_min_size(
                    rect.left_top() + Vec2::new(16., if h < 64. { 3. } else { 9. }),
                    Vec2::new(rect.width() - 32., 21.),
                );
                painter
                    .with_clip_rect(title_rect)
                    .galley(title_rect.min, title, TEXT);
                let label = if rect.width() < 270. {
                    ch.port.kind.label().to_owned()
                } else {
                    format!(
                        "{}  ·  {} {}",
                        ch.port.kind.label(),
                        count,
                        if count == 1 { "route" } else { "routes" }
                    )
                };
                painter.text(
                    Pos2::new(rect.left() + 16., rect.bottom() - 25.),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(12.),
                    tint,
                );
                if let Some(strip) = gui.strips.iter().find(|s| Arc::ptr_eq(&s.ch, ch)) {
                    graph_meter(painter, rect, strip, now);
                }
                painter.circle_filled(socket, 8., BG);
                painter.circle_stroke(socket, 6., Stroke::new(2., tint));
                if count > 0 || hot {
                    painter.circle_filled(socket, 3., tint);
                }
            }
            if let Some(src) = released {
                if let Some(dest) = hover {
                    connect(&graph, src, dest, true);
                }
                gui.graph_selection = None;
            } else if let Some(ch) = click {
                if let Some(prev) = selected.filter(|n| n.port.kind.input() != ch.port.kind.input())
                {
                    connect(&graph, prev, ch, false);
                    gui.graph_selection = None;
                } else {
                    gui.graph_selection = (!selected.is_some_and(|n| Arc::ptr_eq(ch, n)))
                        .then(|| ch.node_name.clone());
                }
            } else if bg.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                gui.graph_selection = None;
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_edits_share_mixer_switches_in_both_directions() {
        let graph = Graph::build(&Layout::starter(&Default::default()), &Graph::default());
        let mixer = graph.clone();
        let lookup = |id: &str| graph.active().find(|ch| ch.node_name == id).unwrap();
        let mic = lookup("voicemeter.mic-in");
        let stream = lookup("voicemeter.stream");
        let voice = lookup("voicemeter.mic");
        let switch = mixer.edge(mic, stream);
        assert!(!switch.load(Relaxed));
        connect(&graph, stream, mic, true);
        connect(&graph, mic, stream, true);
        assert!(switch.load(Relaxed));
        connect(&graph, voice, stream, false);
        assert!(switch.load(Relaxed));
        connect(&graph, stream, mic, false);
        assert!(!switch.load(Relaxed));
        assert!(mixer.edge(mic, voice).load(Relaxed));
    }
}
