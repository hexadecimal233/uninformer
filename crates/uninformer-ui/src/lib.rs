//! GPUI shell for Unix Informer. The main window is the live process list;
//! System Monitor and process details are independent non-modal windows.

use async_channel::Receiver as AsyncReceiver;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::*;

use uninformer_model::{
    CapabilitySet, FieldState, ProcessKey, ProcessRecord, ProcessTable, format_bytes, format_rate,
    format_uptime,
};
use uninformer_sampler::{SamplerHandle, Stores, Tick};
use uninformer_tray::{TrayCommand, TrayHandle};

const ROW_HEIGHT: f32 = 20.0;
const HEADER_HEIGHT: f32 = 22.0;

pub fn run(handle: SamplerHandle) -> anyhow::Result<()> {
    let handle = Arc::new(handle);
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        cx.set_window_appearance(Some(WindowAppearance::Dark));
        Theme::change(ThemeMode::Dark, None, cx);

        let stores = handle.stores.clone();
        let tick_rx = handle.subscribe();
        let (tray, tray_rx) = match TrayHandle::install() {
            Some((tray, receiver)) => (Some(tray), Some(receiver)),
            None => (None, None),
        };

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(90.0), px(90.0)),
                size(px(1120.0), px(720.0)),
            ))),
            window_min_size: Some(size(px(820.0), px(460.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Unix Informer".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let sampler = handle.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| Shell::new(stores, tick_rx, tray, tray_rx, sampler, window, cx))
        })
        .expect("open Unix Informer main window");
    });
    Ok(())
}

struct Shell {
    _sampler: Arc<SamplerHandle>,
    stores: Arc<Stores>,
    tick_rx: Receiver<Tick>,
    tray: Option<TrayHandle>,
    tray_rx: Option<AsyncReceiver<TrayCommand>>,
    input: Entity<InputState>,
    view: ProcessTableDelegate,
    selected: Option<ProcessKey>,
    last_click: Option<(ProcessKey, Instant)>,
    focus_handle: FocusHandle,
    _input_sub: Subscription,
    paused: bool,
    last_process_generation: u64,
    last_system_generation: u64,
    detail_windows: HashMap<ProcessKey, AnyWindowHandle>,
    monitor_window: Option<AnyWindowHandle>,
    _task: Task<()>,
}

