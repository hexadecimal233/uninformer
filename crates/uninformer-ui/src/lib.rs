//! GPUI shell for Unix Informer. The main window is the live process list;
//! System Monitor and process details are independent non-modal windows.

mod launch;

use async_channel::Receiver as AsyncReceiver;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Icon;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::theme::{Theme, ThemeMode, ThemeColor};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::{linear_color_stop, linear_gradient};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use uninformer_model::{
    format_bytes, format_rate, format_uptime, CapabilitySet, FieldState, HandleRecord,
    MemoryRegion, ProcessKey, ProcessRecord, ProcessTable, SourceState, SourceStatus, SystemSample,
    ACTION_KILL, ACTION_PRIORITY, ACTION_QOS, ACTION_RESUME, ACTION_SUSPEND,
};
use uninformer_sampler::{SamplerHandle, Stores, Tick};
use uninformer_tray::{TrayCommand, TrayDisplayMode, TrayHandle};

const ROW_HEIGHT: f32 = 20.0;
const HEADER_HEIGHT: f32 = 22.0;
const CHART_RANGE_OPTIONS: [(u64, &str); 4] = [
    (60, "1m"),
    (300, "5m"),
    (900, "15m"),
    (3600, "1h"),
];

pub fn run(handle: SamplerHandle) -> anyhow::Result<()> {
    let handle = Arc::new(handle);
    let startup_settings = load_settings();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
        gpui_kit::init(cx);
        let settings = load_settings();
        apply_appearance_to_app(settings.appearance, cx);

        let stores = handle.stores.clone();
        let tick_rx = handle.subscribe();
        let (tray, tray_rx) = match TrayHandle::install() {
            Some((tray, receiver)) => (Some(tray), Some(receiver)),
            None => (None, None),
        };

        let options = WindowOptions {
            window_bounds: Some(geometry_bounds(startup_settings.main_bounds, (60.0, 60.0, 1380.0, 820.0))),
            window_min_size: Some(size(px(980.0), px(520.0))),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Normal,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
}

fn tone_color(tone: Tone, theme: ThemeColor) -> Hsla {
    match tone {
        Tone::Normal => theme.foreground,
        Tone::Muted => theme.muted_foreground,
        Tone::Accent => theme.accent_foreground,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Danger => theme.danger,
    }
}

#[derive(Clone, Copy)]
struct ColumnSpec {
    id: &'static str,
    label: &'static str,
    width: f32,
    right: bool,
}

#[derive(Clone)]
struct UiCell {
    text: String,
    tone: Tone,
    spark: Option<Vec<f32>>,
    tooltip: Option<String>,
}

impl UiCell {
    fn text(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            spark: None,
            tooltip: None,
        }
    }

    fn state<T: ToString>(value: &FieldState<T>, tone: Tone) -> Self {
        match value {
            FieldState::Value(value) => Self::text(value.to_string(), tone),
            FieldState::Unavailable(reason) => Self {
                text: String::new(),
                tone: Tone::Muted,
                spark: None,
                tooltip: Some(reason.clone()),
            },
        }
    }
}

#[derive(Clone)]
struct RowTarget {
    id: String,
    process: Option<ProcessKey>,
    copy: Option<String>,
}

#[derive(Clone)]
struct UiRow {
    target: RowTarget,
    depth: usize,
    has_children: bool,
    collapsed: bool,
    cells: Vec<UiCell>,
    tone: Option<Tone>,
}

#[derive(Clone)]
struct SectionData {
    id: &'static str,
    title: &'static str,
    columns: &'static [ColumnSpec],
    rows: Vec<UiRow>,
}

#[derive(Clone)]
struct PageData {
    sections: Vec<SectionData>,
    sources: Vec<SourceStatus>,
    unavailable: Option<String>,
}

#[derive(Clone, Copy)]
struct PageSpec {
    id: &'static str,
    label: &'static str,
    columns: &'static [ColumnSpec],
    default_sort: usize,
    build: fn(&Shell) -> PageData,
}

#[derive(Clone)]
struct ActionSpec {
    id: &'static str,
    label: &'static str,
    handler: fn(&mut Shell, &RowTarget, &mut Context<Shell>),
}

#[derive(Clone)]
struct RuleState {
    id: &'static str,
    label: &'static str,
    tone: Tone,
    enabled: bool,
}

#[derive(Clone)]
struct SparkHover {
    value: f32,
    age: usize,
    x: f32,
    y: f32,
}

#[derive(Clone)]
struct ContextMenuState {
    target: RowTarget,
    x: f32,
    y: f32,
}

#[derive(Clone)]
struct Notice {
    message: String,
    tone: Tone,
    at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppearanceMode {
    System,
    Light,
    Dark,
}

impl AppearanceMode {
    fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

type WindowGeometry = (f32, f32, f32, f32);

#[derive(Clone)]
struct UiSettings {
    appearance: AppearanceMode,
    tray_display: TrayDisplayMode,
    chart_range: u64,
    statistics_range: u64,
    details_range: u64,
    statistics_active: String,
    hidden_series: HashMap<String, HashSet<usize>>,
    main_bounds: Option<WindowGeometry>,
    statistics_bounds: Option<WindowGeometry>,
    details_bounds: Option<WindowGeometry>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            appearance: AppearanceMode::System,
            tray_display: TrayDisplayMode::Both,
            chart_range: 300,
            statistics_range: 300,
            details_range: 300,
            statistics_active: String::new(),
            hidden_series: HashMap::new(),
            main_bounds: None,
            statistics_bounds: None,
            details_bounds: None,
        }
    }
}

fn settings_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    home.join("Library/Application Support/io.uninformer/settings.conf")
}

fn parse_geometry(value: &str) -> Option<WindowGeometry> {
    let parts: Vec<f32> = value
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    (parts.len() == 4).then(|| (parts[0], parts[1], parts[2], parts[3]))
}

fn parse_hidden(value: &str) -> HashMap<String, HashSet<usize>> {
    let mut hidden = HashMap::new();
    for entry in value.split('|') {
        let Some((id, indexes)) = entry.split_once(':') else {
            continue;
        };
        let set: HashSet<usize> = indexes
            .split(',')
            .filter_map(|index| index.parse().ok())
            .collect();
        if !set.is_empty() {
            hidden.insert(id.to_string(), set);
        }
    }
    hidden
}

fn format_hidden(hidden: &HashMap<String, HashSet<usize>>) -> String {
    let mut entries: Vec<String> = hidden
        .iter()
        .filter(|(_, indexes)| !indexes.is_empty())
        .map(|(id, indexes)| {
            let mut indexes: Vec<usize> = indexes.iter().copied().collect();
            indexes.sort_unstable();
            format!(
                "{}:{}",
                id,
                indexes
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect();
    entries.sort();
    entries.join("|")
}

fn format_geometry(geometry: WindowGeometry) -> String {
    format!("{},{},{},{}", geometry.0, geometry.1, geometry.2, geometry.3)
}

fn load_settings() -> UiSettings {
    let Ok(text) = std::fs::read_to_string(settings_path()) else {
        return UiSettings::default();
    };
    let mut settings = UiSettings::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "appearance" => {
                settings.appearance = match value.trim() {
                    "light" => AppearanceMode::Light,
                    "dark" => AppearanceMode::Dark,
                    _ => AppearanceMode::System,
                };
            }
            "tray_display" => {
                settings.tray_display = match value.trim() {
                    "graph" => TrayDisplayMode::Graph,
                    "text" => TrayDisplayMode::Text,
                    _ => TrayDisplayMode::Both,
                };
            }
            "chart_range" => settings.chart_range = value.trim().parse().unwrap_or(300),
            "statistics_range" => settings.statistics_range = value.trim().parse().unwrap_or(300),
            "details_range" => settings.details_range = value.trim().parse().unwrap_or(300),
            "statistics_active" => settings.statistics_active = value.trim().to_string(),
            "hidden_series" => settings.hidden_series = parse_hidden(value),
            "main_bounds" => settings.main_bounds = parse_geometry(value),
            "statistics_bounds" => settings.statistics_bounds = parse_geometry(value),
            "details_bounds" => settings.details_bounds = parse_geometry(value),
            _ => {}
        }
    }
    settings
}

fn save_settings(settings: &UiSettings) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let appearance = match settings.appearance {
        AppearanceMode::System => "system",
        AppearanceMode::Light => "light",
        AppearanceMode::Dark => "dark",
    };
    let tray = match settings.tray_display {
        TrayDisplayMode::Graph => "graph",
        TrayDisplayMode::Text => "text",
        TrayDisplayMode::Both => "both",
        _ => "both",
    };
    let mut contents = String::new();
    contents.push_str(&format!("appearance={appearance}\n"));
    contents.push_str(&format!("tray_display={tray}\n"));
    contents.push_str(&format!("chart_range={}\n", settings.chart_range));
    contents.push_str(&format!("statistics_range={}\n", settings.statistics_range));
    contents.push_str(&format!("details_range={}\n", settings.details_range));
    contents.push_str(&format!("statistics_active={}\n", settings.statistics_active));
    contents.push_str(&format!("hidden_series={}\n", format_hidden(&settings.hidden_series)));
    for (key, value) in [
        ("main_bounds", settings.main_bounds),
        ("statistics_bounds", settings.statistics_bounds),
        ("details_bounds", settings.details_bounds),
    ] {
        if let Some(value) = value {
            contents.push_str(&format!("{key}={}\n", format_geometry(value)));
        }
    }
    let _ = std::fs::write(path, contents);
}

fn update_ui_settings(update: impl FnOnce(&mut UiSettings)) {
    let mut settings = load_settings();
    update(&mut settings);
    save_settings(&settings);
}

fn geometry_bounds(geometry: Option<WindowGeometry>, fallback: (f32, f32, f32, f32)) -> WindowBounds {
    let geometry = geometry.unwrap_or(fallback);
    WindowBounds::Windowed(Bounds::new(
        point(px(geometry.0), px(geometry.1)),
        size(px(geometry.2), px(geometry.3)),
    ))
}

fn apply_appearance_to_app(appearance: AppearanceMode, cx: &mut App) {
    match appearance {
        AppearanceMode::System => {
            cx.set_window_appearance(None);
            Theme::sync_system_appearance(None, cx);
        }
        AppearanceMode::Light => {
            cx.set_window_appearance(Some(WindowAppearance::Light));
            Theme::change(ThemeMode::Light, None, cx);
        }
        AppearanceMode::Dark => {
            cx.set_window_appearance(Some(WindowAppearance::Dark));
            Theme::change(ThemeMode::Dark, None, cx);
        }
    }
}

