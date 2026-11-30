//! GPUI shell for uninformer. The main window is the live process list;
//! System Monitor and process details are independent non-modal windows.

mod launch;

use async_channel::Receiver as AsyncReceiver;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Icon;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::theme::{Theme, ThemeMode, ThemeColor};
use gpui_kit::component::radio::{Radio, RadioGroup};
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
    format_bytes, format_rate, format_uptime, CapabilitySet, CoreKind, FieldState, HandleRecord,
    MemoryRegion, ProcessKey, ProcessRecord, ProcessTable, SourceState, SourceStatus, SystemSample,
    ACTION_KILL, ACTION_PRIORITY, ACTION_QOS, ACTION_RESUME, ACTION_SUSPEND,
};
use uninformer_sampler::{SamplerHandle, Stores, Tick};
use uninformer_tray::{
    TrayCommand, TrayDisplayMode, TrayHandle, TrayItemConfig, TrayMetric, TrayUpdate,
};

use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

static UI_ROW_HEIGHT: AtomicU32 = AtomicU32::new(20);
static UI_FONT_SIZE: AtomicU32 = AtomicU32::new(12);

fn row_height() -> f32 {
    UI_ROW_HEIGHT.load(AtomicOrdering::Relaxed) as f32
}

fn ui_font_size() -> f32 {
    UI_FONT_SIZE.load(AtomicOrdering::Relaxed) as f32
}
const HEADER_HEIGHT: f32 = 22.0;
/// While no window is active the UI is not redrawn; slow the samplers too so
/// an idle app does not burn CPU producing snapshots nobody is looking at.
const INACTIVE_REFRESH_MS: u64 = 5_000;
const CHART_RANGE_OPTIONS: [(u64, &str); 4] = [
    (60, "1m"),
    (300, "5m"),
    (900, "15m"),
    (3600, "1h"),
];

static HELPER_ACTIONS: std::sync::OnceLock<std::sync::mpsc::Sender<uninformer_model::HelperAction>> =
    std::sync::OnceLock::new();

pub fn set_helper_actions(sender: std::sync::mpsc::Sender<uninformer_model::HelperAction>) {
    let _ = HELPER_ACTIONS.set(sender);
}

fn uninformer_ui_send_helper(kind: uninformer_model::HelperActionKind) {
    let _ = send_helper_action(kind);
}

pub fn send_helper_action(kind: uninformer_model::HelperActionKind) -> bool {
    HELPER_ACTIONS
        .get()
        .is_some_and(|sender| sender.send(uninformer_model::HelperAction { kind }).is_ok())
}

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
        let (tray, tray_rx) = match TrayHandle::install(&settings.tray_items) {
            Some((tray, receiver)) => (Some(tray), Some(receiver)),
            None => (None, None),
        };

        let options = WindowOptions {
            window_bounds: Some(geometry_bounds(startup_settings.main_bounds, (60.0, 60.0, 1380.0, 820.0))),
            window_min_size: Some(size(px(980.0), px(520.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Uninformer".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let sampler = handle.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| Shell::new(stores, tick_rx, tray, tray_rx, sampler, window, cx))
        });
        cx.activate(true);
    });
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleIntensity {
    Subtle,
    Normal,
    Strong,
}

impl RuleIntensity {
    fn label(self) -> &'static str {
        match self {
            Self::Subtle => "Subtle",
            Self::Normal => "Normal",
            Self::Strong => "Strong",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Subtle => "subtle",
            Self::Normal => "normal",
            Self::Strong => "strong",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "subtle" => Self::Subtle,
            "strong" => Self::Strong,
            _ => Self::Normal,
        }
    }

    fn alpha(self, dark: bool) -> f32 {
        match (self, dark) {
            (Self::Subtle, true) => 0.18,
            (Self::Normal, true) => 0.23,
            (Self::Strong, true) => 0.28,
            (Self::Subtle, false) => 0.22,
            (Self::Normal, false) => 0.26,
            (Self::Strong, false) => 0.30,
        }
    }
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

    fn formatted_bytes(self) -> Self {
        match self.tooltip.clone() {
            Some(reason) => Self {
                spark: None,
                tooltip: Some(reason),
                ..self
            },
            None => Self {
                text: self
                    .text
                    .parse::<u64>()
                    .map(format_bytes)
                    .unwrap_or(self.text),
                ..self
            },
        }
    }

    fn formatted_rate(self) -> Self {
        match self.tooltip.clone() {
            Some(reason) => Self {
                spark: None,
                tooltip: Some(reason),
                ..self
            },
            None => Self {
                text: self
                    .text
                    .parse::<f32>()
                    .map(|value| format_rate(value as f64))
                    .unwrap_or(self.text),
                ..self
            },
        }
    }

    fn formatted_percent(self) -> Self {
        match self.tooltip.clone() {
            Some(reason) => Self {
                spark: None,
                tooltip: Some(reason),
                ..self
            },
            None => Self {
                text: self
                    .text
                    .parse::<f32>()
                    .map(|value| format!("{value:.1}%"))
                    .unwrap_or(self.text),
                ..self
            },
        }
    }

    fn formatted_energy(self) -> Self {
        match self.tooltip.clone() {
            Some(reason) => Self {
                spark: None,
                tooltip: Some(reason),
                ..self
            },
            None => Self {
                text: self
                    .text
                    .parse::<u64>()
                    .map(format_energy_nj)
                    .unwrap_or(self.text),
                ..self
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
    columns: Vec<ColumnSpec>,
    rows: std::sync::Arc<Vec<UiRow>>,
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
struct HoverTip {
    text: String,
    x: f32,
    y: f32,
    at: Instant,
}

#[derive(Clone)]
struct ContextMenuState {
    target: RowTarget,
    x: f32,
    y: f32,
}

#[derive(Clone)]
struct ConfirmState {
    title: String,
    message: String,
    action: ConfirmAction,
}

#[derive(Clone)]
enum ConfirmAction {
    Kill(RowTarget),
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
    tray_items: Vec<TrayItemConfig>,
    chart_range: u64,
    statistics_range: u64,
    details_range: u64,
    statistics_active: String,
    hidden_series: HashMap<String, HashSet<usize>>,
    process_columns: Option<ProcessColumnState>,
    tree_mode: bool,
    collapsed: HashSet<String>,
    process_sort: Option<String>,
    process_sort_desc: bool,
    statistics_rail_width: f32,
    one_graph_per_cpu: bool,
    start_page: usize,
    refresh_ms: u64,
    history_samples: u64,
    decimal_units: bool,
    density: String,
    font_size: u32,
    process_cpu_graph: bool,
    rule_intensity: RuleIntensity,
    peek_visible: bool,
    peek_height: f32,
    details_summary_height: f32,
    main_bounds: Option<WindowGeometry>,
    statistics_bounds: Option<WindowGeometry>,
    details_bounds: Option<WindowGeometry>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            appearance: AppearanceMode::System,
            tray_items: vec![
                TrayItemConfig::new(TrayMetric::Cpu, TrayDisplayMode::Both),
                TrayItemConfig::new(TrayMetric::Memory, TrayDisplayMode::Graph),
                TrayItemConfig::new(TrayMetric::Network, TrayDisplayMode::Text),
            ],
            chart_range: 300,
            statistics_range: 300,
            details_range: 300,
            statistics_active: String::new(),
            hidden_series: HashMap::new(),
            process_columns: None,
            tree_mode: true,
            collapsed: HashSet::new(),
            process_sort: Some("cpu".to_string()),
            process_sort_desc: true,
            statistics_rail_width: 260.0,
            one_graph_per_cpu: false,
            start_page: 0,
            refresh_ms: 5000,
            history_samples: 3600,
            decimal_units: false,
            density: "normal".to_string(),
            font_size: 12,
            process_cpu_graph: false,
            rule_intensity: RuleIntensity::Normal,
            peek_visible: false,
            peek_height: 190.0,
            details_summary_height: 132.0,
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

fn parse_process_columns(value: &str) -> Option<ProcessColumnState> {
    if value.is_empty() {
        return None;
    }
    let mut state = ProcessColumnState::default();
    let mut order = Vec::new();
    let mut visible = HashSet::new();
    let mut widths = HashMap::new();
    for entry in value.split('|') {
        let mut parts = entry.split(':');
        let id = parts.next()?.to_string();
        let shown = parts.next()? == "1";
        let width = parts.next().and_then(|part| part.parse::<f32>().ok());
        if column_def(&id).is_none() {
            continue;
        }
        if shown {
            visible.insert(id.clone());
        }
        if let Some(width) = width {
            widths.insert(id.clone(), width.clamp(40.0, 900.0));
        }
        if !order.contains(&id) {
            order.push(id);
        }
    }
    for column in PROCESS_COLUMN_CATALOG {
        if !order.iter().any(|id| id == column.id) {
            order.push(column.id.to_string());
        }
    }
    if order.is_empty() {
        return None;
    }
    state.order = order;
    state.visible = visible;
    state.widths = widths;
    Some(state)
}

fn format_process_columns(state: &ProcessColumnState) -> String {
    state
        .order
        .iter()
        .map(|id| {
            let shown = if state.visible.contains(id) { 1 } else { 0 };
            let width = state
                .widths
                .get(id)
                .copied()
                .or_else(|| column_def(id).map(|column| column.width))
                .unwrap_or(80.0);
            format!("{id}:{shown}:{width:.0}")
        })
        .collect::<Vec<_>>()
        .join("|")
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
            "tray_items" => {
                settings.tray_items = value
                    .split(',')
                    .filter_map(|entry| {
                        let (metric, mode) = entry.split_once(':')?;
                        Some(TrayItemConfig::new(
                            TrayMetric::from_key(metric)?,
                            TrayDisplayMode::from_key(mode),
                        ))
                    })
                    .collect();
            }
            "chart_range" => settings.chart_range = value.trim().parse().unwrap_or(300),
            "statistics_range" => settings.statistics_range = value.trim().parse().unwrap_or(300),
            "details_range" => settings.details_range = value.trim().parse().unwrap_or(300),
            "statistics_active" => settings.statistics_active = value.trim().to_string(),
            "hidden_series" => settings.hidden_series = parse_hidden(value),
            "process_columns" => settings.process_columns = parse_process_columns(value.trim()),
            "tree_mode" => settings.tree_mode = value.trim() != "list",
            "collapsed" => {
                settings.collapsed = value
                    .split(',')
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "one_graph_per_cpu" => settings.one_graph_per_cpu = value.trim() == "true",
            "start_page" => settings.start_page = value.trim().parse().unwrap_or(0).min(2),
            "refresh_ms" => settings.refresh_ms = value.trim().parse().unwrap_or(5000).clamp(1_000, 10_000).clamp(1_000, 10_000),
            "history_samples" => settings.history_samples = value.trim().parse().unwrap_or(3600).clamp(60, 86_400),
            "decimal_units" => settings.decimal_units = value.trim() == "true",
            "density" => settings.density = if value.trim() == "compact" { "compact".into() } else { "normal".into() },
            "font_size" => settings.font_size = value.trim().parse().unwrap_or(12).clamp(10, 14),
            "rule_intensity" => settings.rule_intensity = RuleIntensity::from_key(value.trim()),
            "process_cpu_graph" => settings.process_cpu_graph = value.trim() == "true",
            "statistics_rail_width" => {
                settings.statistics_rail_width = value
                    .trim()
                    .parse::<f32>()
                    .unwrap_or(132.0)
                    .clamp(200.0, 420.0)
            }
            "peek_visible" => settings.peek_visible = value.trim() == "true",
            "peek_height" => {
                settings.peek_height = value
                    .trim()
                    .parse::<f32>()
                    .unwrap_or(190.0)
                    .clamp(70.0, 640.0)
            }
            "details_summary_height" => {
                settings.details_summary_height = value
                    .trim()
                    .parse::<f32>()
                    .unwrap_or(132.0)
                    .clamp(60.0, 480.0)
            }
            "process_sort" => {
                let value = value.trim();
                if let Some((id, desc)) = value.split_once(':') {
                    settings.process_sort = Some(id.to_string());
                    settings.process_sort_desc = desc == "desc";
                } else if value == "none" {
                    settings.process_sort = None;
                    settings.process_sort_desc = false;
                }
            }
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
    let tray_items = settings
        .tray_items
        .iter()
        .map(|item| format!("{}:{}", item.metric.key(), item.mode.key()))
        .collect::<Vec<_>>()
        .join(",");
    let mut contents = String::new();
    contents.push_str(&format!("appearance={appearance}\n"));
    contents.push_str(&format!("tray_items={tray_items}\n"));
    contents.push_str(&format!("chart_range={}\n", settings.chart_range));
    contents.push_str(&format!("statistics_range={}\n", settings.statistics_range));
    contents.push_str(&format!("details_range={}\n", settings.details_range));
    contents.push_str(&format!("statistics_active={}\n", settings.statistics_active));
    contents.push_str(&format!("hidden_series={}\n", format_hidden(&settings.hidden_series)));
    if let Some(columns) = &settings.process_columns {
        contents.push_str(&format!("process_columns={}\n", format_process_columns(columns)));
    }
    contents.push_str(&format!(
        "tree_mode={}\n",
        if settings.tree_mode { "tree" } else { "list" }
    ));
    contents.push_str(&format!(
        "statistics_rail_width={:.0}\n",
        settings.statistics_rail_width
    ));
    contents.push_str(&format!(
        "one_graph_per_cpu={}\n",
        if settings.one_graph_per_cpu { "true" } else { "false" }
    ));
    contents.push_str(&format!("start_page={}\n", settings.start_page));
    contents.push_str(&format!("refresh_ms={}\n", settings.refresh_ms));
    contents.push_str(&format!("history_samples={}\n", settings.history_samples));
    contents.push_str(&format!(
        "decimal_units={}\n",
        if settings.decimal_units { "true" } else { "false" }
    ));
    contents.push_str(&format!("density={}\n", settings.density));
    contents.push_str(&format!("font_size={}\n", settings.font_size));
    contents.push_str(&format!("rule_intensity={}\n", settings.rule_intensity.key()));
    contents.push_str(&format!(
        "process_cpu_graph={}\n",
        if settings.process_cpu_graph { "true" } else { "false" }
    ));
    contents.push_str(&format!(
        "peek_visible={}\n",
        if settings.peek_visible { "true" } else { "false" }
    ));
    contents.push_str(&format!("peek_height={:.0}\n", settings.peek_height));
    contents.push_str(&format!(
        "details_summary_height={:.0}\n",
        settings.details_summary_height
    ));
    let mut collapsed: Vec<&str> = settings.collapsed.iter().map(String::as_str).collect();
    collapsed.sort_unstable();
    contents.push_str(&format!("collapsed={}\n", collapsed.join(",")));
    match &settings.process_sort {
        Some(id) => contents.push_str(&format!(
            "process_sort={id}:{}\n",
            if settings.process_sort_desc { "desc" } else { "asc" }
        )),
        None => contents.push_str("process_sort=none\n"),
    }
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
    tray_items: Vec<TrayItemConfig>,
    input: Entity<InputState>,
    run_path: Entity<InputState>,
    run_args: Entity<InputState>,
    process: ProcessTableDelegate,
    process_columns: ProcessColumnState,
    tree_mode: bool,
    view_menu_open: bool,
    columns_open: bool,
    settings_tab: usize,
    confirm: Option<ConfirmState>,
    resize_start: Option<f32>,
    peek_open: bool,
    peek_height: f32,
    column_search: Entity<InputState>,
    page: usize,
    sort_column: usize,
    sort_desc: bool,
    filter: String,
    selected: HashSet<String>,
    active: Option<String>,
    last_click: Option<(String, Instant)>,
    context: Option<ContextMenuState>,
    hover_tip: Option<HoverTip>,
    seen: HashSet<ProcessKey>,
    new_keys: HashSet<ProcessKey>,
    previous_processes: HashSet<ProcessKey>,
    exited_count: usize,
    rules: Vec<RuleState>,
    rule_intensity: RuleIntensity,
    spark_history: HashMap<ProcessKey, VecDeque<f32>>,
    cached_process_page: Option<(String, PageData)>,
    last_paint: Instant,
    rules_open: bool,
    settings_open: bool,
    run_open: bool,
    run_error: Option<String>,
    notice: Option<Notice>,
    paused: bool,
    appearance: AppearanceMode,
    focus_handle: FocusHandle,
    last_bounds: Option<WindowGeometry>,
    _input_sub: Subscription,
    _run_path_sub: Subscription,
    _run_args_sub: Subscription,
    _column_search_sub: Subscription,
    last_process_generation: u64,
    last_system_generation: u64,
    window_active: bool,
    _activation_sub: Subscription,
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
        let initial_settings = load_settings();
        uninformer_sampler::set_interval_ms(initial_settings.refresh_ms);
        uninformer_sampler::set_history_capacity(initial_settings.history_samples);
        uninformer_model::set_decimal_units(initial_settings.decimal_units);
        UI_ROW_HEIGHT.store(
            if initial_settings.density == "compact" { 18 } else { 21 },
            AtomicOrdering::Relaxed,
        );
        UI_FONT_SIZE.store(initial_settings.font_size, AtomicOrdering::Relaxed);
        let process_table = stores.processes.load_full();
        let mut process = ProcessTableDelegate::new((*process_table).clone(), stores.caps.load_full());
        process.set_tree_mode(initial_settings.tree_mode);
        process.restore_sort(
            initial_settings.process_sort.clone(),
            initial_settings.process_sort_desc,
        );
        let collapsed = initial_settings
            .collapsed
            .iter()
            .filter_map(|id| {
                let mut parts = id.split(':');
                let pid = parts.next()?.parse::<u32>().ok()?;
                let start = parts.next()?.parse::<u64>().ok()?;
                Some(ProcessKey { pid, start })
            })
            .collect();
        process.set_collapsed(collapsed);
        let mut process_columns = initial_settings
            .process_columns
            .clone()
            .unwrap_or_default();
        if initial_settings.process_cpu_graph {
            process_columns.visible.insert("cpu-graph".to_string());
        } else {
            process_columns.visible.remove("cpu-graph");
        }
        let seen: HashSet<ProcessKey> = process_table.rows.iter().map(|row| row.key).collect();
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter by name, PID, user, state…"));
        let run_path = cx.new(|cx| InputState::new(window, cx).placeholder("Absolute executable path"));
        let run_args = cx.new(|cx| InputState::new(window, cx).placeholder("Arguments (no shell expansion)"));
        let column_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Find a column…")
        });
        let _column_search_sub = cx.subscribe(&column_search, |_this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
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
                    .timer(Duration::from_millis(500))
                    .await;
                if this.update(&mut *cx, |this, cx| this.poll(cx)).is_err() {
                    break;
                }
            }
        });

        let active = window.is_window_active();
        uninformer_sampler::set_interval_ms(initial_settings.refresh_ms);
        uninformer_sampler::set_inactive(!active);
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                uninformer_sampler::set_inactive(false);
                uninformer_sampler::set_interval_ms(load_settings().refresh_ms);
                cx.notify();
            } else {
                uninformer_sampler::set_inactive(true);
                uninformer_sampler::set_interval_ms(load_settings().refresh_ms);
                window.focus(&this.focus_handle, cx);
            }
        });
        let auto_monitor = std::env::var_os("UNINFORMER_SMOKE_MONITOR").is_some();
        let mut shell = Self {
            _sampler: sampler,
            stores,
            tick_rx,
            tray,
            tray_rx,
            tray_items: initial_settings.tray_items.clone(),
            input,
            run_path,
            run_args,
            process,
            process_columns,
            tree_mode: initial_settings.tree_mode,
            view_menu_open: false,
            columns_open: false,
            settings_tab: 0,
            confirm: None,
            resize_start: None,
            peek_open: initial_settings.peek_visible,
            peek_height: initial_settings.peek_height,
            column_search,
            _column_search_sub,
            page: initial_settings.start_page.min(MAIN_PAGES.len() - 1),
            sort_column: 2,
            sort_desc: true,
            filter: String::new(),
            selected: HashSet::new(),
            active: None,
            last_click: None,
            context: None,
            hover_tip: None,
            seen,
            new_keys: HashSet::new(),
            previous_processes: process_table.rows.iter().map(|row| row.key).collect(),
            exited_count: 0,
            rules: default_rules(),
            rule_intensity: initial_settings.rule_intensity,
            spark_history: HashMap::new(),
            cached_process_page: None,
            last_paint: Instant::now() - Duration::from_secs(10),
            rules_open: false,
            settings_open: false,
            run_open: false,
            run_error: None,
            notice: None,
            paused: false,
            appearance: initial_settings.appearance,
            focus_handle,
            last_bounds: None,
            _input_sub: input_sub,
            _run_path_sub: run_path_sub,
            _run_args_sub: run_args_sub,
            last_process_generation: 0,
            last_system_generation: 0,
            window_active: active,
            _activation_sub: activation_sub,
            detail_windows: HashMap::new(),
            monitor_window: None,
            _task: task,
        };
        if auto_monitor {
            shell.open_monitor(cx);
        }
        match std::env::var("UNINFORMER_DEMO_PANEL").ok().as_deref() {
            Some("columns") => shell.columns_open = true,
            Some("rules") => shell.rules_open = true,
            Some("details") => {
                if let Some(row) = shell.stores.processes.load().rows.first() {
                    shell.open_details(row.key, cx);
                }
            }
            Some("pid-details") => {
                if let Some(pid) = std::env::var("UNINFORMER_DETAIL_PID")
                    .ok()
                    .and_then(|value| value.parse::<u32>().ok())
                {
                    if let Some(row) = shell
                        .stores
                        .processes
                        .load()
                        .rows
                        .iter()
                        .find(|row| row.key.pid == pid)
                    {
                        shell.open_details(row.key, cx);
                    }
                }
            }
            Some("settings") => {
                shell.settings_open = true;
                shell.settings_tab = std::env::var("UNINFORMER_SETTINGS_TAB")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .filter(|tab| *tab <= 7)
                    .unwrap_or(0);
            }
            _ => {}
        }
        shell
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        self.stores
            .platform
            .set_signature_checks(self.process_columns.visible.contains("signature"));
        let mut dirty = false;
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
                for row in &process_table.rows {
                    let history = self.spark_history.entry(row.key).or_default();
                    history.push_back(row.cpu_percent);
                    while history.len() > 90 {
                        history.pop_front();
                    }
                }
                self.spark_history.retain(|key, _| process_table.find(*key).is_some());
                let caps = self.stores.caps.load_full();
                self.process.set_table((*process_table).clone(), caps);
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
        let system_changed = system.generation != self.last_system_generation;
        if system_changed {
            self.last_system_generation = system.generation;
            dirty = true;
        }
        let history = self.stores.history.load_full();
        if system_changed {
            if let Some(tray) = self.tray.as_mut() {
            tray.set_paused(self.paused);
            let mem = if system.sample.mem_total > 0 {
                system.sample.mem_used as f32 / system.sample.mem_total as f32 * 100.0
            } else {
                0.0
            };
            let sensors = self.stores.sensors.load_full();
            let sensor = sensors
                .sensors
                .iter()
                .filter(|sensor| sensor.unit.contains('C') || sensor.unit.contains('°'))
                .max_by(|left, right| {
                    left.value
                        .value()
                        .copied()
                        .unwrap_or(f32::MIN as f64)
                        .total_cmp(&right.value.value().copied().unwrap_or(f32::MIN as f64))
                });
            let sensor_value = sensor
                .and_then(|sensor| sensor.value.value().copied())
                .map(|value| value as f32);
            let sensor_unit = sensor.map(|sensor| sensor.unit.as_str()).unwrap_or("");
            let gpu_percent = if history.gpu.is_empty() {
                system.sample.gpu_percent
            } else {
                history.gpu.last().copied()
            };
            tray.update(TrayUpdate {
                cpu_percent: system.sample.cpu_percent,
                memory_percent: mem,
                net_rx_bps: system.sample.net_rx_bps,
                net_tx_bps: system.sample.net_tx_bps,
                disk_read_bps: system.sample.disk_read_bps,
                disk_write_bps: system.sample.disk_write_bps,
                gpu_percent,
                sensor_value,
                sensor_unit,
                cpu_history: &history.cpu,
                mem_history: &history.mem,
                net_history: &history.net_rx,
                disk_history: &history.disk_read,
                gpu_history: &history.gpu,
            });
            }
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
                TrayCommand::SetDisplayMode(metric, mode) => {
                    if let Some(item) = self
                        .tray_items
                        .iter_mut()
                        .find(|item| item.metric == metric)
                    {
                        item.mode = mode;
                    }
                    if let Some(tray) = self.tray.as_mut() {
                        tray.set_display_mode(metric, mode);
                    }
                    let items = self.tray_items.clone();
                    update_ui_settings(|settings| settings.tray_items = items);
                }
                TrayCommand::Quit => cx.quit(),
                _ => {}
            }
        }

        if self
            .hover_tip
            .as_ref()
            .is_some_and(|tip| tip.at.elapsed() > Duration::from_millis(1500))
        {
            self.hover_tip = None;
            dirty = true;
        }
        if let Some(notice) = &self.notice {
            if notice.at.elapsed() > Duration::from_secs(6) {
                self.notice = None;
                dirty = true;
            }
        }

        if dirty && self.window_active {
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
            settings.tray_items = self.tray_items.clone();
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
        // Capture synchronously while the process still exists. The sampler
        // also runs a background fetch, but short-lived processes can exit
        // before it publishes.
        let captured = self.stores.platform.process_details(key);
        let captured = if captured.generation == 0 && matches!(captured.cmdline, FieldState::Unavailable(ref reason) if reason == "No process selected") {
            uninformer_model::ProcessDetails::not_captured("Not captured before exit")
        } else {
            captured
        };
        self.stores.details.store(std::sync::Arc::new(captured.clone()));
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
            cx.new(|cx| DetailsView::new(key, stores, Some(captured.clone()), window, cx))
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
                    .text_size(px(12.0))
                    .icon(Icon::new(IconName::RefreshCw).size(px(15.0)))
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.poll(cx))),
            )
            .child(
                Button::new("pause")
                    .label(if self.paused { "Resume" } else { "Pause" })
                    .text_size(px(12.0))
                    .icon(if self.paused { IconName::Play } else { IconName::Pause })
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
            .child(
                div()
                    .id("monitor")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h_full()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors.foreground)
                    .rounded(px(4.0))
                    .hover(|this| this.bg(cx.theme().colors.accent.opacity(0.18)))
                    .child(Icon::new(IconName::Settings).size(px(15.0)).text_color(cx.theme().colors.foreground))
                    .child("System Monitor")
                    .on_click(cx.listener(|this, _, _, cx| this.open_monitor(cx))),
            )
            .child(
                Button::new("run")
                    .label("Run")
                    .text_size(px(12.0))
                    .icon(IconName::Play)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_hover();
                        this.run_open = true;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("view")
                    .label("View")
                    .text_size(px(12.0))
                    .icon(IconName::ChevronDown)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_hover();
                        this.view_menu_open = !this.view_menu_open;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("tree-mode")
                    .label(if self.tree_mode { "Tree mode" } else { "List mode" })
                    .text_size(px(12.0))
                    .icon(Icon::new(IconName::ChevronDown).size(px(15.0)))
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tree_mode = !this.tree_mode;
                        this.process.set_tree_mode(this.tree_mode);
                        this.persist_layout();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("columns")
                    .label("Columns")
                    .text_size(px(12.0))
                    .icon(Icon::new(IconName::PanelLeft).size(px(15.0)))
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_hover();
                        this.columns_open = true;
                        this.view_menu_open = false;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("settings")
                    .label("Settings")
                    .text_size(px(12.0))
                    .icon(IconName::Settings)
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_hover();
                        this.settings_open = true;
                        this.settings_tab = 0;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("rules")
                    .label("Rules")
                    .text_size(px(12.0))
                    .icon(Icon::new(IconName::Settings).size(px(15.0)))
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_hover();
                        this.rules_open = !this.rules_open;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child(helper_badge(
                        self.stores.helper.load_full().state,
                        cx.theme().is_dark(),
                        true,
                    )),
            )
            .child(
                Input::new(&self.input)
                    .small()
                    .text_size(px(12.0))
                    .w(px(280.0))
                    .prefix(Icon::new(IconName::Search).size(px(15.0))),
            )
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
                        this.clear_hover();
                        this.page = index;
                        this.sort_column = page.default_sort;
                        this.sort_desc = true;
                        this.active = None;
                        this.selected.clear();
                        if index == 0 {
                            let (sort_id, desc) = this
                                .process
                                .sort_state();
                            this.process.restore_sort(sort_id, desc);
                        } else if let Some(column) = page.columns.get(page.default_sort) {
                            this.process.set_sort(column.id, true);
                        }
                        this.persist_layout();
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
        let sample = &system.sample;
        let mem_percent = if sample.mem_total > 0 {
            sample.mem_used as f64 / sample.mem_total as f64 * 100.0
        } else {
            0.0
        };
        let process_cpu_sum: f32 = table
            .rows
            .iter()
            .filter(|row| row.cpu_unavailable.is_none())
            .map(|row| row.cpu_percent)
            .sum();
        let items = [
            format!("CPU {:.1}%", sample.cpu_percent),
            format!(
                "Σ proc CPU {:.1}%{}",
                process_cpu_sum,
                if process_cpu_sum + 5.0 < sample.cpu_percent {
                    " (rest inaccessible/system)"
                } else {
                    ""
                }
            ),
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
            .gap_2()
            .flex_1()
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
            .child(helper_badge(
                self.stores.helper.load_full().state,
                cx.theme().is_dark(),
                true,
            ));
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
            .text_color(cx.theme().colors.foreground)
            .child(left)
            .child(right)
            .into_any_element()
    }
}