impl Shell {
    fn new(
        stores: Arc<Stores>,
        tick_rx: Receiver<Tick>,
        tray: Option<TrayHandle>,
        tray_rx: Option<AsyncReceiver<TrayCommand>>,
        sampler: Arc<SamplerHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let process_table = stores.processes.load_full();
        let view = ProcessTableDelegate::new((*process_table).clone(), stores.caps.load_full());
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter by name, PID, user, state…"));
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let input_sub = cx.subscribe(&input, |this: &mut Self, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = this.input.read(cx).value().to_string();
                this.view.set_filter(query);
                cx.notify();
            }
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                if this.update(&mut *cx, |this, cx| this.poll(cx)).is_err() {
                    break;
                }
                let _ = cx.update(|window, cx| {
                    window.refresh();
                    let clear = window.draw(cx);
                    clear.clear(cx);
                });
            }
        });

        Self {
            _sampler: sampler,
            stores,
            tick_rx,
            tray,
            tray_rx,
            input,
            view,
            selected: None,
            last_click: None,
            focus_handle,
            _input_sub: input_sub,
            paused: false,
            last_process_generation: 0,
            last_system_generation: 0,
            detail_windows: HashMap::new(),
            monitor_window: None,
            _task: task,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut dirty = false;
        while self.tick_rx.try_recv().is_ok() {
            dirty = true;
        }

        let process_table = self.stores.processes.load_full();
        if process_table.generation != self.last_process_generation {
            self.last_process_generation = process_table.generation;
            if !self.paused {
                let caps = self.stores.caps.load_full();
                self.view.set_table((*process_table).clone(), caps);
                if self.selected.is_none() {
                    self.selected = self.view.key_at(0);
                }
                dirty = true;
            }
        }

        let system = self.stores.system.load_full();
        if system.generation != self.last_system_generation {
            self.last_system_generation = system.generation;
            dirty = true;
        }
        let history = self.stores.history.load_full();
        if let Some(tray) = self.tray.as_mut() {
            tray.set_paused(self.paused);
            tray.update(system.sample.cpu_percent, &history.cpu);
        }

        let commands: Vec<TrayCommand> = self
            .tray_rx
            .as_ref()
            .map(|receiver| {
                let mut commands = Vec::new();
                while let Ok(command) = receiver.try_recv() {
                    commands.push(command);
                }
                commands
            })
            .unwrap_or_default();
        for command in commands {
            match command {
                TrayCommand::OpenMain => cx.activate(true),
                TrayCommand::OpenMonitor => self.open_monitor(cx),
                TrayCommand::TogglePause => self.toggle_pause(cx),
                TrayCommand::Quit => cx.quit(),
            }
        }

        if dirty {
            cx.notify();
        }
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        if let Some(tray) = self.tray.as_mut() {
            tray.set_paused(self.paused);
        }
        cx.notify();
    }

    fn open_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.monitor_window {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let stores = self.stores.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(160.0), px(120.0)),
                size(px(960.0), px(600.0)),
            ))),
            window_min_size: Some(size(px(760.0), px(480.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("System Monitor".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| MonitorView::new(stores, window, cx))
        }) {
            Ok((handle, _)) => self.monitor_window = Some(handle),
            Err(error) => eprintln!("uninformer: open monitor failed: {error}"),
        }
    }

    fn open_details(&mut self, key: ProcessKey, cx: &mut Context<Self>) {
        if let Some(handle) = self.detail_windows.get(&key).copied() {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let stores = self.stores.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(180.0), px(140.0)),
                size(px(980.0), px(700.0)),
            ))),
            window_min_size: Some(size(px(720.0), px(520.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Process details".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| DetailsView::new(key, stores, window, cx))
        }) {
            Ok((handle, _)) => {
                self.detail_windows.insert(key, handle);
            }
            Err(error) => eprintln!("uninformer: open details failed: {error}"),
        }
    }

    fn toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let caps = self.stores.caps.load_full();
        let paused = self.paused;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(32.0))
            .px_2()
            .border_b_1()
            .border_color(cx.theme().colors.border)
            .child(
                Button::new("refresh")
                    .label("Refresh")
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.poll(cx))),
            )
            .child(
                Button::new("pause")
                    .label(if paused { "Resume" } else { "Pause" })
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
            .child(
                Button::new("monitor")
                    .label("System Monitor")
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.open_monitor(cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child(format!("helper: {}", caps.helper_label())),
            )
            .child(Input::new(&self.input).small().w(px(250.0)))
            .into_any_element()
    }

    fn tab_strip(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_end()
            .gap_4()
            .h(px(26.0))
            .px_3()
            .border_b_1()
            .border_color(cx.theme().colors.border)
            .child(
                div()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(cx.theme().colors.foreground)
                    .border_b_2()
                    .border_color(cx.theme().colors.accent)
                    .child("Processes"),
            )
            .into_any_element()
    }

    fn status_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let system = self.stores.system.load_full();
        let table = self.stores.processes.load_full();
        let caps = self.stores.caps.load_full();
        let sample = &system.sample;
        let mem_percent = if sample.mem_total > 0 {
            sample.mem_used as f64 / sample.mem_total as f64 * 100.0
        } else {
            0.0
        };
        let items = [
            format!("CPU {:.1}%", sample.cpu_percent),
            format!("Mem {:.1}%", mem_percent),
            format!("{} procs", table.process_count()),
            format!("{} threads", table.thread_count()),
            format!("load {:.2}", sample.load1),
            format!("uptime {}", format_uptime(sample.uptime_secs)),
        ];
        let left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .flex_1()
            .overflow_hidden()
            .children(
                items
                    .into_iter()
                    .map(|item| div().flex_shrink_0().child(item)),
            );
        let right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .child(div().child(if self.paused { "PAUSED" } else { "LIVE" }))
            .child(div().child(caps.helper_label()));
        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(22.0))
            .flex_shrink_0()
            .px_2()
            .border_t_1()
            .border_color(cx.theme().colors.border)
            .text_size(px(10.0))
            .text_color(cx.theme().colors.muted_foreground)
            .child(left)
            .child(right)
            .into_any_element()
    }
}

