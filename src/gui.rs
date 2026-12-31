//! Native GUI (egui/eframe): console-style strips with painted meters and faders,
//! plus the live RT performance panel. The engine owns the audio callbacks.

use anyhow::{anyhow, Result};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::dsp::lin_to_db;
use crate::engine::Command;

use crate::shared::{Channel, NodeInfo, Shared};

use crate::layout::{Graph, Kind, Layout};
use crate::session::Session;
mod graph_view;
type CommandSender = std::sync::mpsc::Sender<Command>;

const METER_FLOOR_DB: f32 = -60.0;
const METER_CEIL_DB: f32 = 12.0;
const DECAY_DB_PER_S: f32 = 30.0;
const HOLD_SECS: f32 = 1.5;
const GAIN_MIN: f32 = -60.0;
const GAIN_MAX: f32 = 12.0;

const BG: Color32 = Color32::from_rgb(0x15, 0x17, 0x1b);
const PANEL: Color32 = Color32::from_rgb(0x1e, 0x21, 0x27);
const METER_BG: Color32 = Color32::from_rgb(0x0b, 0x0c, 0x0f);
const GREEN: Color32 = Color32::from_rgb(0x3d, 0xd6, 0x8c);
const YELLOW: Color32 = Color32::from_rgb(0xf5, 0xc5, 0x42);
const RED: Color32 = Color32::from_rgb(0xf0, 0x4e, 0x4e);
const DIM: Color32 = Color32::from_rgb(0xaa, 0xb5, 0xc6);
const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe9, 0xee);

struct Strip {
    ch: Arc<Channel>,
    level_db: f32,
    hold_db: f32,
    hold_since: Instant,
}

const BLUE: Color32 = Color32::from_rgb(114, 188, 255);
const CONTROL: Color32 = Color32::from_rgb(48, 55, 67);

#[derive(PartialEq, Clone, Copy)]
enum View {
    Mixer,
    Patchbay,
    Graph,
    Devices,
    Routing,
}
fn color(kind: Kind) -> Color32 {
    match kind {
        Kind::Capture => Color32::from_rgb(255, 190, 114),
        Kind::PlaybackBus => Color32::from_rgb(174, 153, 255),
        Kind::Speakers => GREEN,
        Kind::Recording => BLUE,
    }
}
fn group_title(kind: Kind) -> &'static str {
    match kind {
        Kind::Capture => "Hardware inputs",
        Kind::PlaybackBus => "Virtual inputs",
        Kind::Speakers => "Hardware outputs",
        Kind::Recording => "Virtual outputs",
    }
}
fn role(kind: Kind) -> &'static str {
    match kind {
        Kind::Capture => "From a device",
        Kind::PlaybackBus => "From apps",
        Kind::Speakers => "To a device",
        Kind::Recording => "To apps",
    }
}
fn peers(ch: &Channel, shared: &Shared) -> String {
    let id = ch.node_id.load(Relaxed);
    let nodes = shared.nodes.lock().unwrap();
    let links = shared.links.lock().unwrap();
    let peers = links
        .values()
        .filter_map(|l| {
            if ch.port.kind.input() && l.input_node == id {
                nodes.get(&l.output_node)
            } else if !ch.port.kind.input() && l.output_node == id {
                nodes.get(&l.input_node)
            } else {
                None
            }
        })
        .map(NodeInfo::label)
        .filter(|s| !s.is_empty())
        .collect::<std::collections::BTreeSet<_>>();
    if peers.is_empty() {
        if !cfg!(target_os = "linux") {
            return ch.state();
        }
        return match ch.port.kind {
            Kind::PlaybackBus => "Assign app",
            Kind::Recording => "Assign app",
            _ => "Select device",
        }
        .into();
    }
    peers.into_iter().collect::<Vec<_>>().join(", ")
}
#[derive(Clone, PartialEq)]
enum MixerEdit {
    Add(Kind),
    Rename(String),
    Remove(String),
}

#[derive(Default)]
struct StripEditor {
    action: Option<MixerEdit>,
    name: String,
    target: String,
    focus: bool,
    error: String,
    submit: bool,
    reveal: Option<String>,
    reorder: Option<(String, isize)>,
    start_drag: Option<String>,
    fx: Option<String>,
    neighbors: [bool; 2],
}
impl StripEditor {
    fn begin(&mut self, action: MixerEdit, name: &str) {
        *self = Self {
            action: Some(action),
            name: name.to_owned(),
            focus: true,
            ..Default::default()
        };
    }
    fn title(
        &mut self,
        ui: &mut egui::Ui,
        ch: &Channel,
        width: f32,
        device: Option<&NodeInfo>,
        shared: &Shared,
        current: bool,
        tx: &CommandSender,
    ) {
        #[cfg(not(target_os = "linux"))]
        let _ = (device, shared, current, tx);
        let id = &ch.node_name;
        if matches!(&self.action,Some(MixerEdit::Rename(key)) if key==id) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                let field = ui.add_sized(
                    [width - 34., 24.],
                    egui::TextEdit::singleline(&mut self.name)
                        .id(egui::Id::unique(("strip-rename", id)))
                        .char_limit(40)
                        .desired_width(width - 34.),
                );
                if std::mem::take(&mut self.focus) {
                    field.request_focus();
                    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), field.id) {
                        let end = egui::text::CCursor::new(self.name.chars().count());
                        state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                end,
                            )));
                        state.store(ui.ctx(), field.id);
                    }
                }
                if (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui
                        .add_sized([25., 24.], egui::Button::new("✓"))
                        .on_hover_text("Save name")
                        .clicked()
                {
                    self.submit = true;
                }
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            let title = ui
                .add_sized(
                    [width - 34., 24.],
                    egui::Label::new(RichText::new(&ch.name).strong().size(if width < 115. {
                        12.5
                    } else {
                        15.
                    }))
                    .selectable(false)
                    .truncate()
                    .sense(Sense::click_and_drag()),
                )
                .on_hover_cursor(egui::CursorIcon::Grab)
                .on_hover_text(format!(
                    "{}\nDrag to reorder • Double-click to rename • Right-click for options",
                    ch.name
                ));
            if title.drag_started() {
                self.start_drag = Some(id.clone());
            }
            if title.double_clicked() {
                self.begin(MixerEdit::Rename(id.clone()), &ch.name);
            }
            let mut options = |ui: &mut egui::Ui| {
                ui.set_min_width(126.);
                #[cfg(target_os = "linux")]
                if let Some(node) = device {
                    let label = if node.default_direction() == Some("source") {
                        "Set as system microphone"
                    } else {
                        "Set as desktop output"
                    };
                    if ui
                        .add_enabled(!current, egui::Button::new(label))
                        .on_hover_text(node.label())
                        .clicked()
                    {
                        let _ = tx.send(Command::SetDefault(node.clone()));
                        ui.close();
                    }
                    ui.separator();
                }
                #[cfg(target_os = "linux")]
                if !ch.port.kind.virtual_device() {
                    if let Some(node) = device {
                        unity_device(ui, shared, ch, node);
                    }
                }
                if ui.button("Effects…").clicked() {
                    self.fx = Some(id.clone());
                    ui.close();
                }
                for (i, label) in ["← Move left", "Move right →"].iter().enumerate() {
                    if ui
                        .add_enabled(self.neighbors[i], egui::Button::new(*label))
                        .clicked()
                    {
                        self.reorder = Some((id.clone(), if i == 0 { -1 } else { 1 }));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Rename").clicked() {
                    self.begin(MixerEdit::Rename(id.clone()), &ch.name);
                    ui.close();
                }
                if ui.button(RichText::new("Remove").color(RED)).clicked() {
                    self.begin(MixerEdit::Remove(id.clone()), &ch.name);
                    ui.close();
                }
            };
            title.context_menu(&mut options);
            ui.menu_button(RichText::new("…").strong(), options)
                .response
                .on_hover_text("Effects, move, rename or remove");
        });
    }
}

fn mixer_edit_bar(ui: &mut egui::Ui, gui: &mut Gui, graph: &Graph) {
    let Some(action) = gui.editor.action.clone() else {
        return;
    };
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        gui.editor = Default::default();
        return;
    }
    let mut cancel = false;
    let mut submitted = false;
    let edit = &mut gui.editor;
    if !matches!(action, MixerEdit::Rename(_)) || !edit.error.is_empty() || gui.draft.is_some() {
        egui::Frame::new()
            .fill(PANEL)
            .corner_radius(5.)
            .inner_margin(9.)
            .show(ui, |ui| {
                ui.spacing_mut().interact_size.y = 30.;
                ui.horizontal_wrapped(|ui| {
                    if gui.draft.is_some() {
                        ui.colored_label(
                            YELLOW,
                            "Apply or discard your pending device edits first.",
                        );
                        if ui.button("Devices & profiles").clicked() {
                            gui.view = View::Devices;
                            cancel = true;
                        }
                    } else {
                        match action {
                            MixerEdit::Add(kind) => {
                                ui.label(
                                    RichText::new(format!("Add {}", kind.label().to_lowercase()))
                                        .strong()
                                        .color(color(kind)),
                                );
                                let field = ui.add(
                                    egui::TextEdit::singleline(&mut edit.name)
                                        .hint_text("Strip name")
                                        .char_limit(40)
                                        .desired_width(190.),
                                );
                                if std::mem::take(&mut edit.focus) {
                                    field.request_focus();
                                }
                                if kind.uses_endpoint() {
                                    let nodes: Vec<_> = gui
                                        .shared
                                        .nodes
                                        .lock()
                                        .unwrap()
                                        .values()
                                        .cloned()
                                        .collect();
                                    hardware_picker(
                                        ui,
                                        "mixer-target",
                                        kind,
                                        &mut edit.target,
                                        &nodes,
                                        265.,
                                    );
                                }
                                let valid = !edit.name.trim().is_empty();
                                submitted = ui
                                    .add_enabled(
                                        valid,
                                        egui::Button::new(RichText::new("Add strip").color(BG))
                                            .fill(color(kind)),
                                    )
                                    .clicked()
                                    || (valid
                                        && field.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                            }
                            MixerEdit::Remove(_) => {
                                ui.label(format!(
                                    "Remove “{}” and disconnect its audio routes?",
                                    edit.name
                                ));
                                submitted = ui
                                    .button(RichText::new("Remove strip").color(RED))
                                    .clicked();
                            }
                            MixerEdit::Rename(_) => {}
                        }
                    }
                    cancel |= ui.button("Cancel").clicked();
                    if !edit.error.is_empty() {
                        ui.colored_label(YELLOW, &edit.error);
                    }
                });
            });
        ui.add_space(8.);
    }
    if cancel {
        gui.editor = Default::default();
        return;
    }
    if !submitted && !std::mem::take(&mut edit.submit) {
        return;
    }
    if gui.draft.is_some() {
        return;
    }
    let mut layout = editable_layout(graph, &gui.shared);
    let name = edit.name.trim();
    match action {
        MixerEdit::Add(kind) => {
            if let Err(e) = layout.add(name, kind) {
                edit.error = e.to_string();
                return;
            }
            let port = layout.ports.last_mut().unwrap();
            port.target = edit.target.clone();
            edit.reveal = Some(port.id.clone());
        }
        MixerEdit::Rename(id) => {
            let Some(port) = layout.ports.iter_mut().find(|p| p.id == id) else {
                return;
            };
            port.name = name.to_owned();
            edit.reveal = Some(id);
        }
        MixerEdit::Remove(id) => layout.remove(&id),
    }
    if let Err(e) = layout.validate() {
        edit.error = e.to_string();
        return;
    }
    apply(gui, layout, None);
    if gui.adding.is_none() {
        gui.editor.error = gui.bus_status.clone();
    }
}