impl Shell {
    fn render_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let page = MAIN_PAGES[self.page];
        let data = if page.id == "processes" {
            self.cached_process_page()
        } else {
            (page.build)(self)
        };
        let mut content = div().flex().flex_col().flex_1().min_h(px(0.0)).w_full();
        for (section_index, section) in data.sections.into_iter().enumerate() {
            let rows = section.rows;
            let count = rows.len();
            let columns = section.columns.clone();
            let id = section.id;
            let header = table_header(id, &columns, self, cx);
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
                let use_column_ids = page.id == "processes";
                uniform_list(
                    ElementId::Name(format!("main-rows-{}-{}", page.id, id).into()),
                    count,
                    cx.processor(move |this: &mut Shell, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|index| {
                                let row = rows_for_render[index].clone();
                                this.render_ui_row(row, &columns, use_column_ids, cx)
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
                block = block.h(px((count as f32 * row_height() + HEADER_HEIGHT + 18.0).min(180.0)));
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
        columns: &[ColumnSpec],
        use_column_ids: bool,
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
            .h(px(row_height()))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(ui_font_size()))
            .text_color(theme.foreground)
            .when(selected || active, |this| this.bg(theme.table_active))
            .when_some(row_tone.filter(|_| !selected && !active), |this, tone| {
                let dark = cx.theme().is_dark();
                let color = rule_color(tone, dark);
                this.bg(color.opacity(self.rule_intensity.alpha(dark)))
                    .border_l_3()
                    .border_color(color)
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
            let cell = if use_column_ids {
                column_index(column.id).and_then(|index| row.cells.get(index))
            } else {
                row.cells.get(index)
            };
            let Some(cell) = cell else {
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
            .text_color(if cell.tone == Tone::Muted {
                theme.foreground
            } else {
                tone_color(cell.tone, theme)
            });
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
            element = element
                .child(
                    Icon::new(IconName::Lock)
                        .size(px(11.0))
                        .text_color(theme.foreground),
                );
        } else if let Some(values) = &cell.spark {
            let values = values.clone();
            let max = values.iter().copied().fold(1.0f32, f32::max).max(1.0);
            let spark = canvas(
                move |bounds, _window, _cx| (bounds, values.clone(), max),
                move |_, (bounds, values, max), window, _cx| {
                    if values.len() < 2 {
                        return;
                    }
                    let left = bounds.origin.x.as_f32();
                    let top = bounds.origin.y.as_f32();
                    let width = bounds.size.width.as_f32().max(1.0);
                    let height = bounds.size.height.as_f32().max(1.0);
                    let mut path = PathBuilder::stroke(px(1.0));
                    for (index, value) in values.iter().enumerate() {
                        let x = left + index as f32 / (values.len() - 1) as f32 * width;
                        let y = top + height
                            - (value.clamp(0.0, max) / max) * (height - 1.0)
                            - 0.5;
                        if index == 0 {
                            path.move_to(point(px(x), px(y)));
                        } else {
                            path.line_to(point(px(x), px(y)));
                        }
                    }
                    if let Ok(path) = path.build() {
                        let _ = window.paint_path(path, theme.success);
                    }
                },
            )
            .size_full();
            element = element
                .child(div().w(px(30.0)).h(px(14.0)).flex_shrink_0().child(spark))
                .child(
                    div()
                        .flex_shrink_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .child(cell.text.clone()),
                );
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
            let hover_text = reason.clone();
            return element
                .id(("cell", hash))
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    this.hover_tip = Some(HoverTip {
                        text: hover_text.clone(),
                        x: event.position.x.as_f32(),
                        y: event.position.y.as_f32(),
                        at: Instant::now(),
                    });
                    cx.notify();
                }))
                .on_mouse_exit(cx.listener(|this, _, _, cx| {
                    this.hover_tip = None;
                    cx.notify();
                }))
                .into_any_element();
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
        self.hover_tip = None;
        if double {
            if let Some(key) = target.process {
                self.open_details(key, cx);
                return;
            }
        }
        self.last_click = Some((id, Instant::now()));
        cx.notify();
    }

    fn process_page_key(&self) -> String {
        let columns = self
            .process_columns
            .visible_in_order()
            .iter()
            .map(|column| format!("{}:{:.0}", column.id, column.width))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.stores.processes.load().generation,
            self.filter,
            self.sort_column,
            self.sort_desc,
            self.tree_mode,
            columns,
            self.process.collapsed_fingerprint()
        )
    }

    fn cached_process_page(&mut self) -> PageData {
        let key = self.process_page_key();
        if let Some((cached_key, data)) = &self.cached_process_page {
            if *cached_key == key {
                return data.clone();
            }
        }
        let data = build_process_page(self);
        self.cached_process_page = Some((key, data.clone()));
        data
    }

    fn active_target(&mut self) -> Option<RowTarget> {
        let active = self.active.clone()?;
        let page = MAIN_PAGES[self.page];
        let data = if page.id == "processes" {
            self.cached_process_page()
        } else {
            (page.build)(self)
        };
        for section in data.sections {
            for row in section.rows.iter() {
                if row.target.id == *active {
                    return Some(row.target.clone());
                }
            }
        }
        None
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" | "down" => {
                let page = MAIN_PAGES[self.page];
                let data = if page.id == "processes" {
                    self.cached_process_page()
                } else {
                    (page.build)(self)
                };
                let rows: Vec<RowTarget> = data
                    .sections
                    .iter()
                    .flat_map(|section| {
                        section
                            .rows
                            .iter()
                            .cloned()
                            .map(|row| row.target)
                            .collect::<Vec<_>>()
                    })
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
                self.clear_hover();
                self.context = None;
                if uninformer_model::escape_closes(self.confirm.is_some()) {
                    self.rules_open = false;
                    self.settings_open = false;
                    self.run_open = false;
                    self.view_menu_open = false;
                    self.columns_open = false;
                }
                cx.notify();
            }
            "r" if event.keystroke.modifiers.platform => {
                self.poll(cx);
            }
            "p" if event.keystroke.modifiers.platform => {
                self.toggle_pause(cx);
            }
            "," if event.keystroke.modifiers.platform => {
                self.settings_open = true;
                self.view_menu_open = false;
                cx.notify();
            }
            "+" | "=" if event.keystroke.modifiers.platform || event.keystroke.modifiers.control => {
                self.fit_all();
                cx.notify();
            }
            _ => {}
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.persist_layout();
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
        let window_dims = (
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        );
        let hover_tip = self.hover_tip.clone();
        let toolbar = self.toolbar(cx);
        let tabs = self.tab_strip(cx);
        let page = self.render_page(cx);
        let status = self.status_bar(cx);
        let context = self.context.clone();
        let rules_open = self.rules_open;
        let settings_open = self.settings_open;
        let run_open = self.run_open;
        let view_open = self.view_menu_open;
        let columns_open = self.columns_open;
        let confirm_open = self.confirm.is_some();
        let peek_open = self.peek_open;
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_exit(cx.listener(|this, _, _, cx| {
                if this.hover_tip.take().is_some() {
                    cx.notify();
                }
            }))
            .on_drag_move(cx.listener(
                |this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                    let drag = event.drag(cx);
                    if drag.axis != PaneAxis::Vertical {
                        return;
                    }
                    let _ = drag;
                    let remaining = event.bounds.origin.y.as_f32()
                        + event.bounds.size.height.as_f32()
                        - event.event.position.y.as_f32()
                        - 22.0;
                    this.peek_height = remaining.clamp(70.0, 640.0);
                    cx.notify();
                },
            ))
            .on_drop(cx.listener(|this, _drag: &PaneDrag, _, cx| {
                this.persist_layout();
                cx.notify();
            }))
            .bg(cx.theme().colors.background)
            .text_color(cx.theme().colors.foreground)
            .child(toolbar)
            .child(tabs)
            .child(page)
            .when(peek_open, |this| this.child(self.peek_pane(cx)))
            .child(status)
            .when_some(context, |this, state| this.child(self.context_menu(state, cx)))
            .when_some(hover_tip, |this, tip| {
                this.child(Self::smart_tooltip(
                    tip.text,
                    tip.x,
                    tip.y,
                    window_dims,
                    cx.theme().colors,
                ))
            })
            .when(view_open, |this| this.child(self.view_menu(cx)))
            .when(rules_open, |this| this.child(self.rules_panel(cx)))
            .when(settings_open, |this| this.child(self.settings_panel(cx)))
            .when(columns_open, |this| this.child(self.columns_panel(cx)))
            .when(confirm_open, |this| this.child(self.confirm_panel(cx)))
            .when(run_open, |this| this.child(self.run_panel(cx)))
    }
}

struct ColumnDef {
    id: &'static str,
    label: &'static str,
    group: &'static str,
    width: f32,
    right: bool,
    default_visible: bool,
}

const PROCESS_COLUMN_CATALOG: &[ColumnDef] = &[
    ColumnDef { id: "name", label: "Name", group: "Process", width: 236.0, right: false, default_visible: true },
    ColumnDef { id: "pid", label: "PID", group: "Process", width: 58.0, right: true, default_visible: true },
    ColumnDef { id: "ppid", label: "PPID", group: "Process", width: 58.0, right: true, default_visible: true },
    ColumnDef { id: "pgid", label: "PGID", group: "Process", width: 58.0, right: true, default_visible: false },
    ColumnDef { id: "session", label: "Session", group: "Process", width: 64.0, right: true, default_visible: false },
    ColumnDef { id: "tty", label: "TTY", group: "Process", width: 74.0, right: false, default_visible: false },
    ColumnDef { id: "user", label: "User", group: "Process", width: 88.0, right: false, default_visible: true },
    ColumnDef { id: "uid", label: "UID", group: "Process", width: 54.0, right: true, default_visible: false },
    ColumnDef { id: "gid", label: "GID", group: "Process", width: 54.0, right: true, default_visible: false },
    ColumnDef { id: "state", label: "State", group: "Process", width: 76.0, right: false, default_visible: true },
    ColumnDef { id: "cpu", label: "CPU", group: "CPU", width: 92.0, right: true, default_visible: true },
    ColumnDef { id: "cpu-graph", label: "CPU graph", group: "CPU", width: 90.0, right: false, default_visible: false },
    ColumnDef { id: "cpu-time", label: "CPU time", group: "CPU", width: 82.0, right: true, default_visible: false },
    ColumnDef { id: "user-time", label: "User time", group: "CPU", width: 82.0, right: true, default_visible: false },
    ColumnDef { id: "system-time", label: "System time", group: "CPU", width: 86.0, right: true, default_visible: false },
    ColumnDef { id: "start", label: "Start", group: "Process", width: 78.0, right: false, default_visible: false },
    ColumnDef { id: "elapsed", label: "Elapsed", group: "Process", width: 82.0, right: true, default_visible: false },
    ColumnDef { id: "cmdline", label: "Command line", group: "Process", width: 320.0, right: false, default_visible: false },
    ColumnDef { id: "exe", label: "Executable", group: "Process", width: 300.0, right: false, default_visible: false },
    ColumnDef { id: "cwd", label: "Working directory", group: "Process", width: 260.0, right: false, default_visible: false },
    ColumnDef { id: "bundle", label: "Identifier / bundle", group: "Process", width: 210.0, right: false, default_visible: false },
    ColumnDef { id: "launchd", label: "launchd job", group: "Process", width: 190.0, right: false, default_visible: false },
    ColumnDef { id: "systemd", label: "systemd unit", group: "Process", width: 190.0, right: false, default_visible: false },
    ColumnDef { id: "arch", label: "Architecture", group: "Process", width: 82.0, right: false, default_visible: false },
    ColumnDef { id: "translated", label: "Translated", group: "Process", width: 78.0, right: false, default_visible: false },
    ColumnDef { id: "signature", label: "Signature", group: "Security", width: 118.0, right: false, default_visible: false },
    ColumnDef { id: "team", label: "Team ID", group: "Security", width: 104.0, right: false, default_visible: false },
    ColumnDef { id: "cdhash", label: "CDHash", group: "Security", width: 130.0, right: false, default_visible: false },
    ColumnDef { id: "priority", label: "Priority", group: "Scheduling", width: 64.0, right: true, default_visible: false },
    ColumnDef { id: "nice", label: "Nice", group: "Scheduling", width: 54.0, right: true, default_visible: false },
    ColumnDef { id: "qos", label: "QoS / policy", group: "Scheduling", width: 106.0, right: false, default_visible: false },
    ColumnDef { id: "threads", label: "Threads", group: "Process", width: 58.0, right: true, default_visible: true },
    ColumnDef { id: "handles", label: "Handles / FDs", group: "Process", width: 82.0, right: true, default_visible: true },
    ColumnDef { id: "ports", label: "Ports / sockets", group: "Process", width: 92.0, right: true, default_visible: false },
    ColumnDef { id: "memory", label: "Private bytes", group: "Memory", width: 92.0, right: true, default_visible: true },
    ColumnDef { id: "virtual", label: "Virtual", group: "Memory", width: 84.0, right: true, default_visible: false },
    ColumnDef { id: "private", label: "Private", group: "Memory", width: 84.0, right: true, default_visible: false },
    ColumnDef { id: "compressed", label: "Compressed", group: "Memory", width: 88.0, right: true, default_visible: false },
    ColumnDef { id: "swap", label: "Swap", group: "Memory", width: 76.0, right: true, default_visible: false },
    ColumnDef { id: "faults", label: "Faults", group: "Memory", width: 74.0, right: true, default_visible: false },
    ColumnDef { id: "pageins", label: "Page-ins", group: "Memory", width: 74.0, right: true, default_visible: false },
    ColumnDef { id: "wakeups", label: "Wakeups", group: "CPU", width: 74.0, right: true, default_visible: false },
    ColumnDef { id: "disk-read", label: "Disk read", group: "I/O", width: 84.0, right: true, default_visible: true },
    ColumnDef { id: "disk-write", label: "Disk write", group: "I/O", width: 84.0, right: true, default_visible: true },
    ColumnDef { id: "io-read", label: "I/O read bytes", group: "I/O", width: 96.0, right: true, default_visible: false },
    ColumnDef { id: "io-write", label: "I/O write bytes", group: "I/O", width: 100.0, right: true, default_visible: false },
    ColumnDef { id: "network", label: "Network", group: "Network", width: 150.0, right: true, default_visible: true },
    ColumnDef { id: "net-rx", label: "Net RX", group: "Network", width: 84.0, right: true, default_visible: false },
    ColumnDef { id: "net-tx", label: "Net TX", group: "Network", width: 84.0, right: true, default_visible: false },
    ColumnDef { id: "connections", label: "Connections", group: "Network", width: 90.0, right: true, default_visible: false },
    ColumnDef { id: "gpu", label: "GPU", group: "GPU", width: 58.0, right: true, default_visible: false },
    ColumnDef { id: "energy", label: "Energy", group: "Power", width: 76.0, right: true, default_visible: false },
    ColumnDef { id: "cgroup", label: "cgroup", group: "Container", width: 190.0, right: false, default_visible: false },
    ColumnDef { id: "container", label: "Container", group: "Container", width: 118.0, right: false, default_visible: false },
    ColumnDef { id: "description", label: "Description", group: "Image", width: 190.0, right: false, default_visible: false },
    ColumnDef { id: "company", label: "Company / team", group: "Image", width: 170.0, right: false, default_visible: false },
    ColumnDef { id: "version", label: "Version", group: "Image", width: 110.0, right: false, default_visible: false },
    ColumnDef { id: "filename", label: "File name", group: "Image", width: 180.0, right: false, default_visible: false },
    ColumnDef { id: "cpu-per-core", label: "CPU (per core)", group: "CPU", width: 100.0, right: true, default_visible: false },
    ColumnDef { id: "cpu-kernel", label: "CPU kernel", group: "CPU", width: 84.0, right: true, default_visible: false },
    ColumnDef { id: "cpu-user", label: "CPU user", group: "CPU", width: 78.0, right: true, default_visible: false },
    ColumnDef { id: "working-set", label: "Working set", group: "Memory", width: 94.0, right: true, default_visible: true },
    ColumnDef { id: "peak-working-set", label: "Peak working set", group: "Memory", width: 108.0, right: true, default_visible: false },
    ColumnDef { id: "private-ws", label: "Private WS", group: "Memory", width: 92.0, right: true, default_visible: false },
    ColumnDef { id: "peak-private", label: "Peak private", group: "Memory", width: 96.0, right: true, default_visible: false },
    ColumnDef { id: "shared-ws", label: "Shared WS", group: "Memory", width: 92.0, right: true, default_visible: false },
    ColumnDef { id: "peak-virtual", label: "Peak virtual", group: "Memory", width: 96.0, right: true, default_visible: false },
    ColumnDef { id: "io-total-rate", label: "I/O total rate", group: "I/O", width: 100.0, right: true, default_visible: false },
    ColumnDef { id: "io-total-bytes", label: "I/O total bytes", group: "I/O", width: 104.0, right: true, default_visible: false },
    ColumnDef { id: "io-read-rate", label: "I/O read+other rate", group: "I/O", width: 118.0, right: true, default_visible: false },
    ColumnDef { id: "io-write-rate", label: "I/O write rate", group: "I/O", width: 104.0, right: true, default_visible: false },
    ColumnDef { id: "io-reads", label: "I/O reads", group: "I/O", width: 82.0, right: true, default_visible: false },
    ColumnDef { id: "io-writes", label: "I/O writes", group: "I/O", width: 82.0, right: true, default_visible: false },
    ColumnDef { id: "io-other-ops", label: "I/O other ops", group: "I/O", width: 92.0, right: true, default_visible: false },
    ColumnDef { id: "io-other-bytes", label: "I/O other bytes", group: "I/O", width: 104.0, right: true, default_visible: false },
    ColumnDef { id: "context-switches", label: "Context switches", group: "CPU", width: 110.0, right: true, default_visible: false },
    ColumnDef { id: "cycles", label: "Cycles", group: "CPU", width: 100.0, right: true, default_visible: false },
    ColumnDef { id: "bits", label: "Bits", group: "Image", width: 54.0, right: true, default_visible: false },
    ColumnDef { id: "elevation", label: "Elevation", group: "Security", width: 76.0, right: false, default_visible: false },
    ColumnDef { id: "mitigations", label: "Mitigations", group: "Security", width: 200.0, right: false, default_visible: false },
    ColumnDef { id: "aslr", label: "ASLR", group: "Security", width: 64.0, right: false, default_visible: false },
    ColumnDef { id: "virtualized", label: "Virtualized", group: "Container", width: 96.0, right: false, default_visible: false },
    ColumnDef { id: "subprocesses", label: "Subprocesses", group: "Process", width: 90.0, right: true, default_visible: false },
    ColumnDef { id: "pid-hex", label: "PID (hex)", group: "Process", width: 70.0, right: true, default_visible: false },
    ColumnDef { id: "start-relative", label: "Start relative", group: "Process", width: 116.0, right: false, default_visible: false },
    ColumnDef { id: "short-user", label: "User (short)", group: "Process", width: 92.0, right: false, default_visible: false },
    ColumnDef { id: "services", label: "Services / unit", group: "Process", width: 180.0, right: false, default_visible: false },
    ColumnDef { id: "file-modified", label: "File modified", group: "Image", width: 118.0, right: false, default_visible: false },
    ColumnDef { id: "file-size", label: "File size", group: "Image", width: 84.0, right: true, default_visible: false },
];

fn column_def(id: &str) -> Option<&'static ColumnDef> {
    PROCESS_COLUMN_CATALOG.iter().find(|column| column.id == id)
}

fn column_index(id: &str) -> Option<usize> {
    PROCESS_COLUMN_CATALOG.iter().position(|column| column.id == id)
}

fn format_duration_ns(ns: u64) -> String {
    uninformer_model::format_duration_hms(ns / 1_000_000_000)
}

fn format_energy_nj(nj: u64) -> String {
    if nj >= 1_000_000_000 {
        format!("{:.2} J", nj as f64 / 1e9)
    } else if nj >= 1_000_000 {
        format!("{:.1} mJ", nj as f64 / 1e6)
    } else {
        format!("{nj} nJ")
    }
}

fn format_epoch_short(secs: u64) -> String {
    if secs == 0 {
        return "Unknown".to_string();
    }
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    let secs = secs.min(i64::MAX as u64) as i64;
    let ok = unsafe { libc::localtime_r(&secs, &mut time) };
    if ok.is_null() {
        return "Unknown".to_string();
    }
    uninformer_model::format_civil_datetime(
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
    )
}