impl Shell {
    fn process_table(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.view.visible.len();
        let rows = uniform_list(
            "process-rows",
            count,
            cx.processor(
                |this: &mut Shell, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .map(|row_ix| this.render_process_row(row_ix, cx))
                        .collect::<Vec<_>>()
                },
            ),
        )
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .into_any_element();
        let empty = div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.0))
            .text_color(cx.theme().colors.muted_foreground)
            .child(if self.view.filter_lower.is_empty() {
                "Waiting for the first process sample…"
            } else {
                "No processes match the filter"
            })
            .into_any_element();
        div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.process_header(cx))
            .child(
                div()
                    .id("process-body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(if count == 0 { empty } else { rows }),
            )
            .into_any_element()
    }

    fn process_header(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let columns: [(&'static str, f32, bool, usize); 8] = [
            ("Name", 330.0, false, 0),
            ("PID", 64.0, true, 1),
            ("CPU %", 72.0, true, 2),
            ("Memory", 94.0, true, 3),
            ("Threads", 68.0, true, 4),
            ("User", 120.0, false, 5),
            ("State", 86.0, false, 6),
            ("Signature", 110.0, false, 7),
        ];
        let mut row = div()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(10.0))
            .text_color(theme.muted_foreground);
        for (label, width, right, col) in columns {
            let active = match (col, self.view.sort) {
                (0, SortColumn::Name)
                | (1, SortColumn::Pid)
                | (2, SortColumn::Cpu)
                | (3, SortColumn::Memory)
                | (4, SortColumn::Threads)
                | (5, SortColumn::User)
                | (6, SortColumn::State)
                | (7, SortColumn::Signature) => true,
                _ => false,
            };
            let text = if active {
                format!("{label} {}", if self.view.sort_desc { "▼" } else { "▲" })
            } else {
                label.to_string()
            };
            let mut cell = div()
                .id(("process-header", col))
                .w(px(width))
                .h_full()
                .flex()
                .items_center()
                .px(px(4.0))
                .text_size(px(10.0))
                .text_color(theme.muted_foreground)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.view.set_sort(col);
                    cx.notify();
                }))
                .child(text);
            if right {
                cell = cell.justify_end();
            }
            row = row.child(cell);
        }
        row.into_any_element()
    }

    fn render_process_row(&mut self, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(visible) = self.view.visible.get(row_ix).cloned() else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let Some(record) = self.view.table.rows.get(visible.row) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let theme = cx.theme().colors;
        let key = record.key;
        let selected = self.selected == Some(key);
        let mut row = div()
            .id(("process-row", row_ix))
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(11.0))
            .text_color(theme.foreground)
            .when(selected, |this| this.bg(theme.table_active))
            .when(!selected && row_ix % 2 == 1, |this| {
                this.bg(theme.table_even)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.on_row_click(key, cx);
            }));

        let mut name = div()
            .w(px(330.0))
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .pl(px(visible.depth as f32 * 12.0 + 4.0))
            .pr(px(4.0))
            .overflow_hidden();
        if visible.has_children {
            name = name.child(
                div()
                    .id(("process-toggle", row_ix))
                    .w(px(14.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.0))
                    .text_color(theme.muted_foreground)
                    .child(if self.view.collapsed.contains(&key) {
                        "▶"
                    } else {
                        "▼"
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.view.toggle(row_ix);
                        cx.notify();
                    })),
            );
        } else {
            name = name.child(div().w(px(14.0)));
        }
        name = name.child(
            div()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(theme.foreground)
                .child(record.name.clone()),
        );
        if let FieldState::Value(arch) = &record.arch {
            if arch.translated {
                name = name.child(
                    div()
                        .text_size(px(9.0))
                        .text_color(theme.warning)
                        .child(format!("{} ⤳", arch.label)),
                );
            }
        }
        row = row.child(name);
        row = row.child(row_cell(
            64.0,
            record.key.pid.to_string(),
            true,
            theme.foreground,
        ));
        row = row.child(row_cell(72.0, record.cpu_label(), true, theme.foreground));
        row = row.child(row_cell(
            94.0,
            format_bytes(record.memory_bytes),
            true,
            theme.foreground,
        ));
        row = row.child(row_cell(
            68.0,
            record.threads.to_string(),
            true,
            theme.foreground,
        ));
        row = row.child(row_cell(
            120.0,
            record.user.clone(),
            false,
            theme.foreground,
        ));
        row = row.child(row_cell(
            86.0,
            record.state.label().to_string(),
            false,
            theme.foreground,
        ));
        match &record.signature {
            FieldState::Value(signature) => {
                let label = if signature.signed {
                    signature
                        .identifier
                        .as_deref()
                        .map(|identifier| {
                            let short: String = identifier.chars().take(12).collect();
                            if short.len() < identifier.len() {
                                format!("{short}…")
                            } else {
                                short
                            }
                        })
                        .unwrap_or_else(|| "signed".to_string())
                } else {
                    "unsigned".to_string()
                };
                row = row.child(row_cell(110.0, label, false, theme.foreground));
            }
            FieldState::Unavailable(reason) => {
                let reason = reason.clone();
                let cell = div()
                    .id(("signature-missing", row_ix))
                    .w(px(110.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(theme.muted_foreground)
                    .child("—")
                    .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx));
                row = row.child(cell);
            }
        }
        row.into_any_element()
    }

    fn on_row_click(&mut self, key: ProcessKey, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some((last_key, last_at)) = self.last_click {
            if last_key == key && now.duration_since(last_at) <= Duration::from_millis(450) {
                self.last_click = None;
                self.selected = Some(key);
                self.open_details(key, cx);
                return;
            }
        }
        self.selected = Some(key);
        self.last_click = Some((key, now));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" | "down" => {
                let current = self
                    .selected
                    .and_then(|key| {
                        self.view
                            .visible
                            .iter()
                            .position(|visible| self.view.table.rows[visible.row].key == key)
                    })
                    .unwrap_or(0);
                let next = if event.keystroke.key == "up" {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(self.view.visible.len().saturating_sub(1))
                };
                if let Some(key) = self.view.key_at(next) {
                    self.selected = Some(key);
                    cx.notify();
                }
            }
            "enter" => {
                if let Some(key) = self.selected {
                    self.open_details(key, cx);
                }
            }
            "space" => self.toggle_pause(cx),
            _ => {}
        }
    }
}