struct Shell {
    _sampler: Arc<SamplerHandle>,
    stores: Arc<Stores>,
    tick_rx: Receiver<Tick>,
    tray: Option<TrayHandle>,
    tray_rx: Option<AsyncReceiver<TrayCommand>>,
    input: Entity<InputState>,
    run_path: Entity<InputState>,
    run_args: Entity<InputState>,
    process: ProcessTableDelegate,
    page: usize,
    sort_column: usize,
    sort_desc: bool,
    filter: String,
    selected: HashSet<String>,
    active: Option<String>,
    last_click: Option<(String, Instant)>,
    context: Option<ContextMenuState>,
    spark_hover: Option<SparkHover>,
    spark_history: HashMap<ProcessKey, VecDeque<f32>>,
    spark_origins: HashMap<ProcessKey, Rc<Cell<(f32, f32, f32, f32)>>>,
    seen: HashSet<ProcessKey>,
    new_keys: HashSet<ProcessKey>,
    previous_processes: HashSet<ProcessKey>,
    exited_count: usize,
    rules: Vec<RuleState>,
    rules_open: bool,
    settings_open: bool,
    run_open: bool,
    run_error: Option<String>,
    notice: Option<Notice>,
    paused: bool,
    appearance: AppearanceMode,
    tray_display: TrayDisplayMode,
    focus_handle: FocusHandle,
    last_bounds: Option<WindowGeometry>,
    _input_sub: Subscription,
    _run_path_sub: Subscription,
    _run_args_sub: Subscription,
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
        let process = ProcessTableDelegate::new((*process_table).clone(), stores.caps.load_full());
        let seen: HashSet<ProcessKey> = process_table.rows.iter().map(|row| row.key).collect();
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter by name, PID, user, state…"));
        let run_path = cx.new(|cx| InputState::new(window, cx).placeholder("Absolute executable path"));
        let run_args = cx.new(|cx| InputState::new(window, cx).placeholder("Arguments (no shell expansion)"));
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let input_sub = cx.subscribe(&input, |this: &mut Self, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = this.input.read(cx).value().to_string();
                this.filter = query.clone();
                this.process.set_filter(query);
                this.active = None;
                cx.notify();
            }
        });
        let run_path_sub = cx.subscribe(&run_path, |this: &mut Self, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_error = None;
                cx.notify();
            }
        });
        let run_args_sub = cx.subscribe(&run_args, |this: &mut Self, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_error = None;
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
            run_path,
            run_args,
            process,
            page: 0,
            sort_column: 2,
            sort_desc: true,
            filter: String::new(),
            selected: HashSet::new(),
            active: None,
            last_click: None,
            context: None,
            spark_hover: None,
            spark_history: HashMap::new(),
            spark_origins: HashMap::new(),
            seen,
            new_keys: HashSet::new(),
            previous_processes: process_table.rows.iter().map(|row| row.key).collect(),
            exited_count: 0,
            rules: default_rules(),
            rules_open: false,
            settings_open: false,
            run_open: false,
            run_error: None,
            notice: None,
            paused: false,
            appearance: load_settings().appearance,
            tray_display: load_settings().tray_display,
            focus_handle,
            last_bounds: None,
            _input_sub: input_sub,
            _run_path_sub: run_path_sub,
            _run_args_sub: run_args_sub,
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
                let current: HashSet<ProcessKey> =
                    process_table.rows.iter().map(|row| row.key).collect();
                self.exited_count = self
                    .previous_processes
                    .iter()
                    .filter(|key| !current.contains(*key))
                    .count();
                self.new_keys = current
                    .iter()
                    .copied()
                    .filter(|key| !self.seen.contains(key))
                    .collect();
                for key in &self.new_keys {
                    self.seen.insert(*key);
                }
                self.previous_processes = current;
                let caps = self.stores.caps.load_full();
                self.process.set_table((*process_table).clone(), caps);
                for row in &process_table.rows {
                    let history = self.spark_history.entry(row.key).or_default();
                    history.push_back(row.cpu_percent);
                    while history.len() > 90 {
                        history.pop_front();
                    }
                }
                self.spark_history.retain(|key, _| process_table.find(*key).is_some());
                if self.active.is_none() {
                    self.active = self
                        .process
                        .key_at(0)
                        .map(|key| process_key_id(key));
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
            tray.set_display_mode(self.tray_display);
            let mem = if system.sample.mem_total > 0 {
                system.sample.mem_used as f32 / system.sample.mem_total as f32 * 100.0
            } else {
                0.0
            };
            tray.update(
                system.sample.cpu_percent,
                mem,
                system.sample.net_rx_bps,
                system.sample.net_tx_bps,
                &history.cpu,
            );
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
                TrayCommand::OpenProcesses => {
                    self.page = 0;
                    cx.activate(true);
                }
                TrayCommand::OpenMonitor => self.open_monitor(cx),
                TrayCommand::OpenSettings => self.settings_open = true,
                TrayCommand::OpenRules => self.rules_open = true,
                TrayCommand::TogglePause => self.toggle_pause(cx),
                TrayCommand::SetDisplayMode(mode) => {
                    self.tray_display = mode;
                    update_ui_settings(|settings| {
                        settings.appearance = self.appearance;
                        settings.tray_display = mode;
                    });
                }
                TrayCommand::Quit => cx.quit(),
                _ => {}
            }
        }

        if let Some(notice) = &self.notice {
            if notice.at.elapsed() > Duration::from_secs(6) {
                self.notice = None;
                dirty = true;
            }
        }

        if dirty {
            cx.notify();
        }
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        cx.notify();
    }

    fn set_appearance(&mut self, appearance: AppearanceMode, cx: &mut Context<Self>) {
        self.appearance = appearance;
        update_ui_settings(|settings| {
            settings.appearance = appearance;
            settings.tray_display = self.tray_display;
        });
        apply_appearance_to_app(appearance, cx);
        cx.notify();
    }

    fn set_notice(&mut self, message: impl Into<String>, tone: Tone, cx: &mut Context<Self>) {
        self.notice = Some(Notice {
            message: message.into(),
            tone,
            at: Instant::now(),
        });
        cx.notify();
    }

    fn open_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.monitor_window {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let stores = self.stores.clone();
        let settings = load_settings();
        let options = WindowOptions {
            window_bounds: Some(geometry_bounds(settings.statistics_bounds, (120.0, 90.0, 1180.0, 760.0))),
            window_min_size: Some(size(px(840.0), px(520.0))),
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
            Err(error) => self.set_notice(format!("Could not open System Monitor: {error}"), Tone::Danger, cx),
        }
    }

    fn open_details(&mut self, key: ProcessKey, cx: &mut Context<Self>) {
        if let Some(handle) = self.detail_windows.get(&key).copied() {
            self.stores.request_details(key);
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        self.stores.request_details(key);
        let stores = self.stores.clone();
        let settings = load_settings();
        let options = WindowOptions {
            window_bounds: Some(geometry_bounds(settings.details_bounds, (150.0, 110.0, 1080.0, 760.0))),
            window_min_size: Some(size(px(760.0), px(520.0))),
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
            Err(error) => self.set_notice(format!("Could not open details: {error}"), Tone::Danger, cx),
        }
    }

    fn run_selected_command(&mut self, cx: &mut Context<Self>) {
        let path = self.run_path.read(cx).value().to_string();
        let arguments_text = self.run_args.read(cx).value().to_string();
        let arguments = match launch::split_arguments(&arguments_text) {
            Ok(arguments) => arguments,
            Err(error) => {
                self.run_error = Some(error);
                cx.notify();
                return;
            }
        };
        match launch::spawn_argv(&path, &arguments) {
            Ok(pid) => {
                self.run_open = false;
                self.set_notice(format!("Started PID {pid}"), Tone::Success, cx);
            }
            Err(error) => {
                self.run_error = Some(error);
                cx.notify();
            }
        }
    }

    fn toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let caps = self.stores.caps.load_full();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(34.0))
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
                    .label(if self.paused { "Resume" } else { "Pause" })
                    .icon(if self.paused { IconName::Play } else { IconName::Pause })
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
            .child(
                Button::new("monitor")
                    .label("System Monitor")
                    .icon(IconName::Activity)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.open_monitor(cx))),
            )
            .child(
                Button::new("run")
                    .label("Run")
                    .icon(IconName::Play)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_open = true;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("rules")
                    .label("Rules")
                    .icon(IconName::ListTree)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.rules_open = !this.rules_open;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child(format!("helper: {}", caps.helper_label())),
            )
            .child(Input::new(&self.input).small().w(px(280.0)))
            .into_any_element()
    }

    fn tab_strip(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut strip = div()
            .flex()
            .flex_row()
            .items_end()
            .gap_5()
            .h(px(28.0))
            .px_3()
            .border_b_1()
            .border_color(cx.theme().colors.border);
        for (index, page) in MAIN_PAGES.iter().enumerate() {
            let active = index == self.page;
            strip = strip.child(
                div()
                    .id(("main-tab", index))
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .px(px(2.0))
                    .text_size(px(12.0))
                    .when(active, |this| {
                        this.text_color(cx.theme().colors.foreground)
                            .border_b_2()
                            .border_color(cx.theme().colors.accent)
                    })
                    .when(!active, |this| this.text_color(cx.theme().colors.muted_foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.page = index;
                        this.sort_column = page.default_sort;
                        this.sort_desc = true;
                        this.active = None;
                        this.selected.clear();
                        this.process.set_sort(page.columns[page.default_sort].id, true);
                        cx.notify();
                    }))
                    .child(page.label),
            );
        }
        strip.into_any_element()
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
            format!("Memory {:.1}%", mem_percent),
            format!("{} processes", table.process_count()),
            format!("{} threads", table.thread_count()),
            format!("load {:.2}", sample.load1),
            format!("uptime {}", format_uptime(sample.uptime_secs)),
            format!("{} exited", self.exited_count),
        ];
        let left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .flex_1()
            .overflow_hidden()
            .children(items.into_iter().map(|item| div().flex_shrink_0().child(item)));
        let notice = self.notice.as_ref().map(|notice| {
            div()
                .text_color(tone_color(notice.tone, cx.theme().colors))
                .child(notice.message.clone())
        });
        let right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .children(notice)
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
            .text_size(px(12.0))
            .text_color(cx.theme().colors.muted_foreground)
            .child(left)
            .child(right)
            .into_any_element()
    }
}

impl Shell {
    fn render_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let page = MAIN_PAGES[self.page];
        let data = (page.build)(self);
        let mut content = div().flex().flex_col().flex_1().min_h(px(0.0)).w_full();
        for (section_index, section) in data.sections.into_iter().enumerate() {
            let rows = Arc::new(section.rows);
            let count = rows.len();
            let columns = section.columns;
            let id = section.id;
            let header = table_header(id, columns, self, cx);
            let body = if count == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child("No rows match the current filter")
                    .into_any_element()
            } else {
                let rows_for_render = rows.clone();
                uniform_list(
                    ElementId::Name(format!("main-rows-{}-{}", page.id, id).into()),
                    count,
                    cx.processor(move |this: &mut Shell, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|index| {
                                let row = rows_for_render[index].clone();
                                this.render_ui_row(row, columns, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .into_any_element()
            };
            let fixed = section_index > 0;
            let mut block = div()
                .w_full()
                .flex()
                .flex_col()
                .min_h(px(0.0))
                .child(header)
                .child(body);
            if fixed {
                block = block.h(px((count as f32 * ROW_HEIGHT + HEADER_HEIGHT + 18.0).min(180.0)));
            } else {
                block = block.flex_1();
            }
            if section_index > 0 {
                content = content.child(
                    div()
                        .px_3()
                        .pt_2()
                        .text_size(px(12.0))
                        .text_color(cx.theme().colors.muted_foreground)
                        .child(section.title),
                );
            }
            content = content.child(block);
        }
        if let Some(reason) = data.unavailable {
            content = content.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors.warning)
                    .child(reason),
            );
        }
        if !data.sources.is_empty() {
            content = content.child(source_strip(data.sources, cx));
        }
        content.into_any_element()
    }

    fn render_ui_row(
        &mut self,
        row: UiRow,
        columns: &'static [ColumnSpec],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let selected = self.selected.contains(&row.target.id);
        let active = self.active.as_deref() == Some(row.target.id.as_str());
        let target_click = row.target.clone();
        let target_context = row.target.clone();
        let row_tone = row.tone;
        let mut element = div()
            .id(ElementId::Name(row.target.id.clone().into()))
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.0))
            .text_color(theme.foreground)
            .when(selected || active, |this| this.bg(theme.table_active))
            .when_some(row_tone.filter(|_| !selected && !active), |this, tone| {
                this.bg(match tone {
                    Tone::Success => theme.success.opacity(0.12),
                    Tone::Warning => theme.warning.opacity(0.12),
                    Tone::Danger => theme.danger.opacity(0.12),
                    Tone::Accent => theme.accent.opacity(0.12),
                    Tone::Muted | Tone::Normal => theme.table_even,
                })
            })
            .when(!selected && !active && row_tone.is_none() && row.target.id.len() % 2 == 1, |this| {
                this.bg(theme.table_even)
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.on_row_click(target_click.clone(), event, cx);
            }))
            .on_aux_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let position = match event {
                    ClickEvent::Mouse(mouse) => mouse.down.position,
                    _ => point(px(0.0), px(0.0)),
                };
                this.context = Some(ContextMenuState {
                    target: target_context.clone(),
                    x: position.x.as_f32(),
                    y: position.y.as_f32(),
                });
                this.selected.insert(target_context.id.clone());
                this.active = Some(target_context.id.clone());
                cx.notify();
            }));
        for (index, column) in columns.iter().enumerate() {
            let Some(cell) = row.cells.get(index) else {
                continue;
            };
            element = element.child(self.render_ui_cell(
                column,
                cell,
                &row.target,
                row.depth,
                row.has_children,
                row.collapsed,
                cx,
            ));
        }
        element.into_any_element()
    }

    fn render_ui_cell(
        &mut self,
        column: &ColumnSpec,
        cell: &UiCell,
        target: &RowTarget,
        depth: usize,
        has_children: bool,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let mut element = div()
            .w(px(column.width))
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .px(px(4.0))
            .gap_1()
            .overflow_hidden()
            .when(column.right, |this| this.justify_end())
            .text_color(tone_color(cell.tone, theme));
        if column.id == "name" && has_children {
            let toggle_target = target.clone();
            element = element.child(
                div()
                    .id(ElementId::Name(format!("toggle-{}", target.id).into()))
                    .w(px(14.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted_foreground)
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(10.0))
                        .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(key) = toggle_target.process {
                            this.process.toggle_key(key);
                            cx.notify();
                        }
                    })),
            );
        } else if column.id == "name" {
            element = element.child(div().w(px(14.0)));
        }
        if column.id == "name" && depth > 0 {
            element = element.child(div().w(px(depth as f32 * 11.0)));
        }
        if cell.text.is_empty() && cell.tooltip.is_some() {
            element = element.child(
                Icon::new(IconName::Lock)
                    .size(px(12.0))
                    .text_color(theme.muted_foreground),
            );
        } else if let Some(values) = &cell.spark {
            let key = target.process;
            let spark = self.render_sparkline(key, values, (column.width - 38.0).max(20.0), cx);
            element = element.child(
                div()
                    .text_size(px(12.0))
                    .child(cell.text.clone()),
            )
            .child(spark);
        } else {
            let text = div()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(cell.text.clone());
            element = element.child(text);
        }
        if let Some(reason) = &cell.tooltip {
            let reason = reason.clone();
            let hash = {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                target.id.hash(&mut hasher);
                column.id.hash(&mut hasher);
                hasher.finish() as usize
            };
            return element
                .id(("cell", hash))
                .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
                .into_any_element();
        }
        element.into_any_element()
    }

    fn render_sparkline(
        &mut self,
        key: Option<ProcessKey>,
        values: &[f32],
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let origin = key.and_then(|key| self.spark_origins.get(&key).cloned());
        let paint_values = values.to_vec();
        let origin_for_paint = origin.clone();
        let color = theme.success;
        let canvas = canvas(
            move |bounds, _window, _cx| (bounds, paint_values.clone(), origin_for_paint.clone()),
            move |_, (bounds, values, origin), window, _cx| {
                if let Some(origin) = origin {
                    origin.set((
                        bounds.origin.x.as_f32(),
                        bounds.origin.y.as_f32(),
                        bounds.size.width.as_f32(),
                        bounds.size.height.as_f32(),
                    ));
                }
                if values.len() < 2 {
                    return;
                }
                let max = values.iter().copied().fold(1.0f32, f32::max).max(1.0);
                let width = bounds.size.width.as_f32().max(1.0);
                let height = bounds.size.height.as_f32().max(1.0);
                let left = bounds.origin.x.as_f32();
                let top = bounds.origin.y.as_f32();
                let mut path = PathBuilder::stroke(px(1.0));
                let mut started = false;
                for (index, value) in values.iter().enumerate() {
                    let x = left + index as f32 / (values.len() - 1) as f32 * width;
                    let y = top + height - (value.clamp(0.0, max) / max) * (height - 2.0) - 1.0;
                    if started {
                        path.line_to(point(px(x), px(y)));
                    } else {
                        path.move_to(point(px(x), px(y)));
                        started = true;
                    }
                }
                if let Ok(path) = path.build() {
                    let _ = window.paint_path(path, color);
                }
            },
        );
        let mut element = div()
            .w(px(width))
            .h(px(14.0))
            .flex_shrink_0()
            .relative()
            .child(canvas.size_full());
        if let Some(key) = key {
            let origin = self
                .spark_origins
                .entry(key)
                .or_insert_with(|| Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))))
                .clone();
            let values = values.to_vec();
            element = element.on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let (left, _, width, _) = origin.get();
                if width <= 0.0 {
                    return;
                }
                let x = event.position.x.as_f32();
                let relative = ((x - left) / width).clamp(0.0, 1.0);
                let index = (relative * (values.len().saturating_sub(1)) as f32).round() as usize;
                if let Some(value) = values.get(index) {
                    this.spark_hover = Some(SparkHover {
                        value: *value,
                        age: values.len().saturating_sub(1).saturating_sub(index),
                        x: event.position.x.as_f32(),
                        y: event.position.y.as_f32(),
                    });
                    cx.notify();
                }
            }))
            .on_mouse_exit(cx.listener(|this, _, _, cx| {
                this.spark_hover = None;
                cx.notify();
            }));
        }
        element.into_any_element()
    }

    fn on_row_click(&mut self, target: RowTarget, event: &ClickEvent, cx: &mut Context<Self>) {
        let double = matches!(event, ClickEvent::Mouse(mouse) if mouse.down.click_count >= 2);
        let modifiers = event.modifiers();
        let id = target.id.clone();
        if modifiers.shift || modifiers.platform || modifiers.control {
            if !self.selected.insert(id.clone()) {
                self.selected.remove(&id);
            }
            self.active = Some(id.clone());
        } else {
            self.selected.clear();
            self.selected.insert(id.clone());
            self.active = Some(id.clone());
        }
        self.context = None;
        if double {
            if let Some(key) = target.process {
                self.open_details(key, cx);
                return;
            }
        }
        self.last_click = Some((id, Instant::now()));
        cx.notify();
    }

    fn active_target(&self) -> Option<RowTarget> {
        let active = self.active.as_ref()?;
        let page = MAIN_PAGES[self.page];
        let data = (page.build)(self);
        for section in data.sections {
            for row in section.rows {
                if row.target.id == *active {
                    return Some(row.target);
                }
            }
        }
        None
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" | "down" => {
                let page = MAIN_PAGES[self.page];
                let data = (page.build)(self);
                let rows: Vec<RowTarget> = data
                    .sections
                    .into_iter()
                    .flat_map(|section| section.rows.into_iter().map(|row| row.target))
                    .collect();
                if rows.is_empty() {
                    return;
                }
                let current = self
                    .active
                    .as_ref()
                    .and_then(|active| rows.iter().position(|row| row.id == *active));
                let next = match event.keystroke.key.as_str() {
                    "up" => current.map(|index| index.saturating_sub(1)).unwrap_or(0),
                    _ => current
                        .map(|index| (index + 1).min(rows.len().saturating_sub(1)))
                        .unwrap_or(0),
                };
                self.active = Some(rows[next].id.clone());
                self.selected.clear();
                self.selected.insert(rows[next].id.clone());
                cx.notify();
            }
            "enter" => {
                if let Some(target) = self.active_target() {
                    if let Some(key) = target.process {
                        self.open_details(key, cx);
                    }
                }
            }
            "escape" => {
                self.context = None;
                self.rules_open = false;
                self.settings_open = false;
                self.run_open = false;
                self.spark_hover = None;
                cx.notify();
            }
            "r" if event.keystroke.modifiers.platform => {
                self.poll(cx);
            }
            "p" if event.keystroke.modifiers.platform => {
                self.toggle_pause(cx);
            }
            _ => {}
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if let Some(bounds) = self.last_bounds {
            update_ui_settings(|settings| settings.main_bounds = Some(bounds));
        }
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = window.bounds();
        self.last_bounds = Some((
            bounds.origin.x.as_f32(),
            bounds.origin.y.as_f32(),
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        ));
        let toolbar = self.toolbar(cx);
        let tabs = self.tab_strip(cx);
        let page = self.render_page(cx);
        let status = self.status_bar(cx);
        let context = self.context.clone();
        let rules_open = self.rules_open;
        let settings_open = self.settings_open;
        let run_open = self.run_open;
        let spark = self.spark_hover.clone();
        div()
            .size_full()
            .relative()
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
            .child(page)
            .child(status)
            .when_some(context, |this, state| this.child(self.context_menu(state, cx)))
            .when_some(spark, |this, hover| this.child(self.spark_tooltip(hover, cx)))
            .when(rules_open, |this| this.child(self.rules_panel(cx)))
            .when(settings_open, |this| this.child(self.settings_panel(cx)))
            .when(run_open, |this| this.child(self.run_panel(cx)))
    }
}