fn process_cell(id: &str, record: &ProcessRecord, now_secs: u64) -> UiCell {
    let unavailable = |reason: &str| UiCell {
        text: String::new(),
        tone: Tone::Muted,
        spark: None,
        tooltip: Some(reason.to_string()),
    };
    match id {
        "name" => name_cell(record),
        "pid" => UiCell::text(record.key.pid.to_string(), Tone::Muted),
        "ppid" => UiCell::text(record.ppid.to_string(), Tone::Muted),
        "pgid" => UiCell::text(record.pgid.to_string(), Tone::Muted),
        "session" => UiCell::text(record.session.to_string(), Tone::Muted),
        "tty" => UiCell::state(&record.tty, Tone::Muted),
        "user" => UiCell::text(record.user.clone(), Tone::Muted),
        "uid" => UiCell::text(record.uid.to_string(), Tone::Muted),
        "gid" => UiCell::text(record.gid.to_string(), Tone::Muted),
        "state" => UiCell::text(record.state.label(), state_tone(record.state)),
        "cpu" => match &record.cpu_unavailable {
            Some(reason) => UiCell {
                text: "—".to_string(),
                tone: Tone::Muted,
                    spark: None,
                    tooltip: Some(reason.clone()),
            },
            None => UiCell::text(record.cpu_label(), Tone::Normal),
        },
        "cpu-graph" => UiCell::text(String::new(), Tone::Muted),
        "cpu-time" => UiCell::text(format_duration_ns(record.cpu_time_ns), Tone::Muted),
        "user-time" => UiCell::text(format_duration_ns(record.user_time_ns), Tone::Muted),
        "system-time" => UiCell::text(format_duration_ns(record.system_time_ns), Tone::Muted),
        "start" => UiCell::text(format_epoch_short(record.start_time_secs), Tone::Muted),
        "elapsed" => {
            let elapsed = now_secs.saturating_sub(record.start_time_secs);
            UiCell::text(format_uptime(elapsed), Tone::Muted)
        }
        "cmdline" => match &record.cmdline {
            FieldState::Value(args) => UiCell::text(args.join(" "), Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "exe" => UiCell::state(&record.exe, Tone::Muted),
        "cwd" => UiCell::state(&record.cwd, Tone::Muted),
        "bundle" => UiCell::state(&record.bundle_id, Tone::Muted),
        "launchd" => UiCell::state(&record.launchd_label, Tone::Muted),
        "systemd" => UiCell::state(&record.systemd_unit, Tone::Muted),
        "arch" => match &record.arch {
            FieldState::Value(arch) => UiCell::text(arch.label.clone(), Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "translated" => match &record.arch {
            FieldState::Value(arch) => {
                UiCell::text(if arch.translated { "Yes" } else { "No" }, Tone::Muted)
            }
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "signature" => signature_cell(record),
        "team" => match &record.signature {
            FieldState::Value(info) => match &info.team {
                Some(team) => UiCell::text(team.clone(), Tone::Muted),
                None => unavailable("No signing team identifier"),
            },
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "cdhash" => match &record.signature {
            FieldState::Value(info) => match &info.cdhash {
                Some(hash) => UiCell::text(hash.chars().take(16).collect::<String>(), Tone::Muted),
                None => unavailable("No code directory hash"),
            },
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "priority" => UiCell::state(&record.priority, Tone::Muted),
        "nice" => UiCell::state(&record.nice, Tone::Muted),
        "qos" => UiCell::state(&record.qos, Tone::Muted),
        "threads" => UiCell::text(record.threads.to_string(), Tone::Muted),
        "handles" => UiCell::state(&record.handles, Tone::Normal),
        "ports" => UiCell::state(&record.ports, Tone::Muted),
        "memory" => match &record.memory_unavailable {
            Some(reason) => UiCell {
                text: String::new(),
                tone: Tone::Muted,
                spark: None,
                tooltip: Some(reason.clone()),
            },
            None => UiCell::text(format_bytes(record.memory_bytes), Tone::Normal),
        },
        "virtual" => UiCell::state(&record.virtual_bytes, Tone::Muted).formatted_bytes(),
        "private" => UiCell::state(&record.private_bytes, Tone::Muted).formatted_bytes(),
        "compressed" => UiCell::state(&record.compressed_bytes, Tone::Muted).formatted_bytes(),
        "swap" => UiCell::state(&record.swap_bytes, Tone::Muted).formatted_bytes(),
        "faults" => UiCell::state(&record.faults, Tone::Muted),
        "pageins" => UiCell::state(&record.pageins, Tone::Muted),
        "wakeups" => UiCell::state(&record.wakeups, Tone::Muted),
        "disk-read" => UiCell::text(format_rate(record.disk_read_bps as f64), Tone::Muted),
        "disk-write" => UiCell::text(format_rate(record.disk_write_bps as f64), Tone::Muted),
        "io-read" => UiCell::text(format_bytes(record.io_read_bytes), Tone::Muted),
        "io-write" => UiCell::text(format_bytes(record.io_write_bytes), Tone::Muted),
        "network" => {
            let reason = match (&record.net_rx_bps, &record.net_tx_bps) {
                (FieldState::Unavailable(first), FieldState::Unavailable(second)) => {
                    Some(combined_reason(first, second))
                }
                _ => None,
            };
            UiCell {
                text: match (&record.net_rx_bps, &record.net_tx_bps) {
                    (FieldState::Value(rx), FieldState::Value(tx)) => {
                        format!("RX {} TX {}", format_rate(*rx as f64), format_rate(*tx as f64))
                    }
                    _ => String::new(),
                },
                tone: Tone::Muted,
                    spark: None,
                    tooltip: reason,
            }
        }
        "net-rx" => UiCell::state(&record.net_rx_bps, Tone::Muted).formatted_rate(),
        "net-tx" => UiCell::state(&record.net_tx_bps, Tone::Muted).formatted_rate(),
        "connections" => UiCell::state(&record.connections, Tone::Muted),
        "gpu" => UiCell::state(&record.gpu_percent, Tone::Muted).formatted_percent(),
        "energy" => UiCell::state(&record.energy_nj, Tone::Muted).formatted_energy(),
        "cgroup" => UiCell::state(&record.cgroup, Tone::Muted),
        "container" => UiCell::state(&record.container, Tone::Muted),
        "description" => UiCell::state(&record.description, Tone::Muted),
        "company" => UiCell::state(&record.company, Tone::Muted),
        "version" => UiCell::state(&record.version, Tone::Muted),
        "filename" => match &record.exe {
            FieldState::Value(path) => UiCell::text(
                std::path::Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone()),
                Tone::Muted,
            ),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "cpu-per-core" => UiCell::text(format!("{:.1}%", record.cpu_per_core_percent), Tone::Muted),
        "cpu-kernel" => {
            let ratio = if record.cpu_time_ns > 0 {
                record.system_time_ns as f32 / record.cpu_time_ns as f32
            } else {
                0.0
            };
            UiCell::text(format!("{:.1}%", record.cpu_percent * ratio), Tone::Muted)
        }
        "cpu-user" => {
            let ratio = if record.cpu_time_ns > 0 {
                record.user_time_ns as f32 / record.cpu_time_ns as f32
            } else {
                0.0
            };
            UiCell::text(format!("{:.1}%", record.cpu_percent * ratio), Tone::Muted)
        }
        "working-set" => field_bytes_cell(&record.resident_bytes),
        "peak-working-set" => field_bytes_cell(&record.peak_resident_bytes),
        "private-ws" => field_bytes_cell(&record.private_bytes),
        "peak-private" => field_bytes_cell(&record.private_peak_bytes),
        "shared-ws" => field_bytes_cell(&record.shared_bytes),
        "peak-virtual" => match &record.virtual_bytes {
            FieldState::Value(value) => UiCell::text(format_bytes(*value), Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "io-total-rate" => UiCell::text(
            format_rate((record.disk_read_bps + record.disk_write_bps) as f64),
            Tone::Muted,
        ),
        "io-total-bytes" => UiCell::text(
            format_bytes(record.io_read_bytes.saturating_add(record.io_write_bytes)),
            Tone::Muted,
        ),
        "io-read-rate" => UiCell::text(format_rate(record.disk_read_bps as f64), Tone::Muted),
        "io-write-rate" => UiCell::text(format_rate(record.disk_write_bps as f64), Tone::Muted),
        "io-reads" => UiCell::state(&record.io_read_ops, Tone::Muted),
        "io-writes" => UiCell::state(&record.io_write_ops, Tone::Muted),
        "io-other-ops" => UiCell::state(&record.io_other_ops, Tone::Muted),
        "io-other-bytes" => field_bytes_cell(&record.io_other_bytes),
        "context-switches" => UiCell::state(&record.context_switches, Tone::Muted),
        "cycles" => UiCell::state(&record.cycles, Tone::Muted),
        "bits" => match &record.arch {
            FieldState::Value(arch) => {
                let bits = if arch.label.contains("64") { 64 } else { 32 };
                UiCell::text(bits.to_string(), Tone::Muted)
            }
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "elevation" => match &record.elevated {
            FieldState::Value(true) => UiCell::text("Elevated", Tone::Accent),
            FieldState::Value(false) => UiCell::text("Limited", Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "mitigations" => UiCell::state(&record.mitigations, Tone::Muted),
        "aslr" => match &record.arch {
            FieldState::Value(_) => unavailable("ASLR flags are not decoded from the image header"),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "virtualized" => UiCell::state(&record.container, Tone::Muted),
        "subprocesses" => UiCell::text(String::new(), Tone::Muted),
        "pid-hex" => UiCell::text(format!("{:x}", record.key.pid), Tone::Muted),
        "start-relative" => UiCell::text(
            format!("{} ago", format_uptime(now_secs.saturating_sub(record.start_time_secs))),
            Tone::Muted,
        ),
        "short-user" => UiCell::text(
            record.user.rsplit('\\').next().unwrap_or(&record.user).to_string(),
            Tone::Muted,
        ),
        "services" => {
            let value = match (&record.launchd_label, &record.systemd_unit) {
                (FieldState::Value(label), _) => Some(label.clone()),
                (_, FieldState::Value(unit)) => Some(unit.clone()),
                _ => None,
            };
            match value {
                Some(value) => UiCell::text(value, Tone::Muted),
                None => unavailable("No launchd job or systemd unit"),
            }
        }
        "file-modified" => match &record.file_modified_secs {
            FieldState::Value(secs) => UiCell::text(format_epoch_short(*secs), Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        "file-size" => match &record.file_size {
            FieldState::Value(size) => UiCell::text(format_bytes(*size), Tone::Muted),
            FieldState::Unavailable(reason) => unavailable(reason),
        },
        _ => UiCell::text(String::new(), Tone::Muted),
    }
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
    let show_cpu_graph = load_settings().process_cpu_graph;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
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
        let mut cells: Vec<UiCell> = PROCESS_COLUMN_CATALOG
            .iter()
            .map(|column| process_cell(column.id, record, now_secs))
            .collect();
        if show_cpu_graph {
            if let Some(graph_index) = PROCESS_COLUMN_CATALOG
                .iter()
                .position(|column| column.id == "cpu-graph")
            {
                if let Some(cell) = cells.get_mut(graph_index) {
                    cell.spark = shell
                        .spark_history
                        .get(&record.key)
                        .map(|values| values.iter().copied().collect());
                }
            }
        }
        if let Some(sub_index) = column_index("subprocesses") {
            let count = shell
                .process
                .table
                .rows
                .iter()
                .filter(|child| child.ppid == record.key.pid)
                .count();
            if let Some(cell) = cells.get_mut(sub_index) {
                *cell = UiCell::text(count.to_string(), Tone::Muted);
            }
        }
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
            columns: shell.process_columns.visible_in_order(),
            rows: std::sync::Arc::new(rows),
        }],
        sources: Vec::new(),
        unavailable: None,
    }
}

fn name_cell(record: &ProcessRecord) -> UiCell {
    let mut text = record.name.clone();
    if let FieldState::Value(arch) = &record.arch {
        if arch.translated {
            text.push_str(" (");
            text.push_str(&arch.label);
            text.push_str(", translated)");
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

fn field_bytes_cell(value: &FieldState<u64>) -> UiCell {
    match value {
        FieldState::Value(bytes) => UiCell::text(format_bytes(*bytes), Tone::Muted),
        FieldState::Unavailable(reason) => UiCell {
            text: String::new(),
            tone: Tone::Muted,
            spark: None,
            tooltip: Some(reason.clone()),
        },
    }
}

fn signature_label(record: &ProcessRecord) -> String {
    match &record.signature {
        FieldState::Value(info) if info.signed => {
            let mut label = info
                .identifier
                .clone()
                .unwrap_or_else(|| "signed".to_string());
            if let Some(team) = &info.team {
                label.push_str(" (team ");
                label.push_str(team);
                label.push(')');
            }
            if let Some(cdhash) = &info.cdhash {
                label.push_str(" (");
                label.push_str(&cdhash.chars().take(16).collect::<String>());
                label.push(')');
            }
            label
        }
        FieldState::Value(_) => "unsigned".to_string(),
        FieldState::Unavailable(reason) => reason.clone(),
    }
}

fn signature_cell(record: &ProcessRecord) -> UiCell {
    match &record.signature {
        FieldState::Value(info) => {
            if info.signed {
                let tooltip = [
                    info.identifier.clone(),
                    info.team.clone().map(|team| format!("team {team}")),
                    info.cdhash
                        .clone()
                        .map(|hash| format!("cdhash {}", hash.chars().take(16).collect::<String>())),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n");
                UiCell {
                    text: "Signed".to_string(),
                    tone: Tone::Success,
                            spark: None,
                            tooltip: (!tooltip.is_empty()).then_some(tooltip),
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

fn rule_color(tone: Tone, dark: bool) -> Hsla {
    let hex = match (tone, dark) {
        (Tone::Success, true) => 0x4ade80,
        (Tone::Success, false) => 0x0b7a3b,
        (Tone::Warning, true) => 0xfbbf24,
        (Tone::Warning, false) => 0x9a5b00,
        (Tone::Danger, true) => 0xf87171,
        (Tone::Danger, false) => 0xb42318,
        (Tone::Accent, true) => 0x60a5fa,
        (Tone::Accent, false) => 0x0b5cad,
        _ => 0x94a3b8,
    };
    gpui_kit::rgb(hex).into()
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
            cells: {
                let values = service.display_columns();
                vec![
                    UiCell::text(values[0].clone(), Tone::Normal),
                    UiCell::text(
                        values[1].clone(),
                        if values[1] == "running" { Tone::Success } else { Tone::Muted },
                    ),
                    UiCell::text(values[2].clone(), Tone::Muted),
                    UiCell::text(values[3].clone(), Tone::Muted),
                    UiCell::text(values[4].clone(), Tone::Muted),
                    UiCell::text(values[5].clone(), Tone::Muted),
                    UiCell::text(values[6].clone(), Tone::Muted),
                ]
            },
            tone: None,
        });
    }
    sort_ui_rows(&mut rows, shell.sort_column, shell.sort_desc);
    PageData {
        sections: vec![SectionData {
            id: "services",
            title: "Services",
            columns: SERVICE_COLUMNS.to_vec(),
            rows: std::sync::Arc::new(rows),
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
                columns: NETWORK_FLOW_COLUMNS.to_vec(),
                rows: std::sync::Arc::new(flows),
            },
            SectionData {
                id: "network-interfaces",
                title: "Interfaces",
                columns: NETWORK_INTERFACE_COLUMNS.to_vec(),
                rows: std::sync::Arc::new(interfaces),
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
    columns: &[ColumnSpec],
    shell: &mut Shell,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let theme = cx.theme().colors;
    let process_page = id == "processes";
    let (sort_id, sort_desc) = shell.process.sort_state();
    let mut row = div()
        .id(ElementId::Name(format!("header-row-{}", id).into()))
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .text_size(px(ui_font_size()))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.foreground)
        .on_drag_move(cx.listener(
            |this, event: &DragMoveEvent<ColumnResizeDrag>, _, cx| {
                let drag = event.drag(cx);
                let start = *this.resize_start.get_or_insert(event.event.position.x.as_f32());
                let delta = event.event.position.x.as_f32() - start;
                let width = (drag.start_width + delta).clamp(40.0, 900.0);
                this.process_columns.widths.insert(drag.id.clone(), width);
                cx.notify();
            },
        ))
        .on_drop(cx.listener(|this, _drag: &ColumnResizeDrag, _, cx| {
            this.resize_start = None;
            this.persist_layout();
            cx.notify();
        }));
    for (index, column) in columns.iter().enumerate() {
        let sorted = process_page && sort_id.as_deref() == Some(column.id);
        let descending = sort_desc;
        let column_id = column.id.to_string();
        let click_id = column.id.to_string();
        let drag_label = column.label.to_string();
        let drag_id = column.id.to_string();
        let resize_id = column.id.to_string();
        let resize_width = column.width;
        let fit_id = column.id.to_string();
        let mut cell = div()
            .id(ElementId::Name(format!("header-{}-{}", id, index).into()))
            .w(px(column.width))
            .h_full()
            .relative()
            .flex()
            .items_center()
            .px(px(4.0))
            .gap_1()
            .overflow_hidden()
            .when(column.right, |this| this.justify_end())
            .when(process_page, |this| {
                this.on_drag(
                    ColumnDrag { id: drag_id.clone(), label: drag_label.clone() },
                    |drag, _offset, _, cx| cx.new(|_| (*drag).clone()),
                )
                .on_drop(cx.listener(move |this, drag: &ColumnDrag, _, cx| {
                    this.move_column(&drag.id.clone(), &column_id.clone(), cx);
                }))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if !process_page {
                    return;
                }
                if matches!(event, ClickEvent::Mouse(mouse) if mouse.down.click_count >= 2) {
                    return;
                }
                let (sort, _desc) = this.process.cycle_sort(&click_id);
                this.sort_column = this
                    .process_columns
                    .visible_in_order()
                    .iter()
                    .position(|column| Some(column.id.to_string()) == sort)
                    .unwrap_or(index);
                this.sort_desc = this.process.sort_state().1;
                this.persist_layout();
                cx.notify();
            }))
            .child(div().child(column.label.to_string()));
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
        if process_page {
            let divider = div()
                .id(ElementId::Name(format!("divider-{}-{}", id, index).into()))
                .absolute()
                .right(px(-2.0))
                .top(px(0.0))
                .w(px(5.0))
                .h_full()
                .cursor_col_resize()
                .hover(|this| this.bg(theme.accent.opacity(0.5)))
                .on_drag(
                    ColumnResizeDrag { id: resize_id, start_width: resize_width },
                    |drag, _offset, _, cx| cx.new(|_| (*drag).clone()),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if matches!(event, ClickEvent::Mouse(mouse) if mouse.down.click_count >= 2) {
                        this.fit_one_column(&fit_id);
                        cx.notify();
                    }
                }));
            cell = cell.child(divider);
        }
        row = row.child(cell);
    }
    row.into_any_element()
}

impl Shell {
    fn fit_one_column(&mut self, id: &str) {
        let page = MAIN_PAGES[self.page];
        let columns = if self.page == 0 {
            self.process_columns.visible_in_order()
        } else {
            page.columns.to_vec()
        };
        let data = (page.build)(self);
        if let Some(section) = data.sections.first() {
            self.process_columns.fit_column(id, &section.rows, &columns);
        }
        self.persist_layout();
    }
}

#[derive(Clone)]
struct ColumnDrag {
    id: String,
    label: String,
}

impl Render for ColumnDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(3.0))
            .bg(cx.theme().colors.popover)
            .border_1()
            .border_color(cx.theme().colors.accent)
            .text_size(px(12.0))
            .child(self.label.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaneAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone)]
struct PaneDrag {
    axis: PaneAxis,
    start_pos: f32,
    start_size: f32,
}

impl Render for PaneDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(4.0))
            .h(px(4.0))
            .bg(cx.theme().colors.accent)
    }
}

#[derive(Clone)]
struct ColumnResizeDrag {
    id: String,
    start_width: f32,
}

impl Render for ColumnResizeDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(2.0))
            .h(px(22.0))
            .bg(cx.theme().colors.accent)
    }
}

#[derive(Clone)]
struct ProcessColumnState {
    order: Vec<String>,
    visible: HashSet<String>,
    widths: HashMap<String, f32>,
}

impl Default for ProcessColumnState {
    fn default() -> Self {
        Self {
            order: PROCESS_COLUMN_CATALOG.iter().map(|column| column.id.to_string()).collect(),
            visible: PROCESS_COLUMN_CATALOG
                .iter()
                .filter(|column| column.default_visible)
                .map(|column| column.id.to_string())
                .collect(),
            widths: PROCESS_COLUMN_CATALOG
                .iter()
                .map(|column| (column.id.to_string(), column.width))
                .collect(),
        }
    }
}

impl ProcessColumnState {
    fn visible_in_order(&self) -> Vec<ColumnSpec> {
        self.order
            .iter()
            .filter(|id| self.visible.contains(*id))
            .filter_map(|id| column_def(id))
            .map(|column| ColumnSpec {
                id: column.id,
                label: column.label,
                width: self.widths.get(column.id).copied().unwrap_or(column.width),
                right: column.right,
            })
            .collect()
    }

    fn fit_column(&mut self, id: &str, rows: &[UiRow], columns: &[ColumnSpec]) {
        let Some(column) = columns.iter().find(|column| column.id == id) else {
            return;
        };
        let Some(index) = column_index(id) else {
            return;
        };
        let label_width = column.label.chars().count() as f32 * 7.2 + 22.0;
        let content = rows
            .iter()
            .filter_map(|row| row.cells.get(index))
            .map(|cell| cell.text.chars().count() as f32 * 7.0 + 18.0)
            .fold(0.0f32, f32::max);
        let width = label_width.max(content).clamp(46.0, 640.0);
        self.widths.insert(id.to_string(), width);
    }
}

impl Shell {
    fn persist_layout(&self) {
        let (sort, desc) = self.process.sort_state();
        let collapsed = self
            .process
            .collapsed_keys()
            .into_iter()
            .map(|key| format!("{}:{}", key.pid, key.start))
            .collect();
        update_ui_settings(|settings| {
            settings.process_columns = Some(self.process_columns.clone());
            settings.tree_mode = self.tree_mode;
            settings.collapsed = collapsed;
            settings.process_sort = sort.clone();
            settings.process_sort_desc = desc;
            settings.peek_visible = self.peek_open;
            settings.peek_height = self.peek_height;
        });
    }

    fn move_column(&mut self, dragged: &str, target: &str, cx: &mut Context<Self>) {
        if dragged == target {
            return;
        }
        let Some(from) = self.process_columns.order.iter().position(|id| id == dragged) else {
            return;
        };
        let Some(to) = self.process_columns.order.iter().position(|id| id == target) else {
            return;
        };
        let item = self.process_columns.order.remove(from);
        self.process_columns.order.insert(to, item);
        self.persist_layout();
        cx.notify();
    }

    fn toggle_column(&mut self, id: &str) {
        if id == "cpu-graph" {
            let enabled = !self.process_columns.visible.contains(id);
            update_ui_settings(|settings| settings.process_cpu_graph = enabled);
        }
        if self.process_columns.visible.contains(id) {
            let visible_count = self.process_columns.visible.len();
            if visible_count > 1 {
                self.process_columns.visible.remove(id);
            }
        } else {
            self.process_columns.visible.insert(id.to_string());
        }
        self.persist_layout();
    }

    fn move_column_in_list(&mut self, id: &str, delta: isize) {
        let Some(index) = self.process_columns.order.iter().position(|item| item == id) else {
            return;
        };
        let next = (index as isize + delta)
            .clamp(0, self.process_columns.order.len() as isize - 1) as usize;
        if next != index {
            let item = self.process_columns.order.remove(index);
            self.process_columns.order.insert(next, item);
            self.persist_layout();
        }
    }

    fn fit_all(&mut self) {
        let page = MAIN_PAGES[self.page];
        let columns = if self.page == 0 {
            self.process_columns.visible_in_order()
        } else {
            page.columns.to_vec()
        };
        let data = (page.build)(self);
        if let Some(section) = data.sections.first() {
            for column in &columns {
                self.process_columns.fit_column(column.id, &section.rows, &columns);
            }
        }
        self.persist_layout();
    }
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
        columns: &[],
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
    sort: Option<String>,
    sort_desc: bool,
    tree_mode: bool,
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
            sort: Some("cpu".to_string()),
            sort_desc: true,
            tree_mode: true,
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
        self.sort = Some(id.to_string());
        self.sort_desc = descending;
        self.rebuild();
    }

    /// Tri-state header sort: ascending -> descending -> none (tree order),
    /// matching System Informer's header behavior.
    pub fn cycle_sort(&mut self, id: &str) -> (Option<String>, bool) {
        if self.sort.as_deref() == Some(id) {
            if self.sort_desc {
                self.sort = None;
                self.sort_desc = false;
            } else {
                self.sort_desc = true;
            }
        } else {
            self.sort = Some(id.to_string());
            self.sort_desc = false;
        }
        self.rebuild();
        (self.sort.clone(), self.sort_desc)
    }

    pub fn restore_sort(&mut self, id: Option<String>, descending: bool) {
        self.sort = id;
        self.sort_desc = descending;
        self.rebuild();
    }

    pub fn sort_state(&self) -> (Option<String>, bool) {
        (self.sort.clone(), self.sort_desc)
    }

    pub fn set_tree_mode(&mut self, tree: bool) {
        self.tree_mode = tree;
        self.rebuild();
    }

    pub fn tree_mode(&self) -> bool {
        self.tree_mode
    }

    pub fn collapsed_keys(&self) -> Vec<ProcessKey> {
        self.collapsed.iter().copied().collect()
    }

    pub fn set_collapsed(&mut self, keys: HashSet<ProcessKey>) {
        self.collapsed = keys;
        let live: HashSet<ProcessKey> = self.table.rows.iter().map(|row| row.key).collect();
        self.collapsed.retain(|key| live.contains(key));
        self.rebuild();
    }

    pub fn expand_all(&mut self) {
        self.collapsed.clear();
        self.rebuild();
    }

    pub fn collapse_all(&mut self) {
        let parents: Vec<ProcessKey> = self
            .table
            .rows
            .iter()
            .filter(|row| self.table.rows.iter().any(|child| child.ppid == row.key.pid))
            .map(|row| row.key)
            .collect();
        self.collapsed = parents.into_iter().collect();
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

    pub fn collapsed_fingerprint(&self) -> String {
        let mut keys: Vec<String> = self
            .collapsed
            .iter()
            .map(|key| format!("{}:{}", key.pid, key.start))
            .collect();
        keys.sort();
        keys.join(",")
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
        let order = match self.sort.as_deref() {
            None => left.key.pid.cmp(&right.key.pid),
            Some("name") => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
            Some("pid") => left.key.pid.cmp(&right.key.pid),
            Some("ppid") => left.ppid.cmp(&right.ppid),
            Some("pgid") => left.pgid.cmp(&right.pgid),
            Some("session") => left.session.cmp(&right.session),
            Some("tty") => field_text(&left.tty).cmp(&field_text(&right.tty)),
            Some("gid") => left.gid.cmp(&right.gid),
            Some("uid") => left.uid.cmp(&right.uid),
            Some("cpu") => left.cpu_percent.total_cmp(&right.cpu_percent),
            Some("cpu-time") => left.cpu_time_ns.cmp(&right.cpu_time_ns),
            Some("user-time") => left.user_time_ns.cmp(&right.user_time_ns),
            Some("system-time") => left.system_time_ns.cmp(&right.system_time_ns),
            Some("start") => left.start_time_secs.cmp(&right.start_time_secs),
            Some("elapsed") => right.start_time_secs.cmp(&left.start_time_secs),
            Some("cmdline") => left.command_line().to_lowercase().cmp(&right.command_line().to_lowercase()),
            Some("exe") => field_text(&left.exe).cmp(&field_text(&right.exe)),
            Some("cwd") => field_text(&left.cwd).cmp(&field_text(&right.cwd)),
            Some("bundle") => field_text(&left.bundle_id).cmp(&field_text(&right.bundle_id)),
            Some("launchd") => field_text(&left.launchd_label).cmp(&field_text(&right.launchd_label)),
            Some("systemd") => field_text(&left.systemd_unit).cmp(&field_text(&right.systemd_unit)),
            Some("arch") => match (&left.arch, &right.arch) {
                (FieldState::Value(a), FieldState::Value(b)) => a.label.cmp(&b.label),
                _ => field_state_rank(&left.arch).cmp(&field_state_rank(&right.arch)),
            },
            Some("translated") => {
                let left = matches!(&left.arch, FieldState::Value(arch) if arch.translated);
                let right = matches!(&right.arch, FieldState::Value(arch) if arch.translated);
                left.cmp(&right)
            }
            Some("team") => signature_team(left).cmp(&signature_team(right)),
            Some("cdhash") => signature_cdhash(left).cmp(&signature_cdhash(right)),
            Some("priority") => field_num(&left.priority).total_cmp(&field_num(&right.priority)),
            Some("nice") => field_num(&left.nice).total_cmp(&field_num(&right.nice)),
            Some("qos") => field_text(&left.qos).cmp(&field_text(&right.qos)),
            Some("virtual") => field_num_u64(&left.virtual_bytes).cmp(&field_num_u64(&right.virtual_bytes)),
            Some("private") => field_num_u64(&left.private_bytes).cmp(&field_num_u64(&right.private_bytes)),
            Some("compressed") => field_num_u64(&left.compressed_bytes).cmp(&field_num_u64(&right.compressed_bytes)),
            Some("swap") => field_num_u64(&left.swap_bytes).cmp(&field_num_u64(&right.swap_bytes)),
            Some("faults") => field_num_u64(&left.faults).cmp(&field_num_u64(&right.faults)),
            Some("pageins") => field_num_u64(&left.pageins).cmp(&field_num_u64(&right.pageins)),
            Some("wakeups") => field_num_u64(&left.wakeups).cmp(&field_num_u64(&right.wakeups)),
            Some("io-read") => left.io_read_bytes.cmp(&right.io_read_bytes),
            Some("io-write") => left.io_write_bytes.cmp(&right.io_write_bytes),
            Some("net-rx") => field_num_f32(&left.net_rx_bps).total_cmp(&field_num_f32(&right.net_rx_bps)),
            Some("net-tx") => field_num_f32(&left.net_tx_bps).total_cmp(&field_num_f32(&right.net_tx_bps)),
            Some("connections") => field_num(&left.connections).total_cmp(&field_num(&right.connections)),
            Some("energy") => field_num_u64(&left.energy_nj).cmp(&field_num_u64(&right.energy_nj)),
            Some("cgroup") => field_text(&left.cgroup).cmp(&field_text(&right.cgroup)),
            Some("container") => field_text(&left.container).cmp(&field_text(&right.container)),
            Some("ports") => field_num(&left.ports).total_cmp(&field_num(&right.ports)),
            Some("memory") => left.memory_bytes.cmp(&right.memory_bytes),
            Some("disk-read") => left.disk_read_bps.total_cmp(&right.disk_read_bps),
            Some("disk-write") => left.disk_write_bps.total_cmp(&right.disk_write_bps),
            Some("network") => network_total(left).total_cmp(&network_total(right)),
            Some("handles") => {
                let left = left.handles.value().copied().unwrap_or(0);
                let right = right.handles.value().copied().unwrap_or(0);
                left.cmp(&right)
            }
            Some("gpu") => {
                let left = field_num_f32(&left.gpu_percent);
                let right = field_num_f32(&right.gpu_percent);
                left.total_cmp(&right)
            }
            Some("threads") => left.threads.cmp(&right.threads),
            Some("user") => left.user.to_lowercase().cmp(&right.user.to_lowercase()),
            Some("state") => left.state.label().cmp(right.state.label()),
            Some("signature") => signature_sort(left).cmp(&signature_sort(right)),
            _ => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        };
        if self.sort.is_some() && self.sort_desc {
            order.reverse()
        } else {
            order
        }
    }

    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }

    fn rebuild(&mut self) {
        let rows = &self.table.rows;
        if !self.tree_mode {
            let mut indices: Vec<usize> = (0..rows.len())
                .filter(|index| self.matches_filter(&rows[*index]))
                .collect();
            indices.sort_by(|left, right| self.compare(*left, *right));
            self.visible = indices
                .into_iter()
                .map(|record| VisibleRow {
                    record,
                    depth: 0,
                    has_children: false,
                })
                .collect();
            return;
        }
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
        // Keep ancestors of matching rows so a filter never hides the path to
        // a match; System Informer expands the tree when a filter is applied.
        let mut keep: HashSet<usize> = HashSet::new();
        if self.filter_lower.is_empty() {
            keep.extend(0..rows.len());
        } else {
            for index in 0..rows.len() {
                if self.matches_filter(&rows[index]) {
                    keep.insert(index);
                    let mut parent = by_pid.get(&rows[index].ppid).copied();
                    let mut guard = 0;
                    while let Some(index) = parent {
                        if !keep.insert(index) || guard > rows.len() {
                            break;
                        }
                        parent = by_pid.get(&rows[index].ppid).copied();
                        guard += 1;
                    }
                }
            }
        }
        for values in children.values_mut() {
            values.retain(|index| keep.contains(index));
            values.sort_by(|left, right| self.compare(*left, *right));
        }
        roots.retain(|index| keep.contains(index));
        roots.sort_by(|left, right| self.compare(*left, *right));

        let mut visible = Vec::new();
        let mut stack: Vec<(usize, usize)> =
            roots.iter().rev().copied().map(|index| (index, 0)).collect();
        while let Some((index, depth)) = stack.pop() {
            let row = &rows[index];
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

fn field_text<T: std::fmt::Display>(value: &FieldState<T>) -> String {
    match value {
        FieldState::Value(value) => value.to_string().to_lowercase(),
        FieldState::Unavailable(_) => String::new(),
    }
}

fn field_num<T: Copy + Into<f64>>(value: &FieldState<T>) -> f64 {
    value.value().copied().map(Into::into).unwrap_or(f64::NEG_INFINITY)
}

fn field_num_u64(value: &FieldState<u64>) -> u64 {
    value.value().copied().unwrap_or(0)
}

fn field_num_f32(value: &FieldState<f32>) -> f32 {
    value.value().copied().unwrap_or(0.0)
}

fn field_state_rank<T>(value: &FieldState<T>) -> u8 {
    match value {
        FieldState::Value(_) => 0,
        FieldState::Unavailable(_) => 1,
    }
}

fn signature_team(record: &ProcessRecord) -> String {
    match &record.signature {
        FieldState::Value(info) => info.team.clone().unwrap_or_default(),
        FieldState::Unavailable(_) => String::new(),
    }
}

fn signature_cdhash(record: &ProcessRecord) -> String {
    match &record.signature {
        FieldState::Value(info) => info.cdhash.clone().unwrap_or_default(),
        FieldState::Unavailable(_) => String::new(),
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

fn helper_badge(
    state: uninformer_model::HelperState,
    dark: bool,
    compact: bool,
) -> AnyElement {
    let (base, text) = match state {
        uninformer_model::HelperState::NotInstalled
        | uninformer_model::HelperState::RequiresApproval => {
            if dark { (0xfbbf24, 0xfde68a) } else { (0xd97706, 0x92400e) }
        }
        uninformer_model::HelperState::Connected { .. } => {
            if dark { (0x4ade80, 0xbbf7d0) } else { (0x16a34a, 0x166534) }
        }
        uninformer_model::HelperState::Denied => {
            if dark { (0xf87171, 0xfecaca) } else { (0xdc2626, 0x991b1b) }
        }
        uninformer_model::HelperState::Unsupported => {
            if dark { (0x94a3b8, 0xe2e8f0) } else { (0x64748b, 0x334155) }
        }
    };
    let base: Hsla = gpui_kit::rgb(base).into();
    let text: Hsla = gpui_kit::rgb(text).into();
    let label = if compact {
        state.label().to_string()
    } else {
        format!("Helper: {}", state.label())
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(1.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(base.opacity(0.65))
        .bg(base.opacity(0.20))
        .text_color(text)
        .text_size(px(if compact { 11.0 } else { 12.0 }))
        .font_weight(FontWeight::MEDIUM)
        .child(Icon::new(IconName::Settings).size(px(13.0)).text_color(text))
        .child(label)
        .into_any_element()
}

fn ui_action_icon(id: &str) -> IconName {
    match id {
        "service-start" => IconName::Play,
        "service-stop" => IconName::Pause,
        "service-restart" => IconName::RefreshCw,
        "service-load" => IconName::ChevronDown,
        "service-unload" => IconName::ChevronDown,
        "kill" | "force-kill" => IconName::X,
        "suspend" => IconName::Pause,
        "resume" => IconName::Play,
        "copy" => IconName::Copy,
        "open" => IconName::ExternalLink,
        "reveal" => IconName::FolderOpen,
        "priority" | "priority-normal" | "priority-high" | "priority-low" => IconName::ArrowUp,
        "qos" => IconName::Gauge,
        "inspect" => IconName::Search,
        "view-tree" => IconName::ListTree,
        "view-peek" => IconName::ChevronDown,
        "view-settings" => IconName::Settings,
        "view-expand" => IconName::ChevronDown,
        "view-collapse" => IconName::ChevronDown,
        "view-columns" => IconName::Columns3,
        "view-fit" => IconName::Maximize,
        _ => IconName::Search,
    }
}

impl Shell {
    fn context_menu(&mut self, state: ContextMenuState, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let actions = if state.target.id.starts_with("service:") {
            SERVICE_ACTIONS
        } else if state.target.process.is_some() {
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
                    .child(
                        Icon::new(ui_action_icon(id))
                            .size(px(15.0))
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().w(px(8.0)))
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

    fn smart_tooltip(
        text: String,
        x: f32,
        y: f32,
        window_bounds: (f32, f32),
        theme: ThemeColor,
    ) -> AnyElement {
        let (window_w, window_h) = window_bounds;
        let chars = text.chars().count().max(1) as f32;
        let width = (chars * 6.6 + 18.0).clamp(80.0, 380.0);
        let lines = text.lines().count().max(1) as f32;
        let height = lines * 16.0 + 12.0;
        let gap = 12.0;
        let margin = 8.0;
        let mut left = x + gap;
        if left + width > window_w - margin {
            left = (x - width - gap).max(margin);
        }
        left = left.clamp(margin, (window_w - width - margin).max(margin));
        let mut top = y + gap;
        if top + height > window_h - margin {
            top = (y - height - gap).max(margin);
        }
        top = top.clamp(margin, (window_h - height - margin).max(margin));
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .px_2()
            .py_1()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.accent.opacity(0.5))
            .rounded(px(4.0))
            .shadow_md()
            .text_size(px(11.0))
            .text_color(theme.foreground)
            .child(text)
            .into_any_element()
    }

    fn confirm_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let Some(state) = self.confirm.clone() else {
            return div().into_any_element();
        };
        let action = state.action;
        let content = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.foreground)
                    .child(state.message.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("confirm-cancel")
                            .label("Cancel")
                            .compact()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm = None;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("confirm-apply")
                            .label("Terminate")
                            .compact()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let action = action.clone();
                                this.confirm = None;
                                match action {
                                    ConfirmAction::Kill(target) => {
                                        action_kill_confirmed(this, &target, cx);
                                    }
                                }
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            })),
                    ),
            );
        modal_panel(
            &state.title,
            content.into_any_element(),
            cx,
            |this| this.confirm = None,
            Some(430.0),
            false,
            self.focus_handle.clone(),
        )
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
                    .h(px(32.0))
                    .gap_3()
                    .child(
                        div()
                            .w(px(180.0))
                            .whitespace_nowrap()
                            .child(rule.label),
                    )
                    .child(
                        div()
                            .w(px(70.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .bg(rule_color(rule.tone, cx.theme().is_dark())
                                .opacity(self.rule_intensity.alpha(cx.theme().is_dark()))),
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
        list = list.child(section_label("Intensity", theme));
        list = list.child(radio_row(
            "rule-intensity",
            &["Subtle", "Normal", "Strong"],
            match self.rule_intensity {
                RuleIntensity::Subtle => 0,
                RuleIntensity::Normal => 1,
                RuleIntensity::Strong => 2,
            },
            cx,
            |this, index, cx| {
                this.rule_intensity = match index {
                    0 => RuleIntensity::Subtle,
                    2 => RuleIntensity::Strong,
                    _ => RuleIntensity::Normal,
                };
                update_ui_settings(|settings| settings.rule_intensity = this.rule_intensity);
                cx.notify();
            },
        ));
        list = list.child(section_label("Preview", theme));
        let preview_columns = [ColumnSpec {
            id: "preview",
            label: "Name",
            width: 560.0,
            right: false,
        }];
        let preview_rules: Vec<RuleState> = self
            .rules
            .iter()
            .filter(|rule| matches!(rule.id, "new" | "suspended" | "root" | "unsigned"))
            .cloned()
            .collect();
        for rule in &preview_rules {
            let row = UiRow {
                target: RowTarget {
                    id: format!("rule-preview-{}", rule.id),
                    process: None,
                    copy: None,
                },
                depth: 0,
                has_children: false,
                collapsed: false,
                cells: vec![UiCell::text(
                    format!("{} row preview", rule.label),
                    Tone::Normal,
                )],
                tone: Some(rule.tone),
            };
            let _ = &preview_columns;
            let dark = cx.theme().is_dark();
            let color = rule_color(row.tone.unwrap_or(Tone::Muted), dark);
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(24.0))
                    .border_l_3()
                    .border_color(color)
                    .bg(color.opacity(self.rule_intensity.alpha(dark)))
                    .px_3()
                    .text_size(px(12.0))
                    .child(
                        row.cells
                            .first()
                            .map(|cell| cell.text.clone())
                            .unwrap_or_default(),
                    ),
            );
        }
        modal_panel(
            "Highlight rules",
            list.into_any_element(),
            cx,
            |this| this.rules_open = false,
            Some(720.0),
            true,
            self.focus_handle.clone(),
        )
    }

    fn peek_pane(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let height = self.peek_height;
        let key = self
            .active_target()
            .and_then(|target| target.process);
        let record = key.and_then(|key| self.stores.processes.load_full().find(key).cloned());
        let splitter = div()
            .id("peek-splitter")
            .w_full()
            .h(px(5.0))
            .flex_shrink_0()
            .bg(theme.border)
            .hover(|this| this.bg(theme.accent.opacity(0.6)))
            .cursor_row_resize()
            .on_drag(
                PaneDrag {
                    axis: PaneAxis::Vertical,
                    start_pos: 0.0,
                    start_size: height,
                },
                |drag, _offset, _, cx| cx.new(|_| drag.clone()),
            );
        let content = if let Some(record) = record {
            let field = |label: &str, value: String| {
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .min_h(px(18.0))
                    .child(
                        div()
                            .w(px(86.0))
                            .text_size(px(12.0))
                            .text_color(theme.foreground)
                            .child(label.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .child(value),
                    )
            };
            div()
                .h(px(height))
                .flex_shrink_0()
                .w_full()
                .overflow_hidden()
                .bg(theme.table_even)
                .px_3()
                .py_2()
                .flex()
                .flex_row()
                .gap_6()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .whitespace_nowrap()
                                .child(format!(
                                    "{} (PID {})",
                                    record.name, record.key.pid
                                )),
                        )
                        .child(field("User", format!("{} (uid {})", record.user, record.uid)))
                        .child(field("State", record.state.label().to_string()))
                        .child(field("CPU", record.cpu_label()))
                        .child(field("Resident", format_bytes(record.memory_bytes)))
                        .child(field(
                            "Threads / FDs",
                            format!(
                                "{} threads, {} handles",
                                record.threads,
                                field_or_dash(&record.handles)
                            ),
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(field("Executable", field_or_dash(&record.exe)))
                        .child(field("Arguments", record.command_line()))
                        .child(field("Working dir", field_or_dash(&record.cwd)))
                        .child(field(
                            "Unit / cgroup",
                            match (&record.systemd_unit, &record.launchd_label) {
                                (FieldState::Value(unit), _) => unit.clone(),
                                (_, FieldState::Value(label)) => label.clone(),
                                _ => field_or_reason(&record.cgroup),
                            },
                        ))
                        .child(field("Signature", signature_label(&record))),
                )
                .into_any_element()
        } else {
            div()
                .h(px(height))
                .flex_shrink_0()
                .w_full()
                .flex()
                .items_center()
                .px_3()
                .text_size(px(11.0))
                .text_color(theme.muted_foreground)
                .child("No process selected")
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .child(splitter)
            .child(content)
            .into_any_element()
    }

    fn clear_hover(&mut self) {
        self.hover_tip = None;
    }

    fn toggle_tree_mode(&mut self, cx: &mut Context<Self>) {
        self.tree_mode = !self.tree_mode;
        self.process.set_tree_mode(self.tree_mode);
        self.persist_layout();
        cx.notify();
    }

    fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.process.expand_all();
        self.persist_layout();
        cx.notify();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.process.collapse_all();
        self.persist_layout();
        cx.notify();
    }

    fn view_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let entries: Vec<(&str, String, fn(&mut Shell, &mut Context<Shell>))> = vec![
            (
                "view-tree",
                if self.tree_mode { "Use flat list".to_string() } else { "Use tree".to_string() },
                |this, cx| this.toggle_tree_mode(cx),
            ),
            (
                "view-peek",
                if self.peek_open { "Hide details peek".to_string() } else { "Show details peek".to_string() },
                |this, cx| {
                    this.peek_open = !this.peek_open;
                    this.persist_layout();
                    cx.notify();
                },
            ),
            (
                "view-settings",
                "Settings…".to_string(),
                |this, cx| {
                    this.settings_open = true;
                    this.view_menu_open = false;
                    cx.notify();
                },
            ),
            ("view-expand", "Expand all".to_string(), |this, cx| this.expand_all(cx)),
            ("view-collapse", "Collapse all".to_string(), |this, cx| this.collapse_all(cx)),
            (
                "view-columns",
                "Choose columns…".to_string(),
                |this, cx| {
                    this.columns_open = true;
                    this.view_menu_open = false;
                    cx.notify();
                },
            ),
            (
                "view-fit",
                "Size all columns to fit".to_string(),
                |this, cx| {
                    this.fit_all();
                    this.view_menu_open = false;
                    cx.notify();
                },
            ),
        ];
        let mut menu = div()
            .id("view-menu")
            .absolute()
            .left(px(8.0))
            .top(px(62.0))
            .w(px(230.0))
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
        for (id, label, handler) in entries {
            menu = menu.child(
                div()
                    .id(ElementId::Name(id.into()))
                    .h(px(26.0))
                    .px_3()
                    .flex()
                    .items_center()
                    .hover(|this| this.bg(theme.accent.opacity(0.22)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        (handler)(this, cx);
                    })),
            );
        }
        menu.into_any_element()
    }

    fn columns_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let query = self.column_search.read(cx).value().to_lowercase();
        let visible_ids: Vec<String> = self
            .process_columns
            .order
            .iter()
            .filter(|id| self.process_columns.visible.contains(*id))
            .cloned()
            .collect();
        let mut visible_list = div()
            .id("visible-columns")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.0))
            .overflow_y_scroll();
        for (position, id) in visible_ids.iter().enumerate() {
            let Some(def) = column_def(id) else {
                continue;
            };
            let id_click = id.clone();
            let id_up = id.clone();
            let id_down = id.clone();
            let id_hide = id.clone();
            let up_disabled = position == 0;
            let down_disabled = position + 1 >= visible_ids.len();
            visible_list = visible_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .h(px(24.0))
                    .px_1()
                    .rounded(px(3.0))
                    .bg(theme.table_even)
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(format!("{} ({})", def.label, def.group)),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("col-up-{}", id_click).into()))
                            .icon(Icon::new(IconName::ArrowUp).size(px(14.0)))
                            .tooltip("Move column up")
                            .compact()
                            .ghost()

                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !up_disabled {
                                    this.move_column_in_list(&id_up, -1);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("col-down-{}", id_click).into()))
                            .icon(Icon::new(IconName::ArrowDown).size(px(14.0)))
                            .tooltip("Move column down")
                            .compact()
                            .ghost()

                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !down_disabled {
                                    this.move_column_in_list(&id_down, 1);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("col-hide-{}", id_click).into()))
                            .label("Hide")
                            .compact()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_column(&id_hide);
                                cx.notify();
                            })),
                    ),
            );
        }
        let mut available = div()
            .id("available-columns")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.0))
            .overflow_y_scroll();
        for column in PROCESS_COLUMN_CATALOG {
            if self.process_columns.visible.contains(column.id) {
                continue;
            }
            let haystack = format!("{} {}", column.label, column.group).to_lowercase();
            if !query.is_empty() && !haystack.contains(&query) {
                continue;
            }
            let id = column.id.to_string();
            available = available.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .h(px(24.0))
                    .px_1()
                    .rounded(px(3.0))
                    .hover(|this| this.bg(theme.table_even))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(format!("{} ({})", column.label, column.group)),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("col-show-{}", id).into()))
                            .label("Show")
                            .compact()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_column(&id);
                                cx.notify();
                            })),
                    ),
            );
        }
        let reset = Button::new("col-reset")
            .label("Reset to defaults")
            .compact()
            .on_click(cx.listener(|this, _, _, cx| {
                this.process_columns = ProcessColumnState::default();
                this.persist_layout();
                cx.notify();
            }));
        let content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(Input::new(&self.column_search).small().text_size(px(12.0)).flex_1())
                    .child(reset),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_label("Visible (top to bottom)", theme))
                            .child(visible_list),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_label("Available", theme))
                            .child(available),
                    ),
            );
        modal_panel(
            "Choose columns",
            content.into_any_element(),
            cx,
            |this| this.columns_open = false,
            Some(760.0),
            true,
            self.focus_handle.clone(),
        )
    }

    fn apply_tray_items(&mut self, cx: &mut Context<Self>) {
        let items = self.tray_items.clone();
        update_ui_settings(|settings| settings.tray_items = items.clone());
        match TrayHandle::install(&items) {
            Some((tray, receiver)) => {
                self.tray = Some(tray);
                self.tray_rx = Some(receiver);
            }
            None => {
                self.tray = None;
                self.tray_rx = None;
                self.set_notice("Tray backend unavailable or no items enabled", Tone::Warning, cx);
            }
        }
        cx.notify();
    }

    fn toggle_tray_metric(&mut self, metric: TrayMetric, cx: &mut Context<Self>) {
        if let Some(index) = self.tray_items.iter().position(|item| item.metric == metric) {
            self.tray_items.remove(index);
        } else {
            self.tray_items
                .push(TrayItemConfig::new(metric, TrayDisplayMode::Both));
        }
        self.apply_tray_items(cx);
    }

    fn cycle_tray_mode(&mut self, metric: TrayMetric, cx: &mut Context<Self>) {
        let Some(item) = self.tray_items.iter_mut().find(|item| item.metric == metric) else {
            return;
        };
        item.mode = match item.mode {
            TrayDisplayMode::Graph => TrayDisplayMode::Text,
            TrayDisplayMode::Text => TrayDisplayMode::Both,
            TrayDisplayMode::Both => TrayDisplayMode::Graph,
            _ => TrayDisplayMode::Both,
        };
        self.apply_tray_items(cx);
    }

    fn move_tray_metric(&mut self, metric: TrayMetric, delta: isize, cx: &mut Context<Self>) {
        let Some(index) = self.tray_items.iter().position(|item| item.metric == metric) else {
            return;
        };
        let next = (index as isize + delta).clamp(0, self.tray_items.len() as isize - 1) as usize;
        if next != index {
            let item = self.tray_items.remove(index);
            self.tray_items.insert(next, item);
            self.apply_tray_items(cx);
        }
    }

    fn settings_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let tabs = ["General", "Appearance", "Tray", "Columns", "Charts", "Statistics", "Helper", "About"];
        let mut sidebar = div().flex().flex_col().gap_1().w(px(150.0)).flex_shrink_0();
        for (index, label) in tabs.iter().enumerate() {
            let active = index == self.settings_tab;
            sidebar = sidebar.child(
                div()
                    .id(ElementId::Name(format!("settings-tab-{index}").into()))
                    .h(px(28.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(px(3.0))
                    .text_size(px(12.0))
                    .when(active, |this| {
                        this.bg(theme.accent.opacity(0.22))
                            .text_color(theme.foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |this| this.text_color(theme.muted_foreground))
                    .child(label.to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings_tab = index;
                        cx.notify();
                    })),
            );
        }
        let mut content = div()
            .id("settings-content")
            .flex_1()
            .min_w(px(0.0))
            .max_h(px(520.0))
            .overflow_y_scroll()
            .pl_4()
            .flex()
            .flex_col()
            .gap_3();
        match self.settings_tab {
            0 => {
                content = content.child(section_label("Default view", theme));
                content = content.child(radio_row(
                    "settings-table-mode",
                    &["Tree", "Flat list"],
                    if self.tree_mode { 0 } else { 1 },
                    cx,
                    |this, index, _cx| {
                        this.tree_mode = index == 0;
                        this.process.set_tree_mode(this.tree_mode);
                        this.persist_layout();
                    },
                ));
                content = content.child(section_label("Start page", theme));
                content = content.child(radio_row(
                    "settings-start-page",
                    &["Processes", "Services", "Network"],
                    self.page.min(2),
                    cx,
                    |this, index, _cx| {
                        this.page = index;
                        update_ui_settings(|settings| settings.start_page = index);
                    },
                ));
                content = content.child(section_label("Refresh interval", theme));
                let refresh = load_settings().refresh_ms;
                let refresh_index = [500u64, 1000, 2000, 5000]
                    .iter()
                    .position(|value| *value == refresh)
                    .unwrap_or(1);
                content = content.child(radio_row(
                    "settings-refresh",
                    &["0.5 s", "1 s", "2 s", "5 s"],
                    refresh_index,
                    cx,
                    |_this, index, _cx| {
                        let ms = [500u64, 1000, 2000, 5000][index.min(3)];
                        uninformer_sampler::set_interval_ms(ms);
                        update_ui_settings(|settings| settings.refresh_ms = ms);
                    },
                ));
                content = content.child(section_label("History length", theme));
                let hist = load_settings().history_samples;
                let hist_index = [300u64, 900, 3600]
                    .iter()
                    .position(|value| *value == hist)
                    .unwrap_or(2);
                content = content.child(radio_row(
                    "settings-history",
                    &["300 samples", "900 samples", "3600 samples"],
                    hist_index,
                    cx,
                    |_this, index, _cx| {
                        let samples = [300u64, 900, 3600][index.min(2)];
                        uninformer_sampler::set_history_capacity(samples);
                        update_ui_settings(|settings| settings.history_samples = samples);
                    },
                ));
                content = content.child(section_label("Byte units", theme));
                let decimal = load_settings().decimal_units;
                content = content.child(radio_row(
                    "settings-units",
                    &["Binary (1024)", "Decimal (1000)"],
                    if decimal { 1 } else { 0 },
                    cx,
                    |_this, index, _cx| {
                        uninformer_model::set_decimal_units(index == 1);
                        update_ui_settings(|settings| settings.decimal_units = index == 1);
                    },
                ));
            }
            1 => {
                content = content.child(section_label("Appearance", theme));
                let appearance_index = match self.appearance {
                    AppearanceMode::System => 0,
                    AppearanceMode::Light => 1,
                    AppearanceMode::Dark => 2,
                };
                content = content.child(radio_row(
                    "settings-appearance",
                    &["System", "Light", "Dark"],
                    appearance_index,
                    cx,
                    |this, index, cx| {
                        let mode = match index {
                            1 => AppearanceMode::Light,
                            2 => AppearanceMode::Dark,
                            _ => AppearanceMode::System,
                        };
                        this.set_appearance(mode, cx);
                    },
                ));
                content = content.child(section_label("Density", theme));
                let compact = load_settings().density == "compact";
                content = content.child(radio_row(
                    "settings-density",
                    &["Compact rows", "Normal rows"],
                    if compact { 0 } else { 1 },
                    cx,
                    |_this, index, _cx| {
                        if index == 0 {
                            UI_ROW_HEIGHT.store(18, AtomicOrdering::Relaxed);
                            update_ui_settings(|settings| settings.density = "compact".into());
                        } else {
                            UI_ROW_HEIGHT.store(21, AtomicOrdering::Relaxed);
                            update_ui_settings(|settings| settings.density = "normal".into());
                        }
                    },
                ));
                content = content.child(section_label("Font size", theme));
                let font = load_settings().font_size;
                content = content.child(radio_row(
                    "settings-font",
                    &["11 px", "12 px", "13 px"],
                    if font <= 11 { 0 } else if font == 12 { 1 } else { 2 },
                    cx,
                    |_this, index, _cx| {
                        let size = [11, 12, 13][index.min(2)];
                        UI_FONT_SIZE.store(size, AtomicOrdering::Relaxed);
                        update_ui_settings(|settings| settings.font_size = size);
                    },
                ));
                content = content.child(
                    Button::new("settings-reset-appearance")
                        .label("Reset appearance")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            UI_ROW_HEIGHT.store(21, AtomicOrdering::Relaxed);
                            UI_FONT_SIZE.store(12, AtomicOrdering::Relaxed);
                            update_ui_settings(|settings| {
                                settings.density = "normal".into();
                                settings.font_size = 12;
                            });
                            this.set_appearance(AppearanceMode::System, cx);
                        })),
                );
            }
            2 => {
                content = content.child(section_label("Status items", theme));
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child("Each enabled metric owns its own menu-bar item; order is menu-bar order."),
                );
                for metric in TrayMetric::ALL {
                    let position = self.tray_items.iter().position(|item| item.metric == metric);
                    let enabled = position.is_some();
                    let mode = position.map(|index| self.tray_items[index].mode);
                    let metric_id = metric;
                    content = content.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .h(px(26.0))
                            .child(div().w(px(78.0)).child(metric.label()))
                            .child(
                                Button::new(ElementId::Name(format!("settings-tray-toggle-{}", metric.key()).into()))
                                    .label(if enabled { "On" } else { "Off" })
                                    .compact()
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_tray_metric(metric_id, cx))),
                            )
                            .child(radio_row(
                                format!("settings-tray-mode-{}", metric.key()),
                                &["Graph", "Text", "Both"],
                                match mode {
                                    Some(TrayDisplayMode::Graph) => 0,
                                    Some(TrayDisplayMode::Text) => 1,
                                    Some(TrayDisplayMode::Both) => 2,
                                    _ => 2,
                                },
                                cx,
                                move |this, index, cx| {
                                    if !enabled {
                                        return;
                                    }
                                    let mode = match index {
                                        0 => TrayDisplayMode::Graph,
                                        1 => TrayDisplayMode::Text,
                                        _ => TrayDisplayMode::Both,
                                    };
                                    if let Some(item) = this
                                        .tray_items
                                        .iter_mut()
                                        .find(|item| item.metric == metric_id)
                                    {
                                        item.mode = mode;
                                    }
                                    this.apply_tray_items(cx);
                                },
                            ))
                            .child(div().flex_1())
                            .child(
                                Button::new(ElementId::Name(format!("settings-tray-up-{}", metric.key()).into()))
                                    .icon(Icon::new(IconName::ArrowUp).size(px(14.0)))
                                    .tooltip("Move up")
                                    .compact()
                                    .on_click(cx.listener(move |this, _, _, cx| this.move_tray_metric(metric_id, -1, cx))),
                            )
                            .child(
                                Button::new(ElementId::Name(format!("settings-tray-down-{}", metric.key()).into()))
                                    .icon(Icon::new(IconName::ArrowDown).size(px(14.0)))
                                    .tooltip("Move down")
                                    .compact()
                                    .on_click(cx.listener(move |this, _, _, cx| this.move_tray_metric(metric_id, 1, cx))),
                            ),
                    );
                }
            }
            3 => {
                content = content.child(section_label("Process columns", theme));
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child(format!("{} columns visible. Order and widths persist.", self.process_columns.visible.len())),
                );
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child("No NPU process column: macOS and Linux expose no per-task NPU counter. NPU appears in Statistics only when a device is present."),
                );
                content = content.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            Button::new("settings-choose-columns")
                                .label("Choose columns…")
                                .compact()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.settings_open = false;
                                    this.columns_open = true;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("settings-reset-columns")
                                .label("Reset defaults")
                                .compact()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.process_columns = ProcessColumnState::default();
                                    this.persist_layout();
                                    cx.notify();
                                })),
                        ),
                );
            }
            4 => {
                content = content.child(section_label("Chart time range", theme));
                let current_range = load_settings().statistics_range;
                let range_index = CHART_RANGE_OPTIONS
                    .iter()
                    .position(|(seconds, _)| *seconds == current_range)
                    .unwrap_or(1);
                content = content.child(radio_row(
                    "settings-chart-range",
                    &["1m", "5m", "15m", "1h"],
                    range_index,
                    cx,
                    |_this, index, _cx| {
                        let seconds = CHART_RANGE_OPTIONS[index.min(3)].0;
                        update_ui_settings(|settings| {
                            settings.chart_range = seconds;
                            settings.statistics_range = seconds;
                            settings.details_range = seconds;
                        });
                    },
                ));
                content = content.child(
                    Button::new("settings-reset-charts")
                        .label("Reset to 5m")
                        .compact()
                        .on_click(cx.listener(|_this, _, _, cx| {
                            update_ui_settings(|settings| {
                                settings.chart_range = 300;
                                settings.statistics_range = 300;
                                settings.details_range = 300;
                            });
                            cx.notify();
                        })),
                );
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child("Gradient fill and legend are currently fixed by the chart spec."),
                );
            }
            5 => {
                content = content.child(section_label("Statistics", theme));
                let enabled = self.one_graph_per_cpu_value();
                content = content.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("settings-one-graph")
                                .label(if enabled { "On" } else { "Off" })
                                .compact()
                                .on_click(cx.listener(|_this, _, _, cx| {
                                    update_ui_settings(|settings| {
                                        settings.one_graph_per_cpu = !settings.one_graph_per_cpu;
                                    });
                                    cx.notify();
                                })),
                        )
                        .child("Show one graph per CPU (CPU section)"),
                );
                let npu_devices = self.stores.npus.load_full().devices.len();
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child(if npu_devices == 0 {
                            "NPU devices: 0 (the NPU section is hidden)".to_string()
                        } else {
                            format!("NPU devices: {npu_devices} (shown because an accelerator is present)")
                        }),
                );
                content = content.child(
                    Button::new("settings-reset-statistics")
                        .label("Reset rail width and per-CPU view")
                        .compact()
                        .on_click(cx.listener(|_this, _, _, cx| {
                            update_ui_settings(|settings| {
                                settings.statistics_rail_width = 260.0;
                                settings.one_graph_per_cpu = false;
                            });
                            cx.notify();
                        })),
                );
            }
            6 => {
                let helper = self.stores.helper.load_full();
                let state = helper.state;
                let connected = matches!(state, uninformer_model::HelperState::Connected { .. });
                content = content.child(section_label("Privileged helper", theme));
                content = content.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(helper_badge(state, cx.theme().is_dark(), false))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.muted_foreground)
                                .child(helper.status_detail.clone()),
                        ),
                );
                if !helper.remedy.is_empty() {
                    content = content.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(helper.remedy.clone()),
                    );
                }
                let can_install = matches!(
                    state,
                    uninformer_model::HelperState::NotInstalled | uninformer_model::HelperState::Denied
                );
                let can_approve = matches!(state, uninformer_model::HelperState::RequiresApproval);
                let can_uninstall = !matches!(state, uninformer_model::HelperState::NotInstalled);
                content = content.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            Button::new("helper-install")
                                .label("Install helper")
                                .compact()
                                .opacity(if can_install { 1.0 } else { 0.4 })
                                .on_click(cx.listener(move |_this, _, _, cx| {
                                    if can_install {
                                        uninformer_ui_send_helper(uninformer_model::HelperActionKind::Install);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("helper-approve")
                                .label("Open approval")
                                .compact()
                                .opacity(if can_approve { 1.0 } else { 0.4 })
                                .on_click(cx.listener(move |_this, _, _, cx| {
                                    if can_approve {
                                        uninformer_ui_send_helper(uninformer_model::HelperActionKind::Approve);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("helper-uninstall")
                                .label("Uninstall")
                                .compact()
                                .opacity(if can_uninstall { 1.0 } else { 0.4 })
                                .on_click(cx.listener(move |_this, _, _, cx| {
                                    if can_uninstall {
                                        uninformer_ui_send_helper(uninformer_model::HelperActionKind::Uninstall);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("helper-refresh")
                                .label("Refresh")
                                .compact()
                                .on_click(cx.listener(|_this, _, _, cx| {
                                    uninformer_ui_send_helper(uninformer_model::HelperActionKind::Refresh);
                                    cx.notify();
                                })),
                        ),
                );
                content = content.child(section_label("Capabilities", theme));
                if helper.capabilities.is_empty() {
                    content = content.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(if connected {
                                "Connected, but the helper reported no operations."
                            } else {
                                "No capability probe yet; install and approve the helper, then Refresh."
                            }),
                    );
                }
                for cap in &helper.capabilities {
                    let tone: Hsla = if cap.available {
                        if cx.theme().is_dark() { gpui_kit::rgb(0x4ade80).into() } else { gpui_kit::rgb(0x166534).into() }
                    } else if cap.state == "denied" {
                        if cx.theme().is_dark() { gpui_kit::rgb(0xf87171).into() } else { gpui_kit::rgb(0x991b1b).into() }
                    } else if cx.theme().is_dark() { gpui_kit::rgb(0xe2e8f0).into() } else { gpui_kit::rgb(0x334155).into() };
                    let mut row = div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border);
                    row = row.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .h(px(22.0))
                            .gap_2()
                            .child(div().w(px(150.0)).text_size(px(12.0)).child(cap.label.clone()))
                            .child(
                                div()
                                    .w(px(90.0))
                                    .text_size(px(11.0))
                                    .text_color(tone)
                                    .child(cap.state.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.0))
                                    .text_color(theme.muted_foreground)
                                    .child(cap.detail.clone()),
                            ),
                    );
                    for source in &cap.sources {
                        row = row.child(
                            div()
                                .flex()
                                .flex_row()
                                .h(px(20.0))
                                .gap_2()
                                .pl(px(14.0))
                                .text_size(px(10.0))
                                .text_color(theme.muted_foreground)
                                .child(div().w(px(136.0)).child(source.source.clone()))
                                .child(div().w(px(90.0)).child(source.state.clone()))
                                .child(div().flex_1().child(source.detail.clone())),
                        );
                    }
                    content = content.child(row);
                }
                if !helper.notes.is_empty() {
                    content = content.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(helper.notes.join("\n")),
                    );
                }
            }
            _ => {
                content = content.child(section_label("Uninformer", theme));
                content = content.child(
                    div()
                        .text_size(px(12.0))
                        .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                );
                let caps = self.stores.caps.load_full();
                        content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child(format!("{}\n{}", caps.helper_label(), caps.helper_detail)),
                );
                content = content.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child("Command line: uninformer --install-helper / --uninstall-helper / --helper-status"),
                );
            }
        }
        let body = div()
            .flex()
            .flex_row()
            .gap_3()
            .child(sidebar)
            .child(content);
        modal_panel(
            "Settings",
            body.into_any_element(),
            cx,
            |this| this.settings_open = false,
            Some(860.0),
            true,
            self.focus_handle.clone(),
        )
    }

    fn one_graph_per_cpu_value(&self) -> bool {
        load_settings().one_graph_per_cpu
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
            true,
            self.focus_handle.clone(),
        )
    }
}

