//! Dynamic menu-bar item. The macOS backend uses `tray-icon`/NSStatusItem on
//! the GPUI main thread; no helper process is spawned.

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
    SetDisplayMode(TrayDisplayMode),
    Quit,
}

mod raster {
    use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

    pub fn cpu_icon(samples: &[f32], width: u32, height: u32) -> Option<Vec<u8>> {
        let mut pixmap = Pixmap::new(width, height)?;
        pixmap.fill(Color::TRANSPARENT);
        if samples.is_empty() {
            return Some(pixmap.data().to_vec());
        }
        let max = samples.iter().copied().fold(1.0f32, f32::max).max(1.0);
        let mut paint = Paint::default();
        paint.set_color_rgba8(0x3f, 0xb9, 0x50, 0xff);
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

    #[cfg(target_os = "macos")]
    pub fn blank_icon() -> Option<Vec<u8>> {
        let mut pixmap = Pixmap::new(40, 18)?;
        pixmap.fill(Color::TRANSPARENT);
        Some(pixmap.data().to_vec())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::Arc;

    use async_channel::{Receiver, Sender};
    use tray_icon::TrayIcon;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    use super::{TrayCommand, TrayDisplayMode, raster};

    pub struct TrayHandle {
        icon: TrayIcon,
        paused: bool,
        mode: TrayDisplayMode,
        cpu_item: MenuItem,
        mem_item: MenuItem,
        net_item: MenuItem,
        pause_item: MenuItem,
        mode_item: Submenu,
    }

    impl TrayHandle {
        pub fn install() -> Option<(Self, Receiver<TrayCommand>)> {
            Self::install_with_reason().ok()
        }

        pub fn install_with_reason() -> Result<(Self, Receiver<TrayCommand>), String> {
            Self::install_impl().ok_or_else(|| {
                "NSStatusItem/tray-icon backend unavailable".to_string()
            })
        }

        fn install_impl() -> Option<(Self, Receiver<TrayCommand>)> {
            let (sender, receiver) = async_channel::unbounded();
            install_menu_handler(sender);

            let open = MenuItem::with_id("open", "Open Unix Informer", true, None);
            let processes = MenuItem::with_id("processes", "Processes", true, None);
            let monitor = MenuItem::with_id("monitor", "System Monitor", true, None);
            let cpu_item = MenuItem::with_id("status-cpu", "CPU --", false, None);
            let mem_item = MenuItem::with_id("status-mem", "Memory --", false, None);
            let net_item = MenuItem::with_id("status-net", "Network --", false, None);
            let pause_item = MenuItem::with_id("pause", "Pause", true, None);
            let graph = MenuItem::with_id("mode-graph", "Graph", true, None);
            let text = MenuItem::with_id("mode-text", "Text", true, None);
            let both = MenuItem::with_id("mode-both", "Graph and text", true, None);
            let mode_item = Submenu::with_items(
                "Tray display",
                true,
                &[&graph, &text, &both],
            )
            .ok()?;
            let rules = MenuItem::with_id("rules", "Highlight rules", true, None);
            let settings = MenuItem::with_id("settings", "Settings", true, None);
            let quit = MenuItem::with_id("quit", "Quit Unix Informer", true, None);
            let menu = Menu::new();
            menu.append(&open).ok()?;
            menu.append(&processes).ok()?;
            menu.append(&monitor).ok()?;
            menu.append(&PredefinedMenuItem::separator()).ok()?;
            menu.append(&cpu_item).ok()?;
            menu.append(&mem_item).ok()?;
            menu.append(&net_item).ok()?;
            menu.append(&PredefinedMenuItem::separator()).ok()?;
            menu.append(&pause_item).ok()?;
            menu.append(&mode_item).ok()?;
            menu.append(&rules).ok()?;
            menu.append(&settings).ok()?;
            menu.append(&PredefinedMenuItem::separator()).ok()?;
            menu.append(&quit).ok()?;

            let blank = tray_icon::Icon::from_rgba(vec![0, 0, 0, 0], 1, 1).ok()?;
            let icon = tray_icon::TrayIconBuilder::new()
                .with_icon(blank)
                .with_title("CPU --")
                .with_tooltip("Unix Informer")
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(true)
                .build()
                .ok()?;
            Some((
                Self {
                    icon,
                    paused: false,
                    mode: TrayDisplayMode::Both,
                    cpu_item,
                    mem_item,
                    net_item,
                    pause_item,
                    mode_item,
                },
                receiver,
            ))
        }

        pub fn set_paused(&mut self, paused: bool) {
            self.paused = paused;
            self.pause_item.set_text(if paused { "Resume" } else { "Pause" });
        }

        pub fn set_display_mode(&mut self, mode: TrayDisplayMode) {
            self.mode = mode;
            self.mode_item.set_text(format!("Tray display: {}", mode.label()));
        }

        pub fn update(
            &mut self,
            cpu_percent: f32,
            memory_percent: f32,
            net_rx_bps: f64,
            net_tx_bps: f64,
            samples: &[f32],
        ) {
            self.cpu_item.set_text(format!("CPU {cpu_percent:.0}%"));
            self.mem_item.set_text(format!("Memory {memory_percent:.0}%"));
            self.net_item.set_text(format!(
                "Network down {} up {}",
                uninformer_model::format_rate(net_rx_bps),
                uninformer_model::format_rate(net_tx_bps)
            ));
            let state = if self.paused { " (paused)" } else { "" };
            let title = match self.mode {
                TrayDisplayMode::Graph => None,
                TrayDisplayMode::Text => Some(format!("CPU {cpu_percent:.0}%{state}")),
                TrayDisplayMode::Both => Some(format!("CPU {cpu_percent:.0}%{state}")),
            };
            self.icon.set_title(title.as_deref());
            let data = match self.mode {
                TrayDisplayMode::Text => raster::blank_icon(),
                TrayDisplayMode::Graph | TrayDisplayMode::Both => raster::cpu_icon(samples, 40, 18),
            };
            if let Some(rgba) = data {
                if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, 40, 18) {
                    let _ = self.icon.set_icon(Some(icon));
                }
            }
        }
    }

    fn install_menu_handler(sender: Sender<TrayCommand>) {
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let command = match event.id.as_ref() {
                "open" => TrayCommand::OpenMain,
                "processes" => TrayCommand::OpenProcesses,
                "monitor" => TrayCommand::OpenMonitor,
                "pause" => TrayCommand::TogglePause,
                "mode-graph" => TrayCommand::SetDisplayMode(TrayDisplayMode::Graph),
                "mode-text" => TrayCommand::SetDisplayMode(TrayDisplayMode::Text),
                "mode-both" => TrayCommand::SetDisplayMode(TrayDisplayMode::Both),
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
    use std::sync::{Mutex, OnceLock};

    use async_channel::{Receiver, Sender};
    use ksni::Tray;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{MenuItem, StandardItem, SubMenu};

    use super::{TrayCommand, TrayDisplayMode, raster};

    fn last_error() -> &'static Mutex<Option<String>> {
        static LAST: OnceLock<Mutex<Option<String>>> = OnceLock::new();
        LAST.get_or_init(|| Mutex::new(None))
    }

    pub fn last_install_error() -> Option<String> {
        last_error().lock().ok().and_then(|slot| slot.clone())
    }

    struct LinuxTray {
        sender: Sender<TrayCommand>,
        paused: bool,
        mode: TrayDisplayMode,
        cpu_percent: f32,
        memory_percent: f32,
        net_rx_bps: f64,
        net_tx_bps: f64,
        samples: Vec<f32>,
    }

    impl Tray for LinuxTray {
        const MENU_ON_ACTIVATE: bool = true;

        fn id(&self) -> String {
            "uninformer".to_string()
        }

        fn title(&self) -> String {
            let state = if self.paused { " (paused)" } else { "" };
            match self.mode {
                TrayDisplayMode::Graph => String::new(),
                TrayDisplayMode::Text | TrayDisplayMode::Both => {
                    format!("CPU {:.0}%{state}", self.cpu_percent)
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
            let Some(rgba) = raster::cpu_icon(&self.samples, 22, 22) else {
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
            let open = self.sender.clone();
            let processes = self.sender.clone();
            let monitor = self.sender.clone();
            let pause = self.sender.clone();
            let graph = self.sender.clone();
            let text = self.sender.clone();
            let both = self.sender.clone();
            let rules = self.sender.clone();
            let settings = self.sender.clone();
            let quit = self.sender.clone();
            let item = |label: &str, sender: Sender<TrayCommand>, command: TrayCommand| {
                MenuItem::Standard(StandardItem {
                    label: label.to_string(),
                    activate: Box::new(move |_| {
                        let _ = sender.send_blocking(command);
                    }),
                    ..Default::default()
                })
            };
            let mut status_cpu = StandardItem {
                label: format!("CPU {:.0}%", self.cpu_percent),
                enabled: false,
                ..Default::default()
            };
            status_cpu.visible = true;
            let mut status_mem = StandardItem {
                label: format!("Memory {:.0}%", self.memory_percent),
                enabled: false,
                ..Default::default()
            };
            status_mem.visible = true;
            let mut status_net = StandardItem {
                label: format!(
                    "Network down {} up {}",
                    format_rate(self.net_rx_bps),
                    format_rate(self.net_tx_bps)
                ),
                enabled: false,
                ..Default::default()
            };
            status_net.visible = true;
            let display_menu = SubMenu {
                label: "Tray display".to_string(),
                submenu: vec![
                    item("Graph", graph, TrayCommand::SetDisplayMode(TrayDisplayMode::Graph)),
                    item("Text", text, TrayCommand::SetDisplayMode(TrayDisplayMode::Text)),
                    item("Graph and text", both, TrayCommand::SetDisplayMode(TrayDisplayMode::Both)),
                ],
                ..Default::default()
            };
            vec![
                item("Open Unix Informer", open, TrayCommand::OpenMain),
                item("Processes", processes, TrayCommand::OpenProcesses),
                item("System Monitor", monitor, TrayCommand::OpenMonitor),
                MenuItem::Separator,
                MenuItem::Standard(status_cpu),
                MenuItem::Standard(status_mem),
                MenuItem::Standard(status_net),
                MenuItem::Separator,
                item("Pause / Resume", pause, TrayCommand::TogglePause),
                MenuItem::SubMenu(display_menu),
                item("Highlight rules", rules, TrayCommand::OpenRules),
                item("Settings", settings, TrayCommand::OpenSettings),
                MenuItem::Separator,
                item("Quit Unix Informer", quit, TrayCommand::Quit),
            ]
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.sender.send_blocking(TrayCommand::OpenMain);
        }
    }

    pub struct TrayHandle {
        handle: Handle<LinuxTray>,
    }

    impl TrayHandle {
        pub fn install() -> Option<(Self, Receiver<TrayCommand>)> {
            Self::install_with_reason().ok()
        }

        pub fn install_with_reason() -> Result<(Self, Receiver<TrayCommand>), String> {
            let (sender, receiver) = async_channel::unbounded();
            let tray = LinuxTray {
                sender,
                paused: false,
                mode: TrayDisplayMode::Both,
                cpu_percent: 0.0,
                memory_percent: 0.0,
                net_rx_bps: 0.0,
                net_tx_bps: 0.0,
                samples: Vec::new(),
            };
            match tray.spawn() {
                Ok(handle) => {
                    *last_error().lock().unwrap() = None;
                    Ok((Self { handle }, receiver))
                }
                Err(err) => {
                    let reason = format!(
                        "StatusNotifierWatcher unavailable or rejected the item: {err}"
                    );
                    *last_error().lock().unwrap() = Some(reason.clone());
                    Err(reason)
                }
            }
        }

        pub fn set_paused(&mut self, paused: bool) {
            let _ = self.handle.update(|tray| tray.paused = paused);
        }

        pub fn set_display_mode(&mut self, mode: TrayDisplayMode) {
            let _ = self.handle.update(|tray| tray.mode = mode);
        }

        pub fn update(
            &mut self,
            cpu_percent: f32,
            memory_percent: f32,
            net_rx_bps: f64,
            net_tx_bps: f64,
            samples: &[f32],
        ) {
            let samples = samples.to_vec();
            let _ = self.handle.update(|tray| {
                tray.cpu_percent = cpu_percent;
                tray.memory_percent = memory_percent;
                tray.net_rx_bps = net_rx_bps;
                tray.net_tx_bps = net_tx_bps;
                tray.samples = samples;
            });
        }
    }

    fn format_rate(bytes_per_sec: f64) -> String {
        const UNITS: [&str; 5] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s"];
        let mut value = bytes_per_sec.max(0.0);
        let mut unit = 0;
        while value >= 1024.0 && unit + 1 < UNITS.len() {
            value /= 1024.0;
            unit += 1;
        }
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use async_channel::Receiver;

    use super::TrayCommand;

    pub struct TrayHandle;

    impl TrayHandle {
        pub fn install() -> Option<(Self, Receiver<TrayCommand>)> {
            None
        }

        pub fn install_with_reason() -> Result<(Self, Receiver<TrayCommand>), String> {
            Err("no tray backend for this platform".to_string())
        }

        pub fn set_paused(&mut self, _paused: bool) {}

        pub fn update(&mut self, _cpu_percent: f32, _samples: &[f32]) {}
    }
}

pub use platform::TrayHandle;

#[cfg(target_os = "linux")]
pub use platform::last_install_error;

#[cfg(not(target_os = "linux"))]
pub fn last_install_error() -> Option<String> {
    None
}
