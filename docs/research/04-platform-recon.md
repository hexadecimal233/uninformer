# 04 — Platform Recon: GPUI Kit + Native macOS/Linux Monitoring

Date: 2026-11-30
Host: macOS 27.3 (Build 26C5047e), Mac17,5, Apple A18 Pro, 6 cores, 8 GB, arm64
Purpose: decide the UI stack and native data sources for a System Informer-like monitor.
Status: GPUI window and in-process NSStatusItem both proven to run; no application code written yet.

---

## 1. Build environment

| Item | Value |
|---|---|
| rustc | `1.100.1 (20ddd0171 2026-11-25)`, host `aarch64-apple-darwin`, LLVM 23.1.5 |
| cargo | `1.100.1 (3acc79c0c 2026-11-05)` |
| `xcode-select -p` | `/Applications/Xcode.app/Contents/Developer` (full Xcode, not standalone CLT) |
| Xcode | `27.2 (27B52)` |
| SDK | `macosx27.2`, at `/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk` |
| `xcrun --show-sdk-version` | `27.2` |
| OS | macOS 27.3, kernel `Darwin 27.3.0 ... RELEASE_ARM64_T8140` |
| Display | 2408×1506 Retina, Metal 4 |

The machine is an Apple Silicon Mac (`Mac17,5`, A18 Pro). There is **no classic `AppleSMC` service** on this host (`ioreg -c AppleSMC` returns only the root node), and no fan keys were found. Sensor support must therefore be treated as hardware-dependent; see §5.

Registry note: `~/.cargo/config.toml` redirects crates.io to the USTC sparse mirror. Versions in this document are the latest published on crates.io at recon time, except where the lockfile pins an older one.

---

## 2. gpui-kit 0.11 smoke project

Location: `/tmp/gpui-smoke` (kept).

`gpui-kit` 0.11.0 is a facade. It resolves to **gpui-pre 0.3.14** (GPUI core/platform), **gpui-base 0.11.0**, **gpui-component 0.11.0**, **gpui-kit-assets 0.11.0**. `use gpui_kit::*;` is GPUI; `gpui_kit::component` is gpui-component.

### Exact working `Cargo.toml`

```toml
[package]
name = "gpui-smoke"
version = "0.1.0"
edition = "2024"

[dependencies]
gpui-kit = { version = "0.11", features = ["inspector"] }
```

`inspector` is the optional feature requested; default features (`component`, `assets`, `x11`) remain on. `x11` is inert on macOS.

### `src/main.rs` (README hello-world, window titled "smoke")

```rust
use gpui_kit::component::label::Label;
use gpui_kit::*;

struct Smoke;

impl Render for Smoke {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p_4().child(Label::new("gpui-kit smoke OK"))
    }
}

fn main() {
    eprintln!("[smoke] starting gpui_kit::application()");
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        let opts = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("smoke".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(opts, cx, |_, cx| cx.new(|_| Smoke))
            .expect("failed to open window");
        eprintln!("[smoke] window opened");
    });
    eprintln!("[smoke] event loop exited");
}
```

### Build result

- `cargo build` (dev profile): **success**, `Finished dev profile ... in 3m 50s`.
- 812 packages locked; wgpu 30.0.1, objc2 0.6.5, objc2-app-kit 0.3.2, libc 0.2.191.
- Binary: `target/debug/gpui-smoke`, Mach-O 64-bit arm64, **103 MB** debug.
- No build errors; no linker errors. Xcode SDK 27.2 accepted the generated `cc`/`objc2` link steps.

### Launch result

Ran the binary in the background for 5 s, captured stderr, then killed it.

```
[smoke] starting gpui_kit::application()
[smoke] window opened
```

Process was **alive after 5 s** (no crash, no panic). `CGWindowListCopyWindowInfo` for its PID reported:

```
window owner=gpui-smoke name=smoke layer=0 alpha=1.0
bounds=["Width": 1537, "X": 50, "Height": 994, "Y": 30]
total_windows_for_pid=1
```

So a real, visible, titled window was created (not just an open callback). `osascript`/System Events was unavailable (Accessibility TCC denied), so verification used CoreGraphics window metadata instead.

Caveats:
- The binary is unbundled (no `.app`, `Info.plist`, signing, or notarization). TCC prompts, notification identity, and distribution behavior will differ once bundled.
- `cargo build` time is large; plan a workspace-level shared target dir and expect multi-minute clean builds.

---

## 3. gpui-component 0.11 component inventory

All paths below are under `gpui_kit::component::` unless noted. Public names were read from `gpui-component-0.11.0/src`.