fn radio_row(
    id: impl Into<String>,
    labels: &[&'static str],
    selected: usize,
    cx: &mut Context<Shell>,
    handler: impl Fn(&mut Shell, usize, &mut Context<Shell>) + 'static,
) -> AnyElement {
    let entity = cx.entity();
    let handler = std::rc::Rc::new(handler);
    let id = id.into();
    let mut group = RadioGroup::horizontal(ElementId::Name(id.clone().into()))
        .selected_index(Some(selected))
        .gap_4();
    for (index, label) in labels.iter().enumerate() {
        group = group.child(
            Radio::new(ElementId::Name(format!("{id}-{index}").into()))
                .label(*label)
                .checked(index == selected)
                .accessibility_label(*label),
        );
    }
    group
        .on_click(move |index, _, cx| {
            let index = *index;
            let handler = handler.clone();
            let _ = entity.update(cx, |this, cx| {
                handler(this, index, cx);
                cx.notify();
            });
        })
        .into_any_element()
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
    dismissible: bool,
    focus: FocusHandle,
) -> AnyElement {
    let theme = cx.theme().colors;
    let close = close;
    div()
        .id("modal-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::rgb(0x000000).opacity(0.45))
        .on_click(cx.listener(move |this, _, window, cx| {
            if dismissible {
                close(this);
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }
        }))
        .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "tab" {
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .id("modal-card")
                .w(px(width.unwrap_or(560.0)))
                .max_h(px(640.0))
                .flex()
                .flex_col()
                .bg(theme.popover)
                .text_color(theme.foreground)
                .border_1()
                .border_color(theme.border)
                .rounded(px(6.0))
                .shadow_lg()
                .track_focus(&focus)
                .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                .child(
                    div()
                        .h(px(36.0))
                        .px_3()
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(12.0))
                        .text_color(theme.foreground)
                        .child(title.to_string())
                        .child(div().flex_1())
                        .when(dismissible, |this| {
                            this.child(
                                div()
                                    .id("modal-close")
                                    .p_1()
                                    .rounded(px(3.0))
                                    .hover(|this| this.bg(theme.accent.opacity(0.25)))
                                    .child(Icon::new(IconName::X))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        close(this);
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .id("modal-content")
                        .p_3()
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .text_color(theme.foreground)
                        .child(content),
                )
                .child(
                    div()
                        .h(px(44.0))
                        .px_3()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .text_color(theme.foreground)
                        .child(
                            Button::new("modal-cancel")
                                .label(if dismissible { "Close" } else { "Cancel" })
                                .compact()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    close(this);
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                })),
                        ),
                ),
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

const SERVICE_ACTIONS: &[ActionSpec] = &[
    ActionSpec { id: "service-start", label: "Start service", handler: action_service_start },
    ActionSpec { id: "service-stop", label: "Stop service", handler: action_service_stop },
    ActionSpec { id: "service-restart", label: "Restart service", handler: action_service_restart },
    ActionSpec { id: "service-load", label: "Load service", handler: action_service_load },
    ActionSpec { id: "service-unload", label: "Unload service", handler: action_service_unload },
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

fn action_service_start(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    service_action(this, target, "start", cx);
}

fn action_service_stop(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    service_action(this, target, "stop", cx);
}

fn action_service_restart(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    service_action(this, target, "restart", cx);
}

fn action_service_load(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    service_action(this, target, "load", cx);
}

fn action_service_unload(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    service_action(this, target, "unload", cx);
}

fn service_action(this: &mut Shell, target: &RowTarget, action: &str, cx: &mut Context<Shell>) {
    let Some(label) = target.id.strip_prefix("service:").map(str::to_string) else {
        this.set_notice("No service is associated with this row", Tone::Muted, cx);
        return;
    };
    let snapshot = this.stores.services.load_full();
    let Some(service) = snapshot.services.iter().find(|service| service.label == label) else {
        this.set_notice(format!("Service {label} is no longer present"), Tone::Muted, cx);
        return;
    };
    let domain = service.domain.to_lowercase();
    let system = domain.contains("system")
        || service.service_type.to_lowercase().contains("daemon")
        || service.service_type.to_lowercase().contains("system");
    let helper = this.stores.helper.load_full();
    if system {
        if !helper.can("LaunchdSystem") {
            let reason = helper
                .capability("LaunchdSystem")
                .map(|cap| cap.detail.clone())
                .filter(|detail| !detail.is_empty())
                .unwrap_or_else(|| helper.remedy.clone());
            this.set_notice(
                format!(
                    "System service {label} needs the helper ({}): {}",
                    helper.state.label(),
                    reason
                ),
                Tone::Warning,
                cx,
            );
            return;
        }
        let ops = this.stores.helper_ops.load().as_ref().clone();
        let Some(ops) = ops else {
            this.set_notice("Helper is connected but not callable", Tone::Warning, cx);
            return;
        };
        let result = if action == "restart" {
            ops.launchd_action("stop", &label)
                .and_then(|_| ops.launchd_action("start", &label))
        } else {
            ops.launchd_action(action, &label)
        };
        match result {
            Ok(status) if status == 0 => {
                this.set_notice(format!("{label}: {action} requested via helper"), Tone::Success, cx)
            }
            Ok(status) => this.set_notice(
                format!("{label}: helper returned status {status} for {action}"),
                Tone::Danger,
                cx,
            ),
            Err(error) => this.set_notice(error, Tone::Danger, cx),
        }
        return;
    }
    #[cfg(target_os = "macos")]
    let result = {
        let uid = unsafe { libc::geteuid() };
        let target = if domain.contains("gui") || service.service_type.to_lowercase().contains("agent") {
            format!("gui/{uid}/{label}")
        } else {
            label.clone()
        };
        let command = match action {
            "start" => vec!["kickstart".into(), "-k".into(), target.clone()],
            "stop" => vec!["kill".into(), "SIGTERM".into(), target.clone()],
            "restart" => vec!["kickstart".into(), "-k".into(), target.clone()],
            "load" => vec!["load".into(), "-w".into(), target.clone()],
            "unload" => vec!["unload".into(), "-w".into(), target.clone()],
            _ => vec![],
        };
        if command.is_empty() {
            Err(format!("unknown service action: {action}"))
        } else {
            match std::process::Command::new("launchctl").args(&command).output() {
                Ok(output) if output.status.success() => Ok(format!("{label}: {action} completed")),
                Ok(output) => Err(format!(
                    "{label}: launchctl {action} failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => Err(format!("launchctl {action}: {error}")),
            }
        }
    };
    #[cfg(target_os = "linux")]
    let result = {
        let unit = service.label.clone();
        let verb = match action {
            "start" => "start",
            "stop" => "stop",
            "restart" => "restart",
            "load" => "enable",
            "unload" => "disable",
            _ => "",
        };
        if verb.is_empty() {
            Err(format!("unknown service action: {action}"))
        } else {
            match std::process::Command::new("systemctl")
                .arg("--user")
                .arg(verb)
                .arg(&unit)
                .output()
            {
                Ok(output) if output.status.success() => Ok(format!("{label}: {action} completed")),
                Ok(output) => Err(format!(
                    "{label}: systemctl {verb} failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => Err(format!("systemctl {verb}: {error}")),
            }
        }
    };
    match result {
        Ok(message) => this.set_notice(message, Tone::Success, cx),
        Err(error) => this.set_notice(error, Tone::Danger, cx),
    }
}

fn action_kill(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
    let Some(key) = target.process else {
        this.set_notice("No process is associated with this row", Tone::Muted, cx);
        return;
    };
    let name = this
        .stores
        .processes
        .load_full()
        .find(key)
        .map(|record| record.name.clone())
        .unwrap_or_else(|| format!("PID {}", key.pid));
    this.confirm = Some(ConfirmState {
        title: "Terminate process".to_string(),
        message: format!(
            "Terminate {name} (PID {})? Unsaved work in that process will be lost.",
            key.pid
        ),
        action: ConfirmAction::Kill(target.clone()),
    });
    cx.notify();
}

fn action_kill_confirmed(this: &mut Shell, target: &RowTarget, cx: &mut Context<Shell>) {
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
        Err(error) => {
            let helper = this.stores.helper.load_full();
            let message = match helper_remedy(&helper, &error) {
                Some(remedy) => format!("{error} — {}", remedy),
                None => error,
            };
            this.set_notice(message, Tone::Danger, cx);
        }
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

    fn forget_all_hover(&mut self) {
        for hover in self.hover.values_mut() {
            hover.relative = None;
            hover.index = None;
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
    /// Monotonic timestamp for every value. Empty means the series has no
    /// timestamped source and must not be plotted as if it were continuous.
    times: Vec<Instant>,
}

#[derive(Clone, Copy)]
struct ChartPalette {
    kernel: Hsla,
    user: Hsla,
    memory: Hsla,
    io_read: Hsla,
    io_write: Hsla,
    gpu: Hsla,
    npu: Hsla,
    net_rx: Hsla,
    net_tx: Hsla,
}

fn chart_color(hex: u32) -> Hsla {
    gpui_kit::rgb(hex).into()
}

fn chart_palette(dark: bool) -> ChartPalette {
    if dark {
        ChartPalette {
            kernel: chart_color(0x4ade80),
            user: chart_color(0xf87171),
            memory: chart_color(0x60a5fa),
            io_read: chart_color(0xfbbf24),
            io_write: chart_color(0xfb7185),
            gpu: chart_color(0xc084fc),
            npu: chart_color(0xf97316),
            net_rx: chart_color(0x2dd4bf),
            net_tx: chart_color(0xa78bfa),
        }
    } else {
        ChartPalette {
            kernel: chart_color(0x0b7a3b),
            user: chart_color(0xb42318),
            memory: chart_color(0x0b5cad),
            io_read: chart_color(0x9a5b00),
            io_write: chart_color(0xb42318),
            gpu: chart_color(0x6d28d9),
            npu: chart_color(0xc2410c),
            net_rx: chart_color(0x0f766e),
            net_tx: chart_color(0x6d28d9),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModuleKind {
    Cpu,
    Memory,
    Gpu,
    Npu,
    Disk,
    Network,
    Power,
    Thermal,
    Battery,
    Io,
    Other,
}

fn module_kind(id: &str) -> ModuleKind {
    if id == "cpu" {
        ModuleKind::Cpu
    } else if id == "memory" || id == "memory-composition" {
        ModuleKind::Memory
    } else if id.starts_with("gpu") {
        ModuleKind::Gpu
    } else if id.starts_with("npu") {
        ModuleKind::Npu
    } else if id.starts_with("disk") {
        ModuleKind::Disk
    } else if id.starts_with("net") || id == "network" {
        ModuleKind::Network
    } else if id == "power" {
        ModuleKind::Power
    } else if id == "thermals" {
        ModuleKind::Thermal
    } else if id == "battery" {
        ModuleKind::Battery
    } else if id == "io" {
        ModuleKind::Io
    } else {
        ModuleKind::Other
    }
}

fn icon_name_for_npu() -> IconName {
    IconName::BrainCircuit
}

fn module_icon(kind: ModuleKind) -> IconName {
    match kind {
        ModuleKind::Cpu => IconName::Cpu,
        ModuleKind::Memory => IconName::MemoryStick,
        ModuleKind::Gpu => IconName::Gpu,
        ModuleKind::Npu => IconName::BrainCircuit,
        ModuleKind::Disk => IconName::HardDrive,
        ModuleKind::Network => IconName::Network,
        ModuleKind::Power => IconName::Power,
        ModuleKind::Thermal => IconName::Fan,
        ModuleKind::Battery => IconName::Battery,
        ModuleKind::Io => IconName::Activity,
        ModuleKind::Other => IconName::Gauge,
    }
}

fn module_color(kind: ModuleKind) -> Hsla {
    let hex = match kind {
        ModuleKind::Cpu => 0x22c55e,
        ModuleKind::Memory => 0xc084fc,
        ModuleKind::Gpu => 0x60a5fa,
        ModuleKind::Npu => 0xfb923c,
        ModuleKind::Disk => 0x2dd4bf,
        ModuleKind::Network => 0x3b82f6,
        ModuleKind::Power => 0xfacc15,
        ModuleKind::Thermal => 0xf87171,
        ModuleKind::Battery => 0x4ade80,
        ModuleKind::Io => 0x38bdf8,
        ModuleKind::Other => 0x94a3b8,
    };
    gpui_kit::rgb(hex).into()
}

fn module_value(item: &StatsItem) -> (String, f32) {
    let has_series = item.series.iter().any(|series| !series.values.is_empty());
    let last: f32 = item
        .series
        .iter()
        .filter_map(|series| series.values.last().copied())
        .sum();
    let observed = item
        .series
        .iter()
        .flat_map(|series| series.values.iter().copied())
        .fold(0.0f32, f32::max)
        .max(1.0);
    let value = if !has_series {
        match module_kind(&item.id) {
            ModuleKind::Thermal
            | ModuleKind::Battery
            | ModuleKind::Power
            | ModuleKind::Npu => item.subtitle.clone(),
            _ => item
                .subtitle
                .split(' ')
                .next()
                .unwrap_or(&item.subtitle)
                .trim()
                .to_string(),
        }
    } else if item.percent {
        format!("{:.1}%", last.clamp(0.0, 100.0))
    } else if item.suffix.contains("B/s") {
        format_rate(last as f64)
    } else if item.suffix.contains('%') {
        format!("{last:.1}%")
    } else {
        item.subtitle
            .split("\n")
            .next()
            .unwrap_or(&item.subtitle)
            .trim()
            .to_string()
    };
    let progress = if item.percent {
        (last / 100.0).clamp(0.0, 1.0)
    } else {
        (last / observed).clamp(0.0, 1.0)
    };
    (value, progress)
}

fn mini_sparkline(series: &[ChartSeries], color: Hsla) -> AnyElement {
    let source = series.first();
    let values: Vec<f32> = source
        .map(|series| series.values.iter().rev().take(60).rev().copied().collect())
        .unwrap_or_default();
    let times: Vec<Instant> = source
        .map(|series| series.times.iter().rev().take(60).rev().copied().collect())
        .unwrap_or_default();
    let max = values.iter().copied().fold(1.0f32, f32::max).max(1.0);
    div()
        .w(px(58.0))
        .h(px(20.0))
        .flex_shrink_0()
        .child(canvas(
            move |bounds, _window, _cx| (bounds, values.clone(), times.clone(), max),
            move |_, (bounds, values, times, max), window, _cx| {
                if values.len() < 2 || times.len() != values.len() {
                    return;
                }
                let left = bounds.origin.x.as_f32();
                let top = bounds.origin.y.as_f32();
                let width = bounds.size.width.as_f32().max(1.0);
                let height = bounds.size.height.as_f32().max(1.0);
                let Some(newest) = times.last().copied() else {
                    return;
                };
                let oldest = times.first().copied().unwrap_or(newest);
                let span = newest
                    .saturating_duration_since(oldest)
                    .as_secs_f32()
                    .max(0.001);
                for (start, end) in uninformer_model::series_segments(&times) {
                    let mut line = PathBuilder::stroke(px(1.0));
                    for index in start..end {
                        let elapsed = times[index].saturating_duration_since(oldest).as_secs_f32();
                        let x = left + (elapsed / span).clamp(0.0, 1.0) * width;
                        let y = top + height - (values[index].clamp(0.0, max) / max) * (height - 1.0) - 0.5;
                        if index == start {
                            line.move_to(point(px(x), px(y)));
                        } else {
                            line.line_to(point(px(x), px(y)));
                        }
                    }
                    if let Ok(path) = line.build() {
                        let _ = window.paint_path(path, color);
                    }
                }
            },
        ))
        .into_any_element()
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
    chart_element_sized(host, cx, id, title, series, percent, suffix, stacked, 168.0, true, true)
}

fn paint_chart_segment(
    window: &mut Window,
    top_points: &[(f32, f32)],
    bottom_points: &[(f32, f32)],
    color: Hsla,
    percent: bool,
    stroke: Hsla,
) {
    if top_points.len() < 2 {
        return;
    }
    let mut fill = PathBuilder::fill();
    fill.move_to(point(px(top_points[0].0), px(top_points[0].1)));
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
                linear_color_stop(
                    if percent { color.opacity(0.30) } else { color.opacity(0.10) },
                    0.0,
                ),
                linear_color_stop(
                    if percent { color } else { color.opacity(0.28) },
                    1.0,
                ),
            ),
        );
    }
    let mut line = PathBuilder::stroke(px(1.4));
    line.move_to(point(px(top_points[0].0), px(top_points[0].1)));
    for (x, y) in top_points.iter().skip(1) {
        line.line_to(point(px(*x), px(*y)));
    }
    if let Ok(path) = line.build() {
        let _ = window.paint_path(path, stroke);
    }
}

fn chart_element_sized<T: ChartHost + 'static>(
    host: &mut T,
    cx: &mut Context<T>,
    id: &str,
    title: &str,
    series: Vec<ChartSeries>,
    percent: bool,
    suffix: &'static str,
    stacked: bool,
    height: f32,
    show_axes: bool,
    show_header: bool,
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
    let floor = if id.contains("power") {
        20.0
    } else if suffix.contains("B/s") {
        1_048_576.0
    } else {
        1.0
    };
    let max = if percent {
        100.0
    } else {
        (max_sample * 1.35).max(floor)
    };
    let newest_time = series
        .iter()
        .filter_map(|series| series.times.last().copied())
        .max();
    let stale_age = newest_time.map(|at| at.elapsed());
    let tooltip = state.index.map(|index| {
        let age = newest_time
            .zip(series.iter().find_map(|series| series.times.get(index).copied()))
            .map(|(newest, at)| newest.saturating_duration_since(at).as_secs())
            .unwrap_or(0);
        let lines: Vec<String> = series
            .iter()
            .enumerate()
            .filter(|(series_index, _)| !hidden.contains(series_index))
            .map(|(_, series)| {
                let value = series.values.get(index).copied().unwrap_or(0.0);
                format!("{} {:.1}{}", series.name, value, suffix)
            })
            .collect();
        format!("{}s ago\n{}", age, lines.join("\n"))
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
    let power_chart = id.contains("power");
    let stroke_override = theme.foreground;
    let range_secs = range.max(1) as f32;
    let newest_for_canvas = newest_time;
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
                show_axes,
                power_chart,
                stroke_override,
                newest_for_canvas,
                range_secs,
            )
        },
        move |_, (bounds, series, hidden, origin, hover, max, grid, stacked, show_axes, power_chart, stroke_override, newest, range_secs), window, _cx| {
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
            for step in if show_axes { 0..=4 } else { 1..=0 } {
                let y = top + height * step as f32 / 4.0;
                let mut path = PathBuilder::stroke(px(1.0));
                path.move_to(point(px(left), px(y)));
                path.line_to(point(px(left + width), px(y)));
                if let Ok(path) = path.build() {
                    let _ = window.paint_path(path, grid.opacity(0.55));
                }
            }
            let mut stack_base = vec![0.0f32; series.iter().map(|s| s.values.len()).max().unwrap_or(0)];
            let window_end = newest;
            for (series_index, series) in series.iter().enumerate() {
                if hidden.contains(&series_index) || series.values.len() < 2 {
                    continue;
                }
                if series.times.len() != series.values.len() || series.times.len() < 2 {
                    continue;
                }
                let Some(end) = window_end else { continue };
                let window_start = end
                    .checked_sub(Duration::from_secs_f32(range_secs))
                    .unwrap_or(end);
                let gap = uninformer_model::gap_threshold(&series.times);
                let mut top_points: Vec<(f32, f32)> = Vec::new();
                let mut bottom_points: Vec<(f32, f32)> = Vec::new();
                for (index, value) in series.values.iter().enumerate() {
                    let at = series.times[index];
                    if at < window_start {
                        continue;
                    }
                    if let Some(previous) = top_points.len().checked_sub(1) {
                        let _ = previous;
                        if at.saturating_duration_since(series.times[index - 1]) > gap
                            && !top_points.is_empty()
                        {
                            paint_chart_segment(
                                window,
                                &top_points,
                                &bottom_points,
                                series.color,
                                percent,
                                if power_chart { stroke_override } else { series.color },
                            );
                            top_points.clear();
                            bottom_points.clear();
                        }
                    }
                    let elapsed = at.saturating_duration_since(window_start).as_secs_f32();
                    let x = left + (elapsed / range_secs).clamp(0.0, 1.0) * width;
                    let base = if stacked { stack_base[index] } else { 0.0 };
                    let value = if stacked { base + *value } else { *value };
                    let y = top + height - (value.clamp(0.0, max) / max) * (height - 4.0) - 2.0;
                    let base_y = top + height - (base.clamp(0.0, max) / max) * (height - 4.0) - 2.0;
                    if top_points.is_empty() {
                        top_points.push((x, y));
                        bottom_points.push((x, base_y));
                    } else {
                        top_points.push((x, y));
                        bottom_points.push((x, base_y));
                    }
                    if stacked {
                        stack_base[index] = value;
                    }
                }
                paint_chart_segment(
                    window,
                    &top_points,
                    &bottom_points,
                    series.color,
                    percent,
                    if power_chart { stroke_override } else { series.color },
                );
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
        .when(!show_header, |this| this.h(px(0.0)).overflow_hidden())
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_string()),
        )
        .child(div().flex_1());
    if let Some(age) = stale_age {
        let limit = series
            .iter()
            .find(|series| series.times.len() >= 2)
            .map(|series| uninformer_model::gap_threshold(&series.times))
            .unwrap_or(Duration::from_secs(3));
        if age > limit {
            header = header.child(
                div()
                    .text_size(px(10.0))
                    .text_color(cx.theme().colors.warning)
                    .child(format!("stale, last sample {}s ago", age.as_secs())),
            );
        }
    }
    for (index, series) in series.iter().enumerate().filter(|_| show_header) {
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
        .flex_shrink_0()
        .min_w(px(240.0))
        .h(px(height))
        .min_h(px(height))
        .max_h(px(height))
        .overflow_hidden()
        .when(show_header, |this| this.p_2().border_1().border_color(theme.border))
        .when(!show_header, |this| this.p_0().border_0())
        .flex()
        .flex_col()
        .gap_1()
        .when(show_header, |this| this.child(header))
        .child(
            div()
                .relative()
                .flex_1()
                .child(canvas.size_full())
                .when(show_axes, |this| {
                    this.child(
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
                })
                .when_some(tooltip, |this, text| {
                    let near_right = state.relative.map(|value| value > 0.62).unwrap_or(false);
                    this.child(
                        div()
                            .absolute()
                            .when(!near_right, |this| this.left(px(tooltip_left.unwrap_or(4.0))))
                            .when(near_right, |this| this.right(px(4.0)))
                            .top(px(2.0))
                            .max_w(px(340.0))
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
    last_render_generation: u64,
    last_bounds: Option<WindowGeometry>,
    summary_height: f32,
    range_open: bool,
    focus_handle: FocusHandle,
    window_active: bool,
    cached_record: Option<ProcessRecord>,
    cached_details: Option<uninformer_model::ProcessDetails>,
    exited_at: Option<std::time::SystemTime>,
    last_process_generation: u64,
    _activation_sub: Subscription,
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
            update_ui_settings(|settings| {
                settings.details_bounds = Some(bounds);
                settings.details_summary_height = self.summary_height;
            });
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
        captured: Option<uninformer_model::ProcessDetails>,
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
                if this.update(&mut *cx, |this, cx| {
                    let settings = load_settings();
                    let mut dirty = false;
                    let generation = this.stores.details.load().generation;
                    if generation != this.last_render_generation {
                        this.last_render_generation = generation;
                        dirty = true;
                    }
                    let processes = this.stores.processes.load().generation;
                    if processes != this.last_process_generation {
                        this.last_process_generation = processes;
                        let alive = this
                            .stores
                            .processes
                            .load()
                            .find(this.key)
                            .is_some();
                        if !alive
                            && this.cached_record.is_some()
                            && this.exited_at.is_none()
                        {
                            this.exited_at = Some(std::time::SystemTime::now());
                        }
                        dirty = true;
                    }
                    if this.exited_at.is_none() {
                        dirty = true;
                    }
                    if dirty && (this.window_active || this.exited_at.is_some()) {
                        cx.notify();
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        });
        let mut charts = ChartState::new(settings.details_range);
        charts.hidden = settings.hidden_series.clone();
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        window.activate_window();
        let active = window.is_window_active();
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                cx.notify();
            } else {
                window.focus(&this.focus_handle, cx);
            }
        });
        let initial_record = stores.processes.load().find(key).cloned();
        let initial_details = captured.or_else(|| {
            let details = stores.details.load_full();
            (details.key == key && details.generation > 0).then(|| (*details).clone())
        }).or_else(|| Some(uninformer_model::ProcessDetails::not_captured(
            "Not captured before exit",
        )));
        Self {
            key,
            stores,
            cached_record: initial_record,
            cached_details: initial_details,
            exited_at: None,
            last_process_generation: 0,
            tab: 0,
            charts,
            cpu_history: Vec::new(),
            mem_history: Vec::new(),
            disk_history: Vec::new(),
            net_history: Vec::new(),
            last_history: Instant::now() - Duration::from_secs(2),
            last_bounds: None,
            summary_height: settings.details_summary_height,
            range_open: false,
            focus_handle,
            window_active: active,
            _activation_sub: activation_sub,
            last_render_generation: 0,
            _task: task,
        }
    }

    fn record(&mut self) -> Option<ProcessRecord> {
        let live = self
            .stores
            .processes
            .load_full()
            .find(self.key)
            .cloned()
            .map(|record| (record.key, record));
        let was_exited = self.exited_at.is_some();
        let had_live = live.is_some();
        let record = uninformer_model::bound_process_snapshot(
            self.key,
            live,
            self.cached_record.as_ref(),
        );
        if record.is_some() {
            if had_live {
                self.exited_at = None;
            } else if !was_exited {
                self.exited_at = Some(std::time::SystemTime::now());
            }
            self.cached_record = record.clone();
        }
        record
    }

    fn details_snapshot(&mut self) -> std::sync::Arc<uninformer_model::ProcessDetails> {
        let live = self.stores.details.load_full();
        let placeholder = live.cmdline.reason().is_some_and(|reason| {
            reason == "No process selected" || reason == "Process no longer exists"
        });
        if live.key == self.key && live.generation > 0 && !placeholder {
            self.cached_details = Some((*live).clone());
        }
        match self.cached_details.clone() {
            Some(details) => std::sync::Arc::new(details),
            None => std::sync::Arc::new(uninformer_model::ProcessDetails::not_captured(
                "Not captured before exit",
            )),
        }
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
                .text_color(theme.foreground)
                .child("Waiting for the first process snapshot")
                .into_any_element();
        };
        self.sample_history(&record);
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
        let body = (DETAIL_TABS[self.tab].body)(self, cx);
        let exited_banner = self.exited_at.map(|at| {
            let seconds = at
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            div()
                .flex_shrink_0()
                .px_3()
                .py(px(3.0))
                .bg(theme.warning.opacity(0.18))
                .border_b_1()
                .border_color(theme.warning)
                .text_size(px(11.0))
                .text_color(theme.foreground)
                .child(format!(
                    "Exited at {} — showing the last snapshot. Read-only; PID reuse will not switch this window.",
                    format_epoch_short(seconds)
                ))
        });
        let header_state = if self.exited_at.is_some() {
            "Exited".to_string()
        } else {
            record.state.label().to_string()
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(36.0))
            .min_h(px(36.0))
            .max_h(px(36.0))
            .overflow_hidden()
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .child(record.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "PID {}  {}  {}",
                        record.key.pid,
                        record.user,
                        header_state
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
        let summary_height = self.summary_height;
        let _summary_splitter = div()
            .id("details-splitter")
            .w_full()
            .h(px(5.0))
            .flex_shrink_0()
            .bg(theme.border)
            .hover(|this| this.bg(theme.accent.opacity(0.6)))
            .cursor_row_resize()
            .on_drag(
                PaneDrag {
                    axis: PaneAxis::Vertical,
                    start_pos: 0.0,
                    start_size: summary_height,
                },
                |drag, _offset, _, cx| cx.new(|_| drag.clone()),
            );
        let summary_field = |label: &str, value: String| {
            div()
                .flex()
                .flex_row()
                .gap_2()
                .min_h(px(18.0))
                .child(
                    div()
                        .w(px(74.0))
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .child(value),
                )
        };
        let _summary = div()
            .h(px(summary_height))
            .min_h(px(summary_height))
            .max_h(px(summary_height))
            .flex_shrink_0()
            .overflow_hidden()
            .bg(theme.table_even)
            .px_3()
            .py_2()
            .flex()
            .flex_row()
            .gap_6()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(summary_field(
                        "Identity",
                        format!("PID {}\nPPID {}\nPGID {}", record.key.pid, record.ppid, record.pgid),
                    ))
                    .child(summary_field(
                        "Session / TTY",
                        format!("Session {} ({})", record.session, field_or_dash(&record.tty)),
                    ))
                    .child(summary_field("User", format!("{} (uid {}, gid {})", record.user, record.uid, record.gid)))
                    .child(summary_field("CPU / time", format!("{} ({})", record.cpu_label(), format_duration_ns(record.cpu_time_ns))))
                    .child(summary_field(
                        "Threads / handles",
                        format!("{} threads, {} handles, {} ports", record.threads, field_or_dash(&record.handles), field_or_dash(&record.ports)),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(summary_field(
                        "Memory",
                        format!(
                            "resident {}, private {}, virtual {}, swap {}",
                            format_bytes(record.memory_bytes),
                            field_bytes(&record.private_bytes),
                            field_bytes(&record.virtual_bytes),
                            field_bytes(&record.swap_bytes),
                        ),
                    ))
                    .child(summary_field(
                        "Arch",
                        match &record.arch {
                            FieldState::Value(arch) => {
                                if arch.translated {
                                    format!("{} (translated)", arch.label)
                                } else {
                                    arch.label.clone()
                                }
                            }
                            FieldState::Unavailable(reason) => reason.clone(),
                        },
                    ))
                    .child(summary_field("Signature", signature_label(&record)))
                    .child(summary_field("Unit", match (&record.systemd_unit, &record.launchd_label) {
                        (FieldState::Value(unit), _) => unit.clone(),
                        (_, FieldState::Value(label)) => label.clone(),
                        _ => field_or_reason(&record.cgroup),
                    }))
                    .child(summary_field(
                        "Rates",
                        format!(
                            "disk {} / {}, net {} / {}",
                            format_rate(record.disk_read_bps as f64),
                            format_rate(record.disk_write_bps as f64),
                            field_rate(&record.net_rx_bps),
                            field_rate(&record.net_tx_bps),
                        ),
                    )),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_drag_move(cx.listener(
                |this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                    let drag = event.drag(cx);
                    if drag.axis != PaneAxis::Vertical {
                        return;
                    }
                    let height = event.bounds.origin.y.as_f32()
                        + event.bounds.size.height.as_f32()
                        - event.event.position.y.as_f32();
                    this.summary_height = height.clamp(60.0, 480.0);
                    cx.notify();
                },
            ))
            .on_drop(cx.listener(|this, _drag: &PaneDrag, _, cx| {
                update_ui_settings(|settings| {
                    settings.details_summary_height = this.summary_height;
                });
                cx.notify();
            }))
            .child(header)
            .when_some(exited_banner, |this, banner| this.child(banner))
            .child(tabs)
            .child(div().flex_1().min_h(px(0.0)).overflow_hidden().p_2().child(body))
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

fn helper_remedy(helper: &uninformer_model::HelperSnapshot, reason: &str) -> Option<String> {
    let lower = reason.to_lowercase();
    let privileged = ["permission", "denied", "not permitted", "root", "privileged", "entitlement"]
        .iter()
        .any(|needle| lower.contains(needle));
    if !privileged {
        return None;
    }
    match helper.state {
        uninformer_model::HelperState::Connected { .. } => {
            if helper.remedy.is_empty() {
                None
            } else {
                Some(helper.remedy.clone())
            }
        }
        _ if helper.remedy.is_empty() => None,
        _ => Some(helper.remedy.clone()),
    }
}

fn details_unavailable(view: &DetailsView, reason: &str, cx: &mut Context<DetailsView>) -> AnyElement {
    let helper = view.stores.helper.load_full();
    match helper_remedy(&helper, reason) {
        Some(remedy) => div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section_message(reason, Tone::Warning, cx))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child(format!("{} — {}", helper.state.label(), remedy)),
            )
            .into_any_element(),
        None => section_message(reason, Tone::Warning, cx),
    }
}

fn details_general(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let Some(record) = view.record() else {
        return section_message("No cached snapshot is available for this process", Tone::Muted, cx);
    };
    let theme = cx.theme().colors;
    let details = view.details_snapshot();
    let state_label = if view.exited_at.is_some() {
        "Exited".to_string()
    } else {
        record.state.label().to_string()
    };
    let mut rows: Vec<(&'static str, String)> = vec![
        ("PID", record.key.pid.to_string()),
        ("Parent PID", record.ppid.to_string()),
        ("User", format!("{} ({})", record.user, record.uid)),
        ("State", state_label),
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
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.0))
                        .child(ellipsize(&value, 96).0),
                ),
        );
    }
    content.into_any_element()
}

fn field_bytes(value: &FieldState<u64>) -> String {
    match value {
        FieldState::Value(value) => format_bytes(*value),
        FieldState::Unavailable(reason) => reason.clone(),
    }
}

fn field_rate(value: &FieldState<f32>) -> String {
    match value {
        FieldState::Value(value) => format_rate(*value as f64),
        FieldState::Unavailable(reason) => reason.clone(),
    }
}

fn field_or_reason<T: ToString>(value: &FieldState<T>) -> String {
    match value {
        FieldState::Value(value) => value.to_string(),
        FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
    }
}

fn ellipsize(text: &str, max: usize) -> (String, bool) {
    let mut chars = text.chars();
    let short: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        (format!("{short}…"), true)
    } else {
        (short, false)
    }
}

fn module_subtitle(item: &StatsItem) -> String {
    let (value, _) = module_value(item);
    match module_kind(&item.id) {
        ModuleKind::Cpu => format!("{value} CPU"),
        ModuleKind::Memory => format!("{value} used"),
        ModuleKind::Gpu => format!("{value} utilized"),
        ModuleKind::Npu => item.subtitle.clone(),
        ModuleKind::Disk => {
            if item.series.iter().any(|series| !series.values.is_empty()) {
                format!("{value} read+write")
            } else {
                item.subtitle.clone()
            }
        }
        ModuleKind::Network => format!("{value} throughput"),
        ModuleKind::Battery => value,
        ModuleKind::Power => value,
        ModuleKind::Thermal => item.subtitle.clone(),
        ModuleKind::Io => format!("{value} I/O"),
        ModuleKind::Other => value,
    }
}

fn format_byte_field(value: &FieldState<u64>) -> String {
    match value {
        FieldState::Value(bytes) => format_bytes(*bytes),
        FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
    }
}

fn format_temp_field(value: &FieldState<f32>) -> String {
    match value {
        FieldState::Value(celsius) => format!("{celsius:.1} °C"),
        FieldState::Unavailable(reason) => format!("Unavailable\u{1}{reason}"),
    }
}

fn format_rate_field(value: &FieldState<f64>) -> String {
    match value {
        FieldState::Value(rate) => format_rate(*rate),
        FieldState::Unavailable(reason) => format!("Unavailable ({reason})"),
    }
}

fn details_performance(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let range = view.charts.range;
    let cpu = slice_last(&view.cpu_history, range);
    let mem = slice_last(&view.mem_history, range);
    let disk = slice_last(&view.disk_history, range);
    let palette = chart_palette(cx.theme().is_dark());
    let cpu_chart = chart_element(
        view,
        cx,
        "detail-cpu",
        "CPU",
        vec![ChartSeries { times: Vec::new(), name: "CPU".into(), values: cpu, color: palette.kernel }],
        true,
        "%",
        false,
    );
    let mem_chart = chart_element(
        view,
        cx,
        "detail-memory",
        "Memory",
        vec![ChartSeries { times: Vec::new(), name: "Memory".into(), values: mem, color: palette.memory }],
        false,
        " MB",
        false,
    );
    let disk_chart = chart_element(
        view,
        cx,
        "detail-disk",
        "Disk",
        vec![ChartSeries { times: Vec::new(), name: "Disk".into(), values: disk, color: palette.io_read }],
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
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
    }
}

fn details_modules(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
    }
}

fn details_handles(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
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
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
    }
}

fn details_memory(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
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
    let details = view.details_snapshot();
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
        FieldState::Unavailable(reason) => details_unavailable(view, reason, cx),
    }
}

fn details_security(view: &mut DetailsView, cx: &mut Context<DetailsView>) -> AnyElement {
    let details = view.details_snapshot();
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
                        .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.0))
                        .child(ellipsize(&value, 96).0),
                ),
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
                        .h(px(row_height()))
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
    rail_width: f32,
    one_graph_per_cpu: bool,
    gpu_history: HashMap<String, VecDeque<f32>>,
    gpu_history_times: HashMap<String, VecDeque<Instant>>,
    npu_history: HashMap<String, VecDeque<f32>>,
    npu_history_times: HashMap<String, VecDeque<Instant>>,
    sensor_history: HashMap<String, VecDeque<f32>>,
    sensor_history_times: HashMap<String, VecDeque<Instant>>,
    power_history: VecDeque<f32>,
    thermal_history: VecDeque<f32>,
    last_sensor_generation: u64,
    last_sensor_rows: Vec<uninformer_model::SensorRecord>,
    last_sensor_seen: Option<Instant>,
    network_history: HashMap<String, VecDeque<(f32, f32)>>,
    network_history_times: HashMap<String, VecDeque<Instant>>,
    disk_history: HashMap<String, VecDeque<(f32, f32)>>,
    disk_history_times: HashMap<String, VecDeque<Instant>>,
    power_history_times: VecDeque<Instant>,
    thermal_history_times: VecDeque<Instant>,
    last_gpu_sample: Option<Instant>,
    last_network_sample: Option<Instant>,
    last_disk_sample: Option<Instant>,
    hover_tip: Option<HoverTip>,
    focus_handle: FocusHandle,
    last_bounds: Option<WindowGeometry>,
    range_open: bool,
    window_active: bool,
    _activation_sub: Subscription,
    last_render_generation: u64,
    last_process_generation: u64,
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
            update_ui_settings(|settings| {
                settings.statistics_bounds = Some(bounds);
                settings.statistics_rail_width = self.rail_width;
            });
        }
    }
}

