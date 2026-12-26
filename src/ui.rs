//! Terminal UI: meters, gain control, and the live performance panel.

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Gauge, Paragraph, Row, Table};
use ratatui::Frame;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use crate::dsp::lin_to_db;
use crate::perf::{self, CpuSampler};
use crate::shared::{Channel, Shared};

const METER_FLOOR_DB: f32 = -60.0;
/// Meter fall-back speed in dB per second.
const DECAY_DB_PER_S: f32 = 24.0;
const FRAME_MS: u64 = 33;

struct Strip {
    ch: Arc<Channel>,
    level_db: f32,
    hold_db: f32,
    hold_age: u32,
}

pub struct App {
    shared: Arc<Shared>,
    strips: Vec<Strip>,
    selected: usize,
    cpu: CpuSampler,
    rt_summary: String,
    tick: u64,
}

impl App {
    pub fn new(shared: Arc<Shared>) -> Self {
        let strips = shared
            .all_channels()
            .into_iter()
            .map(|ch| Strip { ch, level_db: METER_FLOOR_DB, hold_db: METER_FLOOR_DB, hold_age: 0 })
            .collect();
        Self {
            shared,
            strips,
            selected: 0,
            cpu: CpuSampler::new(),
            rt_summary: String::new(),
            tick: 0,
        }
    }

    fn update_meters(&mut self) {
        let decay = DECAY_DB_PER_S * FRAME_MS as f32 / 1000.0;
        for s in &mut self.strips {
            let peak_db = lin_to_db(s.ch.peak.swap(0.0)).max(METER_FLOOR_DB);
            s.level_db = (s.level_db - decay).max(peak_db);
            if peak_db >= s.hold_db || s.hold_age > 45 {
                s.hold_db = peak_db;
                s.hold_age = 0;
            } else {
                s.hold_age += 1;
            }
        }
        if self.tick.is_multiple_of(30) {
            self.rt_summary = perf::rt_summary();
            self.cpu.sample();
        }
        self.tick += 1;
    }

    /// Returns false when the user asked to quit.
    fn handle_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        let step = if mods.contains(KeyModifiers::SHIFT) { 6.0 } else { 1.0 };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return false,
            _ if self.strips.is_empty() => return true,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.checked_sub(1).unwrap_or(self.strips.len() - 1)
            }
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1) % self.strips.len(),
            KeyCode::Left | KeyCode::Char('h') => self.adjust_gain(-step),
            KeyCode::Right | KeyCode::Char('l') => self.adjust_gain(step),
            KeyCode::Char('0') => self.strips[self.selected].ch.gain_db.store(0.0),
            KeyCode::Char('m') => {
                let m = &self.strips[self.selected].ch.muted;
                m.store(!m.load(Relaxed), Relaxed);
            }
            KeyCode::Char('r') => self.shared.reset_perf(),
            _ => {}
        }
        true
    }

    fn adjust_gain(&mut self, delta: f32) {
        let g = &self.strips[self.selected].ch.gain_db;
        g.store((g.load() + delta).clamp(-60.0, 12.0));
    }
}

pub fn run(shared: Arc<Shared>) -> Result<()> {
    let mut terminal = ratatui::init();
    let mut app = App::new(shared);
    let result = (|| -> Result<()> {
        loop {
            app.update_meters();
            terminal.draw(|f| draw(f, &app))?;
            if event::poll(Duration::from_millis(FRAME_MS))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind == KeyEventKind::Press && !app.handle_key(k.code, k.modifiers) {
                        return Ok(());
                    }
                }
            }
        }
    })();
    ratatui::restore();
    result
}