fn row_cell(width: f32, text: String, right: bool, color: Hsla) -> AnyElement {
    let mut cell = div()
        .w(px(width))
        .h_full()
        .flex()
        .items_center()
        .px(px(4.0))
        .overflow_hidden()
        .text_size(px(11.0))
        .text_color(color)
        .child(text);
    if right {
        cell = cell.justify_end();
    }
    cell.into_any_element()
}

impl Focusable for Shell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tab_strip(cx);
        let toolbar = self.toolbar(cx);
        let status = self.status_bar(cx);
        let table = self.process_table(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .bg(cx.theme().colors.background)
            .text_color(cx.theme().colors.foreground)
            .child(toolbar)
            .child(tabs)
            .child(table)
            .child(status)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortColumn {
    Name,
    Pid,
    Cpu,
    Memory,
    Threads,
    User,
    State,
    Signature,
}

#[derive(Clone, Debug)]
struct VisibleRow {
    row: usize,
    depth: usize,
    has_children: bool,
}

pub struct ProcessTableDelegate {
    table: ProcessTable,
    filter: String,
    filter_lower: String,
    visible: Vec<VisibleRow>,
    collapsed: HashSet<ProcessKey>,
    sort: SortColumn,
    sort_desc: bool,
    caps: Arc<CapabilitySet>,
}

impl ProcessTableDelegate {
    fn new(table: ProcessTable, caps: Arc<CapabilitySet>) -> Self {
        let mut delegate = Self {
            table,
            filter: String::new(),
            filter_lower: String::new(),
            visible: Vec::new(),
            collapsed: HashSet::new(),
            sort: SortColumn::Cpu,
            sort_desc: true,
            caps,
        };
        delegate.rebuild();
        delegate
    }

    fn set_table(&mut self, table: ProcessTable, caps: Arc<CapabilitySet>) {
        let existing: HashSet<ProcessKey> = self.table.rows.iter().map(|row| row.key).collect();
        let current: HashSet<ProcessKey> = table.rows.iter().map(|row| row.key).collect();
        self.collapsed
            .retain(|key| existing.contains(key) && current.contains(key));
        self.table = table;
        self.caps = caps;
        self.rebuild();
    }

    fn set_sort(&mut self, col_ix: usize) {
        let next = match col_ix {
            0 => SortColumn::Name,
            1 => SortColumn::Pid,
            2 => SortColumn::Cpu,
            3 => SortColumn::Memory,
            4 => SortColumn::Threads,
            5 => SortColumn::User,
            6 => SortColumn::State,
            _ => SortColumn::Signature,
        };
        if self.sort == next {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort = next;
            self.sort_desc = matches!(
                next,
                SortColumn::Cpu | SortColumn::Memory | SortColumn::Threads
            );
        }
        self.rebuild();
    }

    fn set_filter(&mut self, filter: String) {
        self.filter_lower = filter.to_lowercase();
        self.filter = filter;
        self.rebuild();
    }

    fn key_at(&self, row: usize) -> Option<ProcessKey> {
        self.visible
            .get(row)
            .and_then(|visible| self.table.rows.get(visible.row))
            .map(|record| record.key)
    }

    fn record_at(&self, row: usize) -> Option<&ProcessRecord> {
        self.visible
            .get(row)
            .and_then(|visible| self.table.rows.get(visible.row))
    }

    fn toggle(&mut self, row: usize) {
        let Some(key) = self.key_at(row) else { return };
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.rebuild();
    }

    fn matches_filter(&self, record: &ProcessRecord) -> bool {
        if self.filter_lower.is_empty() {
            return true;
        }
        let haystack = format!(
            "{} {} {} {} {} {}",
            record.name.to_lowercase(),
            record.key.pid,
            record.user.to_lowercase(),
            record.state.label().to_lowercase(),
            record
                .exe
                .value()
                .map(|exe| exe.to_lowercase())
                .unwrap_or_default(),
            record
                .signature
                .value()
                .map(|signature| {
                    if signature.signed {
                        "signed".to_string()
                    } else {
                        "unsigned".to_string()
                    }
                })
                .unwrap_or_default()
        );
        self.filter_lower
            .split_whitespace()
            .all(|token| haystack.contains(token))
    }

    fn compare(&self, left: usize, right: usize) -> std::cmp::Ordering {
        let left = &self.table.rows[left];
        let right = &self.table.rows[right];
        let order = match self.sort {
            SortColumn::Name => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
            SortColumn::Pid => left.key.pid.cmp(&right.key.pid),
            SortColumn::Cpu => left.cpu_percent.total_cmp(&right.cpu_percent),
            SortColumn::Memory => left.memory_bytes.cmp(&right.memory_bytes),
            SortColumn::Threads => left.threads.cmp(&right.threads),
            SortColumn::User => left.user.to_lowercase().cmp(&right.user.to_lowercase()),
            SortColumn::State => left.state.label().cmp(right.state.label()),
            SortColumn::Signature => left
                .signature
                .value()
                .map(|signature| signature.signed)
                .cmp(&right.signature.value().map(|signature| signature.signed)),
        };
        if self.sort_desc {
            order.reverse()
        } else {
            order
        }
    }

    fn rebuild(&mut self) {
        let rows = &self.table.rows;
        let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            by_pid.insert(row.key.pid, index);
        }
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut roots = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            match by_pid
                .get(&row.ppid)
                .copied()
                .filter(|parent| *parent != index)
            {
                Some(parent) => children.entry(parent).or_default().push(index),
                None => roots.push(index),
            }
        }
        for values in children.values_mut() {
            values.sort_by(|left, right| self.compare(*left, *right));
        }
        roots.sort_by(|left, right| self.compare(*left, *right));

        let mut visible = Vec::new();
        if self.filter_lower.is_empty() {
            let mut stack: Vec<(usize, usize)> =
                roots.iter().rev().map(|index| (*index, 0)).collect();
            while let Some((index, depth)) = stack.pop() {
                let row = &rows[index];
                let child_count = children.get(&index).map_or(0, Vec::len);
                visible.push(VisibleRow {
                    row: index,
                    depth,
                    has_children: child_count > 0,
                });
                if child_count > 0 && !self.collapsed.contains(&row.key) {
                    let children = &children[&index];
                    for child in children.iter().rev() {
                        stack.push((*child, depth + 1));
                    }
                }
            }
        } else {
            let mut matches: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| self.matches_filter(row))
                .map(|(index, _)| index)
                .collect();
            matches.sort_by(|left, right| self.compare(*left, *right));
            visible.extend(matches.into_iter().map(|row| VisibleRow {
                row,
                depth: 0,
                has_children: false,
            }));
        }
        self.visible = visible;
    }

    fn empty_cell(reason: String, row_ix: usize, col_ix: usize, cx: &App) -> AnyElement {
        div()
            .w_full()
            .flex()
            .justify_end()
            .text_color(cx.theme().colors.muted_foreground)
            .child("—")
            .id(ElementId::Name(
                format!("unavailable-{row_ix}-{col_ix}").into(),
            ))
            .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            .into_any_element()
    }
}

