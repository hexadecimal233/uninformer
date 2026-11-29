//! Dynamic menu-bar icon. The macOS backend uses `tray-icon`/NSStatusItem on
//! the GPUI main thread; no helper process is spawned.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    OpenMain,
    OpenMonitor,
    TogglePause,
    Quit,
}

#[cfg(target_os = "macos")]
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
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::Arc;

    use async_channel::{Receiver, Sender};
    use tray_icon::TrayIcon;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};

    use super::{TrayCommand, raster};

    pub struct TrayHandle {
        icon: TrayIcon,
        paused: bool,
    }

    impl TrayHandle {
        pub fn install() -> Option<(Self, Receiver<TrayCommand>)> {
            let (sender, receiver) = async_channel::unbounded();
            install_menu_handler(sender);

            let open = MenuItem::with_id("open", "Open Unix Informer", true, None);
            let monitor = MenuItem::with_id("monitor", "System Monitor…", true, None);
            let pause = MenuItem::with_id("pause", "Pause / Resume", true, None);
            let quit = MenuItem::with_id("quit", "Quit Unix Informer", true, None);
            let menu = Menu::new();
            menu.append(&open).ok()?;
            menu.append(&monitor).ok()?;
            menu.append(&Separator::item()).ok()?;
            menu.append(&pause).ok()?;
            menu.append(&Separator::item()).ok()?;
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
                },
                receiver,
            ))
        }

        pub fn set_paused(&mut self, paused: bool) {
            self.paused = paused;
        }

        pub fn update(&mut self, cpu_percent: f32, samples: &[f32]) {
            let title = if self.paused {
                "CPU ⏸".to_string()
            } else {
                format!("CPU {cpu_percent:.0}%")
            };
            self.icon.set_title(Some(title));
            if let Some(rgba) = raster::cpu_icon(samples, 40, 18) {
                if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, 40, 18) {
                    let _ = self.icon.set_icon(Some(icon));
                }
            }
        }
    }

    struct Separator;
    impl Separator {
        fn item() -> PredefinedMenuItem {
            PredefinedMenuItem::separator()
        }
    }

    fn install_menu_handler(sender: Sender<TrayCommand>) {
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let command = match event.id.as_ref() {
                "open" => TrayCommand::OpenMain,
                "monitor" => TrayCommand::OpenMonitor,
                "pause" => TrayCommand::TogglePause,
                "quit" => TrayCommand::Quit,
                _ => return,
            };
            let _ = sender.send_blocking(command);
        })));
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use async_channel::Receiver;

    use super::TrayCommand;

    /// No status-item backend is wired outside macOS yet; report absence
    /// instead of showing a tray affordance that does nothing.
    pub struct TrayHandle;

    impl TrayHandle {
        pub fn install() -> Option<(Self, Receiver<TrayCommand>)> {
            None
        }

        pub fn set_paused(&mut self, _paused: bool) {}

        pub fn update(&mut self, _cpu_percent: f32, _samples: &[f32]) {}
    }
}

pub use platform::TrayHandle;