| Need | Module | Main public API | Notes |
|---|---|---|---|
| Process table | `table` | `DataTable`, `TableState`, `TableDelegate`, `Column`, `ColumnSort`, `ColumnFixed`, `TableEvent`, `TableSelection` | `DataTable::new(&state)`. Delegate implements `columns_count`, `rows_count`, `column`, `render_td`, optional `render_header`/`render_tr`/sort/context menu. Rows are virtualized via GPUI `uniform_list`; columns fixed/resizable/movable/sortable; row and cell selection. This is the primary grid. |
| Low-level table | `table` | `Table`, `TableHeader`, `TableBody`, `TableRow`, `TableCell`, `TableHead`, `TableFooter` | Styled primitives if the delegate model is too rigid. |
| Virtualized list | `list`, root | `List`, `ListState`, `ListDelegate`, `ListItem`, `ListEvent`, `VirtualList`, `v_virtual_list`, `h_virtual_list`, `VirtualListScrollHandle` | `List` internally uses `v_virtual_list`. Good for machine/process groups or event feeds. |
| Tree | `tree` | `Tree`, `tree()`, `TreeState`, `TreeEntry`, `TreeItem`, `TreeEvent` | `tree(&state, |ix, entry, selected, window, cx| ListItem)`. Supports context menus, collapse, scrolling. Useful for process trees / service trees. |
| Tabs | `tab` | `TabBar`, `Tab`, `TabVariant` | Variants: underline, pill, outline, segmented, folder; overflow menu; scroll handle. |
| Sidebar/nav | `sidebar` | `Sidebar`, `SidebarGroup`, `SidebarMenu`, `SidebarMenuItem`, `SidebarHeader`, `SidebarFooter`, `SidebarItem`, `SidebarCollapsible` | Collapsible icon/off-canvas modes; context menus. |
| Docking/panels | `dock` | `dock_area`, `DockArea`, `Panel`, `TabPanel`, `PanelStyle`, `PanelControl` | Multi-pane tabbed layout; useful if the app grows beyond single-window tabs. |
| Splitters | `resizable` | `h_resizable`, `v_resizable`, `resize_handle` | For classic list/detail panes. |
| Status bar | `status_bar` | `StatusBar` | `left()`, `right()`, center `child()/children()`; themed border/background; exactly the System Informer footer pattern. |
| Chart | `chart` | `LineChart`, `AreaChart`, `BarChart`, `PieChart`, `RadarChart`, `CandlestickChart`, `SankeyChart` | **Charts exist.** `LineChart::new(iter).x(...).y(...)`; `.x_axis(false)`, `.grid(false)`, `.interactive(false)`, `.appear(false)` produce a sparkline-like graph. |
| Plot primitives | `plot` | `Plot`, `PlotElement`, scales (`ScaleLinear`, `ScaleBand`, `ScalePoint`), `Grid`, `AxisText`, `Curve`, `Tooltip`, `CrossLine`, `Dot` | `plot` re-exports `gpui_base::plot`; styled tooltip overlay. |
| Custom drawing | `gpui` root | `canvas()`, `Window::paint_quad`, `Window::paint_path`, `PathBuilder`, `Path`, `quad()`, `fill()`, `hsla()` | Available if a bespoke graph (e.g., per-core heat strip) is needed. gpui-component's own charts use these. |
| Scroll | `scroll`, root | `Scrollable`, `ScrollableElement`, `ScrollbarMode` (theme), `VirtualListScrollHandle` | `Scrollable` wraps content; scrollbar appearance is theme-controlled (`Theme::scrollbar_mode`). |
| Tooltip | `tooltip` | `Tooltip` | Builder: `.new()`, `.action()`, `.key_binding()`, `.build()`. |
| Menus | `menu` | `PopupMenu`, `PopupMenuItem`, `ContextMenu`, `ContextMenuExt`, `DropdownMenuPopover`, `AppMenuBar` | `PopupMenu::new().item(...)`, context menu extension on elements; `AppMenuBar` for the macOS app menu. |
| Text input | `input` | `Input`, `Textarea`, `Editor`, `NumberInput`, `OtpInput`, `InputGroup`, `InputState`, `InputEvent` | `Editor` for code-like panes; syntax highlighting via optional `tree-sitter`/`syntect` features. |
| Notifications | `notification` | `Notification`, `NotificationType`, `NotificationDelivery`, `NotificationList`, `NotificationSettings` | In-app toasts; `.system()`/`.in_app_and_system()` delivery. Root overlay integration via `Root`. |
| Theme | `theme` | `Theme`, `ThemeMode`, `ThemeConfig`, `ThemeColor`, `ColorName`, `ActiveTheme`, semantic tokens | `Theme::change(ThemeMode::Dark, None, cx)`, `cx.theme()`, `Theme::global_mut(cx)`, `Theme::apply_semantic_config*`; light/dark JSON defaults. |
| Title bar | `title_bar` | `TitleBar` | Custom window chrome; pairs with `WindowOptions.titlebar`. |
| Command palette | `command` | `Command`, `CommandState`, `CommandItem`, `CommandGroup`, `CommandEntry` | Useful for "Go to process/function". |
| Grid layout | `grid_layout` | `GridLayout` | Dashboard-style tile layout. |
| Misc | — | `Root`, `Icon`, `IconName`, `Separator`, `Skeleton`, `Spinner`, `Progress`, `Badge`, `Tag`, `Alert`, `Dialog`, `Sheet`, `Popover`, `HoverCard`, `Resizable`, `VirtualList` | |

### Charts: verdict

- **No component named `Sparkline`.** No `sparkline` symbol in gpui-component 0.11.
- A sparkline is a configured `LineChart`/`AreaChart`: disable axes, grid, hover/interactivity and the appear animation, fix `y_domain`, and give it a small height.
- For a live bar-graph in the menu bar or a dense per-core strip, use `canvas()` + `paint_quad`/`paint_path`; no need to add a plotting dependency.
- There is no time-series ring buffer in the component library; the app owns sampling/history.

---

## 4. System tray / menu-bar icon

### What GPUI provides

Nothing. `gpui-kit`, `gpui-pre 0.3.14`, and `gpui-component 0.11` expose no tray/status-item API. This must be implemented directly with AppKit or a wrapper crate.

### Can NSStatusItem live on GPUI's main-thread run loop? Yes — verified twice