const MIN_STRIP: u32 = 88;
const NORMAL_STRIP: u32 = 144;
const MAX_STRIP: u32 = 220;
const STRIP_GAP: f32 = 6.;
const GROUP_GAP: f32 = 8.;

fn strip_layout(gui: &Gui, available: f32) -> (f32, f32) {
    let count: usize = Kind::ALL
        .iter()
        .map(|kind| {
            gui.strips
                .iter()
                .filter(|strip| strip.ch.port.kind == *kind)
                .count()
                .max(1)
        })
        .sum();
    strip_geometry(count, available, gui.shared.strip_width.load(Relaxed))
}

fn strip_geometry(count: usize, available: f32, preferred: u32) -> (f32, f32) {
    let gaps = STRIP_GAP * (count - 1) as f32 + GROUP_GAP * (Kind::ALL.len() - 1) as f32;
    let width = if preferred == 0 {
        ((available - gaps) / count as f32)
            .floor()
            .clamp(MIN_STRIP as f32, NORMAL_STRIP as f32)
    } else {
        preferred.clamp(MIN_STRIP, MAX_STRIP) as f32
    };
    let inset = ((available - gaps - width * count as f32) * 0.5)
        .floor()
        .max(0.);
    (width, inset)
}

#[test]
fn automatic_strips_stop_growing_at_normal_width() {
    assert_eq!(strip_geometry(7, 900., 0), (120., 0.));
    assert_eq!(strip_geometry(7, 2500., 0), (144., 716.));
    assert_eq!(strip_geometry(13, 850., 0), (88., 0.));
    assert_eq!(strip_geometry(7, 2500., 190).0, 190.);
}

fn strip_width_menu(ui: &mut egui::Ui, gui: &Gui) {
    let (current, _) = strip_layout(gui, ui.ctx().content_rect().width() - 28.);
    ui.menu_button("Strips", |ui| {
        ui.set_min_width(220.);
        ui.spacing_mut().button_padding.x = 6.;
        let pref = &gui.shared.strip_width;
        let width = pref.load(Relaxed);
        ui.strong("Channel width");
        ui.horizontal(|ui| {
            for (name, value) in [("Auto", 0), ("Slim", MIN_STRIP), ("Normal", NORMAL_STRIP)] {
                if ui.selectable_label(width == value, name).clicked() {
                    pref.store(value, Relaxed);
                    ui.close();
                }
            }
        });
        let mut custom = current as u32;
        ui.spacing_mut().slider_width = 155.;
        if ui
            .add(egui::Slider::new(&mut custom, MIN_STRIP..=MAX_STRIP).suffix(" px"))
            .changed()
        {
            pref.store(custom, Relaxed);
        }
    })
    .response
    .on_hover_text("Adjust channel width");
}

fn mixer(ui: &mut egui::Ui, gui: &mut Gui) {
    let graph = gui.shared.graph.lock().unwrap().clone();
    if gui.adding.is_some() {
        ui.spinner();
        return;
    }
    mixer_edit_bar(ui, gui, &graph);
    let gap = STRIP_GAP;
    let (width, inset) = strip_layout(gui, ui.available_width());
    let size = Vec2::new(width, (ui.available_height() - 58.).max(1.));
    egui::ScrollArea::horizontal()
        .id_salt("console")
        .show(ui, |ui| {
            let mut trace = RouteTrace::default();
            ui.spacing_mut().item_spacing = Vec2::new(gap, 6.);
            ui.horizontal_top(|ui| {
                ui.add_space(inset);
                let mut first = true;
                for kind in Kind::ALL {
                    let n = gui.strips.iter().filter(|s| s.ch.port.kind == kind).count();
                    if !first {
                        ui.add_space(GROUP_GAP);
                    }
                    first = false;
                    let group_width = (width + gap) * n.max(1) as f32 - gap;
                    ui.allocate_ui_with_layout(
                        Vec2::new(group_width, size.y + 42.),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(group_width);
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(group_width, 34.), Sense::hover());
                            ui.painter()
                                .rect_filled(rect, 4., color(kind).gamma_multiply(0.16));
                            ui.painter().text(
                                rect.left_center()
                                    + Vec2::new(if group_width < 143. { 4. } else { 9. }, 0.),
                                Align2::LEFT_CENTER,
                                if group_width < 143. {
                                    group_title(kind).replace(' ', "\n")
                                } else {
                                    group_title(kind).to_owned()
                                },
                                FontId::proportional(if group_width < 110. {
                                    10.5
                                } else if group_width < 165. {
                                    12.5
                                } else {
                                    15.
                                }),
                                color(kind),
                            );
                            let plus_rect = Rect::from_center_size(
                                rect.right_center() - Vec2::new(17., 0.),
                                Vec2::splat(26.),
                            );
                            let plus = ui.place(
                                plus_rect,
                                egui::Button::new(RichText::new("+").size(21.).color(color(kind)))
                                    .fill(color(kind).gamma_multiply(0.18)),
                            );
                            if plus
                                .on_hover_text(format!("Add {}", kind.label().to_lowercase()))
                                .clicked()
                            {
                                gui.editor.begin(MixerEdit::Add(kind), "");
                            }
                            if n == 0 {
                                if ui
                                    .add_sized(
                                        [group_width, 64.],
                                        egui::Button::new(
                                            RichText::new(if group_width < 110. {
                                                "+ Add"
                                            } else {
                                                "+ Add strip"
                                            })
                                            .color(DIM),
                                        )
                                        .fill(PANEL),
                                    )
                                    .clicked()
                                {
                                    gui.editor.begin(MixerEdit::Add(kind), "");
                                }
                            }
                            ui.horizontal_top(|ui| {
                                for (index, strip) in gui
                                    .strips
                                    .iter_mut()
                                    .filter(|s| s.ch.port.kind == kind)
                                    .enumerate()
                                {
                                    gui.editor.neighbors = [index > 0, index + 1 < n];
                                    let name = strip.ch.node_name.clone();
                                    let response = ui.push_id(&name, |ui| {
                                        strip_ui(
                                            ui,
                                            strip,
                                            size,
                                            &gui.shared,
                                            &graph,
                                            &gui.tx,
                                            &mut gui.editor,
                                            &mut trace,
                                        );
                                    });
                                    let rect = response.response.rect;
                                    if ui.rect_contains_pointer(rect) {
                                        trace.hover = Some(strip.ch.clone());
                                    }
                                    trace.strips.push((strip.ch.clone(), rect));
                                    if gui.editor.action.is_none()
                                        && gui.editor.reveal.as_ref() == Some(&name)
                                    {
                                        response.response.scroll_to_me(None);
                                        gui.editor.reveal = None;
                                    }
                                }
                            });
                        },
                    );
                }
            });
            if let Some(id) = &gui.editor.start_drag {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let Some((src, _)) = trace.strips.iter().find(|(ch, _)| &ch.node_name == id) {
                    let group: Vec<_> = trace
                        .strips
                        .iter()
                        .filter(|(ch, _)| ch.port.kind == src.port.kind)
                        .collect();
                    let from = group
                        .iter()
                        .position(|(ch, _)| &ch.node_name == id)
                        .unwrap();
                    if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                        if let Some(to) = group.iter().position(|(_, r)| r.contains(pos)) {
                            let r = group[to].1;
                            let x = if from < to { r.right() } else { r.left() };
                            ui.painter().vline(
                                x,
                                r.y_range(),
                                Stroke::new(3., color(src.port.kind)),
                            );
                            if ui.input(|i| i.pointer.primary_released()) {
                                gui.editor.reorder =
                                    Some((id.clone(), to as isize - from as isize));
                            }
                        }
                    }
                }
                if !ui.input(|i| i.pointer.primary_down()) {
                    gui.editor.start_drag = None;
                }
            }
            trace.paint(ui, &graph);
        });
    if let Some(id) = gui.editor.fx.take() {
        gui.fx_panel = Some(id);
    }
    if let Some((id, delta)) = gui.editor.reorder.take() {
        let mut layout = editable_layout(&graph, &gui.shared);
        if layout.move_strip(&id, delta) {
            gui.editor.reveal = Some(id);
            apply(gui, layout, None);
        }
    }
}

struct Gui {
    logo: egui::TextureHandle,
    graph_selection: Option<String>,
    editor: StripEditor,
    view: View,
    new_target: String,
    draft: Option<Layout>,
    new_kind: Kind,
    profile_name: String,
    profiles: Vec<String>,
    diagnostics: bool,
    new_bus: String,
    bus_status: String,
    adding: Option<std::sync::mpsc::Receiver<Result<()>>>,
    config_path: std::path::PathBuf,
    session_path: std::path::PathBuf,
    saved: Option<Instant>,
    client: crate::service::Client,
    offline: Option<String>,
    fx_panel: Option<String>,
    desktop_open: bool,
    desktop_message: String,
    save_failed: bool,
    #[cfg(target_os = "linux")]
    policy_installed: bool,
    #[cfg(target_os = "linux")]
    policy_message: String,
    shared: Arc<Shared>,
    tx: CommandSender,
    strips: Vec<Strip>,