const PROCESS_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { id: "name", label: "Name", width: 232.0, right: false },
    ColumnSpec { id: "pid", label: "PID", width: 58.0, right: true },
    ColumnSpec { id: "cpu", label: "CPU", width: 88.0, right: true },
    ColumnSpec { id: "memory", label: "Memory", width: 82.0, right: true },
    ColumnSpec { id: "disk-read", label: "Disk R", width: 74.0, right: true },
    ColumnSpec { id: "disk-write", label: "Disk W", width: 74.0, right: true },
    ColumnSpec { id: "network", label: "Network", width: 86.0, right: true },
    ColumnSpec { id: "handles", label: "Handles", width: 58.0, right: true },
    ColumnSpec { id: "gpu", label: "GPU", width: 54.0, right: true },
    ColumnSpec { id: "threads", label: "Threads", width: 56.0, right: true },
    ColumnSpec { id: "user", label: "User", width: 88.0, right: false },
    ColumnSpec { id: "state", label: "State", width: 76.0, right: false },
    ColumnSpec { id: "signature", label: "Signature", width: 108.0, right: false },
];

const SERVICE_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { id: "label", label: "Label", width: 300.0, right: false },
    ColumnSpec { id: "state", label: "State", width: 90.0, right: false },
    ColumnSpec { id: "pid", label: "PID", width: 64.0, right: true },
    ColumnSpec { id: "type", label: "Type", width: 100.0, right: false },
    ColumnSpec { id: "domain", label: "Domain", width: 80.0, right: false },
    ColumnSpec { id: "path", label: "Path", width: 390.0, right: false },
    ColumnSpec { id: "description", label: "Description", width: 280.0, right: false },
];

const NETWORK_FLOW_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { id: "process", label: "Process", width: 180.0, right: false },
    ColumnSpec { id: "pid", label: "PID", width: 64.0, right: true },
    ColumnSpec { id: "proto", label: "Proto", width: 60.0, right: false },
    ColumnSpec { id: "local", label: "Local", width: 230.0, right: false },
    ColumnSpec { id: "remote", label: "Remote", width: 230.0, right: false },
    ColumnSpec { id: "state", label: "State", width: 110.0, right: false },
    ColumnSpec { id: "rx", label: "RX", width: 100.0, right: true },
    ColumnSpec { id: "tx", label: "TX", width: 100.0, right: true },
];

const NETWORK_INTERFACE_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { id: "name", label: "Interface", width: 130.0, right: false },
    ColumnSpec { id: "addresses", label: "Addresses", width: 320.0, right: false },
    ColumnSpec { id: "state", label: "State", width: 80.0, right: false },
    ColumnSpec { id: "rx", label: "RX", width: 120.0, right: true },
    ColumnSpec { id: "tx", label: "TX", width: 120.0, right: true },
    ColumnSpec { id: "rx-rate", label: "RX rate", width: 110.0, right: true },
    ColumnSpec { id: "tx-rate", label: "TX rate", width: 110.0, right: true },
];

const MAIN_PAGES: &[PageSpec] = &[
    PageSpec {
        id: "processes",
        label: "Processes",
        columns: PROCESS_COLUMNS,
        default_sort: 2,
        build: build_process_page,
    },
    PageSpec {
        id: "services",
        label: "Services",
        columns: SERVICE_COLUMNS,
        default_sort: 0,
        build: build_services_page,
    },
    PageSpec {
        id: "network",
        label: "Network",
        columns: NETWORK_FLOW_COLUMNS,
        default_sort: 0,
        build: build_network_page,
    },
];

fn default_rules() -> Vec<RuleState> {
    vec![
        RuleState { id: "new", label: "New process", tone: Tone::Success, enabled: true },
        RuleState { id: "exited", label: "Exited process", tone: Tone::Danger, enabled: true },
        RuleState { id: "suspended", label: "Suspended process", tone: Tone::Warning, enabled: true },
        RuleState { id: "root", label: "Root-owned process", tone: Tone::Accent, enabled: true },
        RuleState { id: "unsigned", label: "Unsigned process", tone: Tone::Danger, enabled: true },
        RuleState { id: "helper-denied", label: "Helper unavailable", tone: Tone::Muted, enabled: true },
    ]
}

fn process_key_id(key: ProcessKey) -> String {
    format!("process:{}:{}", key.pid, key.start)
}

fn filtered(text: &str, filter: &str) -> bool {
    filter.is_empty() || text.to_lowercase().contains(filter)
}

fn field_or_dash<T: ToString>(value: &FieldState<T>) -> String {
    match value {
        FieldState::Value(value) => value.to_string(),
        FieldState::Unavailable(_) => "Unavailable".to_string(),
    }
}


fn combined_reason(first: &str, second: &str) -> String {
    if first == second {
        first.to_string()
    } else {
        format!("{first}; {second}")
    }
}