Source in `gpui-pre-macos-0.3.14/src/platform.rs`:
- `MacPlatform` stores a `MainThreadMarker` (`pub struct MacPlatform(Mutex<MacPlatformState>, MainThreadMarker)`), so the platform itself is main-thread-bound.
- `Platform::run()` sets `finish_launching`, then calls `[NSApplication run]` (`msg_send![app, run]`, ~line 570).
- `GPUIApplicationDelegate`'s `applicationDidFinishLaunching:` runs the stored closure (`state.finish_launching.take()`), i.e. the `gpui_kit::application().run(|cx| ...)` callback executes on the main thread inside the AppKit event loop.
- GPUI already links `objc2-app-kit 0.3.2`, `objc2-foundation 0.3.2`, `objc2 0.6.5`, `dispatch2`, `block2`, and uses `MainThreadMarker` internally.

Runtime probes (throwaway, not kept):
1. Direct AppKit, inside the GPUI `run` callback:
   ```
   [tray] MainThreadMarker::new() -> true
   [tray] status item visible=true length=-1
   [tray] button window visible=true frame=CGRect { origin: (0,0), size: 64x0 }
   [tray] window screen frame=1637x1024
   ```
   `NSStatusItem` was created, titled, visible, and attached to a button window. Height 0 because the host's menu bar is auto-hidden; the item is still installed.
2. `tray-icon 0.27.0` inside the same GPUI callback:
   ```
   [tray-icon] NSStatusItem visible=true
   [tray-icon] window opened
   ```
   No crash, process alive, GPUI window still created.

Conclusion: **in-process NSStatusItem is viable; do not spawn a helper process.** The statement in `tray-icon`'s README that an event loop must already be running on the main thread is satisfied because GPUI enters `[NSApplication run]` before invoking the callback.

### Recommended approach: `tray-icon` 0.27.0 + GPUI

- Latest: **0.27.0** (MSRV 1.92; host has 1.100.1). Uses `objc2 0.6`, `objc2-app-kit 0.3.2`, `objc2-foundation 0.3.2` — the same generation GPUI uses, so no duplicate AppKit graph.
- macOS backend creates `NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength)` and requires `MainThreadMarker` (`Error::NotMainThread` otherwise).
- API: `TrayIconBuilder::new().with_title(...).with_tooltip(...).with_icon(...).with_menu(Box<dyn ContextMenu>)`, then `set_title` / `set_icon` / `set_icon_as_template` / `set_menu` / `set_visible`, `ns_status_item()`, and `TrayIconEvent::set_event_handler`. `menu` re-exports `muda` (`Menu`, `MenuItem`, `PredefinedMenuItem`, etc.).
- Keep the `TrayIcon` alive for the process lifetime (store it in app state; dropping it removes the item). It is main-thread-only, so do not move it into a worker thread.

Sketch:

```toml
# Cargo.toml (macOS; add default features / ksni only for Linux)
gpui-kit = "0.11"
tray-icon = { version = "0.27", default-features = false }
```

```rust
use tray_icon::{TrayIconBuilder, TrayIconEvent};
use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};

gpui_kit::application().run(|cx| {
    gpui_kit::init(cx);

    // Main thread, inside [NSApplication run]; NSStatusItem is legal here.
    let (tx, rx) = std::sync::mpsc::channel();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = tx.send(event); // handler is Send + Sync
    }));

    let open = MenuItem::new("Open System Informer", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append(&open).unwrap();
    menu.append(&PredefinedMenuItem::separator()).unwrap();
    menu.append(&quit).unwrap();

    let tray = TrayIconBuilder::new()
        .with_title("CPU 42%")          // dynamic text in the menu bar
        .with_tooltip("System Informer")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .build()
        .expect("tray icon");

    // Dynamic update, from the main thread:
    // tray.set_title(Some(format!("CPU {pct}%")));
    // tray.set_icon(Some(icon));

    // Keep `tray` alive in an Entity/global; dropping it removes the item.
    std::mem::forget(tray); // probe only; real app stores it

    // Bridge `rx` into GPUI (poll from cx.spawn / foreground executor) and
    // call `App::activate(true)` + `WindowHandle::activate_window()` for "Open".
    let _ = rx;
});
```

For menu-bar-only behavior, set `App::set_activation_policy(ActivationPolicy::Accessory)` (hides Dock icon); `Application::with_windowing(WindowingRequest::Headless)` also selects Accessory for a background-style launch. Switch back to `Regular` before showing the main window if a Dock icon is wanted.

### Alternative: direct `objc2-app-kit` NSStatusItem

Use if custom drawing/behavior outweighs menu plumbing:

```rust
use objc2::MainThreadMarker;
use objc2_app_kit::{NSStatusBar, NSVariableStatusItemLength, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

let mtm = MainThreadMarker::new().expect("GPUI callback is main thread");
let item = NSStatusBar::systemStatusBar()
    .statusItemWithLength(NSVariableStatusItemLength);

let button = item.button(mtm).expect("status item button");
button.setTitle(&NSString::from_str("CPU 42%"));     // or button.setImage(...)
button.setToolTip(Some(&NSString::from_str("System Informer")));

let menu = NSMenu::new(mtm);
let open = NSMenuItem::new(mtm);
open.setTitle(&NSString::from_str("Open System Informer"));
// open.setTarget(Some(&target)); open.setAction(Some(sel!(open:)));
menu.addItem(&open);
item.setMenu(Some(&menu));

// Retain `item` for the process lifetime (thread-local/Rc/app state).
// item.setAutosaveName(Some(ns_string("com.example.si.status")));
```