    last_frame: Instant,
    gr_display_db: f32,
}

impl Gui {
    fn new(
        shared: Arc<Shared>,
        client: crate::service::Client,
        config_path: std::path::PathBuf,
        session_path: std::path::PathBuf,
        cc: &eframe::CreationContext<'_>,
    ) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = PANEL;
        visuals.override_text_color = Some(TEXT);
        cc.egui_ctx.set_visuals(visuals);
        let now = Instant::now();
        Self {
            logo: crate::icon::header(&cc.egui_ctx),
            graph_selection: None,
            editor: Default::default(),
            view: View::Mixer,
            new_target: String::new(),
            draft: None,
            new_kind: Kind::PlaybackBus,
            profiles: profile_names(&session_path),
            profile_name: String::new(),
            diagnostics: false,
            new_bus: String::new(),
            bus_status: String::new(),
            adding: None,
            config_path,
            session_path,
            saved: None,
            tx: client.tx.clone(),
            client,
            offline: None,
            fx_panel: None,
            desktop_open: false,
            desktop_message: String::new(),
            save_failed: false,
            #[cfg(target_os = "linux")]
            policy_installed: crate::policy::installed(),
            #[cfg(target_os = "linux")]
            policy_message: String::new(),
            strips: shared
                .all_channels()
                .into_iter()
                .map(|ch| Strip {
                    ch,
                    level_db: METER_FLOOR_DB,
                    hold_db: METER_FLOOR_DB,
                    hold_since: now,
                })
                .collect(),
            shared,

            last_frame: now,
            gr_display_db: 0.0,
        }
    }

    fn sync(&mut self, force: bool) {
        match self.client.sync(&self.shared, force) {
            Ok((changed, saved)) => {
                if changed && self.adding.is_none() {
                    self.strips = self
                        .shared
                        .all_channels()
                        .into_iter()
                        .map(|ch| Strip {
                            ch,
                            level_db: METER_FLOOR_DB,
                            hold_db: METER_FLOOR_DB,
                            hold_since: Instant::now(),
                        })
                        .collect();
                }
                if saved {
                    self.saved = Some(Instant::now());
                }
                self.offline = None;
                if !self.save_failed {
                    if let Some(e) = &self.client.save_error {
                        self.shared.push_error(e.clone());
                    }
                }
                self.save_failed = self.client.save_error.is_some();
            }
            Err(e) => {
                self.offline = Some(e.to_string());
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(rx) = &self.adding {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                result => {
                    self.adding = None;
                    self.bus_status = match result {
                        Ok(Ok(())) => {
                            self.strips = self
                                .shared
                                .all_channels()
                                .into_iter()
                                .map(|ch| Strip {
                                    ch,
                                    level_db: METER_FLOOR_DB,
                                    hold_db: METER_FLOOR_DB,
                                    hold_since: now,
                                })
                                .collect();
                            self.editor = StripEditor {
                                reveal: self.editor.reveal.take(),
                                ..Default::default()
                            };
                            self.draft = None;
                            self.new_bus.clear();
                            "Layout active and saved".into()
                        }
                        Ok(Err(e)) => {
                            self.editor.error = e.to_string();
                            format!("Could not apply changes: {e}")
                        }
                        Err(_) => "Audio engine disconnected".into(),
                    };
                }
            }
        }
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.25);
        self.last_frame = now;
        for s in &mut self.strips {
            let peak_db = lin_to_db(s.ch.peak.swap(0.0)).max(METER_FLOOR_DB);
            s.level_db = (s.level_db - DECAY_DB_PER_S * dt).max(peak_db);
            if peak_db >= s.hold_db || now.duration_since(s.hold_since).as_secs_f32() > HOLD_SECS {
                s.hold_db = peak_db;
                s.hold_since = now;
            }
        }
        let gr = self.shared.gain_reduction_db.swap(0.0);
        self.gr_display_db = (self.gr_display_db - 40.0 * dt).max(gr).max(0.0);
    }
}
impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync(false);
        if std::mem::take(&mut self.client.focus) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }
    fn on_exit(&mut self) {
        self.sync(true);
    }
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.tick();
        if let Some(error) = &self.offline {
            egui::Panel::top("connection").show(root, |ui| {
                ui.colored_label(RED, format!("Engine unavailable · {error}"));
                if ui.button("Reconnect").clicked() {
                    let _ = crate::service::ensure_running(
                        self.config_path
                            .exists()
                            .then_some(self.config_path.as_path()),
                    );
                }
            });
        }
        egui::Panel::top("header")
            .frame(egui::Frame::new().fill(PANEL).inner_margin(14.0))
            .show(root, |ui| header(ui, self));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(14.0))
            .show(root, |ui| match self.view {
                View::Mixer => mixer(ui, self),
                View::Routing => routing_panel(ui, self),
                View::Graph => graph_view::show(ui, self),
                View::Patchbay => {
                    egui::ScrollArea::both()
                        .id_salt("matrix")
                        .show(ui, |ui| patchbay(ui, self));
                }
                View::Devices => {
                    egui::ScrollArea::both()
                        .id_salt("devices")
                        .show(ui, |ui| devices(ui, self));
                }
            });
        settings(root.ctx(), self);
        if self.diagnostics {
            let mut open = true;
            egui::Window::new("Audio diagnostics").open(&mut open).resizable(true).vscroll(true).hscroll(true)
                .show(root.ctx(), |ui| {
                    ui.label("Each audio block has a deadline. High processing times or missed blocks can cause clicks.");
                    let mut summary=format!("{} Hz   •   {}   •   CPU {:.1}%",self.shared.rate,self.client.rt,self.client.cpu);
                    if cfg!(target_os="linux"){summary.push_str(&format!("   •   Memory locked: {}",self.shared.mlocked.load(Relaxed)));}
                    ui.label(summary);
                    perf_panel(ui, self);
                });
            self.diagnostics = open;
        }
        root.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

fn header(ui: &mut egui::Ui, gui: &mut Gui) {
    ui.spacing_mut().interact_size.y = 32.;
    ui.spacing_mut().button_padding.x = if ui.available_width() < 980. { 7. } else { 14. };
    ui.horizontal(|ui| {
        ui.image((gui.logo.id(), Vec2::splat(32.)));
        ui.label(RichText::new("MixWire").strong().size(20.));
        ui.add_space(12.);
        ui.selectable_value(&mut gui.view, View::Mixer, "Mixer");
        ui.selectable_value(&mut gui.view, View::Patchbay, "Patchbay");
        ui.selectable_value(&mut gui.view, View::Graph, "Graph");
        if gui.view != View::Graph {
            gui.graph_selection = None;
        }
        ui.selectable_value(&mut gui.view, View::Devices, "Devices & profiles");
        ui.selectable_value(&mut gui.view, View::Routing, "Routing");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let saved = gui.saved.is_some_and(|t| t.elapsed().as_secs() < 2);
            if ui
                .add_enabled(
                    gui.adding.is_none(),
                    egui::Button::new(
                        RichText::new(if gui.save_failed {
                            "Retry save"
                        } else if saved {
                            "Saved"
                        } else {
                            "Save mix"
                        })
                        .color(BG)
                        .strong(),
                    )
                    .fill(BLUE),
                )
                .clicked()
            {
                gui.sync(true);
            }
            if ui
                .button(if gui.shared.mic_mute.load(Relaxed) {
                    RichText::new("Mics muted").color(RED)
                } else {
                    RichText::new("Desktop")
                })
                .clicked()
            {
                gui.desktop_open = !gui.desktop_open;
            }
            let errors = gui.shared.errors.lock().unwrap().len();
            if ui
                .button(if errors > 0 {
                    format!("Diagnostics ({errors})")
                } else {
                    "Diagnostics".into()
                })
                .clicked()
            {
                gui.diagnostics = !gui.diagnostics;
            }
            if gui.view == View::Mixer {
                strip_width_menu(ui, gui);
            }
            if ui.available_width() > 325. && gui.strips.iter().any(|s| s.ch.port.process) {
                ui.add_space(12.);
                ui.label(format!("Compression {:.1} dB", gui.gr_display_db));
                ui.separator();
                let open = gui.shared.gate_open.load(Relaxed);
                ui.label(if open { "Gate open" } else { "Gate closed" });
                led(ui, open, GREEN);
            }
        });
    });
}

fn led(ui: &mut egui::Ui, on: bool, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    let c = if on {
        color
    } else {
        Color32::from_rgb(0x3a, 0x3f, 0x47)
    };
    ui.painter().circle_filled(rect.center(), 5.0, c);
    if on {
        ui.painter()
            .circle_stroke(rect.center(), 6.0, Stroke::new(1.0, c.gamma_multiply(0.5)));
    }
}