impl TableDelegate for ProcessTableDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        8
    }

    fn rows_count(&self, _cx: &App) -> usize {
        let len = self.visible.len();
        len
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        match col_ix {
            0 => Column::new("name", "Name").width(px(330.0)).sortable(),
            1 => Column::new("pid", "PID")
                .width(px(64.0))
                .text_right()
                .sortable(),
            2 => Column::new("cpu", "CPU %")
                .width(px(72.0))
                .text_right()
                .sortable(),
            3 => Column::new("memory", "Memory")
                .width(px(94.0))
                .text_right()
                .sortable(),
            4 => Column::new("threads", "Threads")
                .width(px(68.0))
                .text_right()
                .sortable(),
            5 => Column::new("user", "User").width(px(120.0)).sortable(),
            6 => Column::new("state", "State").width(px(86.0)).sortable(),
            _ => Column::new("signature", "Signature")
                .width(px(110.0))
                .sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) {
        self.sort = match col_ix {
            0 => SortColumn::Name,
            1 => SortColumn::Pid,
            2 => SortColumn::Cpu,
            3 => SortColumn::Memory,
            4 => SortColumn::Threads,
            5 => SortColumn::User,
            6 => SortColumn::State,
            _ => SortColumn::Signature,
        };
        self.sort_desc = matches!(sort, ColumnSort::Descending);
        self.rebuild();
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        if row_ix == 0 {
            eprintln!("uninformer render_tr row0");
        }
        div().id(("process-row", row_ix))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(visible) = self.visible.get(row_ix) else {
            return div().into_any_element();
        };
        let Some(record) = self.table.rows.get(visible.row) else {
            return div().into_any_element();
        };
        let depth = visible.depth;
        let has_children = visible.has_children;
        let collapsed = self.collapsed.contains(&record.key);
        let theme = cx.theme().colors;
        let foreground = theme.foreground;
        let text = |value: String| {
            div()
                .w_full()
                .overflow_hidden()
                .text_size(px(11.0))
                .text_color(foreground)
                .child(value)
                .into_any_element()
        };

        match col_ix {
            0 => {
                let mut cell = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .pl(px(depth as f32 * 12.0))
                    .text_size(px(11.0))
                    .text_color(theme.foreground);
                if has_children {
                    let toggle = div()
                        .w(px(14.0))
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(9.0))
                        .text_color(theme.muted_foreground)
                        .child(if collapsed { "▶" } else { "▼" })
                        .id(("tree-toggle", row_ix))
                        .on_click(cx.listener(move |state, _: &ClickEvent, _window, cx| {
                            state.delegate_mut().toggle(row_ix);
                            state.refresh(cx);
                        }));
                    cell = cell.child(toggle);
                } else {
                    cell = cell.child(div().w(px(14.0)));
                }
                cell = cell.child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(record.name.clone()),
                );
                if let FieldState::Value(arch) = &record.arch {
                    if arch.translated {
                        cell = cell.child(
                            div()
                                .text_size(px(9.0))
                                .text_color(theme.warning)
                                .child(format!("{} ⤳", arch.label)),
                        );
                    }
                }
                cell.into_any_element()
            }
            1 => text(record.key.pid.to_string()),
            2 => text(record.cpu_label()),
            3 => text(format_bytes(record.memory_bytes)),
            4 => text(record.threads.to_string()),
            5 => text(record.user.clone()),
            6 => text(record.state.label().to_string()),
            _ => match &record.signature {
                FieldState::Value(signature) => {
                    let label = if signature.signed {
                        signature
                            .identifier
                            .as_deref()
                            .map(|id| {
                                if id.len() > 12 {
                                    format!("{}…", &id[..12])
                                } else {
                                    id.to_string()
                                }
                            })
                            .unwrap_or_else(|| "signed".to_string())
                    } else {
                        "unsigned".to_string()
                    };
                    text(label)
                }
                FieldState::Unavailable(reason) => {
                    Self::empty_cell(reason.clone(), row_ix, col_ix, cx)
                }
            },
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _cx: &App) -> Option<SharedString> {
        let record = self.record_at(row_ix)?;
        let text = match col_ix {
            0 => record.name.clone(),
            1 => record.key.pid.to_string(),
            2 => record.cpu_label(),
            3 => format_bytes(record.memory_bytes),
            4 => record.threads.to_string(),
            5 => record.user.clone(),
            6 => record.state.label().to_string(),
            _ => match &record.signature {
                FieldState::Value(signature) => {
                    if signature.signed {
                        "signed".to_string()
                    } else {
                        "unsigned".to_string()
                    }
                }
                FieldState::Unavailable(_) => "unavailable".to_string(),
            },
        };
        Some(text.into())
    }
}