Menu actions require a small Objective-C target class (objc2 `define_class!`) implementing the selector, or use `muda`/`tray-icon`, which already wires targets and action callbacks. Creating the item is trivial; action routing is why `tray-icon` is the lower-risk choice.

Caveats:
- Do all AppKit calls (create, set title/icon, menu changes) on the main thread. GPUI's foreground executor is main-thread; a channel + `cx.spawn` is the safe bridge.
- `NSStatusBarButton::setTitle` takes `&NSString`; `NSStatusItem::setImage` takes `Option<&NSImage>`; check objc2-app-kit 0.3 signatures rather than guessing.
- On this host the menu bar auto-hides; status item `isVisible` was true but its button window height was 0. Do not use height as a success check in CI.
- No entitlement or TCC permission is needed to add a status item. A sandboxed/App Store build is a separate distribution question.

---

## 5. Native API inventory — macOS

Legend: “none” = no root, entitlement, or TCC grant needed for the listed read. TCC categories are noted where relevant. “Verified” means observed on this host. Every row is in product scope; privileged rows run in the helper (§8). Capability state is always `Available | Denied(reason) | Unsupported(hardware)`; denial is surfaced in the UI, not turned into a missing feature.

### Process and CPU/memory

| Capability | API | Crates (latest) | Privilege / TCC | Notes |
|---|---|---|---|---|
| Enumerate PIDs | `proc_listpids`, `libproc` | `libproc 0.15.0`; `libc 0.2.191` | none | `listpids(ProcType::ProcAllPIDS)`. |
| Per-process identity/path | `proc_pidinfo(PROC_PIDTBSDINFO)`, `proc_name`, `proc_pidpath` | `libproc 0.15.0` (`proc_pid::{pidinfo, name, pidpath}`) | none for basic fields; root for some other-user fields; SIP hides Apple processes | `BSDInfo` gives ppid, uid, gid, state, start time, nice, flags. |
| Process args/env | `sysctl KERN_PROCARGS2`, `KERN_PROC_PID` | `libc 0.2.191` / `sysctl 0.7.1` | same user; root for others; no TCC | Parse argc + argv block. |
| Process CPU time / memory / disk IO | `proc_pid_rusage`, `PROC_PIDTASKINFO`, `task_info` | `libproc 0.15.0` (`pid_rusage`), `libc 0.2.191`, `mach2 0.7.0` | same user; root for other users; `task_for_pid` for task ports | `rusage_info_v4`: user/system time, `ri_phys_footprint`, logical/physical writes, energy. `PROC_PIDTASKINFO` for resident/virtual size and faults. |
| System CPU ticks | `host_statistics64(HOST_CPU_LOAD_INFO)`, `host_processor_info(PROCESSOR_CPU_LOAD_INFO)` | `libc 0.2.191` (bindings exist), `mach2 0.7.0` (types), `sysinfo 0.40.4` | none | `mach2` does **not** wrap `host_statistics64`; libc does. macmon uses exactly this. |
| Per-core ticks | `host_processor_info` | `libc 0.2.191` | none | Returns `[user, system, idle, nice]` per cpu; deallocate with `vm_deallocate`. |
| VM statistics | `host_statistics64(HOST_VM_INFO64)` | `libc 0.2.191` (`vm_statistics64`), `sysinfo 0.40.4` | none | free/active/inactive/wired/compressed pages; page size via `sysconf`. |
| Memory pressure | `sysctl kern.memorystatus_vm_pressure_level`, `sysctl vm.memory_pressure`; dispatch memory-pressure source | `libc 0.2.191` / `sysctl 0.7.1` | none | Verified values: level 2, `vm.memory_pressure` 1043. |
| Process enumeration fallback | `sysctl KERN_PROC_ALL` | `libc 0.2.191`, `sysctl 0.7.1` | none | `kinfo_proc` array. |

### Disk, network, filesystem