fn strip_ui(
    ui: &mut egui::Ui,
    strip: &mut Strip,
    size: Vec2,
    shared: &Shared,
    graph: &Graph,
    tx: &CommandSender,
    editor: &mut StripEditor,
    trace: &mut RouteTrace,
) {
    let ch = strip.ch.clone();
    let slim = size.x < 126.;
    let margin = if slim { 4. } else { 8. };
    let w = size.x - 2. * margin;
    egui::Frame::new()
        .fill(PANEL)
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(margin as i8, 8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(w, size.y - 16.));
            ui.set_max_width(w);
            if slim {
                ui.spacing_mut().item_spacing.x = 3.;
                ui.spacing_mut().button_padding.x = 3.;
                ui.spacing_mut().interact_size.x = 20.;
            }
            ui.vertical_centered(|ui| {
                let kind = ch.port.kind;
                let accent = color(kind);
                ui.add_space(3.);
                let id = ch.node_id.load(Relaxed);
                let endpoint = match kind {
                    Kind::Capture => shared.source_of(id),
                    Kind::Speakers => shared.destination_of(id),
                    _ => Some(id),
                };
                let device = endpoint
                    .and_then(|id| shared.nodes.lock().unwrap().get(&id).cloned())
                    .filter(|n| n.default_direction().is_some());
                let current = device.as_ref().is_some_and(|n| {
                    shared
                        .defaults
                        .lock()
                        .unwrap()
                        .get(n.default_direction().unwrap())
                        == Some(&n.name)
                });
                editor.title(ui, &ch, w, device.as_ref(), shared, current, tx);
                let status = shared.unity_status.lock().unwrap();
                let caption = if status
                    .get(&ch.node_name)
                    .is_some_and(|s| s == "System muted")
                    || (kind == Kind::Speakers
                        && status.get("desktop").is_some_and(|s| s == "System muted")
                        && shared
                            .unity
                            .lock()
                            .unwrap()
                            .desktop
                            .as_ref()
                            .is_some_and(|(_, out)| out == &ch.node_name))
                {
                    "System muted"
                } else if kind == Kind::Capture && shared.mic_mute.load(Relaxed) {
                    "Mics muted"
                } else if kind == Kind::Capture && shared.talk_blocked.load(Relaxed) {
                    "PTT closed"
                } else if status
                    .get(&ch.node_name)
                    .is_some_and(|s| s.starts_with("0 dB"))
                {
                    "Unity · 0 dB"
                } else if current {
                    match kind {
                        Kind::Capture | Kind::Recording => "System mic",
                        _ => "Desktop output",
                    }
                } else {
                    role(kind)
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(if ch.fx.load().enabled() {
                            format!("FX · {caption}")
                        } else {
                            caption.to_owned()
                        })
                        .color(accent)
                        .size(if slim { 10.5 } else { 12. }),
                    )
                    .truncate(),
                );
                drop(status);
                strip_picker(ui, &ch, shared, tx, w);
                ui.add_space(6.);
                let outputs = graph.active().filter(|c| !c.port.kind.input()).count();
                let compact = size.y < 345.;
                let collapse = outputs > 1 && size.y < 310. + outputs as f32 * 34.;
                let rows = if collapse { 1 } else { outputs };
                let reserve = if compact {
                    34.
                } else {
                    (rows as f32 * 34.).max(68.)
                };
                let body_h = (size.y - 192. - reserve).max(48.);
                ui.horizontal(|ui| {
                    let meter_w = if slim { 14. } else { 22. };
                    let scale_w = 30.0;
                    let fader_w = 24.0;
                    let used = meter_w + scale_w + fader_w + 2.0 * ui.spacing().item_spacing.x;
                    let pad = ((ui.available_width() - used) / 2.0).max(0.0);
                    ui.add_space(pad);
                    meter(
                        ui,
                        strip.level_db,
                        strip.hold_db,
                        Vec2::new(meter_w, body_h),
                    );
                    scale(ui, Vec2::new(scale_w, body_h));
                    fader(ui, &ch, Vec2::new(fader_w, body_h));
                });

                ui.add_space(6.0);
                let reset_w = if slim { 24. } else { 38. };
                let muted = ch.muted.load(Relaxed);
                let gain = ch.gain_db.load();
                let gain_text = if muted {
                    "MUTED".to_string()
                } else {
                    format!("{gain:+.1} dB")
                };
                ui.label(RichText::new(gain_text).monospace().color(if muted {
                    RED
                } else {
                    TEXT
                }));
                ui.horizontal(|ui| {
                    let mute_btn =
                        egui::Button::new(RichText::new("MUTE").strong().color(if muted {
                            Color32::BLACK
                        } else {
                            TEXT
                        }))
                        .fill(if muted {
                            RED
                        } else {
                            Color32::from_rgb(0x2b, 0x30, 0x38)
                        })
                        .min_size(Vec2::new(w - reset_w - ui.spacing().item_spacing.x, 28.));
                    if ui.add(mute_btn).clicked() {
                        ch.muted.store(!muted, Relaxed);
                    }
                    if ui
                        .add(egui::Button::new("0").min_size(Vec2::new(reset_w, 28.)))
                        .on_hover_text("unity gain")
                        .clicked()
                    {
                        ch.gain_db.store(0.0);
                    }
                });
                ui.add_space(3.);
                if kind.input() && collapse {
                    let on = graph
                        .active()
                        .filter(|d| !d.port.kind.input() && graph.edge(&ch, d).load(Relaxed))
                        .count();
                    egui::ComboBox::from_id_salt(("sends", &ch.node_name))
                        .width(w)
                        .truncate()
                        .selected_text(if slim {
                            format!("Out {on}/{outputs}")
                        } else {
                            format!("Outputs  {on}/{outputs}")
                        })
                        .show_ui(ui, |ui| {
                            ui.set_min_width(180.);
                            for dest in graph.active().filter(|d| !d.port.kind.input()) {
                                send_button(ui, &ch, dest, &graph.edge(&ch, dest), trace);
                            }
                        });
                } else if kind.input() {
                    for dest in graph.active().filter(|d| !d.port.kind.input()) {
                        send_button(ui, &ch, dest, &graph.edge(&ch, dest), trace);
                    }
                } else {
                    if !compact {
                        ui.label(
                            RichText::new(if slim { "From" } else { "Receiving from" })
                                .small()
                                .color(DIM),
                        );
                    }
                    let sources = graph
                        .active()
                        .filter(|src| src.port.kind.input() && graph.edge(src, &ch).load(Relaxed))
                        .map(|src| src.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.add(
                        egui::Label::new(if sources.is_empty() {
                            "No inputs"
                        } else {
                            &sources
                        })
                        .truncate(),
                    )
                    .on_hover_text(&sources);
                    if !compact && kind == Kind::Recording {
                        ui.add(
                            egui::Label::new(RichText::new(ch.port.description()).color(BLUE))
                                .truncate(),
                        )
                        .on_hover_text(ch.port.description());
                    }
                }
            });
        });
}

#[derive(Default)]
struct RouteTrace {
    strips: Vec<(Arc<Channel>, Rect)>,
    buttons: Vec<(Arc<Channel>, Arc<Channel>, bool, egui::Response)>,
    hover: Option<Arc<Channel>>,
}
impl RouteTrace {
    fn paint(self, ui: &egui::Ui, graph: &Graph) {
        let hovered = self.buttons.iter().find(|b| b.3.hovered());
        let Some(focus) = hovered.map(|b| &b.1).or(self.hover.as_ref()) else {
            return;
        };
        let input = focus.port.kind.input();
        let mut lit = std::collections::BTreeSet::from([&focus.node_name]);
        for (other, _) in &self.strips {
            if other.port.kind.input() == input {
                continue;
            }
            let (a, b) = if input {
                (focus, other)
            } else {
                (other, focus)
            };
            if graph.edge(a, b).load(Relaxed) {
                lit.insert(&other.node_name);
            }
        }
        for (src, dest, on, response) in &self.buttons {
            if (input && Arc::ptr_eq(src, focus) && *on) || Arc::ptr_eq(dest, focus) {
                if *on || response.hovered() {
                    lit.insert(&src.node_name);
                    lit.insert(&dest.node_name);
                }
                let tint = color(dest.port.kind);
                let stroke = if response.hovered() {
                    Stroke::new(2., TEXT)
                } else if *on {
                    Stroke::new(1.5, tint)
                } else {
                    Stroke::new(1., tint.gamma_multiply(0.52))
                };
                if response.layer_id == ui.layer_id() {
                    ui.painter().rect_stroke(
                        response.rect.expand(1.5),
                        5.,
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
        for (ch, rect) in &self.strips {
            if lit.contains(&ch.node_name) {
                let tint = color(ch.port.kind);
                ui.painter().rect_stroke(
                    *rect,
                    6.,
                    Stroke::new(if Arc::ptr_eq(ch, focus) { 2.5 } else { 1.5 }, tint),
                    egui::StrokeKind::Inside,
                );
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        rect.min + Vec2::splat(3.),
                        Vec2::new(rect.width() - 6., 40.),
                    ),
                    4.,
                    tint.gamma_multiply(0.10),
                );
            }
        }
    }
}

fn send_button(
    ui: &mut egui::Ui,
    src: &Arc<Channel>,
    dest: &Arc<Channel>,
    flag: &std::sync::atomic::AtomicBool,
    trace: &mut RouteTrace,
) {
    let label = &dest.name;
    let color = color(dest.port.kind);
    let on = flag.load(Relaxed);
    let text = format!("{}  {label}", if on { "●" } else { "○" });
    let button = egui::Button::new(
        RichText::new(text)
            .strong()
            .color(if on { BG } else { TEXT }),
    )
    .truncate()
    .fill(if on { color } else { CONTROL });
    let response = ui
        .add_sized([ui.available_width(), 28.], button)
        .on_hover_text(format!(
            "{} → {} · {}",
            src.name,
            label,
            if on { "Connected" } else { "Off" }
        ));
    if response.clicked() {
        flag.store(!on, Relaxed);
    }
    trace
        .buttons
        .push((src.clone(), dest.clone(), on, response));
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).strong().size(16.));
    ui.add_space(2.0);
}

fn set_route(shared: &Shared, tx: &CommandSender, key: String, target: Option<String>) {
    let mut rules = shared.routes.lock().unwrap();
    // WirePlumber's -1 overrides a node's initial target and follows the default.
    rules.insert(key, target.unwrap_or_else(|| "-1".into()));
    drop(rules);
    if tx.send(Command::Reconcile).is_err() {
        shared.push_error("Audio engine disconnected".into());
    }
}

fn fallback_label(kind: Kind) -> &'static str {
    if kind.virtual_device() {
        "Unassigned"
    } else {
        "System default"
    }
}
fn eligible(kind: Kind, n: &NodeInfo) -> bool {
    if n.is_ours() || n.name.is_empty() && n.app_name.is_empty() {
        return false;
    }
    if !cfg!(target_os = "linux") {
        return match kind {
            Kind::Capture => n.media_class == "Audio/Source",
            Kind::PlaybackBus => n.default_direction() == Some("source"),
            Kind::Recording | Kind::Speakers => n.default_direction() == Some("sink"),
        };
    }
    match kind {
        Kind::Capture => matches!(
            n.media_class.as_str(),
            "Audio/Source" | "Audio/Source/Virtual"
        ),
        Kind::Speakers => n.media_class == "Audio/Sink",
        Kind::PlaybackBus => n.media_class == "Stream/Output/Audio",
        Kind::Recording => n.media_class == "Stream/Input/Audio",
    }
}
fn hardware_picker(
    ui: &mut egui::Ui,
    id: &str,
    kind: Kind,
    target: &mut String,
    nodes: &[NodeInfo],
    width: f32,
) -> bool {
    let options: Vec<_> = nodes.iter().filter(|n| eligible(kind, n)).collect();
    let label = if target.is_empty() {
        fallback_label(kind).to_owned()
    } else {
        options
            .iter()
            .find(|n| n.name == *target)
            .map(|n| n.label().to_owned())
            .unwrap_or_else(|| format!("Offline · {target}"))
    };
    let before = target.clone();
    egui::ComboBox::from_id_salt(id)
        .width(width)
        .truncate()
        .selected_text(&label)
        .show_ui(ui, |ui| {
            ui.set_min_width(280.);
            ui.selectable_value(target, String::new(), fallback_label(kind));
            for n in &options {
                ui.selectable_value(target, n.name.clone(), n.label())
                    .on_hover_text(&n.name);
            }
            if options.is_empty() {
                ui.label("No compatible devices connected");
            }
        })
        .response
        .on_hover_text(label);
    *target != before
}