struct MonitorView {
    stores: Arc<Stores>,
    _task: Task<()>,
}

impl MonitorView {
    fn new(stores: Arc<Stores>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this.update(&mut *cx, |_this, cx| cx.notify()).is_err() {
                    break;
                }
                let _ = cx.update(|window, cx| {
                    window.refresh();
                    let clear = window.draw(cx);
                    clear.clear(cx);
                });
            }
        });
        Self {
            stores,
            _task: task,
        }
    }
}

impl Render for MonitorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let system = self.stores.system.load_full();
        let history = self.stores.history.load_full();
        let sample = &system.sample;
        let cpu = history.cpu.clone();
        let mem = history.mem.clone();
        let disk_read = history.disk_read.clone();
        let disk_write = history.disk_write.clone();
        let net_rx = history.net_rx.clone();
        let net_tx = history.net_tx.clone();
        let theme = cx.theme().colors;

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(42.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_size(px(14.0)).child("System Monitor"))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "CPU {:.1}% · Mem {:.1}% · {}",
                        sample.cpu_percent,
                        if sample.mem_total > 0 {
                            sample.mem_used as f32 / sample.mem_total as f32 * 100.0
                        } else {
                            0.0
                        },
                        sample.cpu_brand
                    )),
            );

        let body = div()
            .flex_1()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(chart_card(
                        "CPU",
                        format!(
                            "{:.1}% · {} cores",
                            sample.cpu_percent,
                            sample.per_core.len()
                        ),
                        vec![cpu],
                        vec![theme.success],
                        cx,
                    ))
                    .child(chart_card(
                        "Memory",
                        format!(
                            "{} / {}",
                            format_bytes(sample.mem_used),
                            format_bytes(sample.mem_total)
                        ),
                        vec![mem],
                        vec![theme.info],
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(chart_card(
                        "Disk",
                        format!(
                            "R {} · W {}",
                            format_rate(sample.disk_read_bps),
                            format_rate(sample.disk_write_bps)
                        ),
                        vec![disk_read, disk_write],
                        vec![theme.warning, theme.danger],
                        cx,
                    ))
                    .child(chart_card(
                        "Network",
                        format!(
                            "↓ {} · ↑ {}",
                            format_rate(sample.net_rx_bps),
                            format_rate(sample.net_tx_bps)
                        ),
                        vec![net_rx, net_tx],
                        vec![theme.success, theme.info],
                        cx,
                    )),
            );

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .h(px(24.0))
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(10.0))
            .text_color(theme.muted_foreground)
            .child(format!(
                "GPU {}",
                sample
                    .gpu_percent
                    .map(|value| format!("{value:.0}%"))
                    .unwrap_or_else(|| "—".to_string())
            ))
            .child(format!(
                "Battery {}",
                sample
                    .battery_percent
                    .map(|value| format!("{value}%"))
                    .unwrap_or_else(|| "—".to_string())
            ))
            .child(div().flex_1())
            .child(if sample.cpu_brand.is_empty() {
                "live".to_string()
            } else {
                format!("live · {}", sample.cpu_brand)
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(body)
            .child(footer)
    }
}