| Capability | API | Crates | Privilege / TCC | Notes |
|---|---|---|---|---|
| Disk IO counters | IOKit `IOBlockStorageDriver` → `Statistics` dict | `io-kit-sys 0.5.0`, `objc2-io-kit 0.3.2`, `core-foundation 0.10.1` | none | Verified keys: `Bytes (Read)`, `Bytes (Write)`, `Operations (Read/Write)`, `Total Time`, errors/retries. `sysinfo::Disks` for capacity. |
| Disk SMART | Helper issues ATA SAT ATA PASS-THROUGH (0xA1) through `SCSITaskDeviceInterface`, and NVMe SMART/Health log page 0x02 through the `IONVMeController` user client; **no `smartctl`** | `io-kit-sys 0.5.0`, `objc2-io-kit 0.3.2`; `SCSITaskLib.h` is in the SDK; NVMe user-client structs/selectors live in the helper | root helper; no TCC | Reads attributes, temperature, wear, power-on hours, error counters. `Unsupported(device)` only when both SAT and NVMe pass-through are rejected by the bridge/device. Internal Apple NVMe that exposes no SMART is labeled “unsupported by device”, not hidden. |
| Mounts / free space | `getmntinfo`, `statfs`/`statvfs` | `libc 0.2.191`; `sysinfo 0.40.4` | none | Verified `mount` output (APFS sealed root, Data volume, etc.). |
| Mount/unmount events | DiskArbitration (`DASessionCreate`, `DADiskCreateFromBSDName`, `DADiskMount`) | `diskarbitration-sys 0.0.7`, `objc2-disk-arbitration 0.3.2` | read none; mount/unmount requires root/authorization | DiskArbitration.framework exists in SDK. |
| Interface list/counters | `sysctl NET_RT_IFLIST2` (`if_msghdr2`/`if_data64`), `getifaddrs` | `libc 0.2.191`, `if-addrs 0.15.0`, `network-interface 2.0.5`, `sysinfo 0.40.4` | none | Verified `netstat -ib` counters. Includes bytes/packets/errors/drops per interface. |
| Routes | `sysctl PF_ROUTE` / `NET_RT_DUMP` | `libc 0.2.191` | none | Parse `rt_msghdr2`; no public high-level crate. |
| Per-process sockets | `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`, `PROC_PIDLISTFDS` | `libproc 0.15.0` (`pidfdinfo::<SocketFDInfo>`, `listpidinfo::<ListFDs>`) | same user; root for other users; no TCC | Gives local/remote addr, state, protocol; iterate FDs. This is the reliable PID→connection map. |
| System-wide TCP/UDP sockets | `sysctl net.inet.tcp.pcblist_n`, `net.inet.udp.pcblist_n`; legacy `pcblist` | `libc 0.2.191`, `netstat 0.7.0` (has OSX backend) | none (verified `netstat -an` and pcblist readable) | Parse `xinpgen`/`xsocket` from `<netinet/in_pcb.h>`. netstat itself uses this. |
| Connection attribution (nettop-style) | Helper uses private `NetworkStatistics.framework` / NECP flow client, with pcblist + libproc as the attribution fallback | raw FFI to NetworkStatistics/NECP; `libc 0.2.191`, `libproc 0.15.0` | helper; private API may be entitlement-gated | In scope. No `nettop` subprocess; if the private route is unavailable the helper returns `Denied(private-API)` and still renders pcblist/libproc data. |

### Services, hardware, security

| Capability | API | Crates | Privilege / TCC | Notes |
|---|---|---|---|---|
| launchd services | In-process only: plist roots (`/Library/LaunchDaemons`, `/Library/LaunchAgents`, `~/Library/LaunchAgents`, app `Contents/Library/{LaunchDaemons,LaunchAgents}`) plus `launch_msg`/`launch_data_*` from `<launch.h>` (`LAUNCH_KEY_GETJOBS`, `STARTJOB`, `STOPJOB`, `LOAD`, `UNLOAD`), and private XPC to `com.apple.xpc.launchd.domain.system` / `com.apple.xpc.launchd.domain.user.<uid>` for modern domain state and operations | `objc2-service-management 0.3.2`, `launchd 0.3.0` (plist construction), direct `libSystem` `launch_msg`, XPC via `xpc-connection 0.2.3` or raw `xpc_connection_create_mach_service` | user-domain enumeration unprivileged; system-domain mutation root helper; `SMAppService` user approval | **No `launchctl` CLI.** `<launch.h>` exists in the SDK and exposes `launch_msg`, but is deprecated/private; per-domain management uses launchd's private XPC protocol (no public headers). Helper owns the system domain; the GUI owns the user domain. |
| Login item / agent / daemon registration | `SMAppService` (`mainApp`, `agent(plistName:)`, `daemon(plistName:)`) | `objc2-service-management 0.3.2` | user approval; daemon registration requires privileged helper/admin; notarized app for distribution | Modern replacement for `SMJobBless`/launchd plists. |
| Sensors / temperatures / fans | In-process IOReport (CPU/GPU power, energy, frequency), IOHIDEventSystemClient (thermal/ambient), and SMC `AppleSMC` where the machine exposes it; capability-probed per key | `io-kit-sys 0.5.0`, `objc2-io-kit 0.3.2`, `core-foundation 0.10.1`; `macmon 0.12.1` as the reference for private IOReport channel IDs; `smc 0.2.4` for SMC keys | none for reads; fan/SMC writes via root helper | unix-informer implements IOReport/IOHID in-process. This host has no AppleSMC, so only keys the machine exposes are shown; `Unsupported(hardware)` is per-key, never a global “no sensors” state. |
| GPU utilization | IOKit `IOAccelerator` → `PerformanceStatistics` | `io-kit-sys 0.5.0`, `objc2-io-kit 0.3.2`, `core-foundation 0.10.1` | none | Verified on `AGXAcceleratorG17P`: `Device Utilization %`=60, `Renderer Utilization %`=60, `Tiler Utilization %`=8, plus `In use system memory` and `Alloc system memory`. |
| GPU power / per-process GPU | Private IOReport / IOAccelerator `AppUsage` | `macmon 0.12.1` (reference) | none (private API) | `macmon` walks IOAccelerator services for per-process GPU; fragile across OS releases. |
| Battery / power source | IOKit `AppleSmartBattery`; IOPowerSources (`IOPSCopyPowerSourcesInfo`, `IOPSGetPowerSourceDescription`) | `starship-battery 0.12.0` (maintained fork; MSRV 1.89); `io-kit-sys 0.5.0`; `objc2-io-kit 0.3.2` | none | Verified `AppleSmartBattery` present and `pmset -g batt` reports 80% AC. `battery 0.7.8` is older; prefer `starship-battery`. |
| Code signing / entitlements | `SecCode`, `SecStaticCode`, `SecTask` (`SecCodeCopyGuestWithAttributes`, `SecCodeCheckValidity`, `SecTaskCopyValueForEntitlement`) | `security-framework 3.7.0` (`code_signing` module), `objc2-security 0.3.2` | none to inspect; hardened-runtime checks apply | `security-framework` exposes `SecCode::copy_guest_with_attribues`, `check_validity`, `path`; `objc2-security` exposes `SecTask`. `codesign -dv` fallback. |
| `task_for_pid` / task ports | `task_for_pid`, `task_info` | `libc 0.2.191`, `mach2 0.7.0` | helper: root **or** `com.apple.security.cs.debugger` / target `get-task-allow`; SIP | Helper uses task ports for deep inspection where permitted; otherwise per-process stats come from libproc. A refusal is `Denied(entitlement)` with a retry path, never a missing panel. |
| EndpointSecurity | `libEndpointSecurity` (`es_new_client`, `es_subscribe`, message decode) | `endpoint-sec 0.6.2` (MSRV 1.88) | helper only; entitlement `com.apple.developer.endpoint-security.client` (Apple approval) + root daemon; TCC not the gate | Client code ships in the helper. UI maps `es_new_client` result: `Available`, `Denied(entitlement)`, `Denied(helper)`, or `Error`. SDK has headers + `.tbd`, no `.framework`. |
| DTrace / USDT | libdtrace consumer in helper (`dtrace_open`, `dtrace_program_strcompile`, `dtrace_go`) plus `probe`/`usdt` probes emitted by the app | `probe 0.5.2`, `usdt 0.6.0`; private `libdtrace` | root helper; SIP must permit the requested provider | In-scope helper feature. If SIP blocks the provider, report `Denied(SIP)` with the probe list that remains usable; no shell-out. |
| Packet capture | BPF `/dev/bpf*`; libpcap | `pcap 2.5.0`, `pcap-parser 0.17.0`, `etherparse 0.21.1` | root, or `access_bpf` group if configured; no TCC | Host: `/dev/bpf*` are `crw------- root wheel`; unprivileged capture requires changing group/permissions or root. |
| SIP status | In-process `dlsym(RTLD_DEFAULT, "csr_get_active_config")` → `int csr_get_active_config(uint32_t *config)`; config 0 = fully enabled, non-zero bits = disabled policies; `csr_check` for individual policies | `libc 0.2.191` (`dlsym`) | none to read; changing requires recovery | Verified on macOS 27.3: symbol resolves from libSystem and returns ret 0, config 0x0. No sysctl key and **no `csrutil` spawn**. If the symbol is absent, report `Unsupported(API)` and hide the SIP item. |
| System extensions | `SystemExtensions.framework` / `OSSystemExtensionRequest` | `objc2-system-extensions 0.3.2` | entitlement `com.apple.developer.system-extension.install`, notarized bundle, user approval; root for system extension activation paths | SystemExtensions.framework present in SDK. |
| Network/system config | SystemConfiguration (`SCDynamicStore`) | `system-configuration 0.8.0`, `objc2-system-configuration 0.3.2` | none | Proxy/DNS/interface state; not a counter source. |
| Window list / titles | CoreGraphics `CGWindowListCopyWindowInfo` | `core-graphics`/`objc2-core-graphics` or direct FFI | Screen Recording TCC for other apps' window titles/images; basic bounds/owner readable | Used during recon; titles of other apps may be redacted without TCC. |