fn strip_picker(ui: &mut egui::Ui, ch: &Channel, shared: &Shared, tx: &CommandSender, width: f32) {
    let kind = ch.port.kind;
    let peer = peers(ch, shared);
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 30.;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = CONTROL;
        egui::ComboBox::from_id_salt(("assign", &ch.node_name))
            .width(width)
            .truncate()
            .selected_text(match (width < 120., peer.as_str()) {
                (true, "Select device") => "Device",
                (true, "Assign app") => "Apps",
                (_, label) => label,
            })
            .show_ui(ui, |ui| {
                ui.set_min_width(280.);
                let nodes: Vec<_> = shared
                    .nodes
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|n| eligible(kind, n))
                    .cloned()
                    .collect();
                let mut seen = std::collections::BTreeSet::new();
                let rules = shared.routes.lock().unwrap().clone();
                if kind.uses_endpoint() {
                    let key = ch.port.route_key();
                    let assigned = rules
                        .get(&key)
                        .map(String::as_str)
                        .unwrap_or(&ch.port.target);
                    if ui
                        .selectable_label(
                            assigned.is_empty() || assigned == "-1",
                            fallback_label(kind),
                        )
                        .clicked()
                    {
                        set_route(shared, tx, key.clone(), None);
                    }
                    for n in &nodes {
                        if ui
                            .selectable_label(assigned == n.name, n.label())
                            .on_hover_text(&n.name)
                            .clicked()
                        {
                            set_route(shared, tx, key.clone(), Some(n.name.clone()));
                        }
                    }
                    if nodes.is_empty() {
                        ui.label("No compatible devices connected");
                    }
                } else {
                    for n in &nodes {
                        let Some(key) = n.route_key() else { continue };
                        if !seen.insert(key.clone()) {
                            continue;
                        }
                        let current = if kind.input() {
                            shared.destination_of(n.id)
                        } else {
                            shared.source_of(n.id)
                        };
                        let active = current == Some(ch.node_id.load(Relaxed));
                        let label = if active {
                            format!("{}  •  Assigned", n.label())
                        } else {
                            n.label().to_owned()
                        };
                        if ui
                            .selectable_label(active, label)
                            .on_hover_text(if active {
                                "Return this app to the system default"
                            } else {
                                "Assign this app"
                            })
                            .clicked()
                        {
                            set_route(shared, tx, key, (!active).then(|| ch.node_name.clone()));
                        }
                    }
                    if seen.is_empty() {
                        ui.label(if kind.input() {
                            "Start playback in an app to assign it."
                        } else {
                            "Start recording in an app to assign it."
                        });
                    }
                }
            })
            .response
            .on_hover_text(&peer);
    });
}

fn editable_layout(graph: &Graph, shared: &Shared) -> Layout {
    let mut layout = graph.layout();
    let rules = shared.routes.lock().unwrap();
    for port in layout.ports.iter_mut().filter(|p| p.kind.uses_endpoint()) {
        if let Some(name) = rules.get(&port.route_key()) {
            port.target = if name == "-1" {
                String::new()
            } else {
                name.clone()
            };
        }
    }
    layout
}

#[cfg(target_os = "linux")]
fn find_node(nodes: &[NodeInfo], id: u32) -> Option<&NodeInfo> {
    nodes.iter().find(|n| n.id == id)
}

/// Dropdown that routes `node_id` to one of `options` (or back to the default) via WirePlumber.
#[cfg(target_os = "linux")]
fn route_combo(
    ui: &mut egui::Ui,
    gui: &Gui,
    salt: (&str, u32),
    node_id: u32,
    current: Option<u32>,
    options: &[&NodeInfo],
    nodes: &[NodeInfo],
) {
    let cur_text = current
        .and_then(|id| find_node(nodes, id))
        .map(|n| n.label().to_string())
        .unwrap_or_else(|| "Unlinked".to_string());
    let key = find_node(nodes, node_id).and_then(NodeInfo::route_key);
    let enabled = key.is_some();
    let key = key.unwrap_or_default();
    let desired = gui
        .shared
        .routes
        .lock()
        .unwrap()
        .get(&key)
        .filter(|s| *s != "-1")
        .cloned();
    let change = |target| set_route(&gui.shared, &gui.tx, key.clone(), target);
    ui.add_enabled_ui(enabled, |ui| {
        ui.spacing_mut().interact_size.y = 34.;
        ui.spacing_mut().button_padding.x = 10.;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = CONTROL;
        egui::ComboBox::from_id_salt(salt)
            .selected_text(&cur_text)
            .width(ui.available_width())
            .truncate()
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(desired.is_none(), "Follow system default")
                    .clicked()
                {
                    change(None);
                }
                for o in options {
                    if ui
                        .selectable_label(desired.as_ref() == Some(&o.name), o.label())
                        .clicked()
                    {
                        change(Some(o.name.clone()));
                    }
                }
            })
            .response
            .on_hover_text(cur_text);
    });
    if let Some(name) = desired {
        if !options.iter().any(|o| o.name == name) {
            ui.colored_label(YELLOW, format!("Waiting for {name}"));
        }
    }
}

#[cfg(target_os = "linux")]
fn mixer_only(ui: &mut egui::Ui, gui: &mut Gui, mics: &[&NodeInfo], default: Option<&String>) {
    let state = gui.shared.mic_policy.lock().unwrap().clone();
    let active = mics
        .iter()
        .copied()
        .find(|node| state.as_deref() == Some(node.id.to_string().as_str()));
    let selected = mics
        .iter()
        .copied()
        .find(|node| Some(&node.name) == default);
    ui.horizontal_wrapped(|ui|{
        ui.strong("Mixer-only microphones");
        if let Some(node)=active {
            ui.colored_label(GREEN,format!("On · {}",node.label()));
            if ui.button("Turn off").clicked(){let _=gui.tx.send(Command::MixerOnly(node.clone(),false));}
        } else if state.as_deref()==Some("off") && gui.policy_installed {
            ui.label("Off");
            if let Some(node)=selected {
                if ui.button(format!("Enable with {}",node.label())).clicked(){let _=gui.tx.send(Command::MixerOnly(node.clone(),true));}
            } else {ui.weak("Choose a MixWire device as the system microphone first.");}
        } else if gui.policy_installed {
            ui.colored_label(YELLOW,"Policy inactive · Sign out and back in to load it");
        } else {ui.weak("Off · Setup required");}
        ui.menu_button("Setup",|ui|{
            ui.set_width(345.);
            ui.label("This installs a per-user PipeWire and WirePlumber policy. It changes how apps get audio permissions at sign-in. Requires WirePlumber 0.5.19+ and the standard PipeWire sockets.");
            ui.label("Sign out and back in after setup or removal. Your audio services will keep running until then.");
            let install=!gui.policy_installed;
            if ui.add_enabled(active.is_none(),egui::Button::new(if install {"Install user policy"} else {"Remove user policy"})).clicked(){
                gui.policy_message=match crate::policy::configure(install) {
                    Ok(())=>{gui.policy_installed=install;"Sign out and back in to finish changing the audio policy.".into()}
                    Err(e)=>format!("Setup failed — {e}"),
                };
                ui.close();
            }
        });
    });
    ui.weak("While enabled, ordinary apps use MixWire microphones. Other mic requests go to the selected mix. Closing the mixer or removing that output restores direct access.");
    if !gui.policy_message.is_empty() {
        ui.colored_label(YELLOW, &gui.policy_message);
    }
}

#[cfg(not(target_os = "linux"))]
fn routing_panel(ui: &mut egui::Ui, gui: &mut Gui) {
    ui.horizontal(|ui| {
        ui.heading(if cfg!(windows) {
            "WASAPI routing"
        } else {
            "Core Audio routing"
        });
        if ui.button("Open sound settings").clicked() {
            if let Err(e) = crate::desktop::sound_settings() {
                gui.shared.push_error(e.to_string());
            }
        }
    });
    ui.label("Choose a microphone and speakers for hardware strips. Virtual strips need an installed audio cable. Use a separate cable for each direction.");
    ui.label("From apps · Send the app to the cable’s playback device and select its recording device here.");
    ui.label("To apps · Select the cable’s playback device here and its recording device as the app’s microphone.");
    if cfg!(windows) {
        ui.label("Desktop audio captures everything playing on a Windows output. Monitor through a different device.");
    }
    let graph = gui.shared.graph.lock().unwrap().clone();
    egui::ScrollArea::both().show(ui, |ui| {
        for kind in [
            Kind::Capture,
            Kind::PlaybackBus,
            Kind::Speakers,
            Kind::Recording,
        ] {
            ui.add_space(10.);
            ui.strong(role(kind));
            for ch in graph.active().filter(|c| c.port.kind == kind) {
                ui.horizontal(|ui| {
                    ui.add_sized([150., 30.], egui::Label::new(&ch.name).truncate())
                        .on_hover_text(&ch.name);
                    strip_picker(ui, ch, &gui.shared, &gui.tx, 300.);
                    ui.weak(ch.state());
                });
            }
        }
    });
}