fn chart_card(
    title: &str,
    detail: String,
    series: Vec<Vec<f32>>,
    colors: Vec<Hsla>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme().colors;
    div()
        .flex_1()
        .min_w(px(260.0))
        .h(px(150.0))
        .p_2()
        .border_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().text_size(px(11.0)).child(title.to_string()))
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(theme.muted_foreground)
                        .child(detail),
                ),
        )
        .child(
            canvas(
                move |bounds, _window, _cx| (bounds, series, colors),
                move |_outer_bounds, (bounds, series, colors), window, _cx| {
                    let width = bounds.size.width.as_f32().max(1.0);
                    let height = bounds.size.height.as_f32().max(1.0);
                    let left = bounds.origin.x.as_f32();
                    let top = bounds.origin.y.as_f32();
                    for (series_index, values) in series.iter().enumerate() {
                        if values.len() < 2 {
                            continue;
                        }
                        let max = values.iter().copied().fold(1.0f32, f32::max).max(1.0);
                        let color = colors
                            .get(series_index)
                            .copied()
                            .unwrap_or_else(|| colors[0]);
                        let mut path = PathBuilder::stroke(px(1.0));
                        let mut started = false;
                        for (index, value) in values.iter().enumerate() {
                            let x = left + index as f32 / (values.len() - 1) as f32 * width;
                            let y =
                                top + height - (value.clamp(0.0, max) / max) * (height - 4.0) - 2.0;
                            if !started {
                                path.move_to(point(px(x), px(y)));
                                started = true;
                            } else {
                                path.line_to(point(px(x), px(y)));
                            }
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                    }
                },
            )
            .w_full()
            .h_full(),
        )
        .into_any_element()
}

struct DetailsView {
    key: ProcessKey,
    stores: Arc<Stores>,
    tab: usize,
    _task: Task<()>,
}

impl DetailsView {
    fn new(
        key: ProcessKey,
        stores: Arc<Stores>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this.update(&mut *cx, |_this, cx| cx.notify()).is_err() {
                    break;
                }
                let _ = cx.update(|window, cx| {
                    window.refresh();
                    let clear = window.draw(cx);
                    clear.clear(cx);
                });
            }
        });
        Self {
            key,
            stores,
            tab: 0,
            _task: task,
        }
    }
}

impl Render for DetailsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.stores.processes.load_full();
        let system = self.stores.system.load_full();
        let record = table.find(self.key);
        let theme = cx.theme().colors;
        let Some(record) = record else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.background)
                .text_color(theme.muted_foreground)
                .child("This process has exited.")
                .into_any_element();
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(30.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_size(px(13.0)).child(record.name.clone()))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "PID {} · {} · {}",
                        record.key.pid,
                        record.user,
                        record.state.label()
                    )),
            )
            .when_some(record.arch.value(), |this, arch| {
                if arch.translated {
                    this.child(
                        div()
                            .text_size(px(9.0))
                            .text_color(theme.warning)
                            .child(format!("{} ⤳", arch.label)),
                    )
                } else {
                    this
                }
            });

        let tabs = div()
            .flex()
            .flex_row()
            .gap_4()
            .h(px(28.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(tab_button("General", 0, self.tab, cx, |this, cx| {
                this.tab = 0;
                cx.notify();
            }))
            .child(tab_button("Performance", 1, self.tab, cx, |this, cx| {
                this.tab = 1;
                cx.notify();
            }));

        let body = if self.tab == 0 {
            general_body(record, cx)
        } else {
            performance_body(record, system.sample.mem_total, cx)
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

fn tab_button(
    label: &'static str,
    index: usize,
    active: usize,
    cx: &mut Context<DetailsView>,
    action: impl Fn(&mut DetailsView, &mut Context<DetailsView>) + 'static,
) -> AnyElement {
    let theme = cx.theme().colors;
    let mut tab = div()
        .h_full()
        .flex()
        .items_center()
        .text_size(px(11.0))
        .text_color(if index == active {
            theme.foreground
        } else {
            theme.muted_foreground
        });
    if index == active {
        tab = tab.border_b_2().border_color(theme.accent);
    }
    tab.id(("details-tab", index))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            action(this, cx);
        }))
        .child(label)
        .into_any_element()
}