### Entitlement / TCC summary

- **No grant needed:** `libproc` basic info, sysctl CPU/memory/network counters, IOKit block-storage/GPU/battery, DiskArbitration reads, `SecCode` inspection of on-disk code, status item.
- **Root (or admin):** SMART, BPF capture, DTrace, `task_for_pid`, mounting/unmounting, managing system launchd jobs, `powermetrics`.
- **Apple-granted entitlement:** EndpointSecurity client, debugger (`task_for_pid` alternative), system-extension installation.
- **TCC:** Full Disk Access for protected files; Accessibility for UI automation; Screen Recording for other-app window contents; Input Monitoring for event taps. None are needed for the core stats above.

---

## 6. Native API inventory — Linux (untested on this macOS host)

| Capability | API | Crates (latest) | Privilege | Notes |
|---|---|---|---|---|
| Processes | procfs `/proc/[pid]/{stat,status,smaps,io,fd,net}` | `procfs 0.18.0`, `procfs-core 0.18.0`, `nix 0.32.0` | none for same user; `hidepid=2` hides others; root for all | `smaps_rollup` for per-process memory; `/proc/[pid]/io` for IO (may be restricted). |
| Hardware sensors / power | sysfs `/sys/class/hwmon`, `/sys/class/power_supply`, `/sys/class/thermal` | read via `std::fs` (`sysfs 0.0.2` is ancient/unusable) | none | hwmon `temp*_input`, `fan*_input`; battery `capacity`, `power_now`. |
| Disk IO | sysfs `/sys/block/*/stat`, `/sys/class/net/*/statistics` | `std::fs`; `sysinfo 0.40.4` for totals | none | Sectors/ops/ticks; per-device. |
| Network interfaces | rtnetlink / sysfs | `netlink-packet-route 0.34.0`, `netlink-sys 0.9.0`, `if-addrs 0.15.0` | none for read | Netlink dump or sysfs counters. |
| Socket→process mapping | netlink `sock_diag` (`INET_DIAG`, `UNIX_DIAG`) | `netlink-packet-sock-diag 0.5.0`, `netlink-sys 0.9.0` | none in own netns; root/CAP_NET_ADMIN for some dumps and other users' UID mapping | `ss -p` uses this. |
| CPU performance counters | `perf_event_open` | `perf-event2 0.7.4` (or `perf-event 0.4.9`) | `perf_event_paranoid`; root/CAP_PERFMON for system-wide/kernel | Per-process counters possible at paranoid ≤ 2. |
| eBPF | bpf syscall / BPF programs | `aya 0.16.0`, `libbpf-rs 0.27.2` | CAP_BPF + CAP_PERFMON (root) or unprivileged if enabled | Depends on `kernel.unprivileged_bpf_disabled`; CO-RE/BTF. |
| Device events | libudev | `udev 0.9.3`, `libudev-sys 0.1.4` | none for enumeration/monitor | Hotplug, device properties. |
| systemd services | D-Bus `org.freedesktop.systemd1` | `zbus 6.5.0` | read often unprivileged; management via polkit/root | List units, properties, start/stop (polkit). |
| Mounts | `/proc/self/mountinfo`, `statvfs` | `procfs 0.18.0`, `nix 0.32.0` | none | Mount/unmount root. |
| SMART | helper issues SG_IO ATA PASS-THROUGH / NVMe admin passthrough via ioctl; no `smartctl` | raw `nix`/`libc`; no maintained high-level crate | root / CAP_SYS_RAWIO | Same product path as macOS; `Unsupported(device)` only when the kernel/device rejects both. |