#[cfg(target_os = "linux")]
fn routing_panel(ui: &mut egui::Ui, gui: &mut Gui) {
    let nodes: Vec<NodeInfo> = gui
        .shared
        .nodes
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    let hw_sinks: Vec<&NodeInfo> = nodes
        .iter()
        .filter(|n| n.media_class == "Audio/Sink" && !n.is_ours())
        .collect();
    let hw_sources: Vec<&NodeInfo> = nodes
        .iter()
        .filter(|n| {
            matches!(
                n.media_class.as_str(),
                "Audio/Source" | "Audio/Source/Virtual"
            ) && !n.is_ours()
        })
        .collect();
    let vm_sinks: Vec<&NodeInfo> = nodes
        .iter()
        .filter(|n| n.media_class == "Audio/Sink" && n.is_ours())
        .collect();
    let vm_mic: Vec<&NodeInfo> = nodes
        .iter()
        .filter(|n| n.media_class == "Audio/Source" && n.is_ours())
        .collect();
    let bus_options: Vec<&NodeInfo> = vm_sinks.iter().chain(hw_sinks.iter()).copied().collect();
    let mic_options: Vec<&NodeInfo> = vm_mic.iter().chain(hw_sources.iter()).copied().collect();

    ui.heading("Routing");
    ui.add_space(8.);
    let defaults = gui.shared.defaults.lock().unwrap().clone();
    ui.columns(2, |cols| {
        for (col, direction, label, options) in [
            (0, "sink", "Desktop output", &bus_options),
            (1, "source", "System microphone", &mic_options),
        ] {
            let ui = &mut cols[col];
            ui.label(RichText::new(label).strong());
            let selected = options
                .iter()
                .find(|n| defaults.get(direction) == Some(&n.name))
                .map(|n| n.label())
                .unwrap_or("Choose a device");
            egui::ComboBox::from_id_salt(("system-default", direction))
                .width(ui.available_width())
                .truncate()
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for &node in options {
                        let current = defaults.get(direction) == Some(&node.name);
                        if ui.selectable_label(current, node.label()).clicked() && !current {
                            let _ = gui.tx.send(Command::SetDefault(node.clone()));
                        }
                    }
                });
        }
    });
    ui.weak("Changes Linux sound settings immediately.");
    ui.add_space(10.);
    egui::ScrollArea::vertical()
        .id_salt("routing-page")
        .show(ui, |ui| {
            desktop_fader(ui, &gui.shared, defaults.get("sink"));
            ui.separator();
            mixer_only(ui, gui, &vm_mic, defaults.get("source"));
            ui.separator();
            ui.columns(2, |columns| {
                let (left, right) = columns.split_at_mut(1);
                let ui = &mut left[0];
                for kind in [Kind::Capture, Kind::Speakers] {
                    section(ui, group_title(kind));
                    for ch in gui
                        .shared
                        .all_channels()
                        .iter()
                        .filter(|ch| ch.port.kind == kind)
                    {
                        ui.add_space(8.);
                        ui.label(RichText::new(&ch.name).color(color(kind)));
                        let id = ch.node_id.load(Relaxed);
                        let (options, current) = if kind == Kind::Speakers {
                            (&hw_sinks, gui.shared.destination_of(id))
                        } else {
                            (&hw_sources, gui.shared.source_of(id))
                        };
                        route_combo(ui, gui, (&ch.name, id), id, current, options, &nodes);
                        if let Some(node) = current.and_then(|p| find_node(&nodes, p)) {
                            unity_device(ui, &gui.shared, ch, node);
                        }
                    }
                    ui.add_space(12.);
                    ui.separator();
                }
                let ui = &mut right[0];
                for (title, class, options, empty) in [
                    (
                        "Playback apps",
                        "Stream/Output/Audio",
                        &bus_options,
                        "Start playing audio to route an app.",
                    ),
                    (
                        "Recording apps",
                        "Stream/Input/Audio",
                        &mic_options,
                        "Apps using a microphone appear here.",
                    ),
                ] {
                    section(ui, title);
                    let mut seen = std::collections::BTreeSet::new();
                    for app in nodes
                        .iter()
                        .filter(|n| n.media_class == class && !n.is_ours())
                    {
                        let Some(key) = app.route_key() else { continue };
                        if !seen.insert(key) {
                            continue;
                        }
                        ui.add(egui::Label::new(RichText::new(app.label()).color(DIM)).truncate())
                            .on_hover_text(app.label());
                        let current = if class == "Stream/Output/Audio" {
                            gui.shared.destination_of(app.id)
                        } else {
                            gui.shared.source_of(app.id)
                        };
                        route_combo(ui, gui, (class, app.id), app.id, current, options, &nodes);
                        ui.add_space(5.);
                    }
                    if seen.is_empty() {
                        ui.colored_label(DIM, empty);
                    }
                    ui.add_space(6.);
                    ui.separator();
                }
            });
            section(ui, "Virtual devices");
            ui.label("Use virtual inputs as app speakers and virtual outputs as app microphones.");
            ui.colored_label(
                DIM,
                "In KDE, right-click the speaker icon and enable Show virtual devices.",
            );
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.label("Hardware monitoring gain");
                let mut gain = gui.shared.monitor_gain_db.load();
                if ui
                    .add(
                        egui::DragValue::new(&mut gain)
                            .range(-60.0..=12.0)
                            .speed(0.5)
                            .suffix(" dB"),
                    )
                    .changed()
                {
                    gui.shared.monitor_gain_db.store(gain);
                }
            });
        });
}