fn build_process_page(shell: &Shell) -> PageData {
    let mut rows = Vec::new();
    for (index, visible) in shell.process.visible.iter().enumerate() {
        let Some(record) = shell.process.table.rows.get(visible.record) else {
            continue;
        };
        let target = RowTarget {
            id: process_key_id(record.key),
            process: Some(record.key),
            copy: record
                .exe
                .value()
                .cloned()
                .or_else(|| record.cmdline.value().map(|arguments| arguments.join(" "))),
        };
        let history = shell
            .spark_history
            .get(&record.key)
            .map(|values| values.iter().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        let network_reason = match (&record.net_rx_bps, &record.net_tx_bps) {
            (FieldState::Unavailable(first), FieldState::Unavailable(second)) => {
                Some(combined_reason(first, second))
            }
            _ => None,
        };
        let cells = vec![
            name_cell(record),
            UiCell::text(record.key.pid.to_string(), Tone::Muted),
            UiCell {
                text: record.cpu_label(),
                tone: Tone::Normal,
                spark: Some(history),
                tooltip: None,
            },
            UiCell::text(format_bytes(record.memory_bytes), Tone::Normal),
            UiCell::text(format_rate(record.disk_read_bps as f64), Tone::Muted),
            UiCell::text(format_rate(record.disk_write_bps as f64), Tone::Muted),
            UiCell {
                text: match (&record.net_rx_bps, &record.net_tx_bps) {
                    (FieldState::Value(rx), FieldState::Value(tx)) => {
                        format!("RX {} TX {}", format_rate(*rx as f64), format_rate(*tx as f64))
                    }
                    _ => String::new(),
                },
                tone: Tone::Muted,
                spark: None,
                tooltip: network_reason,
            },
            UiCell::state(&record.handles, Tone::Normal),
            UiCell::state(&record.gpu_percent, Tone::Normal),
            UiCell::text(record.threads.to_string(), Tone::Muted),
            UiCell::text(record.user.clone(), Tone::Muted),
            UiCell::text(record.state.label(), state_tone(record.state)),
            signature_cell(record),
        ];
        let selected = shell.selected.contains(&target.id);
        rows.push(UiRow {
            target,
            depth: visible.depth,
            has_children: visible.has_children,
            collapsed: shell.process.collapsed.contains(&record.key),
            cells,
            tone: if selected { None } else { row_rule_tone(shell, record) },
        });
        let _ = index;
    }
    PageData {
        sections: vec![SectionData {
            id: "processes",
            title: "Processes",
            columns: PROCESS_COLUMNS,
            rows,
        }],
        sources: Vec::new(),
        unavailable: None,
    }
}

fn name_cell(record: &ProcessRecord) -> UiCell {
    let mut text = record.name.clone();
    if let FieldState::Value(arch) = &record.arch {
        if arch.translated {
            text.push_str(" · ");
            text.push_str(&arch.label);
            text.push_str(" translated");
        }
    }
    let tooltip = record
        .bundle_id
        .value()
        .map(|bundle| format!("Bundle: {bundle}"));
    UiCell {
        text,
        tone: Tone::Normal,
        spark: None,
        tooltip,
    }
}

fn state_tone(state: uninformer_model::ProcessState) -> Tone {
    match state {
        uninformer_model::ProcessState::Running => Tone::Success,
        uninformer_model::ProcessState::Sleeping => Tone::Muted,
        uninformer_model::ProcessState::Stopped => Tone::Warning,
        uninformer_model::ProcessState::Zombie => Tone::Danger,
        uninformer_model::ProcessState::Idle | uninformer_model::ProcessState::Unknown => Tone::Muted,
    }
}

fn signature_cell(record: &ProcessRecord) -> UiCell {
    match &record.signature {
        FieldState::Value(info) => {
            if info.signed {
                let label = info
                    .identifier
                    .as_deref()
                    .map(|identifier| identifier.chars().take(18).collect::<String>())
                    .unwrap_or_else(|| "signed".to_string());
                UiCell {
                    text: label,
                    tone: Tone::Muted,
                    spark: None,
                    tooltip: info.team.clone(),
                }
            } else {
                UiCell::text("unsigned", Tone::Danger)
            }
        }
        FieldState::Unavailable(reason) => UiCell {
            text: String::new(),
            tone: Tone::Muted,
            spark: None,
            tooltip: Some(reason.clone()),
        },
    }
}

fn row_rule_tone(shell: &Shell, record: &ProcessRecord) -> Option<Tone> {
    for rule in &shell.rules {
        if !rule.enabled {
            continue;
        }
        let matches = match rule.id {
            "new" => shell.new_keys.contains(&record.key),
            "suspended" => record.state == uninformer_model::ProcessState::Stopped,
            "root" => record.uid == 0,
            "unsigned" => matches!(&record.signature, FieldState::Value(info) if !info.signed),
            "helper-denied" => {
                record
                    .signature
                    .reason()
                    .or(record.handles.reason())
                    .is_some_and(|reason| reason.to_lowercase().contains("helper"))
            }
            _ => false,
        };
        if matches {
            return Some(rule.tone);
        }
    }
    None
}

fn build_services_page(shell: &Shell) -> PageData {
    let snapshot = shell.stores.services.load_full();
    let filter = shell.filter.to_lowercase();
    let mut rows = Vec::new();
    for service in &snapshot.services {
        let path = match &service.path {
            FieldState::Value(path) => path.clone(),
            FieldState::Unavailable(_) => String::new(),
        };
        let row_text = format!(
            "{} {} {} {} {} {}",
            service.label,
            service.state,
            service.pid.unwrap_or(0),
            service.service_type,
            service.domain,
            path
        );
        if !filtered(&row_text, &filter) {
            continue;
        }
        let target = RowTarget {
            id: format!("service:{}", service.label),
            process: service.pid.and_then(|pid| process_key_for_pid(shell, pid)),
            copy: Some(if path.is_empty() { service.label.clone() } else { path.clone() }),
        };
        rows.push(UiRow {
            target,
            depth: 0,
            has_children: false,
            collapsed: false,
            cells: vec![
                UiCell::text(service.label.clone(), Tone::Normal),
                UiCell::text(service.state.clone(), if service.state == "running" { Tone::Success } else { Tone::Muted }),
                UiCell::text(service.pid.map(|pid| pid.to_string()).unwrap_or_else(|| "Not running".to_string()), Tone::Muted),
                UiCell::text(service.service_type.clone(), Tone::Muted),
                UiCell::text(service.domain.clone(), Tone::Muted),
                UiCell::state(&service.path, Tone::Muted),
                UiCell::state(&service.description, Tone::Muted),
            ],
            tone: None,
        });
    }
    sort_ui_rows(&mut rows, shell.sort_column, shell.sort_desc);
    PageData {
        sections: vec![SectionData {
            id: "services",
            title: "Services",
            columns: SERVICE_COLUMNS,
            rows,
        }],
        sources: snapshot.sources.clone(),
        unavailable: snapshot.unavailable.clone(),
    }
}

fn build_network_page(shell: &Shell) -> PageData {
    let snapshot = shell.stores.network.load_full();
    let filter = shell.filter.to_lowercase();
    let mut flows = Vec::new();
    for (index, flow) in snapshot.flows.iter().enumerate() {
        let process = flow.process.value().cloned().unwrap_or_else(|| "Unknown".to_string());
        let row_text = format!(
            "{} {} {} {} {} {}",
            process, flow.pid, flow.proto, flow.local, flow.remote, flow.state
        );
        if !filtered(&row_text, &filter) {
            continue;
        }
        let target = RowTarget {
            id: format!("flow:{index}"),
            process: process_key_for_pid(shell, flow.pid),
            copy: Some(format!("{} -> {}", flow.local, flow.remote)),
        };
        flows.push(UiRow {
            target,
            depth: 0,
            has_children: false,
            collapsed: false,
            cells: vec![
                UiCell::text(process, Tone::Normal),
                UiCell::text(flow.pid.to_string(), Tone::Muted),
                UiCell::text(flow.proto.clone(), Tone::Muted),
                UiCell::text(flow.local.clone(), Tone::Normal),
                UiCell::text(flow.remote.clone(), Tone::Muted),
                UiCell::text(flow.state.clone(), Tone::Muted),
                flow_cell(&flow.rx_bps, &flow.rx_bytes),
                flow_cell(&flow.tx_bps, &flow.tx_bytes),
            ],
            tone: None,
        });
    }
    sort_ui_rows(&mut flows, shell.sort_column, shell.sort_desc);
    let mut interfaces = Vec::new();
    for interface in &snapshot.interfaces {
        let addresses = interface.addresses.join(", ");
        let target = RowTarget {
            id: format!("interface:{}", interface.name),
            process: None,
            copy: Some(addresses.clone()),
        };
        interfaces.push(UiRow {
            target,
            depth: 0,
            has_children: false,
            collapsed: false,
            cells: vec![
                UiCell::text(interface.name.clone(), Tone::Normal),
                UiCell::text(addresses, Tone::Muted),
                UiCell::text(if interface.up { "up" } else { "down" }, if interface.up { Tone::Success } else { Tone::Muted }),
                UiCell::text(format_bytes(interface.rx_bytes), Tone::Muted),
                UiCell::text(format_bytes(interface.tx_bytes), Tone::Muted),
                UiCell::text(format_rate(interface.rx_bps), Tone::Muted),
                UiCell::text(format_rate(interface.tx_bps), Tone::Muted),
            ],
            tone: if interface.loopback { Some(Tone::Muted) } else { None },
        });
    }
    PageData {
        sections: vec![
            SectionData {
                id: "network-flows",
                title: "Connections",
                columns: NETWORK_FLOW_COLUMNS,
                rows: flows,
            },
            SectionData {
                id: "network-interfaces",
                title: "Interfaces",
                columns: NETWORK_INTERFACE_COLUMNS,
                rows: interfaces,
            },
        ],
        sources: snapshot.sources.clone(),
        unavailable: snapshot.unavailable.clone(),
    }
}

fn flow_cell(rate: &FieldState<f32>, bytes: &FieldState<u64>) -> UiCell {
    match rate {
        FieldState::Value(value) => UiCell::text(format_rate(*value as f64), Tone::Muted),
        FieldState::Unavailable(reason) => UiCell {
            text: match bytes {
                FieldState::Value(bytes) => format_bytes(*bytes),
                FieldState::Unavailable(_) => "Unavailable".to_string(),
            },
            tone: Tone::Muted,
            spark: None,
            tooltip: Some(reason.clone()),
        },
    }
}

fn process_key_for_pid(shell: &Shell, pid: u32) -> Option<ProcessKey> {
    shell
        .stores
        .processes
        .load_full()
        .rows
        .iter()
        .find(|row| row.key.pid == pid)
        .map(|row| row.key)
}

fn sort_ui_rows(rows: &mut [UiRow], column: usize, descending: bool) {
    rows.sort_by(|left, right| {
        let left_text = left
            .cells
            .get(column)
            .map(|cell| cell.text.to_lowercase())
            .unwrap_or_default();
        let right_text = right
            .cells
            .get(column)
            .map(|cell| cell.text.to_lowercase())
            .unwrap_or_default();
        let order = match (left_text.parse::<f64>(), right_text.parse::<f64>()) {
            (Ok(left), Ok(right)) => left.total_cmp(&right),
            _ => left_text.cmp(&right_text),
        };
        if descending { order.reverse() } else { order }
    });
}

fn table_header(
    id: &'static str,
    columns: &'static [ColumnSpec],
    shell: &mut Shell,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let theme = cx.theme().colors;
    let mut row = div()
        .id(ElementId::Name(format!("header-row-{}", id).into()))
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .text_size(px(12.0))
        .text_color(theme.muted_foreground);
    for (index, column) in columns.iter().enumerate() {
        let sorted = shell.sort_column == index;
        let descending = shell.sort_desc;
        let column_id = column.id;
        let mut cell = div()
            .id(ElementId::Name(format!("header-{}-{}", id, index).into()))
            .w(px(column.width))
            .h_full()
            .flex()
            .items_center()
            .px(px(4.0))
            .gap_1()
            .overflow_hidden()
            .when(column.right, |this| this.justify_end())
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.sort_column == index {
                    this.sort_desc = !this.sort_desc;
                } else {
                    this.sort_column = index;
                    this.sort_desc = true;
                }
                this.process.set_sort(column_id, this.sort_desc);
                cx.notify();
            }))
            .child(div().child(column.label));
        if sorted {
            cell = cell.child(
                Icon::new(if descending {
                    IconName::ArrowDown
                } else {
                    IconName::ArrowUp
                })
                .size(px(9.0))
                .text_color(theme.muted_foreground),
            );
        }
        row = row.child(cell);
    }
    row.into_any_element()
}

fn source_strip(sources: Vec<SourceStatus>, cx: &App) -> AnyElement {
    let theme = cx.theme().colors;
    let mut strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .flex_shrink_0()
        .overflow_hidden()
        .text_size(px(12.0));
    for source in sources {
        let tone = match source.state {
            SourceState::Available => theme.success,
            SourceState::Denied => theme.warning,
            SourceState::Unsupported => theme.muted_foreground,
            SourceState::Error => theme.danger,
            _ => theme.muted_foreground,
        };
        strip = strip.child(
            div()
                .px_1()
                .rounded(px(3.0))
                .border_1()
                .border_color(theme.border)
                .text_color(tone)
                .child(source.label),
        );
    }
    strip.into_any_element()
}

struct VisibleRow {
    record: usize,
    depth: usize,
    has_children: bool,
}

pub struct ProcessTableDelegate {
    table: ProcessTable,
    filter: String,
    filter_lower: String,
    visible: Vec<VisibleRow>,
    collapsed: HashSet<ProcessKey>,
    sort: String,
    sort_desc: bool,
    caps: Arc<CapabilitySet>,
}

impl ProcessTableDelegate {
    pub fn new(table: ProcessTable, caps: Arc<CapabilitySet>) -> Self {
        let mut delegate = Self {
            table,
            filter: String::new(),
            filter_lower: String::new(),
            visible: Vec::new(),
            collapsed: HashSet::new(),
            sort: "cpu".to_string(),
            sort_desc: true,
            caps,
        };
        delegate.rebuild();
        delegate
    }

    pub fn set_table(&mut self, table: ProcessTable, caps: Arc<CapabilitySet>) {
        let existing: HashSet<ProcessKey> = self.table.rows.iter().map(|row| row.key).collect();
        let current: HashSet<ProcessKey> = table.rows.iter().map(|row| row.key).collect();
        self.collapsed
            .retain(|key| existing.contains(key) && current.contains(key));
        self.table = table;
        self.caps = caps;
        self.rebuild();
    }

    pub fn set_sort(&mut self, id: &str, descending: bool) {
        self.sort = id.to_string();
        self.sort_desc = descending;
        self.rebuild();
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter_lower = filter.to_lowercase();
        self.filter = filter;
        self.rebuild();
    }

    pub fn key_at(&self, row: usize) -> Option<ProcessKey> {
        self.visible
            .get(row)
            .and_then(|visible| self.table.rows.get(visible.record))
            .map(|record| record.key)
    }

    pub fn record_at(&self, row: usize) -> Option<&ProcessRecord> {
        self.visible
            .get(row)
            .and_then(|visible| self.table.rows.get(visible.record))
    }

    pub fn toggle_key(&mut self, key: ProcessKey) {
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
            "{} {} {} {} {} {} {}",
            record.name.to_lowercase(),
            record.key.pid,
            record.user.to_lowercase(),
            record.state.label().to_lowercase(),
            record
                .exe
                .value()
                .map(|value| value.to_lowercase())
                .unwrap_or_default(),
            record
                .cmdline
                .value()
                .map(|args| args.join(" ").to_lowercase())
                .unwrap_or_default(),
            record
                .bundle_id
                .value()
                .map(|value| value.to_lowercase())
                .unwrap_or_default()
        );
        haystack.contains(&self.filter_lower)
    }

    fn compare(&self, left: usize, right: usize) -> std::cmp::Ordering {
        let left = &self.table.rows[left];
        let right = &self.table.rows[right];
        let order = match self.sort.as_str() {
            "name" => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
            "pid" => left.key.pid.cmp(&right.key.pid),
            "cpu" => left.cpu_percent.total_cmp(&right.cpu_percent),
            "memory" => left.memory_bytes.cmp(&right.memory_bytes),
            "disk-read" => left.disk_read_bps.total_cmp(&right.disk_read_bps),
            "disk-write" => left.disk_write_bps.total_cmp(&right.disk_write_bps),
            "network" => network_total(left).total_cmp(&network_total(right)),
            "handles" => {
                let left = left.handles.value().copied().unwrap_or(0);
                let right = right.handles.value().copied().unwrap_or(0);
                left.cmp(&right)
            }
            "gpu" => {
                let left = left.gpu_percent.value().copied().unwrap_or(0.0);
                let right = right.gpu_percent.value().copied().unwrap_or(0.0);
                left.total_cmp(&right)
            }
            "threads" => left.threads.cmp(&right.threads),
            "user" => left.user.to_lowercase().cmp(&right.user.to_lowercase()),
            "state" => left.state.label().cmp(right.state.label()),
            "signature" => signature_sort(left).cmp(&signature_sort(right)),
            _ => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        };
        if self.sort_desc { order.reverse() } else { order }
    }

    pub fn visible_len(&self) -> usize {
        self.visible.len()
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
        let mut stack: Vec<(usize, usize)> = roots.iter().rev().copied().map(|index| (index, 0)).collect();
        while let Some((index, depth)) = stack.pop() {
            let row = &rows[index];
            if !self.matches_filter(row) {
                continue;
            }
            let child_count = children.get(&index).map_or(0, Vec::len);
            visible.push(VisibleRow {
                record: index,
                depth,
                has_children: child_count > 0,
            });
            if child_count > 0 && !self.collapsed.contains(&row.key) {
                let child_rows = &children[&index];
                for child in child_rows.iter().rev() {
                    stack.push((*child, depth + 1));
                }
            }
        }
        self.visible = visible;
    }
}

fn network_total(record: &ProcessRecord) -> f32 {
    record.net_rx_bps.value().copied().unwrap_or(0.0)
        + record.net_tx_bps.value().copied().unwrap_or(0.0)
}

fn signature_sort(record: &ProcessRecord) -> (bool, String) {
    match &record.signature {
        FieldState::Value(info) => (
            info.signed,
            info.identifier.clone().unwrap_or_default(),
        ),
        FieldState::Unavailable(reason) => (false, reason.clone()),
    }
}