---

## 7. SDK framework verification

SDK root: `/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk` (macosx27.2).

| Framework | Path | Present |
|---|---|---|
| DiskArbitration | `System/Library/Frameworks/DiskArbitration.framework` | yes |
| IOKit | `System/Library/Frameworks/IOKit.framework` | yes (includes `Headers/ps/IOPowerSources.h`) |
| Security | `System/Library/Frameworks/Security.framework` | yes (`SecCode.h`, `SecTask.h`) |
| ServiceManagement | `System/Library/Frameworks/ServiceManagement.framework` | yes |
| SystemExtensions | `System/Library/Frameworks/SystemExtensions.framework` | yes |
| Network | `System/Library/Frameworks/Network.framework` | yes |
| SystemConfiguration | `System/Library/Frameworks/SystemConfiguration.framework` | yes |
| CoreWLAN | `System/Library/Frameworks/CoreWLAN.framework` | yes |
| **EndpointSecurity** | **No `.framework` bundle.** Headers: `usr/include/EndpointSecurity/EndpointSecurity.h`; link stubs: `usr/lib/libEndpointSecurity.tbd`, `usr/lib/libEndpointSecuritySystem.tbd` | yes (as library/tbd, not framework) |
| **NetworkStatistics** | `System/Library/PrivateFrameworks/NetworkStatistics.framework` (SDK and `/System/Library/PrivateFrameworks`) | private only |

`libEndpointSecurity.tbd` install-name is `/usr/lib/libEndpointSecurity.dylib`; on this OS the dylib itself lives in the dyld shared cache (no file at `/usr/lib/libEndpointSecurity.dylib`). Link with the tbd, not `-framework EndpointSecurity`.

---

## 8. Privileged helper (single binary, no sidecar)

Every privileged capability ships in one helper running under `launchd`. There is no second executable, no `setuid` app, and no shell-outs.

### Bundle layout

```
Unix Informer.app/
  Contents/MacOS/unix-informer                                  # GUI + helper, one binary
  Contents/Library/LaunchDaemons/com.unixinformer.helper.plist  # root helper
  Contents/Library/LaunchAgents/com.unixinformer.agent.plist    # optional per-user agent
```

`com.unixinformer.helper.plist`:

```xml
<dict>
<key>Label</key><string>com.unixinformer.helper</string>
<key>BundleProgram</key><string>Contents/MacOS/unix-informer</string>
<key>ProgramArguments</key><array><string>--uninformer-helper</string></array>
<key>MachServices</key><dict><key>com.unixinformer.helper</key><true/></dict>
<key>RunAtLoad</key><false/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
```

- `SMAppService.daemon(plistName: "com.unixinformer.helper")` registers the root helper; `registerAndReturnError:` triggers the approval prompt, `status` maps to `NotRegistered | RequiresApproval | Enabled | NotFound`, and `unregisterAndReturnError:` removes it. The app must be notarized and installed in `/Applications` for daemon registration.
- `SMAppService.agent(plistName:)` registers the optional per-user agent from `Contents/Library/LaunchAgents`; it is not required for root operations.
- Both plists use `BundleProgram` so relocation of the `.app` keeps the helper path valid.

### Re-exec

- `main()` checks `std::env::args()` for `--uninformer-helper` **before** `gpui_kit::application()`.
- Helper branch: no GPUI/AppKit window setup; create the XPC listener and run its dispatch loop.
- GUI branch: never calls a privileged API directly; all privileged requests go through XPC and return typed capability states.
- Same code signature, Team ID, and entitlements for both branches; the helper is the only process with `geteuid() == 0`.

### XPC / Mach service