fn profile_names(path: &std::path::Path) -> Vec<String> {
    let mut items = std::fs::read_dir(path.with_extension("profiles"))
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let p = e.ok()?.path();
            if p.extension()?.to_str()? != "json" {
                return None;
            }
            Some(p.file_stem()?.to_str()?.to_owned())
        })
        .collect::<Vec<_>>();
    items.sort();
    items
}
fn apply(gui: &mut Gui, layout: Layout, profile: Option<Session>) {
    if gui.adding.is_some() {
        return;
    }
    if let Err(e) = layout.validate() {
        gui.bus_status = e.to_string();
        return;
    }
    let (reply, rx) = std::sync::mpsc::channel();
    if gui
        .tx
        .send(Command::Apply {
            layout,
            profile,
            path: gui.session_path.clone(),
            reply,
        })
        .is_ok()
    {
        gui.adding = Some(rx);
        gui.bus_status = "Applying layout…".into();
    } else {
        gui.bus_status = "Audio engine offline".into();
    }
}
fn patchbay(ui: &mut egui::Ui, gui: &mut Gui) {
    let graph = gui.shared.graph.lock().unwrap().clone();
    ui.heading("Patchbay");
    ui.label("Each row is an input. Each column is a separate mix. Connect an input to every destination that should hear it.");
    ui.add_space(14.);
    let outs = graph
        .active()
        .filter(|c| !c.port.kind.input())
        .collect::<Vec<_>>();
    let col = ((ui.available_width() - 242.) / outs.len().max(1) as f32 - 8.).clamp(144., 230.);
    ui.spacing_mut().item_spacing = Vec2::new(8., 8.);
    ui.horizontal(|ui| {
        ui.add_sized([230., 60.], egui::Label::new("Inputs"));
        for ch in &outs {
            let hardware = ch.port.kind == Kind::Speakers;
            let device = if ch.port.kind.uses_endpoint() {
                peers(ch, &gui.shared)
            } else {
                ch.port.description()
            };
            let purpose = if hardware {
                "Speakers / headphones"
            } else if ch.node_name == "voicemeter.mic" {
                "Voice apps"
            } else if ch.node_name == "voicemeter.stream" {
                "Recording / streaming"
            } else {
                "Virtual microphone"
            };
            ui.allocate_ui_with_layout(
                Vec2::new(col, 60.),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.set_width(col);
                    ui.spacing_mut().item_spacing.y = 3.;
                    ui.add(
                        egui::Label::new(
                            RichText::new(&ch.name)
                                .strong()
                                .size(16.)
                                .color(color(ch.port.kind)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&ch.name);
                    ui.label(RichText::new(purpose).size(12.));
                    ui.add(
                        egui::Label::new(RichText::new(&device).color(DIM).size(12.)).truncate(),
                    )
                    .on_hover_text(&device);
                },
            );
        }
    });
    for src in graph.active().filter(|c| c.port.kind.input()) {
        ui.separator();
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(230., 48.),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(230.);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&src.name)
                                .color(color(src.port.kind))
                                .size(16.),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(peers(src, &gui.shared)).color(DIM))
                            .truncate(),
                    );
                },
            );
            for dest in &outs {
                let flag = graph.edge(src, dest);
                let on = flag.load(Relaxed);
                let c = color(dest.port.kind);
                let button = egui::Button::new(
                    RichText::new(if on { "Connected" } else { "Off" }).color(if on {
                        BG
                    } else {
                        TEXT
                    }),
                )
                .fill(if on { c } else { CONTROL });
                if ui
                    .add_sized([col, 42.], button)
                    .on_hover_text(format!("{} → {}", src.name, dest.name))
                    .clicked()
                {
                    flag.store(!on, Relaxed);
                }
            }
        });
    }
    ui.separator();
    section(ui, "Add a virtual input");
    if gui.draft.is_some() {
        ui.label("Apply or discard the pending device edits first.");
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = 32.;
        let ready = gui.adding.is_none() && gui.draft.is_none();
        let input = ui.add_enabled(
            ready,
            egui::TextEdit::singleline(&mut gui.new_bus)
                .hint_text("Bus name")
                .char_limit(32),
        );
        let valid = ready && !gui.new_bus.trim().is_empty();
        if ui
            .add_enabled(valid, egui::Button::new("Add bus"))
            .clicked()
            || (valid && input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            let mut layout = editable_layout(&graph, &gui.shared);
            match layout.add(&gui.new_bus, Kind::PlaybackBus) {
                Ok(()) => apply(gui, layout, None),
                Err(e) => gui.bus_status = e.to_string(),
            }
        }
        if ui.button("Manage inputs and outputs").clicked() {
            gui.view = View::Devices;
        }
    });
    ui.label(&gui.bus_status);
}
fn devices(ui: &mut egui::Ui, gui: &mut Gui) {
    let graph = gui.shared.graph.lock().unwrap().clone();
    ui.spacing_mut().interact_size.y = 30.;
    ui.spacing_mut().item_spacing = Vec2::new(8., 8.);
    ui.heading("Devices & profiles");
    #[cfg(not(target_os="linux"))]
    ui.label("Virtual strips connect to existing audio cables. Choose their endpoints here or in Routing.");
    #[cfg(target_os="linux")]
    ui.label("Virtual inputs appear as speakers in apps. Virtual outputs appear as microphones. Hide a device to keep its settings without publishing it.");
    ui.add_space(5.);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut gui.profile_name)
                .hint_text("Profile name")
                .char_limit(48)
                .desired_width(190.),
        );
        let name = gui.profile_name.trim().to_owned();
        let valid = !name.is_empty() && !name.contains('/') && !name.chars().any(char::is_control);
        let exists = gui.profiles.contains(&name);
        let path = gui
            .session_path
            .with_extension("profiles")
            .join(format!("{name}.json"));
        if ui
            .add_enabled(
                valid && gui.adding.is_none() && gui.draft.is_none(),
                egui::Button::new(if exists {
                    "Update profile"
                } else {
                    "Save as profile"
                }),
            )
            .clicked()
        {
            gui.bus_status = match gui.shared.save_session(&path) {
                Ok(()) => {
                    gui.profiles = profile_names(&gui.session_path);
                    format!("Saved {name}")
                }
                Err(e) => e.to_string(),
            };
        }
        egui::ComboBox::from_id_salt("profiles")
            .selected_text("Saved profiles")
            .width(170.)
            .show_ui(ui, |ui| {
                if gui.profiles.is_empty() {
                    ui.label("No saved profiles");
                }
                for item in &gui.profiles {
                    if ui.selectable_label(item == &name, item).clicked() {
                        gui.profile_name = item.clone();
                    }
                }
            });
        if ui
            .add_enabled(
                valid && exists && gui.adding.is_none() && gui.draft.is_none(),
                egui::Button::new("Load profile"),
            )
            .clicked()
        {
            match Session::read(&path) {
                Ok(profile) => apply(gui, Layout::default(), Some(profile)),
                Err(e) => gui.bus_status = e.to_string(),
            }
        }
    });
    ui.separator();
    let devices: Vec<_> = gui.shared.nodes.lock().unwrap().values().cloned().collect();
    let active = editable_layout(&graph, &gui.shared);
    let mut draft = gui.draft.take().unwrap_or_else(|| active.clone());
    let mut dirty = draft.ports != active.ports;
    if dirty && gui.bus_status == "Layout active and saved" {
        gui.bus_status.clear();
    }
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("kind")
            .selected_text(gui.new_kind.label())
            .width(158.)
            .show_ui(ui, |ui| {
                for k in Kind::ALL {
                    if ui
                        .selectable_value(&mut gui.new_kind, k, k.label())
                        .changed()
                    {
                        gui.new_target.clear();
                    }
                }
            });
        ui.add(
            egui::TextEdit::singleline(&mut gui.new_bus)
                .hint_text("New device name")
                .char_limit(40)
                .desired_width(205.),
        );
        if gui.new_kind.uses_endpoint() {
            hardware_picker(
                ui,
                "new_target",
                gui.new_kind,
                &mut gui.new_target,
                &devices,
                246.,
            );
        }
        if ui
            .add_enabled(
                !gui.new_bus.trim().is_empty(),
                egui::Button::new("+ Add device"),
            )
            .clicked()
        {
            let mut next = draft.clone();
            match next.add(&gui.new_bus, gui.new_kind) {
                Ok(()) => {
                    if let Some(port) = next.ports.last_mut() {
                        port.target = std::mem::take(&mut gui.new_target);
                    }
                    draft = next;
                    dirty = true;
                    gui.new_bus.clear();
                    gui.bus_status.clear();
                }
                Err(e) => gui.bus_status = e.to_string(),
            }
        }
        if ui.button("Empty layout").clicked() {
            draft = Layout::default();
            dirty = true;
        }
        if ui.button("Starter layout").clicked() {
            match crate::config::Config::load(Some(&gui.config_path)) {
                Ok(c) => {
                    draft = Layout::starter(&c);
                    dirty = true;
                }
                Err(_) if !gui.config_path.exists() => {
                    draft = Layout::starter(&Default::default());
                    dirty = true;
                }
                Err(e) => gui.bus_status = e.to_string(),
            }
        }
    });
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                dirty && gui.adding.is_none(),
                egui::Button::new(RichText::new("Apply & save layout").color(BG)).fill(BLUE),
            )
            .clicked()
        {
            apply(gui, draft.clone(), None);
        }
        if ui
            .add_enabled(dirty, egui::Button::new("Discard edits"))
            .clicked()
        {
            draft = active.clone();
            dirty = false;
            gui.bus_status.clear();
        }
        if dirty && gui.bus_status.is_empty() {
            ui.colored_label(YELLOW, "Pending edits");
        }
        ui.label(&gui.bus_status);
    });
    ui.colored_label(
        DIM,
        "Choose hardware beside each strip name. Apply changes to connect the selected devices.",
    );
    let mut remove = None;
    for kind in Kind::ALL {
        ui.separator();
        ui.label(
            RichText::new(group_title(kind))
                .color(color(kind))
                .size(16.),
        );
        if !draft.ports.iter().any(|p| p.kind == kind) {
            ui.colored_label(DIM, "None");
        }
        for port in draft.ports.iter_mut().filter(|p| p.kind == kind) {
            ui.push_id(&port.id, |ui| {
                ui.horizontal(|ui| {
                    dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut port.name)
                                .char_limit(40)
                                .desired_width(196.),
                        )
                        .changed();
                    if kind.uses_endpoint() {
                        dirty |=
                            hardware_picker(ui, "hardware", kind, &mut port.target, &devices, 290.);
                    }
                    dirty |= ui
                        .checkbox(
                            &mut port.enabled,
                            if !kind.uses_endpoint() {
                                "Expose in apps"
                            } else {
                                "Active"
                            },
                        )
                        .changed();
                    if ui.checkbox(&mut port.mono, "Mono").changed() {
                        dirty = true;
                        if !port.mono {
                            port.process = false;
                        }
                    }
                    if kind.input() && ui.checkbox(&mut port.process, "Mic processing").changed() {
                        dirty = true;
                        if port.process {
                            port.mono = true;
                        }
                    }
                    if ui.button("Remove").clicked() {
                        remove = Some(port.id.clone());
                    }
                });
            });
        }
    }
    if let Some(id) = remove {
        draft.remove(&id);
        dirty = true;
    }
    if dirty {
        gui.draft = Some(draft);
    }
}
fn db_to_frac(db: f32) -> f32 {
    ((db - METER_FLOOR_DB) / (METER_CEIL_DB - METER_FLOOR_DB)).clamp(0.0, 1.0)
}

const METER_BANDS: [(f32, f32, Color32); 3] = [
    (METER_FLOOR_DB, -12.0, GREEN),
    (-12.0, -3.0, YELLOW),
    (-3.0, METER_CEIL_DB, RED),
];

fn meter(ui: &mut egui::Ui, level_db: f32, hold_db: f32, size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, METER_BG);
    let inner = rect.shrink2(Vec2::new(2., 8.));
    let y_of = |db: f32| inner.max.y - inner.height() * db_to_frac(db);

    // Segmented fill: green to -12, yellow to -3, red above.
    for (lo, hi, color) in METER_BANDS {
        if level_db <= lo {
            continue;
        }
        let top = y_of(level_db.min(hi));
        let bottom = y_of(lo);
        p.rect_filled(
            Rect::from_min_max(Pos2::new(inner.min.x, top), Pos2::new(inner.max.x, bottom)),
            0.0,
            color,
        );
    }
    // Peak hold line.
    if hold_db > METER_FLOOR_DB {
        let y = y_of(hold_db);
        let c = if hold_db > -3.0 {
            RED
        } else if hold_db > -12.0 {
            YELLOW
        } else {
            GREEN
        };
        p.line_segment(
            [Pos2::new(inner.min.x, y), Pos2::new(inner.max.x, y)],
            Stroke::new(2.0, c),
        );
    }
    // 0 dBFS reference.
    let y0 = y_of(0.0);
    p.line_segment(
        [Pos2::new(rect.min.x, y0), Pos2::new(rect.max.x, y0)],
        Stroke::new(1.0, Color32::from_white_alpha(60)),
    );
}

fn scale(ui: &mut egui::Ui, size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    let inner = rect.shrink2(Vec2::new(0.0, 8.0));
    for db in [12, 6, 0, -6, -12, -18, -24, -36, -48, -60] {
        if size.y < 155. && !matches!(db, 12 | 0 | -12 | -36 | -60) {
            continue;
        }
        if size.y < 90. && !matches!(db, 12 | 0 | -60) {
            continue;
        }
        let y = inner.max.y - inner.height() * db_to_frac(db as f32);
        p.line_segment(
            [Pos2::new(rect.min.x, y), Pos2::new(rect.min.x + 4.0, y)],
            Stroke::new(1.0, DIM),
        );
        p.text(
            Pos2::new(rect.min.x + 6.0, y),
            Align2::LEFT_CENTER,
            format!("{db}"),
            FontId::monospace(9.0),
            DIM,
        );
    }
}

fn fader(ui: &mut egui::Ui, ch: &Arc<Channel>, size: Vec2) {
    let mut gain = ch.gain_db.load();
    ui.spacing_mut().slider_width = size.y;
    let slider = egui::Slider::new(&mut gain, GAIN_MIN..=GAIN_MAX)
        .vertical()
        .handle_shape(egui::style::HandleShape::Rect { aspect_ratio: 0.7 })
        .show_value(false)
        .step_by(0.5);
    let resp = ui.add_sized(size, slider);
    if resp.changed() {
        ch.gain_db.store(gain);
    }
    if resp.double_clicked() {
        ch.gain_db.store(0.0);
    }
    resp.on_hover_text("drag: gain, double-click: unity");
}