impl Shell {
    fn context_menu(&mut self, state: ContextMenuState, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let actions = if state.target.process.is_some() {
            PROCESS_ACTIONS
        } else {
            GENERIC_ACTIONS
        };
        let mut menu = div()
            .id("context-menu")
            .absolute()
            .left(px(state.x.max(8.0)))
            .top(px(state.y.max(8.0)))
            .w(px(248.0))
            .flex()
            .flex_col()
            .py_1()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(5.0))
            .shadow_md()
            .text_size(px(12.0))
            .occlude();
        for action in actions {
            let target = state.target.clone();
            let id = action.id;
            let handler = action.handler;
            menu = menu.child(
                div()
                    .id(ElementId::Name(format!("context-action-{}", id).into()))
                    .h(px(24.0))
                    .px_3()
                    .flex()
                    .items_center()
                    .hover(|this| this.bg(theme.accent.opacity(0.22)))
                    .child(action.label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context = None;
                        (handler)(this, &target, cx);
                    })),
            );
            if id == "resume" || id == "copy" || id == "priority-normal" {
                menu = menu.child(
                    div()
                        .h(px(1.0))
                        .w_full()
                        .bg(theme.border),
                );
            }
        }
        menu.into_any_element()
    }

    fn spark_tooltip(&mut self, hover: SparkHover, _cx: &mut Context<Self>) -> AnyElement {
        let theme = _cx.theme().colors;
        div()
            .absolute()
            .left(px(hover.x + 10.0))
            .top(px(hover.y + 12.0))
            .px_2()
            .py_1()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(4.0))
            .text_size(px(12.0))
            .child(format!("{}s ago · {:.1}%", hover.age, hover.value))
            .occlude()
            .into_any_element()
    }

    fn rules_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut list = div().flex().flex_col().gap_2();
        for index in 0..self.rules.len() {
            let rule = self.rules[index].clone();
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(26.0))
                    .gap_3()
                    .child(div().w(px(140.0)).child(rule.label))
                    .child(
                        div()
                            .w(px(70.0))
                            .h(px(14.0))
                            .rounded(px(3.0))
                            .bg(tone_color(rule.tone, theme).opacity(0.35)),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(("rule-toggle", index))
                            .label(if rule.enabled { "On" } else { "Off" })
                            .compact()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(rule) = this.rules.get_mut(index) {
                                    rule.enabled = !rule.enabled;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        modal_panel(
            "Highlight rules",
            list.into_any_element(),
            cx,
            |this| this.rules_open = false,
            None,
        )
    }

    fn settings_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut content = div().flex().flex_col().gap_3();
        content = content.child(section_label("Appearance", theme));
        let mut appearance_row = div().flex().flex_row().gap_2();
        for mode in [AppearanceMode::System, AppearanceMode::Light, AppearanceMode::Dark] {
            appearance_row = appearance_row.child(
                Button::new(mode.label())
                    .label(mode.label())
                    .compact()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_appearance(mode, cx);
                    })),
            );
        }
        content = content.child(appearance_row);
        content = content.child(section_label("Tray", theme));
        content = content.child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(
                    Button::new("tray-graph")
                        .label("Graph")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tray_display = TrayDisplayMode::Graph;
                            update_ui_settings(|settings| {
                                settings.appearance = this.appearance;
                                settings.tray_display = this.tray_display;
                            });
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("tray-text")
                        .label("Text")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tray_display = TrayDisplayMode::Text;
                            update_ui_settings(|settings| {
                                settings.appearance = this.appearance;
                                settings.tray_display = this.tray_display;
                            });
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("tray-both")
                        .label("Graph and text")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tray_display = TrayDisplayMode::Both;
                            update_ui_settings(|settings| {
                                settings.appearance = this.appearance;
                                settings.tray_display = this.tray_display;
                            });
                            cx.notify();
                        })),
                ),
        );
        content = content.child(section_label("Capabilities", theme));
        let caps = self.stores.caps.load_full();
        content = content.child(
            div()
                .text_size(px(12.0))
                .text_color(theme.muted_foreground)
                .child(format!("{} · {}", caps.helper_label(), caps.helper_detail)),
        );
        content = content.child(
            Button::new("open-rules")
                .label("Highlight rules")
                .compact()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings_open = false;
                    this.rules_open = true;
                    cx.notify();
                })),
        );
        modal_panel(
            "Settings",
            content.into_any_element(),
            cx,
            |this| this.settings_open = false,
            None,
        )
    }

    fn run_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut content = div().flex().flex_col().gap_3();
        content = content.child(section_label("Executable", theme));
        content = content.child(Input::new(&self.run_path).w_full());
        content = content.child(section_label("Arguments", theme));
        content = content.child(Input::new(&self.run_args).w_full());
        if let Some(error) = &self.run_error {
            content = content.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }
        content = content.child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("run-cancel")
                        .label("Cancel")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.run_open = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("run-start")
                        .label("Run")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| this.run_selected_command(cx))),
                ),
        );
        modal_panel(
            "Run new process",
            content.into_any_element(),
            cx,
            |this| this.run_open = false,
            None,
        )
    }
}

fn section_label(label: &str, theme: ThemeColor) -> AnyElement {
    div()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(label.to_string())
        .into_any_element()
}

fn modal_panel(
    title: &str,
    content: AnyElement,
    cx: &mut Context<Shell>,
    close: fn(&mut Shell),
    width: Option<f32>,
) -> AnyElement {
    let theme = cx.theme().colors;
    let close = close;
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::rgb(0x000000).opacity(0.45))
        .occlude()
        .child(
            div()
                .w(px(width.unwrap_or(560.0)))
                .max_h(px(620.0))
                .flex()
                .flex_col()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .rounded(px(6.0))
                .shadow_lg()
                .child(
                    div()
                        .h(px(36.0))
                        .px_3()
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(12.0))
                        .child(title.to_string())
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("modal-close")
                                .child(Icon::new(IconName::X))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    close(this);
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().p_3().flex_1().overflow_hidden().child(content)),
        )
        .into_any_element()
}

const PROCESS_ACTIONS: &[ActionSpec] = &[
    ActionSpec { id: "details", label: "Details", handler: action_details },
    ActionSpec { id: "kill", label: "Kill", handler: action_kill },
    ActionSpec { id: "suspend", label: "Suspend", handler: action_suspend },
    ActionSpec { id: "resume", label: "Resume", handler: action_resume },
    ActionSpec { id: "priority-normal", label: "Priority: Normal", handler: action_priority_normal },
    ActionSpec { id: "priority-high", label: "Priority: High", handler: action_priority_high },
    ActionSpec { id: "priority-low", label: "Priority: Low", handler: action_priority_low },
    ActionSpec { id: "qos", label: "QoS: User initiated", handler: action_qos },
    ActionSpec { id: "copy", label: "Copy path", handler: action_copy },
    ActionSpec { id: "open", label: "Open executable", handler: action_open },
    ActionSpec { id: "reveal", label: "Reveal executable", handler: action_reveal },
];

const GENERIC_ACTIONS: &[ActionSpec] = &[
    ActionSpec { id: "details", label: "Process details", handler: action_details_or_select },
    ActionSpec { id: "copy", label: "Copy address / path", handler: action_copy },
];

fn action_details(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    if let Some(key) = target.process {
        this.open_details(key, cx);
    } else {
        this.set_notice("No process is associated with this row", Tone::Muted, cx);
    }
}

fn action_details_or_select(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    if let Some(key) = target.process {
        this.open_details(key, cx);
    } else {
        action_copy(this, target, cx);
    }
}

fn action_kill(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_KILL, None, cx);
}

fn action_suspend(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_SUSPEND, None, cx);
}

fn action_resume(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_RESUME, None, cx);
}

fn action_priority_normal(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_PRIORITY, Some("0"), cx);
}

fn action_priority_high(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_PRIORITY, Some("-10"), cx);
}

fn action_priority_low(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_PRIORITY, Some("10"), cx);
}

fn action_qos(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    apply_process_action(this, target, ACTION_QOS, Some("User initiated"), cx);
}

fn apply_process_action(
    this: &mut Shell,
    target: &RowTarget,
    action_id: &str,
    value: Option<&str>,
    cx: &mut Context<Shell>,
) {
    let Some(key) = target.process else {
        this.set_notice("This row has no process target", Tone::Muted, cx);
        return;
    };
    let action = match value {
        Some(value) => uninformer_model::ProcessAction::with_value(action_id, value),
        None => uninformer_model::ProcessAction::new(action_id),
    };
    match this.stores.platform.process_action(key, action) {
        Ok(()) => this.set_notice("Action completed", Tone::Success, cx),
        Err(error) => this.set_notice(error, Tone::Danger, cx),
    }
}

fn action_copy(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    let Some(text) = target.copy.clone() else {
        this.set_notice("Nothing to copy for this row", Tone::Muted, cx);
        return;
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    this.set_notice("Copied", Tone::Success, cx);
}

fn action_open(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    let Some(path) = target.copy.clone() else {
        this.set_notice("No executable path is available", Tone::Muted, cx);
        return;
    };
    match launch::open_path(&path, false) {
        Ok(()) => this.set_notice("Opened", Tone::Success, cx),
        Err(error) => this.set_notice(error, Tone::Danger, cx),
    }
}

fn action_reveal(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    let Some(path) = target.copy.clone() else {
        this.set_notice("No executable path is available", Tone::Muted, cx);
        return;
    };
    match launch::open_path(&path, true) {
        Ok(()) => this.set_notice("Revealed", Tone::Success, cx),
        Err(error) => this.set_notice(error, Tone::Danger, cx),
    }
}

#[derive(Clone)]
struct ChartHover {
    relative: Option<f32>,
    index: Option<usize>,
    origin: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl Default for ChartHover {
    fn default() -> Self {
        Self {
            relative: None,
            index: None,
            origin: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
        }
    }
}

#[derive(Default)]
struct ChartState {
    range: u64,
    hover: HashMap<String, ChartHover>,
    hidden: HashMap<String, HashSet<usize>>,
}

impl ChartState {
    fn new(range: u64) -> Self {
        Self {
            range,
            ..Self::default()
        }
    }

    fn forget_hover(&mut self, id: &str) {
        if let Some(hover) = self.hover.get_mut(id) {
            hover.relative = None;
            hover.index = None;
        }
    }
}

trait ChartHost {
    fn chart_state(&mut self) -> &mut ChartState;
    fn persist_chart_state(&self) {}
}

#[derive(Clone)]
struct ChartSeries {
    name: String,
    values: Vec<f32>,
    color: Hsla,
}

fn slice_last(values: &[f32], seconds: u64) -> Vec<f32> {
    let count = (seconds as usize).min(values.len());
    values[values.len().saturating_sub(count)..].to_vec()
}

fn chart_element<T: ChartHost + 'static>(
    host: &mut T,
    cx: &mut Context<T>,
    id: &str,
    title: &str,
    series: Vec<ChartSeries>,
    percent: bool,
    suffix: &'static str,
    stacked: bool,
) -> AnyElement {
    let theme = cx.theme().colors;
    let id = id.to_string();
    let range = host.chart_state().range;
    let origin = host
        .chart_state()
        .hover
        .entry(id.clone())
        .or_default()
        .origin
        .clone();
    let state = host.chart_state().hover.get(&id).cloned().unwrap_or_default();
    let hidden = host
        .chart_state()
        .hidden
        .get(&id)
        .cloned()
        .unwrap_or_default();
    let max_sample = series
        .iter()
        .enumerate()
        .filter(|(index, _)| !hidden.contains(index))
        .flat_map(|(_, series)| series.values.iter().copied())
        .fold(0.0f32, f32::max);
    let max = if percent {
        100.0
    } else {
        (max_sample * 1.15).max(1.0)
    };
    let tooltip = state.index.map(|index| {
        let age = series
            .iter()
            .map(|series| series.values.len())
            .max()
            .unwrap_or(0)
            .saturating_sub(1)
            .saturating_sub(index);
        let lines: Vec<String> = series
            .iter()
            .enumerate()
            .filter(|(series_index, _)| !hidden.contains(series_index))
            .map(|(_, series)| {
                let value = series.values.get(index).copied().unwrap_or(0.0);
                format!("{}: {:.1}{}", series.name, value, suffix)
            })
            .collect();
        format!("-{}s · {}", age, lines.join(" · "))
    });
    let tooltip_left = state.relative.map(|relative| {
        let (left, _, width, _) = origin.get();
        left + relative * width
    });

    let values_for_canvas = series.clone();
    let hidden_for_canvas = hidden.clone();
    let origin_for_canvas = origin.clone();
    let hover_for_canvas = state.relative;
    let grid = theme.border;
    let canvas = canvas(
        move |bounds, _window, _cx| {
            (
                bounds,
                values_for_canvas.clone(),
                hidden_for_canvas.clone(),
                origin_for_canvas.clone(),
                hover_for_canvas,
                max,
                grid,
                stacked,
            )
        },
        move |_, (bounds, series, hidden, origin, hover, max, grid, stacked), window, _cx| {
            origin.set((
                bounds.origin.x.as_f32(),
                bounds.origin.y.as_f32(),
                bounds.size.width.as_f32(),
                bounds.size.height.as_f32(),
            ));
            let left = bounds.origin.x.as_f32();
            let top = bounds.origin.y.as_f32();
            let width = bounds.size.width.as_f32().max(1.0);
            let height = bounds.size.height.as_f32().max(1.0);
            for step in 0..=4 {
                let y = top + height * step as f32 / 4.0;
                let mut path = PathBuilder::stroke(px(1.0));
                path.move_to(point(px(left), px(y)));
                path.line_to(point(px(left + width), px(y)));
                if let Ok(path) = path.build() {
                    let _ = window.paint_path(path, grid.opacity(0.55));
                }
            }
            let mut stack_base = vec![0.0f32; series.iter().map(|s| s.values.len()).max().unwrap_or(0)];
            for (series_index, series) in series.iter().enumerate() {
                if hidden.contains(&series_index) || series.values.len() < 2 {
                    continue;
                }
                let mut fill = PathBuilder::fill();
                let mut line = PathBuilder::stroke(px(1.4));
                let mut started = false;
                let mut top_points = Vec::with_capacity(series.values.len());
                let mut bottom_points = Vec::with_capacity(series.values.len());
                for (index, value) in series.values.iter().enumerate() {
                    let x = left + index as f32 / (series.values.len() - 1) as f32 * width;
                    let base = if stacked { stack_base[index] } else { 0.0 };
                    let value = if stacked { base + *value } else { *value };
                    let y = top + height - (value.clamp(0.0, max) / max) * (height - 4.0) - 2.0;
                    let base_y = top + height - (base.clamp(0.0, max) / max) * (height - 4.0) - 2.0;
                    top_points.push((x, y));
                    bottom_points.push((x, base_y));
                    if !started {
                        line.move_to(point(px(x), px(y)));
                        started = true;
                    } else {
                        line.line_to(point(px(x), px(y)));
                    }
                    if stacked {
                        stack_base[index] = value;
                    }
                }
                if let Some((x, y)) = top_points.first().copied() {
                    fill.move_to(point(px(x), px(y)));
                }
                for (x, y) in top_points.iter().skip(1) {
                    fill.line_to(point(px(*x), px(*y)));
                }
                for (x, y) in bottom_points.iter().rev() {
                    fill.line_to(point(px(*x), px(*y)));
                }
                fill.close();
                if let Ok(path) = fill.build() {
                    let _ = window.paint_path(
                        path,
                        linear_gradient(
                            0.0,
                            linear_color_stop(series.color.opacity(0.30), 0.0),
                            linear_color_stop(series.color, 1.0),
                        ),
                    );
                }
                if let Ok(path) = line.build() {
                    let _ = window.paint_path(path, series.color);
                }
            }
            if let Some(relative) = hover {
                let x = left + relative.clamp(0.0, 1.0) * width;
                let mut path = PathBuilder::stroke(px(1.0));
                path.move_to(point(px(x), px(top)));
                path.line_to(point(px(x), px(top + height)));
                if let Ok(path) = path.build() {
                    let _ = window.paint_path(path, grid);
                }
            }
        },
    );

    let mut header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_string()),
        )
        .child(div().flex_1());
    for (index, series) in series.iter().enumerate() {
        let id_for_toggle = id.clone();
        let series_name = series.name.clone();
        let color = series.color;
        let hidden_series = hidden.contains(&index);
        header = header.child(
            div()
                .id(ElementId::Name(format!("series-{}-{}", id, index).into()))
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .text_size(px(12.0))
                .text_color(if hidden_series {
                    theme.muted_foreground
                } else {
                    color
                })
                .child(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded(px(2.0))
                        .bg(if hidden_series { theme.muted_foreground } else { color }),
                )
                .child(series_name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let state = this.chart_state();
                    let hidden = state.hidden.entry(id_for_toggle.clone()).or_default();
                    if !hidden.remove(&index) {
                        hidden.insert(index);
                    }
                    this.persist_chart_state();
                    cx.notify();
                })),
        );
    }

    let mut element = div()
        .flex_1()
        .min_w(px(240.0))
        .h(px(168.0))
        .p_2()
        .border_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .gap_1()
        .child(header)
        .child(
            div()
                .relative()
                .flex_1()
                .child(canvas.size_full())
                .child(
                    div()
                        .absolute()
                        .left(px(2.0))
                        .top(px(0.0))
                        .text_size(px(8.0))
                        .text_color(theme.muted_foreground)
                        .child(format!("{max:.0}{suffix}")),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(2.0))
                        .bottom(px(0.0))
                        .text_size(px(8.0))
                        .text_color(theme.muted_foreground)
                        .child("0"),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(2.0))
                        .bottom(px(0.0))
                        .text_size(px(8.0))
                        .text_color(theme.muted_foreground)
                        .child(format!("-{range}s")),
                )
                .when_some(tooltip, |this, text| {
                    this.child(
                        div()
                            .absolute()
                            .left(px(tooltip_left.unwrap_or(4.0)))
                            .top(px(2.0))
                            .px_2()
                            .py_1()
                            .bg(theme.popover)
                            .border_1()
                            .border_color(theme.border)
                            .rounded(px(3.0))
                            .text_size(px(12.0))
                            .child(text),
                    )
                }),
        );
    let origin_for_hover = origin.clone();
    let id_for_move = id.clone();
    let id_for_exit = id.clone();
    let series_lengths: Vec<usize> = series.iter().map(|series| series.values.len()).collect();
    element = element
        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
            let (left, _, width, _) = origin_for_hover.get();
            if width <= 0.0 {
                return;
            }
            let relative = ((event.position.x.as_f32() - left) / width).clamp(0.0, 1.0);
            let max_len = series_lengths.iter().copied().max().unwrap_or(0);
            if max_len == 0 {
                return;
            }
            let index = (relative * (max_len.saturating_sub(1)) as f32).round() as usize;
            let hover = this
                .chart_state()
                .hover
                .entry(id_for_move.clone())
                .or_default();
            hover.relative = Some(relative);
            hover.index = Some(index);
            cx.notify();
        }))
        .on_mouse_exit(cx.listener(move |this, _, _, cx| {
            this.chart_state().forget_hover(&id_for_exit);
            cx.notify();
        }));
    element.into_any_element()
}