- Helper listener: `xpc_connection_create_mach_service("com.unixinformer.helper", dispatch_get_main_queue(), XPC_CONNECTION_MACH_SERVICE_LISTENER)`, then `xpc_connection_set_event_handler` / `xpc_connection_resume`. `NSXPCListener(machServiceName:)` is equivalent and acceptable.
- Peer authorization: read `xpc_connection_get_audit_token`, call `SecCodeCopyGuestWithAttributes(NULL, {kSecGuestAttributeAudit: token}, ...)`, then `SecCodeCheckValidity` against the app's designated requirement/Team ID. Reject unknown clients before decoding a request.
- App client: `xpc_connection_create_mach_service("com.unixinformer.helper", ..., 0)` and `xpc_connection_send_message_with_reply`, or `NSXPCConnection` with a versioned protocol.
- Protocol is a versioned, allowlisted set of typed messages: `list_processes`, `task_info`, `task_port`, `smart_read`, `launchd_list`, `launchd_action`, `es_start`, `es_stop`, `sensors_read`, `sip_status`, `mount`, `packet_capture`, `dtrace`. No arbitrary command strings, paths, or environment passed to a shell.
- Helper replies `Denied(not-root)` if `geteuid() != 0`, `Denied(entitlement)` for gated APIs, and `Unsupported(hardware)` only from a real device probe.
- GUI helper-state machine: `NotInstalled | RequiresApproval | Enabled | Failed(reason)`; privileged panels render `Denied(helper)` while not Enabled.

### Root operations owned by the helper

- Mach task ports / `task_for_pid` and deep `task_info`.
- EndpointSecurity client and event stream (`es_new_client`; entitlement-gated).
- SMART: SAT pass-through via `SCSITaskDeviceInterface` and NVMe SMART/Health log page 0x02 via the `IONVMeController` user client.
- launchd system-domain enumeration and mutation (`launch_msg` + private launchd XPC), plus daemon/agent plist management.
- BPF/pcap packet capture, libdtrace consumer, mount/unmount, fan/SMC writes, system-extension installation.
- Any newly required root operation is added to this allowlist; the GUI never gains root.

### Development

- Run the same binary as `sudo ./unix-informer --uninformer-helper` and point the GUI at the Mach service; there is no separate dev helper.
- ES/debugger code compiles unconditionally into the helper. A build without the Apple-granted entitlement simply reports `Denied(entitlement)`; the feature is not removed.

---

## 9. Design constraints and capability states

Every native capability is always present in the product and reports exactly one state:

`Available | Denied(reason) | Unsupported(hardware)`

`Denied` covers runtime gates: helper not installed/approved, entitlement not granted, SIP, TCC, or missing root. `Unsupported(hardware)` is only for hardware/OS that cannot supply the datum. The UI always renders the state and the remedy; no capability is hidden because it is privileged.

- **EndpointSecurity:** helper ships `endpoint-sec 0.6.2` and the `es_new_client` lifecycle. `Available` with the entitlement; `Denied(entitlement)` without it; `Denied(helper)` when not registered. Event stream status and last error are visible in the Security panel.
- **SMART:** helper implements SAT ATA PASS-THROUGH and NVMe SMART itself; no `smartctl`. `Unsupported(device)` only when the device/bridge rejects both. Internal Apple NVMe with no SMART log is shown as device-unsupported, not omitted.
- **Sensors/fans:** IOReport/IOHID run in-process and SMC is probed per machine. This host has no AppleSMC, so those keys are `Unsupported(hardware)` while IOReport keys remain `Available`.
- **launchd:** in-process `launch_msg` plus private launchd XPC for system/user domains; no `launchctl`. Plist roots supply definitions; runtime state comes from launchd.
- **SIP:** in-process `dlsym` of `csr_get_active_config` (verified); no `csrutil` spawn. Missing symbol → `Unsupported(API)` and the item is hidden, not stubbed.
- **Network attribution:** helper’s NetworkStatistics/NECP client with pcblist+libproc fallback; `Denied(private-API)` still renders fallback data.
- **task_for_pid:** helper attempts it with root/debugger entitlement; refusal is `Denied(entitlement)` and libproc-backed stats stay visible.
- **DTrace/BPF:** helper features; `Denied(SIP)` or `Denied(permission)` where blocked, with the usable subset listed.
- **GUI/tray:** `gpui-kit 0.11` + `tray-icon 0.27`; unbundled smoke is for build validation only. The shipped `.app` carries `Info.plist`, signing, notarization, and the helper plists; TCC prompts are part of the enabled flow.
- **Build:** 812 packages, ~4 min dev build, 103 MB debug binary; shared target dir/caching in CI.
- **Platforms:** Linux rows are design targets; validate netlink/perf/eBPF/udev/systemd on real hardware.
- **Versioning:** pin `gpui-kit 0.11`, `gpui-pre 0.3.14`, `tray-icon 0.27` (Rust ≥ 1.92), and capability crates in the lockfile; re-check APIs on upgrade.

---

## 10. Implementation sequence

1. Scaffold the app and the `--uninformer-helper` branch in the same binary.
2. Implement `SMAppService` daemon/agent registration, the helper plist(s), XPC listener/client, audit-token validation, and helper-state UI.
3. Add the capability enum and per-source probes; every panel renders `Available | Denied | Unsupported` with a remedy.
4. Implement data sources: process/CPU/memory/GPU/disk/network/battery, sensors (IOReport/IOHID/SMC), SMART SAT/NVMe, launchd, ES, SIP, packet/DTrace.
5. Build the UI on `DataTable`/`TableState`, `StatusBar`, `LineChart` sparklines, and the menu-bar tray with dynamic title/menu events.
6. Package the `.app`, entitlements, notarization, and validate helper registration at login and reboot.