fn draw(f: &mut Frame, app: &App) {
    let n = app.strips.len() as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(n + 2),
            Constraint::Length(n + 3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(f.area());

    draw_header(f, chunks[0], app);
    draw_strips(f, chunks[1], app);
    draw_perf(f, chunks[2], app);
    draw_errors(f, chunks[3], app);
    f.render_widget(
        Paragraph::new(" ↑/↓ select  ←/→ gain ±1 dB (shift ±6)  0 unity  m mute  r reset perf  q quit")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[4],
    );
}

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let gate = if app.shared.gate_open.load(Relaxed) { ("GATE OPEN", Color::Green) } else { ("gate closed", Color::DarkGray) };
    let gr = app.shared.gain_reduction_db.swap(0.0);
    let mlock = if app.shared.mlocked.load(Relaxed) { ("mlock ✓", Color::Green) } else { ("mlock ✗", Color::Red) };
    let rt_color = if app.rt_summary.contains("NO RT") { Color::Red } else { Color::Green };
    let line = Line::from(vec![
        Span::styled(" voicemeter ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(format!("{} Hz │ ", app.shared.rate)),
        Span::styled(gate.0, Style::default().fg(gate.1)),
        Span::raw(format!(" │ GR {gr:>4.1} dB │ ")),
        Span::styled(app.rt_summary.as_str(), Style::default().fg(rt_color)),
        Span::raw(" │ "),
        Span::styled(mlock.0, Style::default().fg(mlock.1)),
        Span::raw(format!(" │ CPU {:>4.1}%", app.cpu.percent)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn draw_strips(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default().borders(Borders::ALL).title(" channels (peak dBFS, pre-fader) ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(vec![Constraint::Length(1); app.strips.len()])
        .split(inner);

    for (i, (s, row)) in app.strips.iter().zip(rows.iter()).enumerate() {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(12),
                Constraint::Min(20),
                Constraint::Length(11),
                Constraint::Length(12),
            ])
            .split(*row);

        let selected = i == app.selected;
        let name_style = if selected {
            Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        f.render_widget(Paragraph::new(format!("{} {}", if selected { "▶" } else { " " }, s.ch.name)).style(name_style), cols[0]);

        let ratio = ((s.level_db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0) as f64;
        let color = if s.level_db > -3.0 {
            Color::Red
        } else if s.level_db > -12.0 {
            Color::Yellow
        } else {
            Color::Green
        };
        f.render_widget(
            Gauge::default()
                .ratio(ratio)
                .gauge_style(Style::default().fg(color).bg(Color::Black))
                .label(format!("{:>6.1}  hold {:>6.1}", s.level_db, s.hold_db))
                .use_unicode(true),
            cols[1],
        );

        let muted = s.ch.muted.load(Relaxed);
        let gain = s.ch.gain_db.load();
        let gain_text = if muted { "  MUTED  ".to_string() } else { format!("{gain:>+6.1} dB") };
        let gain_style = if muted { Style::default().fg(Color::Red) } else { Style::default() };
        f.render_widget(Paragraph::new(gain_text).style(gain_style), cols[2]);
        f.render_widget(
            Paragraph::new(s.ch.state()).style(Style::default().fg(Color::DarkGray)),
            cols[3],
        );
    }
}

fn draw_perf(f: &mut Frame, area: Rect, app: &App) {
    let rate = app.shared.rate as f64;
    let header = Row::new(["stream", "calls", "avg µs", "max µs", "budget µs", "max %", "frames", "under", "over"])
        .style(Style::default().add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = app
        .strips
        .iter()
        .map(|s| {
            let p = s.ch.perf.snapshot();
            let budget_us = if p.frames_per_call == 0 { 0.0 } else { p.frames_per_call as f64 / rate * 1e6 };
            let pct = if budget_us == 0.0 { 0.0 } else { 100.0 * p.max_us / budget_us };
            let pct_style = if pct > 50.0 {
                Style::default().fg(Color::Red)
            } else if pct > 20.0 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::Green)
            };
            let xrun_style = |n: u64| if n > 0 { Style::default().fg(Color::Red) } else { Style::default() };
            Row::new(vec![
                Cell::from(s.ch.name.clone()),
                Cell::from(p.calls.to_string()),
                Cell::from(format!("{:.1}", p.avg_us)),
                Cell::from(format!("{:.1}", p.max_us)),
                Cell::from(format!("{budget_us:.0}")),
                Cell::from(format!("{pct:.1}")).style(pct_style),
                Cell::from(p.frames_per_call.to_string()),
                Cell::from(p.underruns.to_string()).style(xrun_style(p.underruns)),
                Cell::from(p.overruns.to_string()).style(xrun_style(p.overruns)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(10),
        Constraint::Length(9),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(10),
        Constraint::Length(7),
        Constraint::Length(7),
        Constraint::Length(7),
        Constraint::Length(7),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .block(Block::default().borders(Borders::ALL).title(" RT callback cost vs quantum budget "));
    f.render_widget(table, area);
}

fn draw_errors(f: &mut Frame, area: Rect, app: &App) {
    let errs = app.shared.errors.lock().map(|v| v.clone()).unwrap_or_default();
    if errs.is_empty() {
        return;
    }
    let text: Vec<Line> = errs.iter().rev().take(area.height as usize).map(|e| Line::from(e.as_str())).collect();
    f.render_widget(Paragraph::new(text).style(Style::default().fg(Color::Red)), area);
}