struct DetailTabSpec {
    id: &'static str,
    label: &'static str,
    body: fn(&mut DetailsView, &mut Context<DetailsView>) -> AnyElement,
}

struct DetailsView {
    key: ProcessKey,
    stores: Arc<Stores>,
    tab: usize,
    charts: ChartState,
    cpu_history: Vec<f32>,
    mem_history: Vec<f32>,
    disk_history: Vec<f32>,
    net_history: Vec<f32>,
    last_history: Instant,
    last_bounds: Option<WindowGeometry>,
    range_open: bool,
    _task: Task<()>,
}

impl ChartHost for DetailsView {
    fn chart_state(&mut self) -> &mut ChartState {
        &mut self.charts
    }

    fn persist_chart_state(&self) {
        update_ui_settings(|settings| {
            settings.hidden_series = self.charts.hidden.clone();
        });
    }
}

impl Drop for DetailsView {
    fn drop(&mut self) {
        if let Some(bounds) = self.last_bounds {
            update_ui_settings(|settings| settings.details_bounds = Some(bounds));
        }
    }
}

const DETAIL_TABS: &[DetailTabSpec] = &[
    DetailTabSpec { id: "general", label: "General", body: details_general },
    DetailTabSpec { id: "performance", label: "Performance", body: details_performance },
    DetailTabSpec { id: "threads", label: "Threads", body: details_threads },
    DetailTabSpec { id: "modules", label: "Modules", body: details_modules },
    DetailTabSpec { id: "handles", label: "Handles", body: details_handles },
    DetailTabSpec { id: "network", label: "Network", body: details_network },
    DetailTabSpec { id: "memory", label: "Memory map", body: details_memory },
    DetailTabSpec { id: "environment", label: "Environment", body: details_environment },
    DetailTabSpec { id: "security", label: "Security", body: details_security },
];

impl DetailsView {
    fn new(
        key: ProcessKey,
        stores: Arc<Stores>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        stores.request_details(key);
        let settings = load_settings();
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
        let mut charts = ChartState::new(settings.details_range);
        charts.hidden = settings.hidden_series.clone();
        Self {
            key,
            stores,
            tab: 0,
            charts,
            cpu_history: Vec::new(),
            mem_history: Vec::new(),
            disk_history: Vec::new(),
            net_history: Vec::new(),
            last_history: Instant::now() - Duration::from_secs(2),
            last_bounds: None,
            range_open: false,
            _task: task,
        }
    }

    fn record(&self) -> Option<ProcessRecord> {
        self.stores
            .processes
            .load_full()
            .find(self.key)
            .cloned()
    }

    fn sample_history(&mut self, record: &ProcessRecord) {
        if self.last_history.elapsed() < Duration::from_millis(900) {
            return;
        }
        self.last_history = Instant::now();
        self.cpu_history.push(record.cpu_percent);
        self.mem_history.push(record.memory_bytes as f32 / 1024.0 / 1024.0);
        self.disk_history
            .push((record.disk_read_bps + record.disk_write_bps) as f32 / 1024.0);
        let net = record.net_rx_bps.value().copied().unwrap_or(0.0)
            + record.net_tx_bps.value().copied().unwrap_or(0.0);
        self.net_history.push(net / 1024.0);
        for history in [
            &mut self.cpu_history,
            &mut self.mem_history,
            &mut self.disk_history,
            &mut self.net_history,
        ] {
            if history.len() > 3600 {
                history.remove(0);
            }
        }
    }

    fn range_buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let range = self.charts.range;
        let current = CHART_RANGE_OPTIONS
            .iter()
            .find(|(seconds, _)| *seconds == range)
            .map(|(_, label)| *label)
            .unwrap_or("5m");
        let mut control = div().relative().flex().flex_col();
        control = control.child(
            div()
                .id("detail-range-button")
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(px(3.0))
                .border_1()
                .border_color(theme.border)
                .text_size(px(12.0))
                .child(current)
                .child(Icon::new(IconName::ChevronDown).size(px(12.0)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.range_open = !this.range_open;
                    cx.notify();
                })),
        );
        if self.range_open {
            let mut menu = div()
                .absolute()
                .top(px(30.0))
                .right(px(0.0))
                .w(px(90.0))
                .flex()
                .flex_col()
                .p_1()
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .rounded(px(4.0))
                .occlude();
            for (seconds, label) in CHART_RANGE_OPTIONS {
                menu = menu.child(
                    div()
                        .id(("detail-range-option", seconds))
                        .px_2()
                        .py_1()
                        .text_size(px(12.0))
                        .when(self.charts.range == seconds, |this| this.text_color(theme.accent))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.charts.range = seconds;
                            this.range_open = false;
                            update_ui_settings(|settings| settings.details_range = seconds);
                            cx.notify();
                        })),
                );
            }
            control = control.child(menu);
        }
        control.into_any_element()
    }
}

impl Render for DetailsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().colors;
        let bounds = window.bounds();
        self.last_bounds = Some((
            bounds.origin.x.as_f32(),
            bounds.origin.y.as_f32(),
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        ));
        let record = self.record();
        let Some(record) = record else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.background)
                .text_color(theme.muted_foreground)
                .child("Process exited")
                .into_any_element();
        };
        self.sample_history(&record);
        let details = self.stores.details.load_full();
        let details_current = details.key == self.key && details.generation > 0;
        let mut tabs = div()
            .flex()
            .flex_row()
            .gap_4()
            .h(px(30.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border);
        for (index, tab) in DETAIL_TABS.iter().enumerate() {
            let active = index == self.tab;
            let tab_id = tab.id;
            tabs = tabs.child(
                div()
                    .id(ElementId::Name(format!("detail-tab-{}", tab_id).into()))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(if active { theme.foreground } else { theme.muted_foreground })
                    .when(active, |this| {
                        this.border_b_2().border_color(theme.accent)
                    })
                    .child(tab.label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = index;
                        cx.notify();
                    })),
            );
        }
        let body = if details_current {
            (DETAIL_TABS[self.tab].body)(self, cx)
        } else {
            section_message(
                "Process details are unavailable for this process",
                Tone::Warning,
                cx,
            )
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(36.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(record.name.clone()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "PID {} · {} · {}",
                        record.key.pid,
                        record.user,
                        record.state.label()
                    )),
            )
            .when_some(record.arch.value(), |this, arch| {
                this.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(if arch.translated { theme.warning } else { theme.muted_foreground })
                        .child(if arch.translated {
                            format!("{} translated", arch.label)
                        } else {
                            arch.label.clone()
                        }),
                )
            })
            .child(div().flex_1())
            .child(self.range_buttons(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(tabs)
            .child(div().flex_1().min_h(px(0.0)).p_2().child(body))
            .into_any_element()
    }
}

fn section_message(message: &str, tone: Tone, cx: &App) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_size(px(12.0))
        .text_color(tone_color(tone, cx.theme().colors))
        .child(message.to_string())
        .into_any_element()
}

fn details_general(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let Some(record) = view.record() else {
        return section_message("Process exited", Tone::Muted, cx);
    };
    let theme = cx.theme().colors;
    let details = view.stores.details.load_full();
    let mut rows: Vec<(&'static str, String)> = vec![
        ("PID", record.key.pid.to_string()),
        ("Parent PID", record.ppid.to_string()),
        ("User", format!("{} ({})", record.user, record.uid)),
        ("State", record.state.label().to_string()),
        ("CPU", record.cpu_label()),
        ("Memory", format_bytes(record.memory_bytes)),
        ("Threads", record.threads.to_string()),
        ("Handles", field_or_dash(&record.handles)),
        ("Ports", field_or_dash(&record.ports)),
        ("Disk read", format_rate(record.disk_read_bps as f64)),
        ("Disk write", format_rate(record.disk_write_bps as f64)),
        ("IO read", format_bytes(record.io_read_bytes)),
        ("IO write", format_bytes(record.io_write_bytes)),
        ("Energy", match &record.energy_nj {
            FieldState::Value(value) => format!("{:.3} J", *value as f64 / 1_000_000_000.0),
            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
        }),
        ("Executable", field_or_reason(&record.exe)),
        ("Command line", match &details.cmdline {
            FieldState::Value(args) => args.join(" "),
            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
        }),
        ("Working directory", field_or_reason(&details.cwd)),
        ("Bundle", field_or_reason(&details.bundle_id)),
        ("launchd label", field_or_reason(&details.launchd_label)),
        ("Architecture", match &record.arch {
            FieldState::Value(arch) => arch.label.clone(),
            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
        }),
    ];
    rows.retain(|(_, value)| !value.is_empty());
    let mut content = div().flex().flex_col().gap_1().p_2();
    for (label, value) in rows {
        content = content.child(
            div()
                .flex()
                .flex_row()
                .min_h(px(22.0))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .w(px(140.0))
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().text_size(px(12.0)).child(value)),
        );
    }
    content.into_any_element()
}

fn field_or_reason<T: ToString>(value: &FieldState<T>) -> String {
    match value {
        FieldState::Value(value) => value.to_string(),
        FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
    }
}

fn details_performance(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let range = view.charts.range;
    let cpu = slice_last(&view.cpu_history, range);
    let mem = slice_last(&view.mem_history, range);
    let disk = slice_last(&view.disk_history, range);
    let theme = cx.theme().colors;
    let cpu_chart = chart_element(
        view,
        cx,
        "detail-cpu",
        "CPU",
        vec![ChartSeries { name: "CPU".into(), values: cpu, color: theme.success }],
        true,
        "%",
        false,
    );
    let mem_chart = chart_element(
        view,
        cx,
        "detail-memory",
        "Memory",
        vec![ChartSeries { name: "Memory".into(), values: mem, color: theme.info }],
        false,
        " MB",
        false,
    );
    let disk_chart = chart_element(
        view,
        cx,
        "detail-disk",
        "Disk",
        vec![ChartSeries { name: "Disk".into(), values: disk, color: theme.warning }],
        false,
        " KB/s",
        false,
    );
    let mut content = div().flex().flex_col().gap_2();
    content = content.child(div().flex().flex_row().gap_2().child(cpu_chart).child(mem_chart));
    content = content.child(div().flex().flex_row().gap_2().child(disk_chart));
    content.into_any_element()
}

