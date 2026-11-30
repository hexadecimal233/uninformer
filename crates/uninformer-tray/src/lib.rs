//! Dynamic menu-bar items. Each enabled metric owns its own NSStatusItem /
//! StatusNotifierItem; nothing is merged. The macOS backend uses
//! `tray-icon` on the GPUI main thread; Linux uses ksni. No helper process.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayDisplayMode {
    Graph,
    Text,
    Both,
}

impl TrayDisplayMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::Text => "Text",
            Self::Both => "Graph and text",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Graph => "graph",
            Self::Text => "text",
            Self::Both => "both",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "graph" => Self::Graph,
            "text" => Self::Text,
            _ => Self::Both,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrayMetric {
    Cpu,
    Memory,
    Network,
    Disk,
    Gpu,
    Sensors,
}

impl TrayMetric {
    pub const ALL: [Self; 6] = [
        Self::Cpu,
        Self::Memory,
        Self::Network,
        Self::Disk,
        Self::Gpu,
        Self::Sensors,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Network => "network",
            Self::Disk => "disk",
            Self::Gpu => "gpu",
            Self::Sensors => "sensors",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|metric| metric.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Network => "Network",
            Self::Disk => "Disk",
            Self::Gpu => "GPU",
            Self::Sensors => "Sensors",
        }
    }

    pub fn color(self) -> (u8, u8, u8) {
        match self {
            Self::Cpu => (0x3f, 0xb9, 0x50),
            Self::Memory => (0x60, 0xa5, 0xfa),
            Self::Network => (0x2d, 0xd4, 0xbf),
            Self::Disk => (0xfb, 0xbf, 0x24),
            Self::Gpu => (0xc0, 0x84, 0xfc),
            Self::Sensors => (0xfb, 0x92, 0x3c),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayItemConfig {
    pub metric: TrayMetric,
    pub mode: TrayDisplayMode,
}

impl TrayItemConfig {
    pub fn new(metric: TrayMetric, mode: TrayDisplayMode) -> Self {
        Self { metric, mode }
    }
}

impl Default for TrayItemConfig {
    fn default() -> Self {
        Self {
            metric: TrayMetric::Cpu,
            mode: TrayDisplayMode::Both,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayCommand {
    OpenMain,
    OpenProcesses,
    OpenMonitor,
    OpenSettings,
    OpenRules,
    TogglePause,
    SetDisplayMode(TrayMetric, TrayDisplayMode),
    Quit,
}

/// One sampling tick for every configured item. Slices are already scaled to
/// 0..100 for percentages and bytes/second for rates.
#[derive(Clone, Copy, Default)]
pub struct TrayUpdate<'a> {
    pub cpu_percent: f32,
    pub memory_percent: f32,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub gpu_percent: Option<f32>,
    pub sensor_value: Option<f32>,
    pub sensor_unit: &'a str,
    pub cpu_history: &'a [f32],
    pub mem_history: &'a [f32],
    pub net_history: &'a [f32],
    pub disk_history: &'a [f32],
    pub gpu_history: &'a [f32],
}

fn short_rate(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        "0".to_string()
    } else if bps >= 1_048_576.0 {
        format!("{:.0}M", bps / 1_048_576.0)
    } else if bps >= 1024.0 {
        format!("{:.0}K", bps / 1024.0)
    } else {
        format!("{bps:.0}")
    }
}

impl TrayUpdate<'_> {
    fn history(&self, metric: TrayMetric) -> &[f32] {
        match metric {
            TrayMetric::Cpu => self.cpu_history,
            TrayMetric::Memory => self.mem_history,
            TrayMetric::Network => self.net_history,
            TrayMetric::Disk => self.disk_history,
            TrayMetric::Gpu => self.gpu_history,
            TrayMetric::Sensors => &[],
        }
    }

    fn title(&self, metric: TrayMetric, paused: bool) -> String {
        let state = if paused { " (paused)" } else { "" };
        let body = match metric {
            TrayMetric::Cpu => format!("CPU {:.0}%", self.cpu_percent),
            TrayMetric::Memory => format!("Mem {:.0}%", self.memory_percent),
            TrayMetric::Network => format!(
                "N {}/{}",
                short_rate(self.net_rx_bps),
                short_rate(self.net_tx_bps)
            ),
            TrayMetric::Disk => format!(
                "Disk R {} W {}",
                uninformer_model::format_rate(self.disk_read_bps),
                uninformer_model::format_rate(self.disk_write_bps)
            ),
            TrayMetric::Gpu => match self.gpu_percent {
                Some(value) => format!("GPU {value:.0}%"),
                None => "GPU —".to_string(),
            },
            TrayMetric::Sensors => match self.sensor_value {
                Some(value) => format!("{value:.1}{}", self.sensor_unit),
                None => "Sensors —".to_string(),
            },
        };
        format!("{body}{state}")
    }

    fn menu_line(&self, metric: TrayMetric) -> String {
        match metric {
            TrayMetric::Cpu => format!("CPU {:.1}%", self.cpu_percent),
            TrayMetric::Memory => format!("Memory {:.1}%", self.memory_percent),
            TrayMetric::Network => format!(
                "Network down {} up {}",
                uninformer_model::format_rate(self.net_rx_bps),
                uninformer_model::format_rate(self.net_tx_bps)
            ),
            TrayMetric::Disk => format!(
                "Disk read {} write {}",
                uninformer_model::format_rate(self.disk_read_bps),
                uninformer_model::format_rate(self.disk_write_bps)
            ),
            TrayMetric::Gpu => match self.gpu_percent {
                Some(value) => format!("GPU {value:.1}%"),
                None => "GPU unavailable".to_string(),
            },
            TrayMetric::Sensors => match self.sensor_value {
                Some(value) => format!("Sensors max {value:.1}{}", self.sensor_unit),
                None => "Sensors unavailable".to_string(),
            },
        }
    }
}

mod raster {
    use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

    pub fn metric_icon(
        samples: &[f32],
        color: (u8, u8, u8),
        width: u32,
        height: u32,
    ) -> Option<Vec<u8>> {
        let mut pixmap = Pixmap::new(width, height)?;
        pixmap.fill(Color::TRANSPARENT);
        if samples.is_empty() {
            return Some(pixmap.data().to_vec());
        }
        let max = samples.iter().copied().fold(1.0f32, f32::max).max(1.0);
        let mut paint = Paint::default();
        paint.set_color_rgba8(color.0, color.1, color.2, 0xff);
        let mut path = PathBuilder::new();
        let w = width as f32;
        let h = height as f32;
        path.move_to(0.0, h);
        for (index, sample) in samples.iter().enumerate() {
            let x = if samples.len() <= 1 {
                0.0
            } else {
                index as f32 / (samples.len() - 1) as f32 * w
            };
            let y = h - (sample.clamp(0.0, max) / max) * (h - 2.0) - 1.0;
            path.line_to(x, y);
        }
        path.line_to(w, h);
        path.close();
        if let Some(path) = path.finish() {
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        Some(pixmap.data().to_vec())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::Arc;

    use async_channel::{Receiver, Sender};
    use tray_icon::TrayIcon;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    use super::{
        TrayCommand, TrayDisplayMode, TrayItemConfig, TrayMetric, TrayUpdate, raster,
    };

    struct Entry {
        metric: TrayMetric,
        icon: TrayIcon,
        mode: TrayDisplayMode,
        status_item: MenuItem,
        mode_title: Submenu,
        pause_item: MenuItem,
    }

    pub struct TrayHandle {
        entries: Vec<Entry>,
        paused: bool,
    }

    impl TrayHandle {
        pub fn install(config: &[TrayItemConfig]) -> Option<(Self, Receiver<TrayCommand>)> {
            Self::install_with_reason(config).ok()
        }

        pub fn install_with_reason(
            config: &[TrayItemConfig],
        ) -> Result<(Self, Receiver<TrayCommand>), String> {
            Self::install_impl(config).ok_or_else(|| {
                "NSStatusItem/tray-icon backend unavailable".to_string()
            })
        }

        fn install_impl(
            config: &[TrayItemConfig],
        ) -> Option<(Self, Receiver<TrayCommand>)> {
            if config.is_empty() {
                return None;
            }
            let (sender, receiver) = async_channel::unbounded();
            install_menu_handler(sender);
            let mut entries = Vec::new();
            for item in config {
                let metric = item.metric;
                let mode = item.mode;
                let key = metric.key();
                let open = MenuItem::with_id(format!("{key}:open"), "Open Uninformer", true, None);
                let processes = MenuItem::with_id(format!("{key}:processes"), "Processes", true, None);
                let monitor = MenuItem::with_id(format!("{key}:monitor"), "System Monitor", true, None);
                let status_item = MenuItem::with_id(
                    format!("{key}:status"),
                    format!("{} --", metric.label()),
                    false,
                    None,
                );
                let pause_item = MenuItem::with_id(format!("{key}:pause"), "Pause", true, None);
                let graph = MenuItem::with_id(
                    format!("{key}:mode-graph"),
                    "Graph",
                    true,
                    None,
                );
                let text = MenuItem::with_id(format!("{key}:mode-text"), "Text", true, None);
                let both = MenuItem::with_id(
                    format!("{key}:mode-both"),
                    "Graph and text",
                    true,
                    None,
                );
                let mode_title = Submenu::with_items(
                    format!("{} display: {}", metric.label(), mode.label()),
                    true,
                    &[&graph, &text, &both],
                )
                .ok()?;
                let rules = MenuItem::with_id(format!("{key}:rules"), "Highlight rules", true, None);
                let settings = MenuItem::with_id(format!("{key}:settings"), "Settings", true, None);
                let quit = MenuItem::with_id(format!("{key}:quit"), "Quit Uninformer", true, None);
                let menu = Menu::new();
                menu.append(&open).ok()?;
                menu.append(&processes).ok()?;
                menu.append(&monitor).ok()?;
                menu.append(&PredefinedMenuItem::separator()).ok()?;
                menu.append(&status_item).ok()?;
                menu.append(&PredefinedMenuItem::separator()).ok()?;
                menu.append(&pause_item).ok()?;
                menu.append(&mode_title).ok()?;
                menu.append(&rules).ok()?;
                menu.append(&settings).ok()?;
                menu.append(&PredefinedMenuItem::separator()).ok()?;
                menu.append(&quit).ok()?;

                let blank = tray_icon::Icon::from_rgba(vec![0, 0, 0, 0], 1, 1).ok()?;
                let icon = tray_icon::TrayIconBuilder::new()
                    .with_icon(blank)
                    .with_title(format!("{} --", metric.label()))
                    .with_tooltip(format!("Uninformer {}", metric.label()))
                    .with_menu(Box::new(menu))
                    .with_menu_on_left_click(true)
                    .build()
                    .ok()?;
                let _ = icon.set_visible(true);
                entries.push(Entry {
                    metric,
                    icon,
                    mode,
                    status_item,
                    mode_title,
                    pause_item,
                });
            }
            Some((Self { entries, paused: false }, receiver))
        }

        pub fn set_paused(&mut self, paused: bool) {
            if self.paused == paused {
                return;
            }
            self.paused = paused;
            for entry in &self.entries {
                entry
                    .pause_item
                    .set_text(if paused { "Resume" } else { "Pause" });
            }
        }

        pub fn set_display_mode(&mut self, metric: TrayMetric, mode: TrayDisplayMode) {
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.metric == metric) {
                entry.mode = mode;
                entry
                    .mode_title
                    .set_text(format!("{} display: {}", metric.label(), mode.label()));
            }
        }

        pub fn modes(&self) -> Vec<(TrayMetric, TrayDisplayMode)> {
            self.entries
                .iter()
                .map(|entry| (entry.metric, entry.mode))
                .collect()
        }

        pub fn update(&mut self, update: TrayUpdate<'_>) {
            for entry in &mut self.entries {
                let metric = entry.metric;
                entry.status_item.set_text(update.menu_line(metric));
                let title = match entry.mode {
                    TrayDisplayMode::Graph => None,
                    TrayDisplayMode::Text | TrayDisplayMode::Both => {
                        Some(update.title(metric, self.paused))
                    }
                };
                entry.icon.set_title(title.as_deref());
                let data = match entry.mode {
                    TrayDisplayMode::Text => None,
                    TrayDisplayMode::Graph | TrayDisplayMode::Both => raster::metric_icon(
                        update.history(metric),
                        metric.color(),
                        40,
                        18,
                    ),
                };
                match data {
                    Some(rgba) => {
                        if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, 40, 18) {
                            let _ = entry.icon.set_icon(Some(icon));
                        }
                    }
                    None => {
                        if let Ok(icon) =
                            tray_icon::Icon::from_rgba(vec![0, 0, 0, 0], 40, 18)
                        {
                            let _ = entry.icon.set_icon(Some(icon));
                        }
                    }
                }
            }
        }
    }

    fn install_menu_handler(sender: Sender<TrayCommand>) {
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let id = event.id.as_ref();
            let (metric_key, action) = match id.split_once(':') {
                Some(parts) => parts,
                None => return,
            };
            let Some(metric) = TrayMetric::from_key(metric_key) else {
                return;
            };
            let command = match action {
                "open" => TrayCommand::OpenMain,
                "processes" => TrayCommand::OpenProcesses,
                "monitor" => TrayCommand::OpenMonitor,
                "pause" => TrayCommand::TogglePause,
                "mode-graph" => TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Graph),
                "mode-text" => TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Text),
                "mode-both" => TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Both),
                "rules" => TrayCommand::OpenRules,
                "settings" => TrayCommand::OpenSettings,
                "quit" => TrayCommand::Quit,
                _ => return,
            };
            let _ = sender.send_blocking(command);
        })));
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::{LazyLock, Mutex};

    use async_channel::{Receiver, Sender};
    use ksni::Tray;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{MenuItem, StandardItem, SubMenu};

    use super::{TrayCommand, TrayDisplayMode, TrayItemConfig, TrayMetric, TrayUpdate, raster};

    static LAST_ERROR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

    pub fn last_install_error() -> Option<String> {
        LAST_ERROR.lock().ok().and_then(|slot| slot.clone())
    }

    struct LinuxTray {
        metric: TrayMetric,
        mode: TrayDisplayMode,
        sender: Sender<TrayCommand>,
        paused: bool,
        update: OwnedUpdate,
    }

    #[derive(Clone, Default)]
    struct OwnedUpdate {
        cpu_percent: f32,
        memory_percent: f32,
        net_rx_bps: f64,
        net_tx_bps: f64,
        disk_read_bps: f64,
        disk_write_bps: f64,
        gpu_percent: Option<f32>,
        sensor_value: Option<f32>,
        sensor_unit: String,
        cpu_history: Vec<f32>,
        mem_history: Vec<f32>,
        net_history: Vec<f32>,
        disk_history: Vec<f32>,
        gpu_history: Vec<f32>,
    }

    impl OwnedUpdate {
        fn apply(&mut self, update: TrayUpdate<'_>) {
            self.cpu_percent = update.cpu_percent;
            self.memory_percent = update.memory_percent;
            self.net_rx_bps = update.net_rx_bps;
            self.net_tx_bps = update.net_tx_bps;
            self.disk_read_bps = update.disk_read_bps;
            self.disk_write_bps = update.disk_write_bps;
            self.gpu_percent = update.gpu_percent;
            self.sensor_value = update.sensor_value;
            self.sensor_unit = update.sensor_unit.to_string();
            self.cpu_history = update.cpu_history.to_vec();
            self.mem_history = update.mem_history.to_vec();
            self.net_history = update.net_history.to_vec();
            self.disk_history = update.disk_history.to_vec();
            self.gpu_history = update.gpu_history.to_vec();
        }

        fn as_update(&self) -> TrayUpdate<'_> {
            TrayUpdate {
                cpu_percent: self.cpu_percent,
                memory_percent: self.memory_percent,
                net_rx_bps: self.net_rx_bps,
                net_tx_bps: self.net_tx_bps,
                disk_read_bps: self.disk_read_bps,
                disk_write_bps: self.disk_write_bps,
                gpu_percent: self.gpu_percent,
                sensor_value: self.sensor_value,
                sensor_unit: &self.sensor_unit,
                cpu_history: &self.cpu_history,
                mem_history: &self.mem_history,
                net_history: &self.net_history,
                disk_history: &self.disk_history,
                gpu_history: &self.gpu_history,
            }
        }

        fn history(&self, metric: TrayMetric) -> &[f32] {
            match metric {
                TrayMetric::Cpu => &self.cpu_history,
                TrayMetric::Memory => &self.mem_history,
                TrayMetric::Network => &self.net_history,
                TrayMetric::Disk => &self.disk_history,
                TrayMetric::Gpu => &self.gpu_history,
                TrayMetric::Sensors => &[],
            }
        }
    }

    impl Tray for LinuxTray {
        const MENU_ON_ACTIVATE: bool = true;

        fn id(&self) -> String {
            format!("uninformer-{}", self.metric.key())
        }

        fn title(&self) -> String {
            match self.mode {
                TrayDisplayMode::Graph => String::new(),
                TrayDisplayMode::Text | TrayDisplayMode::Both => {
                    self.update.as_update().title(self.metric, self.paused)
                }
            }
        }

        fn status(&self) -> ksni::Status {
            if self.paused {
                ksni::Status::Passive
            } else {
                ksni::Status::Active
            }
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            if matches!(self.mode, TrayDisplayMode::Text) {
                return Vec::new();
            }
            let Some(rgba) =
                raster::metric_icon(self.update.history(self.metric), self.metric.color(), 22, 22)
            else {
                return Vec::new();
            };
            let mut argb = Vec::with_capacity(rgba.len());
            for pixel in rgba.chunks_exact(4) {
                argb.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
            }
            vec![ksni::Icon {
                width: 22,
                height: 22,
                data: argb,
            }]
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let sender = self.sender.clone();
            let item = |label: &str, command: TrayCommand| {
                let sender = sender.clone();
                MenuItem::Standard(StandardItem {
                    label: label.to_string(),
                    activate: Box::new(move |_| {
                        let _ = sender.send_blocking(command.clone());
                    }),
                    ..Default::default()
                })
            };
            let mut status = StandardItem {
                label: self.update.as_update().menu_line(self.metric),
                enabled: false,
                ..Default::default()
            };
            status.visible = true;
            let metric = self.metric;
            let display_menu = SubMenu {
                label: format!("{} display: {}", metric.label(), self.mode.label()),
                submenu: vec![
                    item(
                        "Graph",
                        TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Graph),
                    ),
                    item(
                        "Text",
                        TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Text),
                    ),
                    item(
                        "Graph and text",
                        TrayCommand::SetDisplayMode(metric, TrayDisplayMode::Both),
                    ),
                ],
                ..Default::default()
            };
            vec![
                item("Open Uninformer", TrayCommand::OpenMain),
                item("Processes", TrayCommand::OpenProcesses),
                item("System Monitor", TrayCommand::OpenMonitor),
                MenuItem::Separator,
                MenuItem::Standard(status),
                MenuItem::Separator,
                item("Pause / Resume", TrayCommand::TogglePause),
                MenuItem::SubMenu(display_menu),
                item("Highlight rules", TrayCommand::OpenRules),
                item("Settings", TrayCommand::OpenSettings),
                MenuItem::Separator,
                item("Quit Uninformer", TrayCommand::Quit),
            ]
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.sender.send_blocking(TrayCommand::OpenMain);
        }
    }

    pub struct TrayHandle {
        handles: Vec<Handle<LinuxTray>>,
        modes: Vec<(TrayMetric, TrayDisplayMode)>,
    }

    impl TrayHandle {
        pub fn install(config: &[TrayItemConfig]) -> Option<(Self, Receiver<TrayCommand>)> {
            Self::install_with_reason(config).ok()
        }

        pub fn install_with_reason(
            config: &[TrayItemConfig],
        ) -> Result<(Self, Receiver<TrayCommand>), String> {
            if config.is_empty() {
                return Err("no tray items enabled".to_string());
            }
            let (sender, receiver) = async_channel::unbounded();
            let mut handles = Vec::new();
            let mut modes = Vec::new();
            for item in config {
                let tray = LinuxTray {
                    metric: item.metric,
                    mode: item.mode,
                    sender: sender.clone(),
                    paused: false,
                    update: OwnedUpdate::default(),
                };
                match tray.spawn() {
                    Ok(handle) => {
                        handles.push(handle);
                        modes.push((item.metric, item.mode));
                    }
                    Err(err) => {
                        let reason = format!(
                            "StatusNotifierWatcher rejected {}: {err}",
                            item.metric.label()
                        );
                        *LAST_ERROR.lock().unwrap() = Some(reason.clone());
                        return Err(reason);
                    }
                }
            }
            *LAST_ERROR.lock().unwrap() = None;
            Ok((Self { handles, modes }, receiver))
        }

        pub fn set_paused(&mut self, paused: bool) {
            for handle in &mut self.handles {
                let _ = handle.update(|tray| tray.paused = paused);
            }
        }

        pub fn set_display_mode(&mut self, metric: TrayMetric, mode: TrayDisplayMode) {
            for (index, handle) in self.handles.iter_mut().enumerate() {
                if self.modes.get(index).map(|entry| entry.0) == Some(metric) {
                    let _ = handle.update(|tray| tray.mode = mode);
                    if let Some(entry) = self.modes.get_mut(index) {
                        entry.1 = mode;
                    }
                }
            }
        }

        pub fn modes(&self) -> Vec<(TrayMetric, TrayDisplayMode)> {
            self.modes.clone()
        }

        pub fn update(&mut self, update: TrayUpdate<'_>) {
            for handle in &mut self.handles {
                let _ = handle.update(|tray| tray.update.apply(update));
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use async_channel::Receiver;

    use super::{TrayCommand, TrayDisplayMode, TrayItemConfig, TrayMetric, TrayUpdate};

    pub struct TrayHandle;

    impl TrayHandle {
        pub fn install(_config: &[TrayItemConfig]) -> Option<(Self, Receiver<TrayCommand>)> {
            None
        }

        pub fn install_with_reason(
            _config: &[TrayItemConfig],
        ) -> Result<(Self, Receiver<TrayCommand>), String> {
            Err("no tray backend for this platform".to_string())
        }

        pub fn set_paused(&mut self, _paused: bool) {}

        pub fn set_display_mode(&mut self, _metric: TrayMetric, _mode: TrayDisplayMode) {}

        pub fn modes(&self) -> Vec<(TrayMetric, TrayDisplayMode)> {
            Vec::new()
        }

        pub fn update(&mut self, _update: TrayUpdate<'_>) {}
    }
}

pub use platform::TrayHandle;

#[cfg(target_os = "linux")]
pub use platform::last_install_error;

#[cfg(not(target_os = "linux"))]
pub fn last_install_error() -> Option<String> {
    None
}