impl MonitorView {
    fn new(stores: Arc<Stores>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = load_settings();
        let column_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Find a column…")
        });
        let _column_search_sub = cx.subscribe(&column_search, |_this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this.update(&mut *cx, |this, cx| {
                    let settings = load_settings();
                    let mut dirty = false;
                    let generation = this.stores.details.load().generation;
                    if generation != this.last_render_generation {
                        this.last_render_generation = generation;
                        dirty = true;
                    }
                    let processes = this.stores.processes.load().generation;
                    if processes != this.last_process_generation {
                        this.last_process_generation = processes;
                        dirty = true;
                    }
                    if dirty && this.window_active {
                        cx.notify();
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        });
        let mut charts = ChartState::new(settings.statistics_range);
        charts.hidden = settings.hidden_series.clone();
        let active = window.is_window_active();
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                cx.notify();
            } else {
                window.focus(&this.focus_handle, cx);
            }
        });
        // Deterministic view selection for visual verification runs.
        let (section_view, active_section) = match std::env::var("UNINFORMER_STATS_VIEW").ok().as_deref() {
            Some("summary") => (false, String::new()),
            Some(section) if !section.is_empty() => (true, section.to_string()),
            _ => (
                !settings.statistics_active.is_empty(),
                settings.statistics_active,
            ),
        };
        Self {
            stores,
            section_view,
            charts,
            active_section,
            focus_index: 0,
            item_ids: Vec::new(),
            rail_width: settings.statistics_rail_width,
            one_graph_per_cpu: settings.one_graph_per_cpu,
            gpu_history: HashMap::new(),
            gpu_history_times: HashMap::new(),
            npu_history: HashMap::new(),
            npu_history_times: HashMap::new(),
            sensor_history: HashMap::new(),
            sensor_history_times: HashMap::new(),
            power_history: VecDeque::new(),
            thermal_history: VecDeque::new(),
            last_sensor_generation: u64::MAX,
            last_sensor_rows: Vec::new(),
            last_sensor_seen: None,
            network_history: HashMap::new(),
            network_history_times: HashMap::new(),
            disk_history: HashMap::new(),
            disk_history_times: HashMap::new(),
            power_history_times: VecDeque::new(),
            thermal_history_times: VecDeque::new(),
            last_gpu_sample: None,
            last_network_sample: None,
            last_disk_sample: None,
            hover_tip: None,
            focus_handle,
            last_bounds: None,
            range_open: false,
            window_active: active,
            _activation_sub: activation_sub,
            last_render_generation: 0,
            last_process_generation: 0,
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

    fn render_summary(&mut self, items: &[StatsItem], row_height: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut content = div()
            .id("monitor-summary")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll();
        for item in items {
            if item.series.is_empty() {
                let item_id = item.id.clone();
                let kind = module_kind(&item.id);
                let color = module_color(kind);
                let (value, _) = module_value(item);
                let mut facts = div().flex().flex_row().gap_4().flex_1().min_w(px(0.0)).overflow_hidden();
                for (label, detail) in item.details.iter().take(4) {
                    let text = detail.split('\u{1}').next().unwrap_or(detail);
                    facts = facts.child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .text_color(theme.muted_foreground)
                                    .child(ellipsize(label, 20).0),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.foreground)
                                    .child(ellipsize(text, 26).0),
                            ),
                    );
                }
                content = content.child(
                    div()
                        .id(ElementId::Name(format!("summary-{}", item.id).into()))
                        .h(px(row_height))
                        .min_h(px(row_height))
                        .max_h(px(row_height))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .border_b_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .child(
                            div()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded(px(7.0))
                                .bg(color.opacity(0.18))
                                .border_1()
                                .border_color(color.opacity(0.6))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(module_icon(kind)).size(px(17.0)).text_color(color)),
                        )
                        .child(
                            div()
                                .w(px(160.0))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.muted_foreground)
                                        .child(ellipsize(&value, 22).0),
                                ),
                        )
                        .child(facts)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.enter_section(item_id.clone(), cx);
                        })),
                );
                continue;
            }
            let chart = if item.series.is_empty() {
                let mut tile = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_1()
                    .px_2();
                for (label, value) in item.details.iter().take(3) {
                    let text = value.split('\u{1}').next().unwrap_or(value);
                    tile = tile.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .text_size(px(11.0))
                            .child(
                                div()
                                    .w(px(130.0))
                                    .text_color(theme.muted_foreground)
                                    .child(ellipsize(label, 16).0),
                            )
                            .child(div().flex_1().child(text.to_string())),
                    );
                }
                tile.into_any_element()
            } else {
                chart_element_sized(
                    self,
                    cx,
                    &format!("summary-{}", item.id),
                    "",
                    item.series.clone(),
                    item.percent,
                    item.suffix,
                    item.stacked,
                    row_height,
                    false,
                    false,
                )
            };
            let id = item.id.clone();
            content = content.child(
                div()
                    .id(ElementId::Name(format!("summary-{}", item.id).into()))
                    .relative()
                    .h(px(row_height))
                    .min_h(px(row_height))
                    .max_h(px(row_height))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(chart)
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .w(px(300.0))
                            .p_2()
                            .occlude()
                            .bg(linear_gradient(
                                90.0,
                                linear_color_stop(theme.background, 0.0),
                                linear_color_stop(theme.background.opacity(0.0), 1.0),
                            ))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.foreground.opacity(0.78))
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
        let rail_width = self.rail_width;
        let mut rail = div()
            .id("monitor-rail")
            .w(px(rail_width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme.border);
        let mut rail_items = div()
            .id("monitor-rail-items")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll();
        for (index, item) in items.iter().enumerate() {
            let selected = item.id == active.id;
            let focused = index == self.focus_index;
            let id = item.id.clone();
            let kind = module_kind(&item.id);
            let icon_color = module_color(kind);
            let spark = mini_sparkline(&item.series, icon_color);
            let selected_bg = gpui_kit::rgb(0x2563eb);
            let row = div()
                .id(ElementId::Name(format!("rail-{}", item.id).into()))
                .h(px(58.0))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .flex_shrink_0()
                .relative()
                .overflow_hidden()
                .rounded(px(4.0))
                .when(selected, |this| this.bg(selected_bg).text_color(gpui_kit::white()))
                .when(focused && !selected, |this| {
                    this.bg(theme.accent.opacity(0.12))
                        .border_1()
                        .border_color(theme.accent)
                })
                .child(
                    div()
                        .w(px(30.0))
                        .h(px(30.0))
                        .flex_shrink_0()
                        .rounded(px(7.0))
                        .bg(icon_color.opacity(if selected { 1.0 } else { 0.18 }))
                        .border_1()
                        .border_color(icon_color.opacity(0.65))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(module_icon(kind))
                                .size(px(17.0))
                                .text_color(if selected { gpui_kit::white() } else { icon_color }),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .when(!selected, |this| this.text_color(theme.foreground))
                                .when(selected, |this| this.text_color(gpui_kit::white()))
                                .whitespace_nowrap()
                                .child(short_rail_title(&item.title)),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .when(selected, |this| this.text_color(gpui_kit::white()))
                                .when(!selected, |this| this.text_color(theme.foreground))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(module_subtitle(item)),
                        ),
                )
                .child(spark)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.focus_index = index;
                    this.enter_section(id.clone(), cx);
                }));
            rail_items = rail_items.child(row);
        }
        rail = rail.child(rail_items);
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
        let one_graph = self.one_graph_per_cpu;
        let cpu_section = active.id == "cpu";
        let chart = if cpu_section && one_graph {
            let system = self.stores.system.load_full();
            let sample = &system.sample;
            let history = self.stores.history.load_full();
            let range = self.charts.range;
            let palette = chart_palette(cx.theme().is_dark());
            let mut cores = Vec::new();
            for index in 0..sample.per_core.len() {
                let kind = sample
                    .core_kinds
                    .get(index)
                    .copied()
                    .unwrap_or(CoreKind::Unknown);
                let user = history
                    .per_core_user
                    .get(index)
                    .map(|values| slice_last(values, range))
                    .unwrap_or_default();
                let kernel = history
                    .per_core_system
                    .get(index)
                    .map(|values| slice_last(values, range))
                    .unwrap_or_default();
                let user_times = uninformer_model::last_times(
                    history.stamps.iter().copied(),
                    user.len(),
                );
                let kernel_times = uninformer_model::last_times(
                    history.stamps.iter().copied(),
                    kernel.len(),
                );
                let percent = sample.per_core.get(index).copied().unwrap_or(0.0);
                cores.push((
                    format!("CPU {index}  {}  {percent:.1}%", kind.label()),
                    kernel,
                    user,
                    kernel_times,
                    user_times,
                ));
            }
            let mut grid = div()
                .id("cpu-per-core-grid")
                .flex()
                .flex_col()
                .gap_2()
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll();
            for (chunk_index, chunk) in cores.chunks(2).enumerate() {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_shrink_0();
                for (index, (title, kernel, user, kernel_times, user_times)) in chunk.iter().enumerate() {
                    let absolute = chunk_index * 2 + index;
                    row = row.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(chart_element_sized(
                                self,
                                cx,
                                &format!("cpu-core-{absolute}"),
                                title,
                                vec![
                                    ChartSeries {
                                        times: kernel_times.clone(),
                                        name: "Kernel".into(),
                                        values: kernel.clone(),
                                        color: palette.kernel,
                                    },
                                    ChartSeries {
                                        times: user_times.clone(),
                                        name: "User".into(),
                                        values: user.clone(),
                                        color: palette.user,
                                    },
                                ],
                                true,
                                "%",
                                true,
                                140.0,
                                false,
                                true,
                            )),
                    );
                }
                grid = grid.child(row);
            }
            grid.into_any_element()
        } else if active.series.is_empty() {
            div().into_any_element()
        } else {
            chart_element_sized(
                self,
                cx,
                &active.id,
                &active.title,
                active.series.clone(),
                active.percent,
                active.suffix,
                active.stacked,
                if active.id.contains("power") { 520.0 } else { 420.0 },
                true,
                true,
            )
        };
        let entries: Vec<(String, String)> = active.details.clone();
        let per_column = entries.len().div_ceil(3).max(1);
        let mut details = div()
            .id("stats-details")
            .flex()
            .flex_row()
            .gap_4()
            .p_2()
            .flex_1()
            .min_h(px(120.0))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme.border);
        for chunk in entries.chunks(per_column) {
            let mut column = div().flex_1().min_w(px(0.0)).flex().flex_col();
            for (label, value) in chunk {
                column = column.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .h(px(22.0))
                        .min_h(px(22.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .w(px(140.0))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(10.0))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(ellipsize(label, 16).0),
                        )
                        .child({
                            let (text, tip) = match value.split_once('\u{1}') {
                                Some((text, tip)) => (text.to_string(), Some(tip.to_string())),
                                None => (value.clone(), None),
                            };
                            let (shown, truncated) = ellipsize(&text, 18);
                            let full = tip.unwrap_or_else(|| value.clone());
                            let cell = div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(ui_font_size()))
                                .child(shown);
                            if truncated || full.contains('\u{1}') {
                                cell.id(ElementId::Name(format!("detail-tip-{}", label).into()))
                                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                                    .into_any_element()
                            } else {
                                cell.into_any_element()
                            }
                        }),
                );
            }
            details = details.child(column);
        }
        let kind = module_kind(&active.id);
        let icon_color = module_color(kind);
        let (big_value, progress) = module_value(&active);
        let header = div()
            .h(px(64.0))
            .flex_shrink_0()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .w(px(38.0))
                    .h(px(38.0))
                    .rounded(px(8.0))
                    .bg(icon_color.opacity(0.18))
                    .border_1()
                    .border_color(icon_color.opacity(0.6))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(module_icon(kind)).size(px(21.0)).text_color(icon_color)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(active.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(module_subtitle(&active)),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(big_value),
                    )
                    .child(
                        div()
                            .w(px(180.0))
                            .h(px(4.0))
                            .rounded(px(2.0))
                            .bg(theme.border)
                            .child(
                                div()
                                    .w(px(180.0 * progress))
                                    .h_full()
                                    .rounded(px(2.0))
                                    .bg(icon_color),
                            ),
                    ),
            )
            .when(cpu_section, |this| {
                this.child(
                    div()
                        .id("cores-expanded-pill")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(if one_graph { theme.accent } else { theme.border })
                        .when(one_graph, |this| this.bg(theme.accent.opacity(0.22)))
                        .text_size(px(11.0))
                        .child(Icon::new(if one_graph {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        }).size(px(12.0)))
                        .child("Cores expanded")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.one_graph_per_cpu = !this.one_graph_per_cpu;
                            update_ui_settings(|settings| {
                                settings.one_graph_per_cpu = this.one_graph_per_cpu;
                            });
                            cx.notify();
                        })),
                )
            });
        let splitter = div()
            .id("monitor-rail-splitter")
            .w(px(5.0))
            .h_full()
            .flex_shrink_0()
            .bg(theme.border)
            .hover(|this| this.bg(theme.accent.opacity(0.6)))
            .cursor_col_resize()
            .on_drag(
                PaneDrag {
                    axis: PaneAxis::Horizontal,
                    start_pos: 0.0,
                    start_size: rail_width,
                },
                |drag, _offset, _, cx| cx.new(|_| drag.clone()),
            );
        let row = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .on_drag_move(cx.listener(
                |this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                    let drag = event.drag(cx);
                    if drag.axis != PaneAxis::Horizontal {
                        return;
                    }
                    let width = event.event.position.x.as_f32()
                        - event.bounds.origin.x.as_f32();
                    this.rail_width = width.clamp(200.0, 420.0);
                    cx.notify();
                },
            ))
            .on_drop(cx.listener(|this, _drag: &PaneDrag, _, cx| {
                update_ui_settings(|settings| {
                    settings.statistics_rail_width = this.rail_width;
                });
                cx.notify();
            }))
            .child(rail)
            .child(splitter)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .p_2()
                    .gap_2()
                    .child(header)
                    .child(chart)
                    .when(active.id.starts_with("npu"), |this| {
                        let npus = self.stores.npus.load_full();
                        let device = npus.devices.first();
                        let color = module_color(ModuleKind::Npu);
                        let mut card = div()
                            .flex_shrink_0()
                            .mx_2()
                            .mb_2()
                            .p_3()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(color.opacity(0.5))
                            .bg(color.opacity(0.08))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_4();
                        card = card.child(
                            div()
                                .w(px(44.0))
                                .h(px(44.0))
                                .rounded(px(9.0))
                                .bg(color.opacity(0.2))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(icon_name_for_npu()).size(px(24.0)).text_color(color)),
                        );
                        if let Some(device) = device {
                            card = card
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(device.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "{} cores  {}  {}",
                                                    device.cores.unwrap_or(0),
                                                    device.arch.clone().unwrap_or_else(|| "architecture unknown".into()),
                                                    device.version.value().cloned().unwrap_or_else(|| "version unavailable".into())
                                                )),
                                        ),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_end()
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(theme.muted_foreground)
                                                .child("Driver"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .child(device.driver.value().cloned().unwrap_or_else(|| "Unavailable".into())),
                                        ),
                                );
                        }
                        this.child(card)
                    })
                    .when(active.id.starts_with("npu"), |this| {
                        let npus = self.stores.npus.load_full();
                        let color = module_color(ModuleKind::Npu);
                        let mut panel = div()
                            .flex_shrink_0()
                            .mx_2()
                            .mb_2()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(theme.border)
                            .flex()
                            .flex_col();
                        panel = panel.child(
                            div()
                                .h(px(28.0))
                                .px_3()
                                .flex()
                                .items_center()
                                .border_b_1()
                                .border_color(theme.border)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child("SOURCE STATUS"),
                        );
                        for source in &npus.sources {
                            let state = source.state.label();
                            panel = panel.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .h(px(28.0))
                                    .px_3()
                                    .gap_3()
                                    .border_b_1()
                                    .border_color(theme.border.opacity(0.5))
                                    .child(
                                        div()
                                            .w(px(180.0))
                                            .text_size(px(11.0))
                                            .child(source.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(px(72.0))
                                            .text_size(px(11.0))
                                            .text_color(if source.state == SourceState::Available {
                                                color
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .child(state),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .child(source.detail.clone()),
                                    ),
                            );
                        }
                        this.child(panel)
                    })
                    .when(cpu_section && !one_graph, |this| {
                        this.child(per_core_strip(
                            &self.stores.system.load_full().sample,
                            theme,
                            cx,
                        ))
                    })
                    .child(details),
            );
        row.into_any_element()
    }
}