fn details_threads(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.threads {
        FieldState::Value(threads) => {
            let rows = threads
                .iter()
                .map(|thread| {
                    vec![
                        thread.id.to_string(),
                        thread.name.value().cloned().unwrap_or_else(|| "Unnamed".to_string()),
                        thread.state.label().to_string(),
                        format!("{:.1}%", thread.cpu_percent),
                        thread.priority.to_string(),
                        format!("{:.2}s", (thread.user_time_ns + thread.system_time_ns) as f64 / 1_000_000_000.0),
                    ]
                })
                .collect();
            table_element(
                "detail-threads-table",
                &[("TID", 100.0), ("Name", 300.0), ("State", 100.0), ("CPU", 80.0), ("Priority", 70.0), ("CPU time", 100.0)],
                rows,
                "No threads are readable",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn details_modules(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.modules {
        FieldState::Value(modules) => {
            let rows = modules
                .iter()
                .map(|module| {
                    vec![
                        module.path.clone(),
                        format!("{:#x}", module.base),
                        format_bytes(module.size),
                        match &module.signature {
                            FieldState::Value(info) => {
                                if info.signed { "signed".to_string() } else { "unsigned".to_string() }
                            }
                            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
                        },
                    ]
                })
                .collect();
            table_element(
                "detail-modules-table",
                &[("Path", 520.0), ("Base", 110.0), ("Size", 90.0), ("Signature", 240.0)],
                rows,
                "No mapped modules are readable",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn details_handles(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.handles {
        FieldState::Value(handles) => {
            let rows = handles
                .iter()
                .map(handle_row)
                .collect();
            table_element(
                "detail-handles-table",
                &[("FD", 60.0), ("Type", 110.0), ("Path", 460.0), ("Detail", 300.0)],
                rows,
                "No handles are readable",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn handle_row(handle: &HandleRecord) -> Vec<String> {
    vec![
        handle.fd.to_string(),
        handle.kind.clone(),
        field_or_reason(&handle.path),
        field_or_reason(&handle.detail),
    ]
}

fn details_network(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.network {
        FieldState::Value(flows) => {
            let rows = flows
                .iter()
                .map(|flow| {
                    vec![
                        flow.proto.clone(),
                        flow.local.clone(),
                        flow.remote.clone(),
                        flow.state.clone(),
                        match &flow.rx_bps {
                            FieldState::Value(value) => format_rate(*value as f64),
                            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
                        },
                        match &flow.tx_bps {
                            FieldState::Value(value) => format_rate(*value as f64),
                            FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
                        },
                    ]
                })
                .collect();
            table_element(
                "detail-network-table",
                &[("Proto", 70.0), ("Local", 260.0), ("Remote", 260.0), ("State", 120.0), ("RX", 140.0), ("TX", 140.0)],
                rows,
                "No sockets are readable",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn details_memory(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.memory {
        FieldState::Value(regions) => {
            let rows = regions
                .iter()
                .map(memory_row)
                .collect();
            table_element(
                "detail-memory-table",
                &[("Start", 130.0), ("End", 130.0), ("Prot", 70.0), ("Resident", 90.0), ("Dirty", 80.0), ("Path", 420.0)],
                rows,
                "No memory regions are readable",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn memory_row(region: &MemoryRegion) -> Vec<String> {
    vec![
        format!("{:#x}", region.start),
        format!("{:#x}", region.end),
        region.protection.clone(),
        region.resident_pages.to_string(),
        region.dirty_pages.to_string(),
        field_or_reason(&region.path),
    ]
}

fn details_environment(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.environment {
        FieldState::Value(environment) => {
            let rows = environment
                .iter()
                .map(|entry| vec![entry.key.clone(), field_or_reason(&entry.value)])
                .collect();
            table_element(
                "detail-environment-table",
                &[("Name", 300.0), ("Value", 720.0)],
                rows,
                "Environment is empty",
                cx,
            )
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn details_security(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.stores.details.load_full();
    match &details.security {
        FieldState::Value(signature) => {
            let theme = cx.theme().colors;
            let rows = vec![
                ("Signed", if signature.signed { "Yes" } else { "No" }.to_string()),
                ("Identifier", signature.identifier.clone().unwrap_or_else(|| "Unknown".to_string())),
                ("Team", signature.team.clone().unwrap_or_else(|| "Unknown".to_string())),
            ];
            let mut content = div().flex().flex_col().gap_1().p_2();
            for (label, value) in rows {
                content = content.child(
                    div()
                        .flex()
                        .min_h(px(22.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().w(px(140.0)).text_size(px(12.0)).text_color(theme.muted_foreground).child(label))
                        .child(div().flex_1().text_size(px(12.0)).child(value)),
                );
            }
            content.into_any_element()
        }
        FieldState::Unavailable(reason) => section_message(reason, Tone::Warning, cx),
    }
}

fn table_element(
    id: &'static str,
    columns: &[(&'static str, f32)],
    rows: Vec<Vec<String>>,
    empty: &'static str,
    cx: &mut App,
) -> AnyElement {
    let theme = cx.theme().colors;
    if rows.is_empty() {
        return section_message(empty, Tone::Muted, cx);
    }
    let rows = Arc::new(rows);
    let columns = Arc::new(columns.to_vec());
    let mut header = div()
        .h(px(HEADER_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .text_size(px(12.0))
        .text_color(theme.muted_foreground);
    for (label, width) in columns.iter() {
        header = header.child(div().w(px(*width)).px(px(4.0)).child(*label));
    }
    let count = rows.len();
    let columns_for_rows = columns.clone();
    let rows_for_rows = rows.clone();
    let body = uniform_list(
        ElementId::Name(format!("{}-rows", id).into()),
        count,
        move |range, _window, _cx| {
            range
                .map(|index| {
                    let mut row = div()
                        .id(("table-row", index))
                        .h(px(ROW_HEIGHT))
                        .flex()
                        .flex_row()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(12.0));
                    for (column, (_, width)) in columns_for_rows.iter().enumerate() {
                        row = row.child(
                            div()
                                .w(px(*width))
                                .px(px(4.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(rows_for_rows[index].get(column).cloned().unwrap_or_default()),
                        );
                    }
                    row
                })
                .collect::<Vec<_>>()
        },
    )
    .flex_1()
    .min_h(px(0.0))
    .w_full();
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .child(header)
        .child(body)
        .into_any_element()
}

#[derive(Clone)]
struct StatsItem {
    id: String,
    title: String,
    subtitle: String,
    series: Vec<ChartSeries>,
    percent: bool,
    suffix: &'static str,
    stacked: bool,
    details: Vec<(String, String)>,
    unavailable: Option<String>,
}

struct MonitorView {
    stores: Arc<Stores>,
    charts: ChartState,
    active_section: String,
    section_view: bool,
    focus_index: usize,
    item_ids: Vec<String>,
    gpu_history: HashMap<String, VecDeque<f32>>,
    network_history: HashMap<String, VecDeque<(f32, f32)>>,
    disk_history: HashMap<String, VecDeque<(f32, f32)>>,
    last_gpu_sample: Option<Instant>,
    last_network_sample: Option<Instant>,
    last_disk_sample: Option<Instant>,
    focus_handle: FocusHandle,
    last_bounds: Option<WindowGeometry>,
    range_open: bool,
    _task: Task<()>,
}

impl ChartHost for MonitorView {
    fn chart_state(&mut self) -> &mut ChartState {
        &mut self.charts
    }

    fn persist_chart_state(&self) {
        update_ui_settings(|settings| {
            settings.hidden_series = self.charts.hidden.clone();
        });
    }
}

impl Drop for MonitorView {
    fn drop(&mut self) {
        if let Some(bounds) = self.last_bounds {
            update_ui_settings(|settings| settings.statistics_bounds = Some(bounds));
        }
    }
}

impl MonitorView {
    fn new(stores: Arc<Stores>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = load_settings();
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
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
        let mut charts = ChartState::new(settings.statistics_range);
        charts.hidden = settings.hidden_series.clone();
        Self {
            stores,
            section_view: !settings.statistics_active.is_empty(),
            charts,
            active_section: settings.statistics_active,
            focus_index: 0,
            item_ids: Vec::new(),
            gpu_history: HashMap::new(),
            network_history: HashMap::new(),
            disk_history: HashMap::new(),
            last_gpu_sample: None,
            last_network_sample: None,
            last_disk_sample: None,
            focus_handle,
            last_bounds: None,
            range_open: false,
            _task: task,
        }
    }

    fn range_buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let range = self.charts.range;
        let current = CHART_RANGE_OPTIONS
            .iter()
            .find(|(seconds, _)| *seconds == range)
            .map(|(_, label)| *label)
            .unwrap_or("5m");
        let mut control = div().relative().flex().flex_col();
        control = control.child(
            div()
                .id("monitor-range-button")
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(px(3.0))
                .border_1()
                .border_color(theme.border)
                .text_size(px(12.0))
                .child(current)
                .child(Icon::new(IconName::ChevronDown).size(px(12.0)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.range_open = !this.range_open;
                    cx.notify();
                })),
        );
        if self.range_open {
            let mut menu = div()
                .absolute()
                .top(px(30.0))
                .right(px(0.0))
                .w(px(90.0))
                .flex()
                .flex_col()
                .p_1()
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .rounded(px(4.0))
                .occlude();
            for (seconds, label) in CHART_RANGE_OPTIONS {
                menu = menu.child(
                    div()
                        .id(("monitor-range-option", seconds))
                        .px_2()
                        .py_1()
                        .text_size(px(12.0))
                        .when(self.charts.range == seconds, |this| this.text_color(theme.accent))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.charts.range = seconds;
                            this.range_open = false;
                            update_ui_settings(|settings| settings.statistics_range = seconds);
                            cx.notify();
                        })),
                );
            }
            control = control.child(menu);
        }
        control.into_any_element()
    }

    fn enter_section(&mut self, id: String, cx: &mut Context<Self>) {
        self.active_section = id;
        self.section_view = true;
        self.focus_index = self
            .item_ids
            .iter()
            .position(|item| item == &self.active_section)
            .unwrap_or(0);
        update_ui_settings(|settings| settings.statistics_active = self.active_section.clone());
        cx.notify();
    }

    fn back_to_summary(&mut self, cx: &mut Context<Self>) {
        self.section_view = false;
        update_ui_settings(|settings| settings.statistics_active.clear());
        cx.notify();
    }

    fn move_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.item_ids.is_empty() {
            return;
        }
        self.focus_index = (self.focus_index as isize + delta)
            .clamp(0, self.item_ids.len() as isize - 1) as usize;
        cx.notify();
    }

    fn handle_monitor_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "backspace" || (modifiers.alt && key == "left") {
            if self.section_view {
                self.back_to_summary(cx);
            }
            return;
        }
        if let Some(digit) = key.parse::<usize>().ok().filter(|value| (1..=9).contains(value)) {
            if let Some(id) = self.item_ids.get(digit - 1).cloned() {
                self.enter_section(id, cx);
            }
            return;
        }
        if !self.section_view {
            match key {
                "down" => self.move_focus(1, cx),
                "up" => self.move_focus(-1, cx),
                "enter" | "space" => {
                    if let Some(id) = self.item_ids.get(self.focus_index).cloned() {
                        self.enter_section(id, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            "up" | "left" => self.move_focus(-1, cx),
            "down" | "right" => self.move_focus(1, cx),
            "enter" | "space" => {
                if let Some(id) = self.item_ids.get(self.focus_index).cloned() {
                    self.enter_section(id, cx);
                }
            }
            _ => {}
        }
    }

    fn render_summary(&mut self, items: &[StatsItem], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut content = div()
            .id("monitor-summary")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll();
        for item in items {
            let chart = if item.series.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(
                        item.unavailable
                            .clone()
                            .unwrap_or_else(|| "No history available".into()),
                    )
                    .into_any_element()
            } else {
                chart_element(
                    self,
                    cx,
                    &format!("summary-{}", item.id),
                    "",
                    item.series.clone(),
                    item.percent,
                    item.suffix,
                    item.stacked,
                )
            };
            let id = item.id.clone();
            content = content.child(
                div()
                    .id(ElementId::Name(format!("summary-{}", item.id).into()))
                    .relative()
                    .h(px(168.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(chart)
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .w(px(260.0))
                            .p_2()
                            .bg(theme.background.opacity(0.86))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.muted_foreground)
                                    .child(item.subtitle.clone()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.enter_section(id.clone(), cx);
                    })),
            );
        }
        content.into_any_element()
    }

    fn render_section(&mut self, items: &[StatsItem], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        if items.is_empty() {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child("No statistics sections")
                .into_any_element();
        }
        if !self.item_ids.iter().any(|id| id == &self.active_section) {
            self.active_section = items[0].id.clone();
            self.focus_index = 0;
        }
        let active = items
            .iter()
            .find(|item| item.id == self.active_section)
            .cloned()
            .unwrap_or_else(|| items[0].clone());
        let mut rail = div()
            .id("monitor-rail")
            .w(px(132.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(theme.border);
        for (index, item) in items.iter().enumerate() {
            let selected = item.id == active.id;
            let focused = index == self.focus_index;
            let id = item.id.clone();
            let graph = rail_graph(&item.series, selected);
            let row = div()
                .id(ElementId::Name(format!("rail-{}", item.id).into()))
                .h(px(72.0))
                .flex()
                .flex_row()
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.border)
                .when(selected, |this| this.bg(theme.table_active))
                .when(focused && !selected, |this| this.border_l_2().border_color(theme.accent))
                .child(div().w(px(48.0)).h_full().child(graph))
                .child(
                    div()
                        .flex_1()
                        .p_1()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .whitespace_nowrap()
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(short_subtitle(item)),
                        ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.focus_index = index;
                    this.enter_section(id.clone(), cx);
                }));
            rail = rail.child(row);
        }
        rail = rail.child(
            div()
                .id("monitor-back")
                .h(px(32.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .text_size(px(12.0))
                .border_t_1()
                .border_color(theme.border)
                .child(Icon::new(IconName::ChevronLeft).size(px(12.0)))
                .child("Back")
                .on_click(cx.listener(|this, _, _, cx| this.back_to_summary(cx))),
        );
        let chart = if active.series.is_empty() {
            div()
                .flex_1()
                .min_h(px(160.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .text_color(theme.muted_foreground)
                .child(
                    active
                        .unavailable
                        .clone()
                        .unwrap_or_else(|| "No history available".into()),
                )
                .into_any_element()
        } else {
            chart_element(
                self,
                cx,
                &active.id,
                &active.title,
                active.series.clone(),
                active.percent,
                active.suffix,
                active.stacked,
            )
        };
        let mut details = div().flex().flex_col().gap_1().p_2();
        for (label, value) in &active.details {
            details = details.child(
                div()
                    .flex()
                    .flex_row()
                    .min_h(px(22.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .w(px(150.0))
                            .text_size(px(12.0))
                            .text_color(theme.muted_foreground)
                            .child(label.clone()),
                    )
                    .child(div().flex_1().text_size(px(12.0)).child(value.clone())),
            );
        }
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .child(rail)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .p_2()
                    .gap_2()
                    .child(chart)
                    .when(active.id == "cpu", |this| {
                        this.child(per_core_strip(
                            &self.stores.system.load_full().sample,
                            theme,
                        ))
                    })
                    .child(details),
            )
            .into_any_element()
    }
}

fn record_device_history(view: &mut MonitorView) {
    let gpus = view.stores.gpus.load_full();
    if gpus.sampled_at != view.last_gpu_sample && gpus.sampled_at.is_some() {
        view.last_gpu_sample = gpus.sampled_at;
        for adapter in &gpus.adapters {
            let value = adapter.utilization_percent.value().copied().unwrap_or(0.0);
            let history = view.gpu_history.entry(adapter.name.clone()).or_default();
            history.push_back(value);
            while history.len() > 3600 {
                history.pop_front();
            }
        }
    }
    let network = view.stores.network.load_full();
    if network.sampled_at != view.last_network_sample && network.sampled_at.is_some() {
        view.last_network_sample = network.sampled_at;
        for interface in &network.interfaces {
            let history = view.network_history.entry(interface.name.clone()).or_default();
            history.push_back((interface.rx_bps as f32, interface.tx_bps as f32));
            while history.len() > 3600 {
                history.pop_front();
            }
        }
    }
    let disks = view.stores.disks.load_full();
    if disks.sampled_at != view.last_disk_sample && disks.sampled_at.is_some() {
        view.last_disk_sample = disks.sampled_at;
        for disk in &disks.disks {
            let (Some(read), Some(write)) = (
                disk.read_bps.value().copied(),
                disk.write_bps.value().copied(),
            ) else {
                continue;
            };
            let history = view.disk_history.entry(disk.device.clone()).or_default();
            history.push_back((read as f32, write as f32));
            while history.len() > 3600 {
                history.pop_front();
            }
        }
    }
}

fn history_slice(values: &[f32], range: u64) -> Vec<f32> {
    slice_last(values, range)
}

fn monitor_items(view: &mut MonitorView, cx: &App) -> Vec<StatsItem> {
    record_device_history(view);
    let range = view.charts.range;
    let system = view.stores.system.load_full();
    let history = view.stores.history.load_full();
    let sample = system.sample.clone();
    let theme = cx.theme().colors;
    let mut items = Vec::new();
    let cpu_user = history_slice(&history.cpu_user, range);
    let cpu_system = history_slice(&history.cpu_system, range);
    let idle = (100.0 - sample.cpu_user_percent - sample.cpu_system_percent).max(0.0);
    items.push(StatsItem {
        id: "cpu".to_string(),
        title: "CPU".to_string(),
        subtitle: format!(
            "Kernel {:.1}%  User {:.1}%  Idle {:.1}%",
            sample.cpu_system_percent, sample.cpu_user_percent, idle
        ),
        series: vec![
            ChartSeries { name: "Kernel".into(), values: cpu_system, color: theme.success },
            ChartSeries { name: "User".into(), values: cpu_user, color: theme.danger },
        ],
        percent: true,
        suffix: "%",
        stacked: true,
        details: vec![
            ("Kernel".into(), format!("{:.1}%", sample.cpu_system_percent)),
            ("User".into(), format!("{:.1}%", sample.cpu_user_percent)),
            ("Idle".into(), format!("{idle:.1}%")),
            ("Load".into(), format!("{:.2} {:.2} {:.2}", sample.load1, sample.load5, sample.load15)),
            ("Logical cores".into(), sample.per_core.len().to_string()),
        ],
        unavailable: None,
    });
    let memory = history_slice(&history.mem, range);
    items.push(StatsItem {
        id: "memory".to_string(),
        title: "Memory".to_string(),
        subtitle: format!("{:.1}% used", if sample.mem_total > 0 { sample.mem_used as f64 / sample.mem_total as f64 * 100.0 } else { 0.0 }),
        series: vec![ChartSeries { name: "Used".into(), values: memory, color: theme.info }],
        percent: true,
        suffix: "%",
        stacked: false,
        details: vec![
            ("Used".into(), format_bytes(sample.mem_used)),
            ("Available".into(), format_bytes(sample.mem_total.saturating_sub(sample.mem_used))),
            ("Swap used".into(), format_bytes(sample.swap_used)),
            ("Total".into(), format_bytes(sample.mem_total)),
        ],
        unavailable: None,
    });
    let disk_read = history_slice(&history.disk_read, range);
    let disk_write = history_slice(&history.disk_write, range);
    items.push(StatsItem {
        id: "io".to_string(),
        title: "I/O".to_string(),
        subtitle: format!("R {}  W {}", format_rate(history.disk_read.last().copied().unwrap_or(0.0) as f64), format_rate(history.disk_write.last().copied().unwrap_or(0.0) as f64)),
        series: vec![
            ChartSeries { name: "Read".into(), values: disk_read, color: theme.warning },
            ChartSeries { name: "Write".into(), values: disk_write, color: theme.danger },
        ],
        percent: false,
        suffix: " B/s",
        stacked: true,
        details: vec![
            ("Read".into(), format_rate(history.disk_read.last().copied().unwrap_or(0.0) as f64)),
            ("Write".into(), format_rate(history.disk_write.last().copied().unwrap_or(0.0) as f64)),
        ],
        unavailable: None,
    });
    let gpus = view.stores.gpus.load_full();
    for adapter in &gpus.adapters {
        let values = view
            .gpu_history
            .get(&adapter.name)
            .map(|history| slice_last(&history.iter().copied().collect::<Vec<_>>(), range))
            .unwrap_or_default();
        items.push(StatsItem {
            id: format!("gpu:{}", adapter.name),
            title: format!("GPU · {}", adapter.name),
            subtitle: field_or_reason(&adapter.utilization_percent),
            series: vec![ChartSeries { name: "GPU".into(), values, color: theme.info }],
            percent: true,
            suffix: "%",
            stacked: false,
            details: vec![
                ("Adapter".into(), adapter.adapter.clone()),
                ("Utilization".into(), field_or_reason(&adapter.utilization_percent)),
                ("Memory used".into(), field_or_reason(&adapter.memory_used)),
                ("Memory total".into(), field_or_reason(&adapter.memory_total)),
            ],
            unavailable: None,
        });
    }
    let disks = view.stores.disks.load_full();
    for disk in &disks.disks {
        let history = view.disk_history.get(&disk.device).cloned().unwrap_or_default();
        let read = history.iter().map(|(read, _)| *read).collect::<Vec<_>>();
        let write = history.iter().map(|(_, write)| *write).collect::<Vec<_>>();
        let (series, unavailable) = if read.len() >= 2 {
            let series = vec![
                ChartSeries { name: "Read".into(), values: slice_last(&read, range).clone(), color: theme.warning },
                ChartSeries { name: "Write".into(), values: slice_last(&write, range).clone(), color: theme.danger },
            ];
            (series, None)
        } else {
            (
                Vec::new(),
                Some(
                    disk.read_bps
                        .reason()
                        .unwrap_or("I/O history is not available")
                        .to_string(),
                ),
            )
        };
        items.push(StatsItem {
            id: format!("disk:{}", disk.device),
            title: format!("Disk · {}", disk.device),
            subtitle: field_or_reason(&disk.mount),
            series,
            percent: false,
            suffix: " B/s",
            stacked: true,
            details: vec![
                ("Mount".into(), field_or_reason(&disk.mount)),
                ("Filesystem".into(), field_or_reason(&disk.filesystem)),
                ("Size".into(), field_or_reason(&disk.total_bytes)),
                ("Free".into(), field_or_reason(&disk.free_bytes)),
                ("Read".into(), field_or_reason(&disk.read_bps)),
                ("Write".into(), field_or_reason(&disk.write_bps)),
                ("SMART".into(), field_or_reason(&disk.smart)),
            ],
            unavailable,
        });
    }
    let network = view.stores.network.load_full();
    for interface in &network.interfaces {
        if interface.loopback {
            continue;
        }
        let history = view.network_history.get(&interface.name).cloned().unwrap_or_default();
        let rx = history.iter().map(|(rx, _)| *rx).collect::<Vec<_>>();
        let tx = history.iter().map(|(_, tx)| *tx).collect::<Vec<_>>();
        let mini = if rx.len() >= 2 {
            vec![
                ChartSeries { name: "Receive".into(), values: slice_last(&rx, range).clone(), color: theme.success },
                ChartSeries { name: "Send".into(), values: slice_last(&tx, range).clone(), color: theme.info },
            ]
        } else {
            Vec::new()
        };
        items.push(StatsItem {
            id: format!("net:{}", interface.name),
            title: format!("Network · {}", interface.name),
            subtitle: format!("{} down · {} up", format_rate(interface.rx_bps), format_rate(interface.tx_bps)),
            series: mini.clone(),
            percent: false,
            suffix: " B/s",
            stacked: true,
            details: vec![
                ("State".into(), if interface.up { "Up".into() } else { "Down".into() }),
                ("Addresses".into(), interface.addresses.join(", ")),
                ("Received".into(), format_bytes(interface.rx_bytes)),
                ("Sent".into(), format_bytes(interface.tx_bytes)),
                ("Receive rate".into(), format_rate(interface.rx_bps)),
                ("Send rate".into(), format_rate(interface.tx_bps)),
            ],
            unavailable: None,
        });
    }
    let sensors = view.stores.sensors.load_full();
    items.push(StatsItem {
        id: "sensors".to_string(),
        title: "Sensors".to_string(),
        subtitle: format!("{} sensors", sensors.sensors.len()),
        series: Vec::new(),
        percent: false,
        suffix: "",
        stacked: false,
        details: sensors
            .sensors
            .iter()
            .map(|sensor| (sensor.name.clone(), format!("{} {}", field_or_reason(&sensor.value), sensor.unit)))
            .collect(),
        unavailable: None,
    });
    items.push(StatsItem {
        id: "power".to_string(),
        title: "Power".to_string(),
        subtitle: sample.battery_percent.map(|value| format!("{value}%")).unwrap_or_else(|| "Unavailable".into()),
        series: Vec::new(),
        percent: false,
        suffix: "",
        stacked: false,
        details: vec![
            ("Battery".into(), sample.battery_percent.map(|value| format!("{value}%")).unwrap_or_else(|| "Unavailable".into())),
            ("Charging".into(), sample.battery_charging.map(|value| if value { "Yes" } else { "No" }.to_string()).unwrap_or_else(|| "Unavailable".into())),
        ],
        unavailable: None,
    });
    items
}

impl Focusable for MonitorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MonitorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().colors;
        let bounds = window.bounds();
        self.last_bounds = Some((
            bounds.origin.x.as_f32(),
            bounds.origin.y.as_f32(),
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        ));
        let system = self.stores.system.load_full();
        let sample = &system.sample;
        let items = monitor_items(self, cx);
        self.item_ids = items.iter().map(|item| item.id.clone()).collect();
        if !self.item_ids.iter().any(|id| id == &self.active_section) {
            if let Some(first) = self.item_ids.first() {
                self.active_section = first.clone();
            }
        }
        self.focus_index = self.focus_index.min(self.item_ids.len().saturating_sub(1));
        let content = if self.section_view {
            self.render_section(&items, cx)
        } else {
            self.render_summary(&items, cx)
        };
        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .h(px(24.0))
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(12.0))
            .text_color(theme.muted_foreground)
            .child(format!("CPU {:.1}%", sample.cpu_percent))
            .child(format!(
                "Memory {} / {}",
                format_bytes(sample.mem_used),
                format_bytes(sample.mem_total)
            ))
            .child(div().flex_1())
            .child(format!("Uptime {}", format_uptime(sample.uptime_secs)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.handle_monitor_key(event, cx);
            }))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(38.0))
                    .px_3()
                    .child(div().flex_1())
                    .child(self.range_buttons(cx)),
            )
            .child(content)
            .child(footer)
    }
}

fn short_subtitle(item: &StatsItem) -> String {
    let value = item.subtitle.replace('\n', " ");
    let mut chars = value.chars();
    let short: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn rail_graph(series: &[ChartSeries], selected: bool) -> AnyElement {
    let theme: Hsla = gpui_kit::rgb(if selected { 0x4f8cff } else { 0x8a8a8a }).into();
    let series = series.to_vec();
    let max = series
        .iter()
        .flat_map(|series| series.values.iter().copied())
        .fold(0.0f32, f32::max)
        .max(1.0);
    div()
        .size_full()
        .relative()
        .bg(gpui_kit::rgb(0x000000).opacity(0.04))
        .child(canvas(
            move |bounds, _window, _cx| (bounds, series.clone(), max, theme),
            move |_, (bounds, series, max, theme), window, _cx| {
                let left = bounds.origin.x.as_f32();
                let top = bounds.origin.y.as_f32();
                let width = bounds.size.width.as_f32().max(1.0);
                let height = bounds.size.height.as_f32().max(1.0);
                for series in &series {
                    if series.values.len() < 2 {
                        continue;
                    }
                    let mut line = PathBuilder::stroke(px(1.0));
                    let mut fill = PathBuilder::fill();
                    let mut started = false;
                    for (index, value) in series.values.iter().enumerate() {
                        let x = left + index as f32 / (series.values.len() - 1) as f32 * width;
                        let y = top + height - (value.clamp(0.0, max) / max) * (height - 2.0) - 1.0;
                        if !started {
                            line.move_to(point(px(x), px(y)));
                            fill.move_to(point(px(x), px(top + height)));
                            started = true;
                        } else {
                            line.line_to(point(px(x), px(y)));
                        }
                        fill.line_to(point(px(x), px(y)));
                    }
                    fill.line_to(point(px(left + width), px(top + height)));
                    fill.close();
                    if let Ok(path) = fill.build() {
                        let _ = window.paint_path(
                            path,
                            linear_gradient(
                                0.0,
                                linear_color_stop(series.color.opacity(0.30), 0.0),
                                linear_color_stop(series.color, 1.0),
                            ),
                        );
                    }
                    if let Ok(path) = line.build() {
                        let _ = window.paint_path(path, theme);
                    }
                }
            },
        ).size_full())
        .into_any_element()
}

fn per_core_strip(sample: &SystemSample, theme: ThemeColor) -> AnyElement {
    let mut strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .h(px(30.0))
        .flex_shrink_0()
        .overflow_hidden();
    strip = strip.child(
        div()
            .text_size(px(12.0))
            .text_color(theme.muted_foreground)
            .w(px(48.0))
            .child("Cores"),
    );
    for (index, percent) in sample.per_core.iter().enumerate() {
        let color = if *percent > 80.0 {
            theme.danger
        } else if *percent > 50.0 {
            theme.warning
        } else {
            theme.success
        };
        strip = strip.child(
            div()
                .id(ElementId::Name(format!("core-{}", index).into()))
                .w(px(26.0))
                .h(px(22.0))
                .rounded(px(2.0))
                .bg(theme.table_even)
                .relative()
                .tooltip({
                    let text = format!("Core {index}: {percent:.1}%");
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .bottom(px(0.0))
                        .w_full()
                        .h(px((*percent / 100.0 * 22.0).max(1.0)))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(1.0))
                        .top(px(1.0))
                        .text_size(px(8.0))
                        .text_color(theme.foreground)
                        .child(format!("{}", index)),
                ),
        );
    }
    strip.into_any_element()
}