fn general_body(record: &ProcessRecord, cx: &App) -> AnyElement {
    let theme = cx.theme().colors;
    let mut body = div()
        .flex_1()
        .p_3()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(11.0));
    let fields = [
        ("PID".to_string(), record.key.pid.to_string()),
        ("Parent PID".to_string(), record.ppid.to_string()),
        ("User".to_string(), record.user.clone()),
        ("State".to_string(), record.state.label().to_string()),
        ("CPU".to_string(), record.cpu_label()),
        ("Memory".to_string(), format_bytes(record.memory_bytes)),
        ("Threads".to_string(), record.threads.to_string()),
        (
            "Disk read".to_string(),
            format_rate(record.disk_read_bps as f64),
        ),
        (
            "Disk write".to_string(),
            format_rate(record.disk_write_bps as f64),
        ),
    ];
    for (label, value) in fields {
        body = body.child(property_row(label, value, theme));
    }
    let exe = match &record.exe {
        FieldState::Value(value) => value.clone(),
        FieldState::Unavailable(reason) => format!("— ({reason})"),
    };
    body = body.child(property_row("Executable".to_string(), exe, theme));
    let signature = match &record.signature {
        FieldState::Value(value) => {
            if value.signed {
                let identifier = value
                    .identifier
                    .as_deref()
                    .filter(|identifier| !identifier.is_empty());
                let team = value.team.as_deref().filter(|team| !team.is_empty());
                match (identifier, team) {
                    (Some(identifier), Some(team)) => format!("{identifier} · {team}"),
                    (Some(identifier), None) => identifier.to_string(),
                    (None, Some(team)) => format!("signed · {team}"),
                    (None, None) => "signed".to_string(),
                }
            } else {
                "unsigned".to_string()
            }
        }
        FieldState::Unavailable(reason) => format!("— ({reason})"),
    };
    body = body.child(property_row("Signature".to_string(), signature, theme));
    let arch = match &record.arch {
        FieldState::Value(value) => {
            if value.translated {
                format!(
                    "{} ⤳ {}",
                    value.label,
                    value.detail.as_deref().unwrap_or("translated")
                )
            } else {
                value.label.clone()
            }
        }
        FieldState::Unavailable(reason) => format!("— ({reason})"),
    };
    body = body.child(property_row("Architecture".to_string(), arch, theme));
    body.child(
        div()
            .mt_2()
            .text_size(px(10.0))
            .text_color(theme.muted_foreground)
            .child("Live view. Values are sampled by the dedicated process thread."),
    )
    .into_any_element()
}

fn property_row(
    label: String,
    value: String,
    theme: gpui_kit::component::theme::ThemeColor,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .h(px(22.0))
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .w(px(140.0))
                .text_size(px(10.0))
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(div().flex_1().text_size(px(11.0)).child(value))
        .into_any_element()
}

fn performance_body(record: &ProcessRecord, mem_total: u64, cx: &App) -> AnyElement {
    let theme = cx.theme().colors;
    let cpu_max = 100.0f32.max(record.cpu_percent);
    let mem_share = if mem_total > 0 {
        (record.memory_bytes as f64 / mem_total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let disk_max = record.disk_read_bps.max(record.disk_write_bps).max(1.0);
    div()
        .flex_1()
        .p_3()
        .flex()
        .flex_col()
        .gap_3()
        .child(meter(
            "CPU",
            record.cpu_label(),
            record.cpu_percent / cpu_max,
            theme.success,
            theme,
        ))
        .child(meter(
            "Memory",
            format!(
                "{} · {:.1}% of RAM",
                format_bytes(record.memory_bytes),
                mem_share * 100.0
            ),
            mem_share,
            theme.info,
            theme,
        ))
        .child(meter(
            "Disk read",
            format_rate(record.disk_read_bps as f64),
            record.disk_read_bps / disk_max,
            theme.warning,
            theme,
        ))
        .child(meter(
            "Disk write",
            format_rate(record.disk_write_bps as f64),
            record.disk_write_bps / disk_max,
            theme.danger,
            theme,
        ))
        .child(
            div()
                .text_size(px(10.0))
                .text_color(theme.muted_foreground)
                .child("Memory is the resident working set as a share of physical RAM. CPU can exceed 100% on multiple cores."),
        )
        .into_any_element()
}

fn meter(
    label: &str,
    value: String,
    fraction: f32,
    color: Hsla,
    theme: gpui_kit::component::theme::ThemeColor,
) -> AnyElement {
    let width = (fraction.clamp(0.0, 1.0) * 240.0).max(1.0);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(90.0))
                        .text_size(px(10.0))
                        .text_color(theme.muted_foreground)
                        .child(label.to_string()),
                )
                .child(div().text_size(px(11.0)).child(value)),
        )
        .child(
            div()
                .w(px(240.0))
                .h(px(6.0))
                .bg(theme.table_even)
                .child(div().w(px(width)).h_full().bg(color)),
        )
        .into_any_element()
}