fn record_device_history(view: &mut MonitorView) {
    let gpus = view.stores.gpus.load_full();
    if gpus.sampled_at != view.last_gpu_sample && gpus.sampled_at.is_some() {
        view.last_gpu_sample = gpus.sampled_at;
        for adapter in &gpus.adapters {
            let value = adapter.utilization_percent.value().copied().unwrap_or(0.0);
            let at = gpus.sampled_at.unwrap_or_else(Instant::now);
            let history = view.gpu_history.entry(adapter.name.clone()).or_default();
            history.push_back(value);
            let times = view.gpu_history_times.entry(adapter.name.clone()).or_default();
            times.push_back(at);
            while history.len() > 3600 {
                history.pop_front();
                times.pop_front();
            }
        }
    }
    let npus = view.stores.npus.load_full();
    if npus.sampled_at.is_some() {
        for device in &npus.devices {
            if let Some(value) = device.utilization_percent.value().copied() {
                let at = npus.sampled_at.unwrap_or_else(Instant::now);
                let history = view.npu_history.entry(device.name.clone()).or_default();
                history.push_back(value);
                let times = view.npu_history_times.entry(device.name.clone()).or_default();
                times.push_back(at);
                while history.len() > 3600 {
                    history.pop_front();
                    times.pop_front();
                }
            }
        }
    }
    let network = view.stores.network.load_full();
    if network.sampled_at != view.last_network_sample && network.sampled_at.is_some() {
        view.last_network_sample = network.sampled_at;
        for interface in &network.interfaces {
            let at = network.sampled_at.unwrap_or_else(Instant::now);
            let history = view.network_history.entry(interface.name.clone()).or_default();
            history.push_back((interface.rx_bps as f32, interface.tx_bps as f32));
            let times = view.network_history_times.entry(interface.name.clone()).or_default();
            times.push_back(at);
            while history.len() > 3600 {
                history.pop_front();
                times.pop_front();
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
            let at = disks.sampled_at.unwrap_or_else(Instant::now);
            let history = view.disk_history.entry(disk.device.clone()).or_default();
            history.push_back((read as f32, write as f32));
            let times = view.disk_history_times.entry(disk.device.clone()).or_default();
            times.push_back(at);
            while history.len() > 3600 {
                history.pop_front();
                times.pop_front();
            }
        }
    }
}

fn history_slice(values: &[f32], range: u64) -> Vec<f32> {
    slice_last(values, range)
}

fn record_sensor_history(view: &mut MonitorView) {
    let sensors = view.stores.sensors.load_full();
    if sensors.generation == view.last_sensor_generation {
        return;
    }
    view.last_sensor_generation = sensors.generation;
    let at = sensors.sampled_at.unwrap_or_else(Instant::now);
    for sensor in &sensors.sensors {
        if let Some(value) = sensor.value.value().copied() {
            let history = view.sensor_history.entry(sensor.name.clone()).or_default();
            history.push_back(value as f32);
            let times = view.sensor_history_times.entry(sensor.name.clone()).or_default();
            times.push_back(at);
            while history.len() > 3600 {
                history.pop_front();
                times.pop_front();
            }
        }
    }
    if let Some(pstr) = sensors
        .sensors
        .iter()
        .find(|sensor| sensor.name.contains("PSTR"))
        .and_then(|sensor| sensor.value.value().copied())
    {
        view.power_history.push_back(pstr as f32);
        view.power_history_times.push_back(at);
        while view.power_history.len() > 3600 {
            view.power_history.pop_front();
            view.power_history_times.pop_front();
        }
    }
    let max_temp = sensors
        .sensors
        .iter()
        .filter(|sensor| sensor.unit.contains('C') || sensor.unit.contains('°'))
        .filter_map(|sensor| sensor.value.value().copied())
        .fold(f32::NEG_INFINITY, |acc, value| acc.max(value as f32));
    if max_temp.is_finite() {
        view.thermal_history.push_back(max_temp);
        view.thermal_history_times.push_back(at);
        while view.thermal_history.len() > 3600 {
            view.thermal_history.pop_front();
            view.thermal_history_times.pop_front();
        }
    }
}

fn attach_chart_times(
    items: &mut [StatsItem],
    history: &uninformer_model::HistoryData,
    view: &MonitorView,
    _range: u64,
) {
    for item in items.iter_mut() {
        for series in &mut item.series {
            let len = series.values.len();
            let times = if let Some(sensor) = history.sensor_stamps.get(&series.name) {
                uninformer_model::last_times(sensor.iter().copied(), len)
            } else if item.id == "power" {
                uninformer_model::last_times(view.power_history_times.iter().copied(), len)
            } else if item.id == "thermals" {
                uninformer_model::last_times(view.thermal_history_times.iter().copied(), len)
            } else if item.id.starts_with("npu") {
                history
                    .npu_util_stamps
                    .get(&series.name)
                    .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    .or_else(|| {
                        view.npu_history_times
                            .get(&series.name)
                            .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    })
                    .unwrap_or_default()
            } else if let Some(device) = item.id.strip_prefix("disk:") {
                view.disk_history_times
                    .get(device)
                    .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    .unwrap_or_default()
            } else if let Some(interface) = item.id.strip_prefix("net:") {
                view.network_history_times
                    .get(interface)
                    .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    .unwrap_or_default()
            } else if item.id.starts_with("gpu") {
                history
                    .gpu_temp_stamps
                    .get(&series.name)
                    .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    .or_else(|| {
                        view.gpu_history_times
                            .get(&series.name)
                            .map(|stamps| uninformer_model::last_times(stamps.iter().copied(), len))
                    })
                    .unwrap_or_else(|| uninformer_model::last_times(history.stamps.iter().copied(), len))
            } else if item.id == "io" || item.id == "memory" || item.id == "battery" {
                uninformer_model::last_times(history.stamps.iter().copied(), len)
            } else {
                uninformer_model::last_times(history.stamps.iter().copied(), len)
            };
            series.times = times;
        }
    }
}

fn monitor_items(view: &mut MonitorView, cx: &App) -> Vec<StatsItem> {
    record_device_history(view);
    record_sensor_history(view);
    let range = view.charts.range;
    let system = view.stores.system.load_full();
    let history = view.stores.history.load_full();
    let sample = system.sample.clone();
    let palette = chart_palette(cx.theme().is_dark());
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
            ChartSeries { times: Vec::new(), name: "Kernel".into(), values: cpu_system, color: palette.kernel },
            ChartSeries { times: Vec::new(), name: "User".into(), values: cpu_user, color: palette.user },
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
            (
                "Cores".into(),
                if sample.core_kinds_resolved {
                    format!(
                        "{}P + {}E (verified)\u{1}{}",
                        sample.core_kinds.iter().filter(|kind| **kind == CoreKind::Performance).count(),
                        sample.core_kinds.iter().filter(|kind| **kind == CoreKind::Efficiency).count(),
                        sample.core_kind_source
                    )
                } else {
                    format!("Unavailable\u{1}{}", sample.core_kind_source)
                },
            ),
            ("Threads".into(), view.stores.processes.load_full().thread_count().to_string()),
            ("Processes".into(), view.stores.processes.load_full().process_count().to_string()),
            ("CPU model".into(), sample.cpu_brand.clone()),
            ("Uptime".into(), format_uptime(sample.uptime_secs)),
            ("Context switches".into(), "Unavailable\u{1}No system-wide context-switch sample source".into()),
            ("Interrupts".into(), "Unavailable\u{1}POSIX has no interrupt/DPC accounting".into()),
            ("System calls".into(), "Unavailable\u{1}No system-wide syscall counter".into()),
            ("Sockets / packages".into(), "Unavailable\u{1}Topology sockets are not sampled".into()),
            ("Cache sizes".into(), "Unavailable\u{1}hw.perfcache* is not part of SystemSample".into()),
        ],
        unavailable: None,
    });
    let memory = history_slice(&history.mem, range);
    items.push(StatsItem {
        id: "memory".to_string(),
        title: "Memory".to_string(),
        subtitle: format!("{:.1}% used", if sample.mem_total > 0 { sample.mem_used as f64 / sample.mem_total as f64 * 100.0 } else { 0.0 }),
        series: vec![ChartSeries { times: Vec::new(), name: "Used".into(), values: memory, color: palette.memory }],
        percent: true,
        suffix: "%",
        stacked: false,
        details: vec![
            ("Used".into(), format_bytes(sample.mem_used)),
            ("Available".into(), format_bytes(sample.mem_total.saturating_sub(sample.mem_used))),
            ("Swap used".into(), format_bytes(sample.swap_used)),
            ("Swap total".into(), format_bytes(sample.swap_total)),
            ("Total".into(), format_bytes(sample.mem_total)),
            ("Wired".into(), "Unavailable (not in SystemSample)".into()),
            ("Active / inactive".into(), "Unavailable (not in SystemSample)".into()),
            ("Compressed".into(), "Unavailable (not in SystemSample)".into()),
            ("Memory pressure".into(), "Unavailable (macOS pressure API not sampled)".into()),
            ("Logical CPUs".into(), sample.per_core.len().to_string()),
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
            ChartSeries { times: Vec::new(), name: "Read".into(), values: disk_read, color: palette.io_read },
            ChartSeries { times: Vec::new(), name: "Write".into(), values: disk_write, color: palette.io_write },
        ],
        percent: false,
        suffix: " B/s",
        stacked: true,
        details: view
            .stores
            .disks
            .load_full()
            .disks
            .iter()
            .map(|disk| {
                (
                    format!("Volume {}", field_or_reason(&disk.mount)),
                    format!(
                        "{} of {} used",
                        format_byte_field(&disk.used_bytes),
                        format_byte_field(&disk.total_bytes),
                    ),
                )
            })
            .collect::<Vec<_>>(),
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
            title: "GPU".to_string(),
            subtitle: match adapter.utilization_percent.value() {
                Some(value) => format!("{value:.1}% utilized"),
                None => "Utilization unavailable".to_string(),
            },
            series: vec![ChartSeries { times: Vec::new(), name: "GPU".into(), values, color: palette.gpu }],
            percent: true,
            suffix: "%",
            stacked: false,
            details: vec![
                ("Adapter".into(), adapter.adapter.clone()),
                ("Cores".into(), adapter.cores.map(|cores| cores.to_string()).unwrap_or_else(|| "Unavailable".to_string())),
                ("Utilization".into(), match adapter.utilization_percent.value() {
                    Some(value) => format!("{value:.1}%"),
                    None => field_or_reason(&adapter.utilization_percent),
                }),
                ("Renderer utilization".into(), match adapter.renderer_percent.value() {
                    Some(value) => format!("{value:.1}%"),
                    None => field_or_reason(&adapter.renderer_percent),
                }),
                ("Tiler utilization".into(), match adapter.tiler_percent.value() {
                    Some(value) => format!("{value:.1}%"),
                    None => field_or_reason(&adapter.tiler_percent),
                }),
                ("Memory in use".into(), format_byte_field(&adapter.memory_used)),
                ("Memory allocated".into(), format_byte_field(&adapter.memory_allocated)),
                ("Memory total".into(), format_byte_field(&adapter.memory_total)),
                ("Power".into(), match adapter.power_watts.value() {
                    Some(value) => format!("{value:.2} W"),
                    None => field_or_reason(&adapter.power_watts),
                }),
                ("Temperature".into(), format_temp_field(&adapter.temperature_c)),
            ],
            unavailable: None,
        });
    }
    let npus = view.stores.npus.load_full();
    for device in &npus.devices {
        let utilization = device
            .utilization_percent
            .value()
            .copied()
            .map(|value| format!("{value:.1}%"))
            .unwrap_or_else(|| field_or_reason(&device.utilization_percent));
        let power = device
            .power_watts
            .value()
            .copied()
            .map(|value| format!("{value:.2} W"))
            .unwrap_or_else(|| field_or_reason(&device.power_watts));
        let cores = device
            .cores
            .map(|cores| format!("{cores} cores"))
            .unwrap_or_else(|| "cores unavailable".to_string());
        let util_values = history
            .npu_util
            .get(&device.name)
            .map(|values| slice_last(values, range))
            .unwrap_or_default();
        let power_values = history
            .npu_power
            .get(&device.name)
            .map(|values| slice_last(values, range))
            .unwrap_or_default();
        let (values, npu_percent, npu_suffix) = if !util_values.is_empty() {
            (util_values, true, "%")
        } else {
            (power_values, false, " W")
        };
        let mut details = vec![
            ("Vendor".into(), device.vendor.clone()),
            ("Cores".into(), cores),
            ("Architecture".into(), device.arch.clone().unwrap_or_else(|| "Unavailable".to_string())),
            ("Utilization".into(), utilization.clone()),
            ("Power".into(), power),
            ("Memory".into(), format_byte_field(&device.memory_bytes)),
            ("Temperature".into(), format_temp_field(&device.temperature_c)),
            ("Driver".into(), field_or_reason(&device.driver)),
            ("Version".into(), field_or_reason(&device.version)),
        ];
        for source in &device.sources {
            details.push((
                format!("Source: {}", source.label),
                format!("{}: {}", source.state.label(), source.detail),
            ));
        }
        items.push(StatsItem {
            id: format!("npu:{}", device.name),
            title: format!("NPU {}", device.name),
            subtitle: device
                .cores
                .map(|cores| format!("{cores} cores"))
                .unwrap_or_else(|| "Neural Engine".to_string()),
            series: if values.is_empty() {
                Vec::new()
            } else {
                vec![ChartSeries { times: Vec::new(), name: "NPU".into(), values, color: palette.npu }]
            },
            percent: npu_percent,
            suffix: npu_suffix,
            stacked: false,
            details,
            unavailable: if device.utilization_percent.value().is_none() {
                Some(field_or_reason(&device.utilization_percent))
            } else {
                None
            },
        });
    }
    let disks = view.stores.disks.load_full();
    let disk_read = history_slice(&history.disk_read, range);
    let disk_write = history_slice(&history.disk_write, range);
    let disk_details = disks
        .disks
        .iter()
        .map(|disk| {
            (
                format!(
                    "{} ({})",
                    field_or_reason(&disk.mount),
                    disk.device.clone()
                ),
                format!(
                    "{} of {} used",
                    format_byte_field(&disk.used_bytes),
                    format_byte_field(&disk.total_bytes),
                ),
            )
        })
        .collect::<Vec<_>>();
    let mut disk_items = disk_details;
    disk_items.push((
        "Read now".into(),
        format_rate(history.disk_read.last().copied().unwrap_or(0.0) as f64),
    ));
    disk_items.push((
        "Write now".into(),
        format_rate(history.disk_write.last().copied().unwrap_or(0.0) as f64),
    ));
    disk_items.push((
        "Volumes".into(),
        format!("{} mounted volumes", disks.disks.len()),
    ));
    items.push(StatsItem {
        id: "disk".to_string(),
        title: "Disk".to_string(),
        subtitle: format!("{} volumes", disks.disks.len()),
        series: vec![
            ChartSeries { times: Vec::new(), name: "Read".into(), values: disk_read, color: palette.io_read },
            ChartSeries { times: Vec::new(), name: "Write".into(), values: disk_write, color: palette.io_write },
        ],
        percent: false,
        suffix: " B/s",
        stacked: true,
        details: disk_items,
        unavailable: None,
    });
    let npus = view.stores.npus.load_full();
    if npus.sampled_at.is_some() {
        for device in &npus.devices {
            if let Some(value) = device.utilization_percent.value().copied() {
                let at = npus.sampled_at.unwrap_or_else(Instant::now);
                let history = view.npu_history.entry(device.name.clone()).or_default();
                history.push_back(value);
                let times = view.npu_history_times.entry(device.name.clone()).or_default();
                times.push_back(at);
                while history.len() > 3600 {
                    history.pop_front();
                    times.pop_front();
                }
            }
        }
    }
    let network = view.stores.network.load_full();
    if network.sampled_at != view.last_network_sample && network.sampled_at.is_some() {
        view.last_network_sample = network.sampled_at;
        for interface in &network.interfaces {
            let at = network.sampled_at.unwrap_or_else(Instant::now);
            let history = view.network_history.entry(interface.name.clone()).or_default();
            history.push_back((interface.rx_bps as f32, interface.tx_bps as f32));
            let times = view.network_history_times.entry(interface.name.clone()).or_default();
            times.push_back(at);
            while history.len() > 3600 {
                history.pop_front();
                times.pop_front();
            }
        }
    }
    let net_rx = history_slice(&history.net_rx, range);
    let net_tx = history_slice(&history.net_tx, range);
    let mut net_details: Vec<(String, String)> = network
        .interfaces
        .iter()
        .map(|interface| {
            (
                format!("{}{}", interface.name, if interface.loopback { " (loopback)" } else { "" }),
                format!(
                    "{}, {} down",
                    if interface.up { "up" } else { "down" },
                    format_rate(interface.rx_bps)
                ),
            )
        })
        .collect();
    net_details.push((
        "Receive now".into(),
        format_rate(history.net_rx.last().copied().unwrap_or(0.0) as f64),
    ));
    net_details.push((
        "Send now".into(),
        format_rate(history.net_tx.last().copied().unwrap_or(0.0) as f64),
    ));
    items.push(StatsItem {
        id: "network".to_string(),
        title: "Network".to_string(),
        subtitle: format!(
            "{} interfaces",
            network.interfaces.iter().filter(|interface| !interface.loopback).count()
        ),
        series: vec![
            ChartSeries { times: Vec::new(), name: "Receive".into(), values: net_rx, color: palette.net_rx },
            ChartSeries { times: Vec::new(), name: "Send".into(), values: net_tx, color: palette.net_tx },
        ],
        percent: false,
        suffix: " B/s",
        stacked: true,
        details: net_details,
        unavailable: None,
    });
    let live_sensors = view.stores.sensors.load_full();
    let mut sensors = (*live_sensors).clone();
    if sensors.sensors.is_empty() && !view.last_sensor_rows.is_empty() {
        sensors.sensors = view.last_sensor_rows.clone();
    } else if !sensors.sensors.is_empty() {
        view.last_sensor_rows = sensors.sensors.clone();
        view.last_sensor_seen = Some(Instant::now());
    }
    let sensor_age = view
        .last_sensor_seen
        .map(|at| at.elapsed().as_secs())
        .unwrap_or(0);
    let mut thermal_series = Vec::new();
    for sensor in sensors
        .sensors
        .iter()
        .filter(|sensor| sensor.unit.contains('C') || sensor.unit.contains('°'))
    {
        if thermal_series.len() >= 3 {
            break;
        }
        if let Some(values) = history.sensors.get(&sensor.name) {
            let values = slice_last(values, range);
            if values.len() >= 2 {
                thermal_series.push(ChartSeries {
                    times: Vec::new(),
                    name: sensor.name.clone(),
                    values,
                    color: palette.io_write,
                });
            }
        }
    }
    if thermal_series.is_empty() && view.thermal_history.len() >= 2 {
        thermal_series.push(ChartSeries {
            times: Vec::new(),
            name: "Max temperature".into(),
            values: slice_last(
                &view.thermal_history.iter().copied().collect::<Vec<_>>(),
                range,
            ),
            color: palette.io_write,
        });
    }
    if thermal_series.is_empty() {
        let source: Vec<Vec<f32>> = if !history.sensors.is_empty() {
            history.sensors.values().cloned().collect()
        } else {
            view.sensor_history
                .values()
                .map(|values| values.iter().copied().collect())
                .collect()
        };
        let max_len = source.iter().map(Vec::len).max().unwrap_or(0);
        if max_len >= 2 {
            let mut combined = Vec::with_capacity(max_len);
            for index in 0..max_len {
                let value = source
                    .iter()
                    .filter_map(|values| values.get(index).copied())
                    .fold(f32::NEG_INFINITY, f32::max);
                combined.push(if value.is_finite() { value } else { 0.0 });
            }
            thermal_series.push(ChartSeries {
                times: Vec::new(),
                name: "Max temperature".into(),
                values: slice_last(&combined, range),
                color: palette.io_write,
            });
        }
    }
    let mut thermal_details = Vec::new();
    thermal_details.push((
        "Data age".into(),
        format!("{sensor_age}s ago"),
    ));
    let fan_sensors: Vec<_> = sensors
        .sensors
        .iter()
        .filter(|sensor| sensor.name.to_lowercase().contains("fan"))
        .collect();
    if fan_sensors.is_empty() {
        thermal_details.push((
            "Fan control".into(),
            "Unavailable (no SMC fan keys)".into(),
        ));
    } else {
        for fan in &fan_sensors {
            thermal_details.push((
                fan.name.clone(),
                format!("{} {}", field_or_reason(&fan.value), fan.unit),
            ));
        }
        let helper = view.stores.helper.load_full();
        let reason = if helper.can("SmcWrite") {
            "Available via helper".to_string()
        } else {
            format!(
                "Unavailable ({})",
                helper
                    .capability("SmcWrite")
                    .map(|cap| cap.detail.clone())
                    .filter(|detail| !detail.is_empty())
                    .unwrap_or_else(|| helper.remedy.clone())
            )
        };
        thermal_details.push(("Fan control".into(), reason));
    }
    for sensor in sensors.sensors.iter().filter(|sensor| {
        sensor.unit.contains('C') || sensor.unit.contains('°') || sensor.category == "power"
    }) {
        let short = sensor
            .name
            .trim_start_matches("SMC temperature ")
            .trim_start_matches("SMC power ")
            .to_string();
        thermal_details.push((
            format!("{short} now"),
            match sensor.value.value() {
                Some(value) => format!("{value:.2} {}", sensor.unit),
                None => format!("Unavailable\u{1}{}", sensor.value.reason().unwrap_or("No value")),
            },
        ));
        thermal_details.push((
            format!("{short} min"),
            sensor.min.map(|value| format!("{value:.2} {}", sensor.unit)).unwrap_or_else(|| "Unavailable".into()),
        ));
        thermal_details.push((
            format!("{short} max"),
            sensor.max.map(|value| format!("{value:.2} {}", sensor.unit)).unwrap_or_else(|| "Unavailable".into()),
        ));
        thermal_details.push((
            format!("{short} acquired"),
            sensor
                .acquired_at
                .map(|at| format!("{}s ago", at.elapsed().as_secs()))
                .unwrap_or_else(|| "Unavailable".into()),
        ));
    }
    items.push(StatsItem {
        id: "thermals".to_string(),
        title: "Thermals".to_string(),
        subtitle: sensors
            .sensors
            .iter()
            .find(|sensor| sensor.unit.contains('C') || sensor.unit.contains('°'))
            .and_then(|sensor| sensor.value.value().copied())
            .map(|value| format!("{value:.1} °C"))
            .unwrap_or_else(|| "No temperature sensors".to_string()),
        series: thermal_series,
        percent: false,
        suffix: " °C",
        stacked: false,
        details: thermal_details,
        unavailable: None,
    });
    if let Some(percent) = sample.battery_percent {
        items.push(StatsItem {
            id: "battery".to_string(),
            title: "Battery".to_string(),
            subtitle: format!("{percent}%"),
            series: {
                let values = history_slice(&history.power, range);
                if values.len() >= 2 {
                    vec![ChartSeries { times: Vec::new(), name: "Charge".into(), values, color: palette.memory }]
                } else {
                    Vec::new()
                }
            },
            percent: true,
            suffix: "%",
            stacked: false,
            details: vec![
                ("Charge".into(), format!("{percent}%")),
                ("State".into(), if sample.battery_charging.unwrap_or(false) { "Charging" } else { "On battery" }.into()),
                ("Power".into(), sample.system_power_watts.map(|watts| format!("{watts:.1} W")).unwrap_or_else(|| "Unavailable".into())),
            ],
            unavailable: None,
        });
    }
    items.push(StatsItem {
        id: "power".to_string(),
        title: "Power".to_string(),
        subtitle: sensors
            .sensors
            .iter()
            .find(|sensor| sensor.name.contains("PSTR"))
            .and_then(|sensor| sensor.value.value().copied())
            .map(|value| format!("{value:.1} W"))
            .or_else(|| sample.system_power_watts.map(|value| format!("{value:.1} W")))
            .unwrap_or_else(|| "Power unavailable".into()),
        series: {
            let values = slice_last(
                &view.power_history.iter().copied().collect::<Vec<_>>(),
                range,
            );
            if values.len() >= 2 {
                vec![ChartSeries { times: Vec::new(), name: "System power".into(), values, color: palette.io_read }]
            } else {
                Vec::new()
            }
        },
        percent: false,
        suffix: " W",
        stacked: false,
        details: {
            let mut rows = Vec::new();
            let pstr = sensors
                .sensors
                .iter()
                .find(|sensor| sensor.name.contains("PSTR"))
                .and_then(|sensor| sensor.value.value().copied());
            rows.push((
                "System power".into(),
                pstr
                    .map(|value| format!("{value:.2} W"))
                    .or_else(|| sample.system_power_watts.map(|value| format!("{value:.2} W")))
                    .unwrap_or_else(|| "Unavailable\u{1}SMC PSTR is not readable".into()),
            ));
            for sensor in sensors.sensors.iter().filter(|sensor| {
                sensor.category == "power"
                    && (sensor.name.contains("PSTR")
                        || sensor.name.contains("PPBR")
                        || sensor.name.contains("PDTR")
                        || sensor.name.to_lowercase().contains("gpu"))
            }) {
                let label = if sensor.name.contains("PSTR") {
                    "System power (PSTR)".to_string()
                } else if sensor.name.contains("PDTR") {
                    "DC input (PDTR)".to_string()
                } else if sensor.name.contains("PPBR") {
                    "Battery power (PPBR)".to_string()
                } else if sensor.name.to_lowercase().contains("gpu") {
                    "GPU energy (IOReport)".to_string()
                } else {
                    sensor.name.clone()
                };
                let value = match sensor.value.value() {
                    Some(value) => format!("{value:.2} W"),
                    None => format!(
                        "Unavailable\u{1}{}",
                        sensor.value.reason().unwrap_or("No power value")
                    ),
                };
                rows.push((label, value));
            }
            rows.push((
                "Battery charge".into(),
                sample.battery_percent.map(|value| format!("{value}%")).unwrap_or_else(|| "No battery present".into()),
            ));
            rows.push((
                "AC state".into(),
                sample
                    .battery_charging
                    .map(|value| if value { "Charging".to_string() } else { "On battery".to_string() })
                    .unwrap_or_else(|| "No battery present".into()),
            ));
            rows.push((
                "Power sensors".into(),
                sensors
                    .sensors
                    .iter()
                    .filter(|sensor| sensor.category == "power")
                    .count()
                    .to_string(),
            ));
            rows.push(("Data age".into(), format!("{sensor_age}s ago")));
            rows
        },
        unavailable: None,
    });
    items.retain(|item| item.id != "disk" && item.id != "network");
    let disks = view.stores.disks.load_full();
    let physical: Vec<&uninformer_model::DiskRecord> = disks
        .disks
        .iter()
        .filter(|disk| disk.mount.reason() == Some("Physical disk (not a mount)"))
        .collect();
    let mounts: Vec<&uninformer_model::DiskRecord> = disks
        .disks
        .iter()
        .filter(|disk| disk.mount.reason() != Some("Physical disk (not a mount)"))
        .collect();
    for (_index, disk) in physical.iter().enumerate() {
        let history_pair = view.disk_history.get(&disk.device).cloned().unwrap_or_default();
        let read: Vec<f32> = history_pair.iter().map(|(read, _)| *read).collect();
        let write: Vec<f32> = history_pair.iter().map(|(_, write)| *write).collect();
        let series = if read.len() >= 2 {
            vec![
                ChartSeries { times: Vec::new(), name: "Read".into(), values: slice_last(&read, range), color: palette.io_read },
                ChartSeries { times: Vec::new(), name: "Write".into(), values: slice_last(&write, range), color: palette.io_write },
            ]
        } else {
            Vec::new()
        };
        let model = field_or_reason(&disk.model);
        let mut details = vec![
            ("Device".into(), disk.device.clone()),
            ("Model".into(), model.clone()),
            ("Media".into(), field_or_reason(&disk.media)),
            ("Interconnect".into(), field_or_reason(&disk.interconnect)),
            ("Size".into(), format_byte_field(&disk.total_bytes)),
            ("Read now".into(), format_rate_field(&disk.read_bps)),
            ("Write now".into(), format_rate_field(&disk.write_bps)),
            ("SMART".into(), field_or_reason(&disk.smart)),
        ];
        let disk_name = disk.device.trim_start_matches("disk").to_string();
        for mount in mounts.iter().filter(|mount| {
            mount
                .device
                .rsplit('/')
                .next()
                .map(|bsd| bsd == disk_name || bsd.starts_with(&format!("disk{disk_name}s")))
                .unwrap_or(false)
        }) {
            details.push((
                format!("Volume {}", field_or_reason(&mount.mount)),
                format!(
                    "{} of {} used",
                    format_byte_field(&mount.used_bytes),
                    format_byte_field(&mount.total_bytes)
                ),
            ));
        }
        items.push(StatsItem {
            id: format!("disk:{}", disk.device),
            title: format!("Disk {}", disk.device),
            subtitle: format_byte_field(&disk.total_bytes),
            series,
            percent: false,
            suffix: " B/s",
            stacked: true,
            details,
            unavailable: None,
        });
    }
    let network = view.stores.network.load_full();
    for interface in network.interfaces.iter().filter(|interface| !interface.loopback) {
        let history_pair = view.network_history.get(&interface.name).cloned().unwrap_or_default();
        let rx: Vec<f32> = history_pair.iter().map(|(rx, _)| *rx).collect();
        let tx: Vec<f32> = history_pair.iter().map(|(_, tx)| *tx).collect();
        let series = if rx.len() >= 2 {
            vec![
                ChartSeries { times: Vec::new(), name: "Receive".into(), values: slice_last(&rx, range), color: palette.net_rx },
                ChartSeries { times: Vec::new(), name: "Send".into(), values: slice_last(&tx, range), color: palette.net_tx },
            ]
        } else {
            Vec::new()
        };
        items.push(StatsItem {
            id: format!("net:{}", interface.name),
            title: if interface.kind.is_empty() || interface.kind == interface.name {
                interface.name.clone()
            } else {
                format!("{} {}", interface.kind, interface.name)
            },
            subtitle: interface.name.clone(),
            series,
            percent: false,
            suffix: " B/s",
            stacked: true,
            details: vec![
                ("Interface".into(), interface.name.clone()),
                ("Kind".into(), interface.kind.clone()),
                ("State".into(), if interface.up { "Up".into() } else { "Down".into() }),
                ("Addresses".into(), interface.addresses.join(", ")),
                ("MAC".into(), field_or_reason(&interface.mac)),
                ("MTU".into(), interface.mtu.to_string()),
                ("Link speed".into(), interface.link_speed_mbps.map(|speed| format!("{speed} Mbps")).unwrap_or_else(|| "Unavailable".into())),
                ("Media".into(), field_or_reason(&interface.media)),
                ("Receive now".into(), format_rate(interface.rx_bps)),
                ("Send now".into(), format_rate(interface.tx_bps)),
                ("Received".into(), format_bytes(interface.rx_bytes)),
                ("Sent".into(), format_bytes(interface.tx_bytes)),
                ("RX errors".into(), interface.rx_errors.to_string()),
                ("TX errors".into(), interface.tx_errors.to_string()),
                ("Drops".into(), interface.drops.to_string()),
                ("Collisions".into(), interface.collisions.to_string()),
            ],
            unavailable: None,
        });
    }
    attach_chart_times(&mut items, &history, view, range);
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
        let hover_tip = self.hover_tip.clone();
        let window_dims = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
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
            let available = (bounds.size.height.as_f32() - 38.0 - 24.0 - 2.0).max(80.0);
            let count = items.len().max(1) as f32;
            let row_height = (available / count).clamp(82.0, 240.0).floor();
            self.render_summary(&items, row_height, cx)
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
            .on_mouse_exit(cx.listener(|this, _, _, cx| {
                if this.hover_tip.take().is_some() {
                    cx.notify();
                }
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
            .when_some(hover_tip, |this, tip| {
                this.child(Shell::smart_tooltip(
                    tip.text,
                    tip.x,
                    tip.y,
                    window_dims,
                    theme,
                ))
            })
    }
}

fn short_rail_subtitle(item: &StatsItem) -> String {
    let value = item.subtitle.replace('\n', " ");
    let mut chars = value.chars();
    let short: String = chars.by_ref().take(26).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn short_rail_title(title: &str) -> String {
    let mut chars = title.chars();
    let short: String = chars.by_ref().take(15).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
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

fn rail_graph(series: &[ChartSeries], selected: bool, theme: ThemeColor) -> AnyElement {
    let background = if selected {
        theme.table_active
    } else {
        theme.background
    };
    let series = series.to_vec();
    let max = series
        .iter()
        .flat_map(|series| series.values.iter().copied())
        .fold(0.0f32, f32::max)
        .max(1.0);
    div()
        .size_full()
        .relative()
        .bg(background)
        .child(canvas(
            move |bounds, _window, _cx| (bounds, series.clone(), max),
            move |_, (bounds, series, max), window, _cx| {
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
                        let _ = window.paint_path(path, series.color);
                    }
                }
            },
        ).size_full())
        .into_any_element()
}

fn per_core_strip(
    sample: &SystemSample,
    theme: ThemeColor,
    cx: &mut Context<MonitorView>,
) -> AnyElement {
    let mut strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .h(px(30.0))
        .flex_shrink_0()
        .overflow_hidden();
    let super_count = sample
        .core_kinds
        .iter()
        .filter(|kind| **kind == CoreKind::Super)
        .count();
    let performance = sample
        .core_kinds
        .iter()
        .filter(|kind| **kind == CoreKind::Performance)
        .count();
    let efficiency = sample
        .core_kinds
        .iter()
        .filter(|kind| **kind == CoreKind::Efficiency)
        .count();
    let label = if !sample.core_kinds_resolved {
        "Cores (kind unknown)".to_string()
    } else {
        let super_part = if super_count > 0 {
            format!("{super_count}S + ")
        } else {
            String::new()
        };
        format!("Cores {super_part}{performance}P + {efficiency}E")
    };
    strip = strip.child(
        div()
            .text_size(px(11.0))
            .text_color(theme.muted_foreground)
            .w(px(if sample.core_kinds_resolved { 130.0 } else { 118.0 }))
            .whitespace_nowrap()
            .child(label),
    );
    for (index, percent) in sample.per_core.iter().enumerate() {
        let kind = sample
            .core_kinds
            .get(index)
            .copied()
            .unwrap_or(CoreKind::Unknown);
        let percent_value = *percent;
        let kind_color = match kind {
            CoreKind::Super => gpui_kit::rgb(0xc084fc).into(),
            CoreKind::Performance => gpui_kit::rgb(0x60a5fa).into(),
            CoreKind::Efficiency => gpui_kit::rgb(0x2dd4bf).into(),
            CoreKind::Unknown => theme.muted_foreground,
        };
        strip = strip.child(
            div()
                .id(ElementId::Name(format!("core-{}", index).into()))
                .w(px(30.0))
                .h(px(22.0))
                .rounded(px(2.0))
                .bg(kind_color.opacity(0.16))
                .border_1()
                .border_color(kind_color.opacity(0.75))
                .relative()
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    this.hover_tip = Some(HoverTip {
                        text: format!(
                            "{} core {index}: {percent_value:.1}%",
                            kind.label()
                        ),
                        x: event.position.x.as_f32(),
                        y: event.position.y.as_f32(),
                        at: Instant::now(),
                    });
                    cx.notify();
                }))
                .on_mouse_exit(cx.listener(|this, _, _, cx| {
                    this.hover_tip = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .bottom(px(0.0))
                        .w_full()
                        .h(px((*percent / 100.0 * 22.0).max(1.0)))
                        .bg(kind_color),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(2.0))
                        .top(px(1.0))
                        .text_size(px(9.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(format!("{}{}", kind.short(), index)),
                ),
        );
    }
    let mut legend = div().flex().flex_row().items_center().gap_2().pl_2();
    for (kind, label) in [
        (CoreKind::Efficiency, "Efficiency"),
        (CoreKind::Performance, "Performance"),
        (CoreKind::Super, "Super"),
    ] {
        if !sample.core_kinds.contains(&kind) {
            continue;
        }
        let color: Hsla = match kind {
            CoreKind::Efficiency => gpui_kit::rgb(0x2dd4bf).into(),
            CoreKind::Performance => gpui_kit::rgb(0x60a5fa).into(),
            CoreKind::Super => gpui_kit::rgb(0xc084fc).into(),
            CoreKind::Unknown => theme.muted_foreground,
        };
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .text_size(px(10.0))
                .text_color(theme.muted_foreground)
                .child(div().w(px(8.0)).h(px(8.0)).rounded(px(2.0)).bg(color))
                .child(label),
        );
    }
    strip = strip.child(legend);
    strip.into_any_element()
}