fn perf_panel(ui: &mut egui::Ui, gui: &mut Gui) {
    let rate = gui.shared.rate as f64;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if cfg!(target_os = "linux") {
                "RT callback cost vs quantum budget"
            } else {
                "Mixer processing time per block"
            })
            .strong(),
        );
        if ui.small_button("reset").clicked() {
            gui.client.reset = true;
        }
    });
    egui::Grid::new("perf")
        .striped(true)
        .min_col_width(60.0)
        .show(ui, |ui| {
            for h in [
                "stream",
                "calls",
                "avg µs",
                "max µs",
                "budget µs",
                "max % of budget",
                "frames",
                "under",
                "over",
            ] {
                ui.label(RichText::new(h).color(DIM).small());
            }
            ui.end_row();
            for s in &gui.strips {
                let p = s.ch.perf.snapshot();
                let budget_us = if p.frames_per_call == 0 {
                    0.0
                } else {
                    p.frames_per_call as f64 / rate * 1e6
                };
                let pct = if budget_us == 0.0 {
                    0.0
                } else {
                    100.0 * p.max_us / budget_us
                };
                let pct_color = if pct > 50.0 {
                    RED
                } else if pct > 20.0 {
                    YELLOW
                } else {
                    GREEN
                };
                ui.label(&s.ch.name);
                ui.label(RichText::new(p.calls.to_string()).monospace());
                ui.label(RichText::new(format!("{:.1}", p.avg_us)).monospace());
                ui.label(RichText::new(format!("{:.1}", p.max_us)).monospace());
                ui.label(RichText::new(format!("{budget_us:.0}")).monospace());
                ui.add(
                    egui::ProgressBar::new((pct / 100.0) as f32)
                        .desired_width(90.0)
                        .fill(pct_color)
                        .text(RichText::new(format!("{pct:.1}%")).monospace().small()),
                );
                ui.label(RichText::new(p.frames_per_call.to_string()).monospace());
                ui.label(
                    RichText::new(p.underruns.to_string())
                        .monospace()
                        .color(if p.underruns > 0 { RED } else { TEXT }),
                );
                ui.label(
                    RichText::new(p.overruns.to_string())
                        .monospace()
                        .color(if p.overruns > 0 { RED } else { TEXT }),
                );
                ui.end_row();
            }
        });
    let errs = gui
        .shared
        .errors
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    for e in errs.iter().rev().take(3) {
        ui.label(RichText::new(e).color(RED).small());
    }
}

pub fn run(
    shared: Arc<Shared>,
    client: crate::service::Client,
    config_path: std::path::PathBuf,
    session_path: std::path::PathBuf,
) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MixWire")
            .with_icon(crate::icon::window())
            .with_app_id("io.github.ejb1123.MixWire")
            .with_inner_size([1280.0, 760.0])
            .with_min_inner_size([900.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "MixWire",
        options,
        Box::new(|cc| {
            Ok(Box::new(Gui::new(
                shared,
                client,
                config_path,
                session_path,
                cc,
            )))
        }),
    )
    .map_err(|e| anyhow!("gui: {e}"))
}

fn settings(ctx: &egui::Context, gui: &mut Gui) {
    if gui.desktop_open {
        let mut open = true;
        egui::Window::new("Desktop").open(&mut open).default_width(420.).vscroll(true).show(ctx,|ui|{
            ui.strong("Background audio");
            ui.label("Closing this window keeps audio running. Launch MixWire again or use the tray to return.");
            let mut auto=crate::desktop::autostart();
            if ui.checkbox(&mut auto,"Start audio at login").changed(){
                gui.desktop_message=crate::desktop::set_autostart(auto).err().map(|e|e.to_string()).unwrap_or_default();
            }
            if !gui.desktop_message.is_empty(){ui.colored_label(RED,&gui.desktop_message);}
            ui.separator();
            ui.strong("Global shortcuts");
            let sh=&gui.shared;
            let mut keys=sh.shortcuts.load(Relaxed);
            if ui.checkbox(&mut keys,if cfg!(target_os="linux"){"Ask the desktop to assign shortcuts"}else{"Enable global shortcuts"}).changed(){sh.shortcuts.store(keys,Relaxed);}
            if cfg!(target_os="linux"){
                ui.weak("Toggle microphone mute, adjust hardware output volume and hold to talk. Your desktop chooses the final keys.");
            }else{
                ui.weak("Hold Ctrl + Alt and press M to mute microphones, ↑ or ↓ to adjust output gain, or Space to talk.");
            }
            ui.label(sh.shortcut_status.lock().unwrap().as_str());
            let mut muted=sh.mic_mute.load(Relaxed);
            if ui.checkbox(&mut muted,"Mute all hardware inputs").changed(){sh.mic_mute.store(muted,Relaxed);}
            let mut ptt=sh.ptt.load(Relaxed);
            if ui.checkbox(&mut ptt,"Push to talk on all hardware inputs").changed(){sh.ptt.store(ptt,Relaxed);}
            if ptt{ui.colored_label(YELLOW,"Hardware inputs stay silent until you hold Talk or send talk-start. Muted strips remain muted.");}
            ui.separator();
            if ui.button(RichText::new("Stop audio and quit").color(RED)).clicked(){
                gui.sync(true);
                match crate::service::control(crate::service::Action::Stop){Ok(())=>ctx.send_viewport_cmd(egui::ViewportCommand::Close),Err(e)=>gui.desktop_message=e.to_string()}
            }
        });
        gui.desktop_open = open;
    }
    let Some(id) = &gui.fx_panel else { return };
    let Some(ch) = gui
        .shared
        .all_channels()
        .into_iter()
        .find(|ch| &ch.node_name == id)
    else {
        gui.fx_panel = None;
        return;
    };
    let mut open = true;
    egui::Window::new(format!("Effects · {}", ch.name))
        .id(egui::Id::unique("rack"))
        .open(&mut open)
        .default_width(390.)
        .vscroll(true)
        .show(ctx, |ui| {
            let mut f = ch.fx.load();
            if ch.port.process {
                ui.weak("This channel also uses the microphone processing in your config.");
            }
            if f.enabled() {
                ui.colored_label(color(ch.port.kind), f.labels().join(" → "));
            } else {
                ui.weak("All effects bypassed");
            }
            ui.separator();
            ui.strong("Equalizer");
            ui.spacing_mut().slider_width = 172.;
            for (name, v) in [
                ("Low", &mut f.low),
                ("Mid", &mut f.mid),
                ("High", &mut f.high),
            ] {
                ui.add(egui::Slider::new(v, -12..=12).suffix(" dB").text(name));
            }
            ui.checkbox(&mut f.eq_last, "Apply EQ after compression");
            ui.separator();
            ui.strong("Dynamics");
            ui.weak("Set a threshold in dB. Zero turns that effect off.");
            for (name, v, min) in [
                ("Noise reduction", &mut f.noise, -80),
                ("Gate", &mut f.gate, -80),
                ("Compressor", &mut f.comp, -48),
                ("Limiter", &mut f.limit, -24),
            ] {
                ui.add(egui::Slider::new(v, min..=0).suffix(" dB").text(name));
            }
            if ui.button("Reset effects").clicked() {
                f = Default::default();
            }
            ch.fx.store(f);
        });
    if !open {
        gui.fx_panel = None;
    }
}

#[cfg(target_os = "linux")]
fn unity_device(ui: &mut egui::Ui, sh: &Shared, ch: &Channel, device: &NodeInfo) {
    if device.is_ours() || device.name.is_empty() || device.default_direction().is_none() {
        return;
    }
    let enabled = sh.unity.lock().unwrap().devices.contains(&device.name);
    ui.horizontal_wrapped(|ui|{
        if enabled{
            ui.strong("Unity gain");
            if let Some(text)=sh.unity_status.lock().unwrap().get(&ch.node_name){
                ui.colored_label(if text.starts_with("0 dB"){GREEN}else{YELLOW},text);
            }
            if ui.button("Turn off").clicked(){sh.unity.lock().unwrap().devices.remove(&device.name);}
        }else{
            ui.menu_button("Unity gain…",|ui|{
                ui.set_width(295.);
                ui.strong(device.label());
                ui.label("Hold this device and its MixWire streams at 100% (0 dB). This also affects other apps using this device. System mute still works.");
                ui.colored_label(YELLOW,if ch.port.kind.input(){"Input sensitivity may increase. Check your recording level."}else{"Volume may jump. Lower your headphones or speakers first."});
                if ui.button("Enable for this device").clicked(){
                    sh.unity.lock().unwrap().devices.insert(device.name.clone());
                    ui.close();
                }
            });
        }
    });
}

#[cfg(target_os = "linux")]
fn desktop_fader(ui: &mut egui::Ui, sh: &Shared, default: Option<&String>) {
    let channels = sh.all_channels();
    let selected = sh.unity.lock().unwrap().desktop.clone();
    let bus = channels
        .iter()
        .find(|c| c.port.kind == Kind::PlaybackBus && Some(&c.node_name) == default);
    let master = selected
        .as_ref()
        .and_then(|(_, out)| channels.iter().find(|c| &c.node_name == out));
    ui.horizontal_wrapped(|ui| {
        ui.strong("Desktop volume");
        egui::ComboBox::from_id_salt("desktop-fader")
            .width(196.)
            .selected_text(
                master
                    .map(|ch| ch.name.as_str())
                    .unwrap_or(if selected.is_some() {
                        "Output unavailable"
                    } else {
                        "System control"
                    }),
            )
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(selected.is_none(), "System control")
                    .clicked()
                {
                    sh.unity.lock().unwrap().desktop = None;
                }
                if let Some(bus) = bus {
                    for out in channels.iter().filter(|c| c.port.kind == Kind::Speakers) {
                        let pair = (bus.node_name.clone(), out.node_name.clone());
                        if ui
                            .selectable_label(selected.as_ref() == Some(&pair), &out.name)
                            .clicked()
                        {
                            sh.unity.lock().unwrap().desktop = Some(pair);
                        }
                    }
                }
            });
        if let Some((name, _)) = &selected {
            if default != Some(name) {
                ui.colored_label(YELLOW, "Paused · desktop output changed");
            } else if let Some(status) = sh.unity_status.lock().unwrap().get("desktop") {
                ui.label(status);
            }
        } else if bus.is_none() {
            ui.weak("Select a MixWire desktop output to link a fader.");
        }
    });
    if bus.is_some() {
        ui.weak("Link the desktop slider and mute to a hardware output. This affects its entire mix and removes desktop attenuation from other sends on this bus.");
    }
    let saved = sh.unity.lock().unwrap().devices.clone();
    if !saved.is_empty() {
        ui.collapsing(format!("Unity gain devices ({})", saved.len()), |ui| {
            for id in saved {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Turn off").clicked() {
                        sh.unity.lock().unwrap().devices.remove(&id);
                    }
                    ui.label(&id);
                });
            }
        });
    }
}
