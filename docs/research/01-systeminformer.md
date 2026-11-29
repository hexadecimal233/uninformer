# 01 — System Informer: architecture, UX, and feature matrix

Date: 2026-11-30
System Informer revision studied: `b6d6255` (2026-11-27, `master`), shallow clone at `/tmp/systeminformer`.
License: MIT (`README.md`).
Platform of the reference implementation: Windows 10+; this document separates *what System Informer does* from *how the same capability is obtained on macOS and Linux*.

Verdict legend used in the matrix:

- 🟢 **Green** — implemented entirely in-process with user-level native APIs; no helper, no special entitlement.
- 🟡 **Yellow** — implementable, but needs the privileged helper, a root-owned resource, a TCC grant, a restricted entitlement, SIP-reduced security, or a private-but-in-process API with a documented fallback.
- 🔴 **Red** — genuinely impossible on that platform, with the platform reason stated. Red rows are Windows-only semantics, not schedule deferrals. Every red row names the nearest in-scope substitute when one exists.

No row is marked “later”, “v2”, or “phase 2”. Every non-red row is part of the shippable product.

---

## 1. What System Informer is

System Informer (formerly Process Hacker) is a Windows system monitor and malware-analysis tool. Its own feature summary (`README.md`) is: highlighted system activity; graphs and statistics; finding which process holds a file; active network connections with the owning process; real-time disk access; kernel/WOW64/.NET stack traces; service creation and control; portable, no installer.

Architecturally it is five layers:

| Layer | Repo path | Role |
|---|---|---|
| Win32 UI | `SystemInformer/` (128 files, ~117 `.c`) | Main window, tab pages, TreeNew lists, property sheets, dialogs, graphs, tray/menu integration. |
| User-mode support library | `phlib/` (81 `.c`), `phnt/` | Object model (`phlib/native*.c`), providers, work queues, settings, graph renderer, TreeNew/TabNew controls, symbol provider, security helpers. |
| Kernel driver + client library | `KSystemInformer/`, `kphlib/` | `KSystemInformer.sys` + `ksi.dll` expose KPH (kernel-process-hacker) messages: broader process/thread/object/memory access, handle information, and an event “informer” ring. |
| DLL plugins | `plugins/*` | Out-of-process-in-DLL extensions: ExtendedTools, HardwareDevices, NetworkTools, ToolStatus, WindowExplorer, DotNetTools, ExtendedServices, ExtendedNotifications, OnlineChecks, UserNotes, AgentTools, Updater. |
| Privileged service | `SystemInformer/phsvc/` | A service used for operations that need a privileged token when the UI is not elevated (`SystemInformer/admintask.c`, `runas.c`). |

### 1.1 UI composition as actually built

The real System Informer main window is **not** a left-sidebar application. It is a top tab strip plus a dense toolbar/rebar, list, and status bar:

| Region | Source evidence | Behavior |
|---|---|---|
| Tab strip | `SystemInformer/mainwnd.c:639-651` (`PhTabNewWindowAtom`, `TNS_TOP` / `TNS_MULTILINE` / `TNS_FIXEDWIDTH` / `TNS_REORDER`); page creation at `mainwnd.c:696-710` | “Processes”, “Services”, “Network” built in; plugins add “Disk”, “GPU”, “Devices”, “Windows”, etc. via `PhPluginCreateTabPage` (`SystemInformer/include/phplug.h`). Tabs are reorderable and their layout is persisted (`mainwnd.c:4573-4644`). |
| Toolbar/rebar | `plugins/ToolStatus/toolbar.c:19-32`, `toolbar.c:829` | Refresh, Options, Find handles/DLLs, System information, window finder/kill, “show details for all processes”; optional always-on-top, power menu, find dialog. Toolbar graphs registered in `plugins/ToolStatus/graph.c:118-155`. |
| Search box | `plugins/ToolStatus/main.c` (`SearchBoxDisplayMode`), `plugins/ToolStatus/filter.c`, `plugins/ToolStatus/find.c` | Live filter by process name, path, command line, company/description/version, user, integrity, signer, PID (decimal/hex), package name, priority class, verification state; separate Find dialog with match-case/whole-word/wildcards. |
| List | `SystemInformer/proctree.c`, `srvlist.c`, `netlist.c` using TreeNew | Virtualized, sortable, resizable, reorderable columns; tree indent with expand/collapse; per-row context menus; custom-drawn cells (sparklines, timelines); multi-select. |
| Status bar | `plugins/ToolStatus/statusbar.c:20-42`, `statusbar.c:233-380` | Configurable items: CPU usage, physical memory, free memory, commit charge, process/thread/handle counts, visible/selected counts, interval, I/O read/write, max-CPU/max-I/O process, selected working set/private bytes, KSI status. |
| Menu bar | `SystemInformer/mainwnd.c:3880-3898` (View/Tools/Help), `plugins/ToolStatus/menubar.c` | File/View/Tools/Help, plus plugin-contributed menu items and per-object actions. |
| Tray | `SystemInformer/notifico.c:362-371`, `notifico.c:1407-1500`, `plugins/ToolStatus/taskbar.c:61-120` | Multiple notification icons (CPU usage, CPU history, I/O history, commit history, physical history, text variants, static). Icons are re-rendered graphs, not static bitmaps. Taskbar overlay icon can show the same graph. Tray click opens a popup/mini-info and a menu. |
| Mini info | `SystemInformer/miniinfo.c:605-630`, section callbacks later in the file | Hover/pin popup with sections “Graphs”, “CPU”, “Commit charge”, “Physical memory”, “I/O”; used from the process list and tray. |
| Options | `SystemInformer/options.c:438-443` | Sections General, Highlighting, Tray Icon, Graphs, Plugins; advanced tree with per-object colors and behaviors. |
| Notifications | `SystemInformer/notifico.c`, `SystemInformer/notiftoast.cpp`, `plugins/ExtendedNotifications/` | Balloon/toast notifications for process/service/device events, filters (include/exclude), file logging. |

There is a left **tree only inside dialogs**: the Options advanced tree (`options.c:3201-3253`), service dependency/trigger trees (`plugins/ExtendedServices`), and the process tree in the list itself. The product requirement for unix-informer asks for a persistent left navigation tree; §5 deliberately adapts the information architecture while retaining System Informer’s dense list, toolbar, status bar, graphs, mini-info, and tray behavior. This is a documented deviation, not an accidental reinterpretation.

### 1.2 Data/provider architecture

System Informer is not a polling loop that walks `/proc`-like tables directly in the UI. It has a provider framework:

- `phlib/provider.c` defines providers with registration, enabled/boost state, and update callbacks. The process/service/network pages subscribe to `GeneralCallbackProcessProvider*Event`, `…ServiceProvider*`, `…NetworkProvider*` events (`SystemInformer/mwpgproc.c:56-78`, `mwpgsrv.c:56-78`, `mwpgnet.c:56-78`).
- `phlib/workqueue.c` and `phlib/circbuf.c` supply the worker pool and lock-free-ish circular buffers used by graphs and provider histories.
- Process records are reference-counted objects (`SystemInformer/procprv.c`, `procrec.c`); the UI holds nodes (`SystemInformer/proctree.c`) that point at records, so a refresh mutates records and invalidates rows instead of rebuilding widgets.
- The network page is backed by `GetExtendedTcpTable`/`GetExtendedUdpTable` with `TCP_TABLE_OWNER_MODULE_ALL` and `UDP_TABLE_OWNER_MODULE` (`SystemInformer/netprv.c:74-92`, `netprv.c:1753-1995`), i.e. the OS returns the owning PID and module directly.
- Service enumeration/control uses SCM APIs in `SystemInformer/srvprv.c`, `srvctl.c`; the ExtendedServices plugin adds dependencies, triggers, recovery, package/PnP pages (`plugins/ExtendedServices/*.c`).

### 1.3 Kernel driver / KPH

`KSystemInformer` is a signed kernel driver with a user-mode client (`ksi.dll`) and a message protocol. Its own README states that it “optimizes retrieval of information, enables broader inspection, and informs of system activity in realtime”, and that access is restricted to verified callers by signing/privilege/state checks (`KSystemInformer/README.md`).

KPH’s user API surface is enumerated in `kphlib/include/kphapi.h`:

- Process classes: basic/state information, quota limits, base priority, priority class, affinity mask, priority boost, I/O priority, page priority, power-throttling state, empty working set, WSL PID, sequence/start key, image section/file name (`kphapi.h:87-104`).
- Thread classes: priority, base priority, affinity, ideal processor, priority boost, I/O/page priority, actual base priority, group affinity, power throttling, I/O counters, WSL TID, kernel stack (`kphapi.h:109-124`).
- Object classes: basic/name/type information, handle flags, process/thread basic info, ETW registration, file-object info, section info/mappings/relocations, object attributes (`kphapi.h:201-223`).
- Memory classes include image/data sections and mapped information (`kphapi.h:413-415`).

The driver also implements a ring-buffer “informer” for events (`KSystemInformer/informer.c`, `ringbuff.c`, `kphlib/kphringbuff.c`) and dynamic data resolution against `ntoskrnl.exe` builds (`kphlib/kphdyn.xml`), which is how it survives Windows version changes. The driver is optional for many features but required for full handle/object/memory/thread access and low-level event monitoring.

### 1.4 Plugin system (explicitly rejected for unix-informer)

Plugins are DLLs exporting a registration entry point and receiving a `PH_PLUGIN_INFORMATION` struct (`SystemInformer/include/phplug.h:676-704`). They can:

- add tab pages (`PhPluginCreateTabPage`), menu items (`PhPluginCreateEMenuItem`), process/thread/module/service/handle context-menu items;
- add process property pages (`GeneralCallbackProcessPropertiesInitializing`);
- register tray icons, mini-info sections, sysinfo sections, TreeNew columns, highlighting colors, tooltips, options pages, and notification handlers;
- call back into the app through function-pointer tables (`phplug.h:469-584`).

Plugin loading is a runtime DLL load (`SystemInformer/plugin.c`, `plugman.c`); plugin access to KPH is restricted unless the plugin is signed by the build key (`KSystemInformer/README.md`). unix-informer does not reproduce this: the same functionality is compiled into built-in modules registered at startup (§4), and there is no `dlopen`/`LoadLibrary` path anywhere.

---

## 2. Process list and process tree

### 2.1 Columns

`SystemInformer/proctree.c:124-231` registers the full column set. Default-visible columns are marked `TRUE` in the first `PhAddTreeNewColumn*` argument:

| Default columns | Optional columns (selection) |
|---|---|
| Name, PID, CPU, I/O total rate, Private bytes, User name, Description | Company, Version, File name, Command line, Peak private bytes, Working set, Private/shared/shareable WS, Virtual size, Page faults, Session ID, Priority class, Base priority, Threads, Handles, GDI/USER handles, I/O read/write/other rates, Integrity, I/O/page priority, Start time, total/kernel/user CPU time, Verification status, Verified signer, ASLR/DEP/CFG Guard/CET, Relative start time, Bits, Elevation, Window title/status, Cycles/delta, CPU/private/IO history sparklines, Context switches/delta, Page-fault delta, I/O counts/bytes/deltas, OS context, paged/nonpaged pool, working-set min/max, subsystem, package/app ID, DPI awareness, file timestamp/size, subprocess count, job ID, protection, desktop, critical, PID hex, architecture, parent PID, parent console PID, commit, priority boost, CPU average/kernel, power throttling, image coherency, error mode, code page, timeline. |

Behavior details worth copying:

- Numeric columns right-aligned; path columns use path ellipsis; sizes/times are human-formatted; cells can be monospace (`PH_ALIGN_MONOSPACE_FONT`).
- “History” columns are custom-drawn sparklines (`TN_COLUMN_FLAG_CUSTOMDRAW`), with descending sort by recent activity.
- Columns are user-reorderable, resizable, hideable; layouts are persisted per column set (`SystemInformer/colsetmgr.c`, `SystemInformer/colmgr.c`).
- The tree column is the name column; indentation and expand/collapse are part of the list control, not a separate pane.

### 2.2 Tree construction and updates

`SystemInformer/proctree.c` builds nodes from process records, links parent/child by PID, handles PID reuse via start time/sequence, and supports “sort child processes”, “sort root processes”, “scroll to new processes”, hide-other-user/signed/system filters (`SystemInformer/mwpgproc.c:96-150`). Rows are updated incrementally on provider add/modify/remove events (`mwpgproc.c:60-78`), with state-highlight animations for new/removed processes (`proctree.c:460-470`, `proctree.c:574-581`).

### 2.3 Highlighting rules

Default semantic colors are applied in `proctree.c:4993-5057`:

- plugin-provided color first (`GeneralCallbackGetProcessHighlightingColor`);
- being debugged, suspended, partially suspended, efficiency mode/power throttling, background priority, low image coherency, packed, protected process, handle-filtered, elevated/UIAccess, Pico/subsystem, immersive.

User rules are configured on the Highlighting options page (`options.c:3968-3977`: Processes, Threads, Environment, Token, Memory, Modules, Handles, Services; color pickers and enable flags), and per-object colors are stored in settings (`SystemInformer/settings.c`). New/removed rows get transient colors (`PhCsColorNew`, `PhCsColorRemoved`).

### 2.4 Search and find

The toolbar search box is a live filter over the current list (`plugins/ToolStatus/filter.c:24-150`), matching many fields including PID hex, signer, priority class and verification state. The Find dialog (`plugins/ToolStatus/find.c`) supports case-sensitive, whole-word, and `*`/`?` wildcard matching over visible columns and navigates matches. A separate “Find handles or DLLs” dialog (`SystemInformer/findobj.c`) searches the object manager/handle space.

### 2.5 Process actions

The process context menu (`SystemInformer/procprp.c:534-621`) includes:

- Terminate / Terminate tree, Suspend / Suspend tree, Resume / Resume tree, Freeze/Thaw, Restart;
- Create dump file (minimal/limited/normal/full/custom), Debug;
- Affinity, Priority (real time/high/above normal/normal/below normal/idle), I/O priority (high/normal/low/very low), Page priority;
- Miscellaneous: activity moderation, critical, detach from debugger, efficiency mode, execution required, GDI handles, heaps, locks, flush heaps, modified pages, reduce working set, Run as…, Run as this user…, virtualization;
- Search online, Open file location, Security.

Actions are dispatched through `SystemInformer/actions.c`; privileged variants go through the phsvc service or KPH (`SystemInformer/phsvc`, `admintask.c`).

### 2.6 Property sheets

`SystemInformer/procprp.c:1878-2040` adds pages in this order:

1. General (`prpggen.c`) — image, company, version, file name, command line, current directory, start time, parent, mitigation policies, integrity, protection, permissions, terminate.
2. Statistics (`prpgstat.c`) — grouped list of CPU, memory, I/O, other and energy counters (see `prpgstat.c:159-223` for the grouping and item list).
3. Performance (`prpgperf.c`) — live CPU, private-bytes and I/O graphs (`prpgperf.c:94-114`).
4. Threads (`prpgthrd.c`) — thread list, priorities, start address/module, state, CPU time, context switches; actions terminate/resume/analyze wait/critical (`prpgthrd.c:526-535`).
5. Token (`tokprp.c`) — user/SID, groups, privileges, integrity, virtualization; editable where permitted.
6. Modules (`prpgmod.c`) — base, size, description, version, file name, load count, verification/signer, ASLR/CFG, timestamp, entry point, parent base; actions open location/properties; static-dependency search.
7. Memory (`prpgmem.c`) — regions with base/type/size/protection/use/working-set breakdown; change protection, read/write, search, dump to text/CSV (`prpgmem.c:423-425`).
8. Monitor (`informer.c`/`ksisup.c`, KPH) — real-time event monitor when the driver is at medium level.
9. Environment (`prpgenv.c`) — process/user environment trees.
10. Handles (`prpghndl.c`) — type, name, granted access, attributes, object address, handle value; close/security/properties.
11. Job (`prpgjob.c`) — job limits, processes, terminate, add process (KPH required).
12. Services (`prpgsrv.c`) — services hosted by the process.
13. WMI providers (`prpgwmi.c`) — for WMI/service-host processes.
14. Plugin pages — .NET assembly/counters, etc.

The property sheet is a tabbed dialog created per process (`procprp.c:2050-2080`), with a “Loading…” placeholder (`PhProcessPropPageLoadingText`) and pages added asynchronously after stage-1 process data is available. This is a pattern to preserve: the sheet opens immediately; each page fills in independently.

### 2.7 Mini info

`SystemInformer/miniinfo.c:613-617` registers sections “Graphs”, “CPU”, “Commit charge”, “Physical memory”, “I/O”. It is a pinned/hover popup with graphs and per-section text, opened from the process list and tray. It has pin types (manual, icon, active, hover, child control) and refresh throttling (`miniinfo.c:24-60`).

---

## 3. Other major areas

### 3.1 Services

`SystemInformer/srvlist.c:145-162` columns: Name, PID, Display name, Type, Status, Start type, Binary path, Error control, Group, Description, key modified time, verification status/signer, file name, timeline, exit code, username. Actions start/continue/pause/stop/restart (`mwpgproc.c` service handlers, `srvctl.c`). ExtendedServices adds Dependencies, Dependents, Triggers, Package, PnP, Other pages and restart (`plugins/ExtendedServices/main.c:300-370`, `srvprgrs.c`).

### 3.2 Network

`SystemInformer/netlist.c:129-143` columns: Name, PID, Local address/port, Remote address/port, Protocol, State, Owner, timestamp, local/remote hostname, timeline, Hyper-V service. The provider fills owner PID/module from the OS table (`netprv.c:1753-1995`), resolves hostnames asynchronously (`netprv.c:40-100`), and supports filters for waiting connections (`mwpgnet.c`). NetworkTools adds ping, traceroute, whois, GeoIP columns and extended TCP statistics (`plugins/NetworkTools/main.c:291-319`, `pages.c`).

### 3.3 Disks, GPU, hardware, devices

- Disk page: `plugins/ExtendedTools/disktab.c` (tab page “Disk”), ETW disk monitor (`etwdisk.c`), per-process disk statistics in the extended Statistics page (`main.c:770-805`).
- GPU page: `plugins/ExtendedTools/gpusys.c`, `gpumon.c`, `gpunodes.c`, `gpuprprp.c`; per-process GPU statistics, GPU details, tray icons.
- NPU page: `npusys.c`, `npunodes.c` (newer).
- Sensors/power: `pwrgrid.c` (power forecast), firmware/SMBIOS/ACPI/TPM pages (`smbios.c`, `acpitables.c`, `firmware.c`, `tpm.c`).
- HardwareDevices: device tree with Disk/Graphics/Network/RAPL device classes (`plugins/HardwareDevices/deviceprops.c`, `devicetree.c`), device enable/disable/restart/uninstall, driver search, registry keys, security.
- System information dialog: `SystemInformer/sysinfo.c:655-657` has CPU, Memory, I/O sections plus plugin sections (GPU, Disk, Network) and graph panels.

### 3.4 Kernel, handles and low-level inspection

- Handle list: `SystemInformer/hndllist.c:89-103` (Type, Name, granted access symbolic, handle, object address, attributes, access, original name, file-share access, handle value/count, reference count, paged/nonpaged size). Handle properties (`hndlprp.c`), security (`secedit.c`), close.
- Kernel objects/object manager: `SystemInformer/findobj.c`, ExtendedTools `objmgr.c`, `objprp.c`; requires KPH.
- Memory read/write/search, protection changes, dumps: `memlist.c`, `memedit.c`, `memprv.c`, `memsrch.c`, `mdump.c`; requires task/process access (KPH or debug privilege).
- Thread stacks/wait chains: `thrdstk.c`, `thrdstks.c`, `anawait.c`, ExtendedTools `waitchain.c`.
- Kernel pool/objects/ETW: ExtendedTools `pooldb.c`, `pooltree.c`, `etwmon.c`, `etwstat.c`.

### 3.5 Tray, taskbar and graphs

- Tray registration (`notifico.c:362-371`): CPU usage, CPU history, I/O history, commit history, physical memory history, text variants (CPU/IO/commit/physical), static icon. The icon update thread runs separately (`notifico.c:1407-1500`); each icon callback draws into a bitmap and returns an `HICON` (`notifico.c:1647-1720` for CPU history).
- Graph style/surfaces: `phlib/graph.c`, `SystemInformer/graphstyles.c`, `graphstyledlg.c`; style options include smooth/motion/fill/text alpha, colors per series (`graphstyles.c:210-302`).
- Toolbar graphs: CPU history, physical memory history, commit charge history, I/O history (`plugins/ToolStatus/graph.c:118-155`); tooltips and per-point values (`graph.c:972-1043`).
- Status bar graphs are values, not sparklines, by default; the toolbar carries the sparklines.
- Taskbar overlay: CPU/IO/commit/physical history or usage as the window’s overlay icon (`plugins/ToolStatus/taskbar.c:61-120`), on a dedicated thread so Explorer hangs do not block the UI.

### 3.6 Run as / elevation / privileged service

`SystemInformer/runas.c` and `runaspkg.c` implement “Run as…” and “Run as this user…”; `admintask.c` implements an admin task via `phsvc` when the UI is not elevated. The phsvc client/server (`SystemInformer/phsvc/`) is a separate privileged service with its own request protocol. This is the direct precedent for the unix-informer helper.

### 3.7 System-wide options

`options.c:438-443` plus the advanced tree:

- General (update interval, highlighting duration, start minimized, etc.);
- Highlighting (per-category color rules; `options.c:3968-3977`);
- Tray Icon (icon choice, size, transparency, click behavior; `options.c` tray dialog);
- Graphs (colors, smooth/fill/motion, text box opacity; `graphstyles.c`);
- Plugins (enable/disable, plugin options).

---

## 4. System Informer plugin → unix-informer built-in module map

The DLL plugin mechanism is rejected. Each plugin’s user-visible functionality becomes a statically registered module in `uninformer-modules`; modules can contribute pages, columns, actions, samplers and settings, but are compiled in and cannot be loaded at runtime.

| System Informer plugin | Path | Functionality | unix-informer module |
|---|---|---|---|
| ToolStatus | `plugins/ToolStatus/` | Toolbar, search, status bar, graphs, tray icon, taskbar overlay, filter/find, window targeting | `toolstatus` (UI chrome + tray/status models; no plugin interface) |
| ExtendedTools | `plugins/ExtendedTools/` | GPU/NPU, disk page + ETW disk, network/disk system graphs, process GPU/disk/net stats, tray icons, pool/object/ETW/SMBIOS/ACPI/firmware/TPM/WBCL/power/cache/named pipes/reparse/unloaded modules/wait chain/WS watch | `gpu`, `npu`, `disks`, `network`, `hardware`, `firmware`, `kernel`, `process-extra` |
| HardwareDevices | `plugins/HardwareDevices/` | Device tree, device properties, enable/disable/restart/uninstall, driver search, registry keys, security | `hardware` |
| NetworkTools | `plugins/NetworkTools/` | Ping, traceroute, whois, GeoIP columns, extended TCP stats | `network-tools` |
| ExtendedServices | `plugins/ExtendedServices/` | Dependencies, dependents, triggers, recovery, package/PnP pages, restart | `services` |
| ExtendedNotifications | `plugins/ExtendedNotifications/` | Notification filters, toast, file logging | `notifications` |
| WindowExplorer | `plugins/WindowExplorer/` | Desktop/thread window lists, window properties, highlighting, UIA | `windows` |
| DotNetTools | `plugins/DotNetTools/` | .NET assemblies, CLR performance counters, thread stacks, .NET process page | `managed-runtime` (Windows-only semantics; see matrix) |
| OnlineChecks | `plugins/OnlineChecks/` | Upload file/hash to VirusTotal/Hybrid-Analysis/filescan/Jotti; scan process/module/service | `online-checks` (explicit user action, opt-in) |
| UserNotes | `plugins/UserNotes/` | Per-executable notes and default priority/IO/page priority (IFEO) | `notes` (notes; priority defaults via helper) |
| AgentTools | `plugins/AgentTools/` | MCP/agent-facing snapshots and tools | `agent` (local MCP server, read/approved actions) |
| Updater | `plugins/Updater/` | Update check/download/install | `updater` (signed HTTP update; no updater CLI) |

---

## 5. Canonical UI/UX specification

This is the final, owner-mandated layout. It supersedes the earlier left-sidebar draft: **the process list is the landing screen and the primary surface**. There is no persistent navigation sidebar; categories that are not process-related live in separate tabs/windows or in the toolbar overflow. Dense, System Informer-like spacing and information density win over decorative navigation.

### 5.1 Layout principles

- **Process-list first.** Launching the app shows the live process tree/list immediately; no dashboard, no overview cards, no sidebar.
- **Compact rows.** Default row height 20 px (18 px optional), header 22 px, UI font 11.5–12 px (system font), numeric columns optionally monospaced. Cell padding 2 px vertical / 4 px horizontal. No oversized buttons or card padding.
- **Few icons.** Only icons that aid scanning: 16 px process icon, 10 px tree disclosure triangle, small status glyphs (lock, paused, signed, root, GPU), and the tray icon. Tabs, toolbar labels and menus are text-first; `gpui_component::Icon` is used sparingly and never as decoration.
- **Charts are secondary and dense.** The main window has no large charts. Four 96×18 micro-sparklines live in the toolbar; the full system monitor opens as a separate popup/window.
- **Everything is a native window.** Main list, system monitor, and process details are independent windows; only destructive confirmations are modal.

### 5.2 Main window (process list)

| Element | Dimension | Behaviour |
|---|---|---|
| Main window | default 1120×720; min 820×460; restored per display | Single instance. Title “Unix Informer — <host>”. Traffic lights in a compact 30 px title strip; no custom large title bar. |
| Toolbar | 32 px | Refresh (⌘R), Pause/resume (Space), Find (⌘F), Find file/handle owner (⇧⌘F), System Monitor (⌘M), Options (⌘,), always-on-top; then 4 micro-sparklines (CPU, memory, disk, network); right-aligned live search field (min 180 px, grows). |
| Tab strip | 26 px | “Processes”, “Services”, “Network” (SI’s built-in pages). Tabs are text + count badge; no icons. Plugins’ pages become modules reachable from the toolbar/menu/system-monitor, not a sidebar. |
| List header | 22 px | Sortable, resizable, reorderable; path ellipsis; numeric right alignment; filter indicator. |
| Process list | flex | The primary surface from top to bottom. Tree indentation 12 px per level; disclosure hitbox 14×14 px; row selection by click; multi-select with ⌘/⇧; keyboard navigation. |
| Inline detail peek | optional 180 px, collapsible | Off by default. When enabled, a bottom pane shows the selected process’s tiny CPU/memory/IO sparklines, command line, and quick actions. It never displaces the list. |
| Status bar | 22 px | CPU, memory, free, process/thread/FD counts, I/O rates, visible/selected counts, sampling interval and live/paused/scrubbed state, helper/TCC chip. |
| Menu bar | native | Unix Informer, File, View, Processes, Tools, Help; app menu includes Settings, Services, Hide, Quit. |

The main window has **no left navigation tree**. `Services` and `Network` are top tabs, matching System Informer’s built-in pages; the monitoring modules (Disks, GPU, Sensors, Power) are also reachable from the System Monitor’s section switcher; Hardware, Windows, Users, Kernel, Notes, Online Checks and Agent are opened from Tools/toolbar overflow. This preserves the compact process-list-first layout.

### 5.3 System Monitor window (popup/window)

- Opened by ⌘M, the toolbar “System Monitor” button, Tools → System Monitor, or the tray menu. **It is never the landing screen.**
- Singleton, non-modal, 960×600 default, min 760×480; restored geometry; can stay open while the main window is closed.
- Header 28 px: section switcher (Overview, CPU, Memory, Disk, Network, GPU, Sensors, Power) as compact text tabs; time-window selector (1 m / 5 m / 15 m / 1 h); pause; “Open process list”.
- Content: dense 2-column grid of 260×140 px charts (no cards, no hero numbers), with 1 px separators and 11 px labels. Overview shows 6 charts: CPU (user/system stacked), memory (used/cached/compressed), disk (read/write), network (RX/TX), GPU (utilization/memory), sensors (hottest 3 + fan). Each section expands its chart to 2× width when selected.
- Hover crosshair + value tooltip; drag to scrub history without stopping sampling; “Live” button returns to now.
- Secondary tables under charts: top processes by the selected metric (10 rows, compact), per-core strip (one 10 px bar per core), interfaces, disks, sensors.
- Closing hides the window; it does not quit the app.

### 5.4 Process details window

- Opened by double-click (or Enter) on a process row. **One non-modal window per process key**, reused and focused if already open; a second double-click focuses the existing window.
- Default 980×700, min 720×520; restored per process key for the session; closes independently of the main list; closing releases its detail subscriptions.
- Compact tab bar (28 px), text-only: **General, Performance, Threads, Modules, Handles/Files, Network, Memory, Environment, Security/Signature**. Platform/module pages append: GPU, Services (launchd/systemd), Windows, Notes. No tab icons.
- General layout: 2-column property grid (label 140 px, value flex), 22 px rows, 11.5 px type; action buttons small and right-aligned (Terminate, Suspend/Resume, Priority, Run as, Open location, Copy).
- Performance tab: three 240×100 graphs (CPU user/system, memory footprint, disk I/O) + current values; no giant chart.
- Threads/Modules/Handles/Files/Network/Memory: compact tables with the same 20 px rows and column behavior as the main list; toolbar has only search + export.
- Unavailable tabs remain visible but disabled with a lock glyph and a one-line reason in the tab tooltip; opening a tab with partial capability shows the available fields plus an inline capability notice.
- The window is a real top-level window (not a sheet, not a modal dialog), so the main list stays interactive and multiple processes can be compared.

### 5.5 Window behaviours

| Behaviour | Rule |
|---|---|
| Single instance | On launch, acquire an exclusive `flock` on `…/instance.lock`. If held, send an “activate” message over a per-user Unix socket (`…/instance.sock`) and exit 0. macOS may additionally use `NSApplication` activation; Linux uses the same socket (no D-Bus requirement). A second launch never creates a second sampler or helper client. |
| Main window | Singleton. Closing it hides it and keeps the tray/System Monitor running when a tray host exists (default). On a Linux desktop with no StatusNotifier host, closing the main window quits (no invisible app). Setting “Quit when main window closes” forces quit. ⌘Q always quits. |
| System Monitor | Singleton; ⌘M toggles show/hide; closing hides; it does not quit. Opening from the tray activates and raises it. |
| Details windows | One per `ProcessKey`; reused/focused; non-modal; closed when the process exits (window shows a “process exited” banner and a Close button, retaining the last snapshot). |
| Window type | Main, System Monitor and details are independent top-level windows, not child windows or sheet attachments. Only the tray menu is a native popup; destructive confirmations are modal dialogs. |
| Focus | New windows become key but do not steal focus from the main list while the user is typing in search. Tray menu actions explicitly activate the target window. |
| Full screen | Allowed for the main window and System Monitor; details windows are resizable but not full-screen by default. |
| Restore | Main and monitor geometry restored; details windows are not restored across launches, only per session. |
| Always on top | Available for System Monitor and details; main window optional. |
| Modal dialogs | Only destructive confirmations (terminate tree, kill other user, eject, kext unload, capture start) and helper/TCC install prompts. |

### 5.6 Compact typography and spacing

| Token | Value |
|---|---|
| UI font | System UI, 11.5 px base, 11 px table cells, 10.5 px status bar, 12 px window titles |
| Numeric font | System monospaced optional (toggle), 11 px |
| Row height | 20 px default; 18 px “thin rows”; 22 px “comfortable” |
| Header height | 22 px |
| Cell padding | 2 px vertical, 4 px horizontal; 6 px before/after tree disclosure |
| Tree indent | 12 px per depth; 10 px disclosure glyph |
| Tab height | 26 px main, 28 px details |
| Toolbar height | 32 px main, 28 px monitor |
| Status bar | 22 px |
| Separators | 1 px, theme border color, no shadows |
| Icons | 16 px process, 12 px status glyphs, 10 px disclosure; tray 18/22 px height |

### 5.7 Column defaults

| Surface | Default-visible columns |
|---|---|
| Processes (main) | Name (tree, with 16 px icon), PID, CPU %, Memory, Disk I/O, Network ↓/↑, Threads, User, Status/Signature |
| Services tab | Label, PID, Domain, Status, Run at load, Program, Last exit, User |
| Network tab | Process, PID, Proto, Local, Remote, State, Interface, ↓ rate, ↑ rate, Total |
| Details → Threads | TID, CPU, State, Priority/QoS, Start address/module, User time, Kernel time |
| Details → Modules | Name, Base, Size, Version, Signed, Load address |
| Details → Handles/Files | Type, Name/Path, Access, FD/Port, Size |
| Details → Network | Proto, Local, Remote, State, ↓/↑ rate, Total |
| Details → Memory | Base, Size, Protection, Type/Use, Resident |
| Monitor → top processes | Name, PID, metric value, % |
| Monitor → disks | Disk, Read, Write, Busy %, Temp/Health |
| Monitor → sensors | Sensor, Value, Unit |

All SI optional columns remain in the column chooser, mapped to the platform concepts (Handles→FDs+Mach ports, Session ID→audit session, Integrity→credentials/capabilities, Verification→code signature). `Page`-specific column sets and widths persist.

### 5.8 Interaction details

- **Context menus**: grouped by verb (Open, Inspect, Copy, Signal, Priority, Affinity/QoS, Debug, Destructive). Destructive items are last, separated, danger-colored, and require a confirmation naming PID + start time + executable.
- **Search**: ⌘F focuses; incremental; `*`/`?`, quoted phrases, `pid:`, `uid:`, `state:`, `port:`, `proto:`, `signed:` tokens; invalid tokens show inline error; Esc clears; matching substrings highlighted in cells.
- **Highlight rules**: rule editor (scope, predicate builder, color swatches, priority, enable, live preview); defaults mirror SI (new, removed, suspended, debugged, elevated/root, unsigned, protected, helper-denied). Rules apply to the list and details tables.
- **Keyboard** (list-first): ↑/↓, PgUp/PgDn, Home/End; ←/→ collapse/expand; Enter opens details; Space pauses sampling; ⌘F search; ⇧⌘F find file/handle owner; ⌘M System Monitor; ⌘K command palette; ⌘R refresh; ⌘, settings; ⌘1/⌘2/⌘3 Processes/Services/Network; Delete terminates (confirmation); Esc clears search/closes transient panel; Tab cycles search ↔ list ↔ status.
- **Mini info**: hover after 350 ms (or pin) shows a compact 280×180 popover with CPU/memory/IO/network sparklines, command line and quick actions; `Pin` keeps up to 4; `Open` opens details.
- **Tray**: dynamic menu-bar icon with live graph or text (CPU, memory, disk, network, GPU, temperature; compact/normal/wide; graph-only/text-only/both). Left click opens the native menu; the menu’s first section shows live values, then “System Monitor…”, “Processes…”, Pause/Resume, “Tray display” submenu, Settings, About, Quit. Right click opens the same menu. Icon/text update at 1 Hz; no animation. Selecting “System Monitor…” opens the monitor window (never the landing screen).
- **Dark theme**: near-black window `#0f1115`, list `#12151a`, header `#1a1f26`, borders `#272d36`, text `#e6e9ef`, muted `#9aa4b2`, accent `#4c9aff`, success `#3fb950`, warning `#d29922`, danger `#f85149`; semantic row colors desaturated; honor reduced motion and increased contrast.
- **Accessibility**: table `cell_label`/`row_label`, focus rings only for keyboard focus, VoiceOver descriptions for tree disclosure and status glyphs, minimum 11 px text (no sub-10 px).

Reference-tool columns folded into this spec (details in `05-reference-tools.md`): per-flow rates/total bytes and responsive connection columns from RustNet; battery health/power and per-device GPU memory from Stats and mission-center; per-core strip and dense chart grammar from btop/syswatch; time-window zoom and process tree/search/kill behavior from bottom. None of their CLI-based data paths are adopted.

---

## 6. Feature matrix

Notation: **Priv** = `none` (user-level), `helper` (privileged helper), `entitlement` (Apple-granted), `TCC` (user privacy grant), `private` (private framework, in-process), `root` (root/daemon). macOS and Linux verdicts are for unix-informer, not for System Informer.

### 6.1 Processes

| # | Feature | System Informer evidence | What SI does | macOS implementation | Linux implementation | Priv | macOS | Linux |
|---|---|---|---|---|---|---|---|---|
| P1 | Enumerate processes, identity, parentage, state, start time, uid/gid, nice | `proctree.c:124-231`, `procprv.c`, `mwpgproc.c:56-150` | Virtualized tree/list with stable identity and PID-reuse handling | `proc_listpids` + `proc_pidinfo(PROC_PIDTBSDINFO)` / `PROC_PIDT_SHORTBSDINFO`; `sysctl KERN_PROC_ALL` for bulk; identity = `(pid, pbi_start_tvsec, pbi_start_tvusec)` | `procfs` `/proc/<pid>/stat` + `status`, `pidfd_open`; identity = `(pid, starttime)` | none | 🟢 | 🟢 |
| P2 | Process tree, expand/collapse, sort roots/children | `proctree.c`, `mwpgproc.c:96-150` | Parent/child tree, reparenting, persistent expansion | Same records; roots = launchd (1) and kernel_task (0); reparent orphans to launchd; flatten in UI | Same; roots = pid 1 and kthreadd (2); reparent to pid 1 | none | 🟢 | 🟢 |
| P3 | CPU %, total/user/system, per-thread | `prpgstat.c`, `prpgthrd.c:97-117`, `proctree.c:126` | Delta of CPU time over interval, per process/thread | `proc_pid_rusage` (`ri_user_time`, `ri_system_time`) for own/other users with privilege; `PROC_PIDTASKINFO`; per-thread `PROC_PIDTHREADINFO`; system ticks `host_statistics64(HOST_CPU_LOAD_INFO)` + `host_processor_info` | `/proc/<pid>/stat` utime/stime, `/proc/<pid>/task/*/stat`; `/proc/stat` | helper for other users' rusage/threads; own none | 🟡 | 🟢 |
| P4 | Memory: resident/footprint, virtual, page faults, compressed | `proctree.c:128,138-145`, `prpgstat.c:181-195` | Multiple memory columns and stats | `proc_pid_rusage` `ri_phys_footprint`, `PROC_PIDTASKINFO` resident/virtual/faults; VM stats `host_statistics64(HOST_VM_INFO64)` | `/proc/<pid>/statm`, `smaps_rollup`, `/proc/meminfo` | helper for other users' taskinfo | 🟡 | 🟢 |
| P5 | Disk I/O per process | `prpgstat.c`, ExtendedTools `main.c:770-805` | Read/write bytes and rates per process | `proc_pid_rusage` `ri_diskio_bytesread/written` | `/proc/<pid>/io` `read_bytes/write_bytes` (root for others) | helper for others | 🟡 | 🟡 |
| P6 | Network per process | `netlist.c:129-143`, `netprv.c:1753-1995` | PID/module attribution from OS table | `NetworkStatistics.framework` (`NStatManagerCreate`, `NStatManagerAddAllTCP/UDP`, description blocks, `kNStatSrcKeyPID`, `kNStatSrcKeyProcessName`, `kNStatSrcKeyRxBytes`, `kNStatSrcKeyTxBytes`); fallback `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` + helper | `NETLINK_SOCK_DIAG` inet/unix diag; inode→`/proc/*/fd`; eBPF/aya for byte counts | private API; helper fallback | 🟡 | 🟡 |
| P7 | Threads page: TID, CPU, priority, state, start address/module, stack | `prpgthrd.c:97-117`, `thrdstk.c`, `thrdstks.c` | Thread list and stack/wait analysis | `task_for_pid` + `task_threads`, `thread_info`, `thread_get_state`, `PROC_PIDLISTTHREADS`; own threads via `mach_thread_self` | `/proc/<pid>/task/*`, `schedstat`, `wchan`, `stack`; unwind via `perf`/DWARF in-process | helper (task port); SIP limits | 🟡 | 🟢 |
| P8 | Modules/libraries page | `prpgmod.c:91-111` | Base, size, version, signer, load info | Own: `_dyld_image_count`/`_dyld_get_image_header`; other: `task_info(TASK_DYLD_INFO)` + read remote `dyld_all_image_infos`; or `proc_pidinfo(PROC_PIDREGIONPATHINFO)` | `/proc/<pid>/maps` + ELF headers; `/proc/<pid>/smaps` | helper for other processes | 🟡 | 🟢 |
| P9 | Memory regions/protection/read/write/search | `prpgmem.c`, `memedit.c`, `memsrch.c` | Region list, protection change, read/write, search, dump | `task_for_pid` + `mach_vm_region_recurse`, `mach_vm_read_overwrite`, `mach_vm_write`, `mach_vm_protect`; own task without helper; SIP-protected Apple binaries work only with SIP/reduced security disabled (helper supports that state) | `/proc/<pid>/maps` + `process_vm_readv/writev`, `mprotect` via helper (ptrace) | helper; SIP protection | 🟡 | 🟡 |
| P10 | Handles (object/fd) page | `hndllist.c:89-103`, `hndlprp.c` | Type/name/access/attributes; close | `PROC_PIDLISTFDS` + `proc_pidfdinfo(PROC_PIDFDVNODEINFO/SOCKETINFO/PIPEINFO/KQUEUEINFO)`; Mach ports via task port `mach_port_space_info` | `/proc/<pid>/fd` + readlink/stat, `fdinfo`, `/proc/<pid>/maps`, pidfd | helper for other users/ports | 🟡 | 🟢 |
| P11 | Credentials/token page (user, groups, privileges) | `tokprp.c`, `prpgtok.c` | View/edit token privileges, integrity, virtualization | Read `proc_pidinfo(PROC_PIDTBSDINFO)` uid/gid/ruid/svuid and code-sign entitlements (`SecTaskCopyValueForEntitlement`). Live credential/token editing has no POSIX equivalent; the helper can only launch a new process with chosen uid/gid (`SpawnAs`) | Read `/proc/<pid>/status` Uid/Gid/CapEff/CapPrm/NoNewPrivs, `loginuid`; live capabilities are not editable from outside the process; helper can `SpawnAs` | none (read); helper for `SpawnAs` | 🟡 (read; no live edit) | 🟡 (read; no live edit) |
| P12 | Environment page | `prpgenv.c:224-225` | Process and user environment trees | `sysctl KERN_PROCARGS2` (argv/env block) for own; helper for others; `NSProcessInfo.environment` for self | `/proc/<pid>/environ`; `/proc/self/environ` | helper for other users | 🟡 | 🟢 |
| P13 | Services hosted by process | `prpgsrv.c` | List services in a PID | Match launchd jobs' PID from `launch_msg`/plists; systemd unit `MainPID` via D-Bus | systemd `MainPID`; cgroup | helper for system domain | 🟡 | 🟢 |
| P14 | Job/limits page (Windows job objects) | `prpgjob.c:82-95` | Job limits, processes, terminate | No job-object analogue. Show resource limits (`getrlimit`), session/coalition and cgroup membership where present; limits are read-only because Windows job editing has no cross-platform equivalent | cgroup v2 `/sys/fs/cgroup`, `prlimit` read | none | 🟡 (read-only) | 🟢 (read-only) |
| P15 | Kill/suspend/resume/restart/tree | `procprp.c:534-540`, `actions.c` | Signal and tree operations | `kill(2)`, `proc_terminate`, `posix_spawn` for restart; same-user without helper; other users root | `kill`, `pidfd_send_signal`, `/proc/<pid>`; cgroup kill | helper for other users/root-owned | 🟡 | 🟡 |
| P16 | Priority class / nice / QoS | `procprp.c:583-589`, KPH `KphProcessPriorityClass` | Six Windows priority classes | `setpriority` nice −20..20; QoS via `task_policy_set(TASK_CATEGORY_POLICY)` and `thread_policy_set(THREAD_QOS_POLICY)`; UI maps classes to (QoS, nice) | `setpriority`, `sched_setscheduler` (RT needs root) | helper to raise/other users | 🟡 | 🟡 |
| P17 | Affinity mask | `procprp.c:581`, KPH `KphProcessAffinityMask` | Hard CPU affinity | macOS has **no hard process affinity**. Only per-thread advisory `THREAD_AFFINITY_POLICY` tags; UI labels it “Affinity tags (advisory)” and never claims pinning | `sched_setaffinity`/`sched_getaffinity` real mask | helper for other users | 🟡 (advisory) | 🟢 |
| P18 | I/O priority / page priority | `procprp.c:592-604` | I/O and page priority classes | I/O: `setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_THROTTLE/NORMAL/PASSIVE)`; page priority has no macOS equivalent (drop column, not defer feature) | `ioprio_set` (root for others); page priority none | helper | 🟡 | 🟢 (I/O) |
| P19 | Reduce working set / flush heaps / empty WS | `procprp.c:608-619`, KPH `KphProcessEmptyWorkingSet` | Memory trimming | `madvise(MADV_DONTNEED)` on own regions / `mach_vm_behavior_set`; no system-wide equivalent; helper for others | `madvise`, `process_madvise` (5.10+) | helper | 🟡 | 🟡 |
| P20 | Process event monitor (create/exit/image/thread) | `informer.c`, KSystemInformer ring buffer, `ksisup.c` | Real-time event list | EndpointSecurity `es_new_client` + `es_subscribe` (EXEC/FORK/EXIT/OPEN/CLOSE) when entitled; fallback `kqueue(EVFILT_PROC, NOTE_EXIT/FORK/EXEC)` for same-user + 1 Hz diff for all | eBPF tracepoints (`sched_process_exec/exit/fork`) via aya; fallback netlink proc connector or polling | entitlement + root; fallback none | 🟡 | 🟡 |
| P21 | Process dump file | `mdump.c`, `procprp.c:549-577` | Minidump/full dump | Build a Mach-O core-like snapshot with helper: `task_for_pid`, `mach_vm_region_recurse`, `mach_vm_read_overwrite`, thread states, dyld info; write ELF/Mach-O-independent `.uidump` plus raw regions | `process_vm_readv` + `/proc/<pid>/maps` + ELF core writer | helper; SIP blocks Apple binaries | 🟡 | 🟡 |
| P22 | Verification status / signer columns | `proctree.c:164-165`, `verify.c` | Authenticode verification | `SecStaticCodeCreateWithPath`, `SecStaticCodeCheckValidity`, `SecCodeCopySigningInformation` (identifier, team, cdhash, flags), `SecTaskCopyValueForEntitlement` | No OS-wide signature concept; show “unsigned”/package origin (deb/rpm/Flatpak) honestly | none | 🟢 | 🟢 (honest N/A) |
| P23 | Search/filter across fields | `plugins/ToolStatus/filter.c`, `find.c` | Live filter + find dialog | Same model; index name/exe/cmdline/user/pid/uid/signature/bundle id | Same + cgroup/namespace | none | 🟢 | 🟢 |
| P24 | Highlighting rules | `proctree.c:4993-5057`, `options.c:3968-3977` | Semantic + user colors | Same rule engine; scopes Process/Thread/Service/Connection/Sensor; predicate builder; default rules | Same | none | 🟢 | 🟢 |
| P25 | Mini info | `miniinfo.c:605-630` | Hover/pin summary with graphs | gpui `HoverCard` + chart widgets; same sections | Same | none | 🟢 | 🟢 |
| P26 | Find handle/DLL/object | `findobj.c`, `prpgmod.c` | Search object manager/handles | “Find file/user” via `proc_listpidspath`; fd/port search via helper; module search via `proc_regionfilename`/dyld | Search `/proc/*/fd`, `/proc/*/maps` in-process | helper for other users | 🟡 | 🟢 |

### 6.2 Services, drivers, kernel

| # | Feature | SI evidence | SI behavior | macOS | Linux | Priv | macOS | Linux |
|---|---|---|---|---|---|---|---|---|
| S1 | Service list + columns | `srvlist.c:145-162` | Launch/stop, status, exit code | `launch_msg(LAUNCH_KEY_GETJOBS)` in the caller's GUI domain (verified: 560 jobs returned unprivileged on macOS 27.3) + `LAUNCH_KEY_GETJOB` per label; plists in `/System/Library/LaunchDaemons`, `/Library/LaunchDaemons`, `/Library/LaunchAgents`, `~/Library/LaunchAgents` via `plist` crate; **system domain requires the helper** | systemd D-Bus `ListUnits`/`GetUnit` via zbus; `/run/systemd` | helper for system domain | 🟡 (user domain 🟢) | 🟢 |
| S2 | Start/stop/restart/enable/disable | `srvctl.c`, `mwpgproc.c` service handlers | SCM control | `launch_msg(LAUNCH_KEY_STARTJOB/STOPJOB/SUBMITJOB/REMOVEJOB)` in system/gui domain; `SMAppService` for own job; root/helper for system domain | `StartUnit`/`StopUnit`/`RestartUnit`/`EnableUnitFiles` via D-Bus + polkit (app-direct, no helper needed) | helper (macOS) / polkit (Linux) | 🟡 | 🟡 |
| S3 | Service properties: dependencies, triggers, recovery, logs, env | ExtendedServices `main.c:300-370` | Dedicated pages | Parse plist keys (`KeepAlive`, `RunAtLoad`, `StartInterval`, `StartCalendarInterval`, `WatchPaths`, `MachServices`, `Sockets`, `ProcessType`, limits, env); “dependencies” = referenced jobs/programs; logs via `OSLog` store (in-process `OSLogStore` API) | systemd `Unit` properties (`Requires`, `After`, `Wants`, `Triggers`, `Restart`, `ExecStart`, env), journal via `sd-journal` | helper for privileged units | 🟡 | 🟢 |
| S4 | Drivers/kexts list, load/unload | `devprv.c`, `srvlist.c` driver type; ExtendedTools `svcext.c` | Driver services and load/unload | `KextManagerCopyLoadedKextInfo` + IOKit registry; load/unload `KextManagerLoadKextWithIdentifier`/`Unload` (root; Apple Silicon requires reduced security for third-party kexts; Apple kexts blocked by SIP) | `/proc/modules`, `/sys/module`; `finit_module`/`delete_module` syscalls (root) | root/helper | 🟡 | 🟡 |
| S5 | Kernel objects / object manager | `findobj.c`, ExtendedTools `objmgr.c` | NT object namespace | No object manager. Substitute: Mach ports/port sets (task port), kobjects via IOKit registry, kernel task stats | `/sys/kernel`, cgroup namespaces, `/proc/kallsyms` (restricted), BPF maps | helper | 🟡 | 🟡 |
| S6 | Kernel pool/ETW traces | ExtendedTools `pooldb.c`, `etwmon.c` | Pool tags, ETW sessions | No ETW/pool. Substitute: `OSLog`/`os_signpost` streams, EndpointSecurity, kdebug (SIP-restricted); show what is available | ftrace/perf/eBPF tracepoints; no CLI (`tracefs` files read, perf_event_open) | root/helper | 🟡 | 🟡 |
| S7 | System information dialog (CPU/Memory/I/O + plugin panels) | `sysinfo.c:655-657`, `syssc*.c`, `syssccpu.c` | Graphs, per-CPU, memory breakdown | `host_statistics64`, `host_processor_info`, `sysctlbyname`, IOKit, IOReport, SMC (if present) | `/proc/stat`, `/proc/meminfo`, `/proc/vmstat`, sysfs | none | 🟢 | 🟢 |

### 6.3 Network

| # | Feature | SI evidence | SI behavior | macOS | Linux | Priv | macOS | Linux |
|---|---|---|---|---|---|---|---|---|
| N1 | TCP/UDP connection table | `netlist.c:129-143`, `netprv.c:1753-1995` | Protocol, addresses/ports, state, owner module/PID | `NetworkStatistics` flows; `sysctl net.inet.tcp.pcblist_n`/`udp.pcblist_n`; `proc_pidfdinfo` for owner | `NETLINK_SOCK_DIAG` (`inet_diag_req_v2` TCP/UDP, `unix_diag`) | none/helper | 🟢 | 🟢 |
| N2 | Per-process network rates | `netlist.c`, extended stats | Down/up bytes and rates | `NetworkStatistics` cumulative byte keys → deltas; fallback per-fd counters | eBPF socket maps (`aya`) or `/proc/<pid>/net` + inode mapping; root for all | helper fallback | 🟡 | 🟡 |
| N3 | Interface stats, addresses, routes, ARP/NDP, DNS | `mwpgnet.c`, `netprv.c` | Interface list, counters, resolution | `getifaddrs`; `sysctl NET_RT_IFLIST2`; `NET_RT_DUMP`; `NET_RT_FLAGS RTF_LLINFO`; SystemConfiguration DNS; CoreWLAN for SSID (Location TCC) | rtnetlink (interfaces/addresses/routes/neighbors), ethtool ioctls, `/etc/resolv.conf` + systemd-resolved D-Bus | TCC for SSID | 🟢 | 🟢 |
| N4 | Hostname resolution, GeoIP, ASN | `netprv.c:40-100`, NetworkTools `country.c` | Async resolution and country column | `getaddrinfo` on worker, `maxminddb` local DB (downloaded by updater, not CLI), `hickory-resolver` for DNS | same | none | 🟢 | 🟢 |
| N5 | Packet capture / DPI | NetworkTools; RustNet comparison | Payload/protocol inspection | `/dev/bpf*` (helper root) or `pcap` crate; PKTAP (`pktap` device) gives process metadata; parse with `etherparse`; no CLI | `AF_PACKET` + TPACKET_V3 (root/CAP_NET_RAW); eBPF socket filter; `etherparse` | root/helper | 🟡 | 🟡 |
| N6 | Network tools: ping/traceroute/whois | NetworkTools `ping.c`, `tracert.c`, `main.c:291-319` | Built-in tools | ICMP via `SOCK_DGRAM/IPPROTO_ICMP` (unprivileged where permitted) or helper raw socket; traceroute via UDP/TTL + `IP_RECVTTL` (helper for raw); whois over TCP/43; DNS via `hickory-resolver` | ICMP datagram socket (`ping_group_range`), UDP traceroute, TCP/43, hickory | helper for raw ICMP/traceroute | 🟡 | 🟡 |

### 6.4 Storage, GPU, sensors, hardware

| # | Feature | SI evidence | SI behavior | macOS | Linux | Priv | macOS | Linux |
|---|---|---|---|---|---|---|---|---|
| D1 | Disk/volume list, capacity, mount info | ExtendedTools `disktab.c`, `etwsys.c:77-84` | Disk page, details, graphs | `getfsstat`/`statfs`, DiskArbitration (`DADiskCreateFromBSDName`, `DADiskCopyDescription`), IOKit `IOBlockStorageDriver` properties | `/proc/mounts`, `statvfs`, `/sys/class/block`, udev | none; mount/eject helper | 🟢 | 🟢 |
| D2 | Disk I/O rates and busy % | `etwsys.c`, `etwdisk.c`, `disktab.c` | Per-disk read/write/IOPS/busy | IOKit `IOBlockStorageDriver` `Statistics` (`Bytes (Read/Write)`, `Operations`, `Total Time`); per-process from `proc_pid_rusage` | `/proc/diskstats`, `/sys/block/*/stat` | read none | 🟢 | 🟢 |
| D3 | SMART / NVMe health | ExtendedTools disk details, `smartctl` external in SI? SI uses `IOCTL_STORAGE_PREDICT_FAILURE`/SMART via storage APIs | SMART attributes, temperature, health | `IONVMeSMARTInterface::SMARTReadData` (`NVMeSMARTData`: temperature, spare, percent used, data units, power cycles, unsafe shutdowns, media errors) and `IOATASMARTInterface`; attempt only when the service exposes the user client; otherwise show `Unavailable(DeviceNotSupported)`; Apple internal SSD commonly does not expose it | `ioctl(NVME_IOCTL_ADMIN_CMD)` on `/dev/nvme*` or `SG_IO` ATA IDENTIFY/READ DATA; root | root/helper | 🟡 | 🟡 |
| D4 | GPU utilization/memory/power/temp | `gpusys.c`, `gpumon.c`, `gpunodes.c` | GPU page, per-process GPU stats, tray icons | IOKit `IOAccelerator` `PerformanceStatistics` (`Device Utilization %`, `Renderer Utilization %`, `Tiler Utilization %`, memory keys); IOReport channels (`GPU Stats`, `Energy Model`) for power/freq; `metal` for device metadata; per-process GPU process list via IOAccelerator `AGCInfo.fLastSubmissionPID` + `AppUsage` where available | `/sys/class/drm/card*/device/gpu_busy_percent`, `mem_info_*`, hwmon; NVML (`nvml-wrapper`) for NVIDIA; fdinfo (`drm-engine-*`, `drm-memory-*`) for per-process | none/private | 🟢/🟡 | 🟢 |
| D5 | NPU / accelerator | `npusys.c`, `npunodes.c` | NPU page | IOReport/IOHID energy channels for ANE where exposed; no public per-process ANE stats; show measured energy/power only | `/sys/class/accel/*`, fdinfo | none/private | 🟡 | 🟢 |
| D6 | Sensors, temperatures, fans | ExtendedTools power page, HardwareDevices | Temperatures, fans, voltages, power | AppleSMC user client (`AppleSMC` service; `SMCKeyData` read) where present (this host has **no AppleSMC service**); IOHIDEventSystemClient thermal services (private); IOReport energy; fan control via SMC write + helper | `/sys/class/hwmon/*` (`temp*_input`, `fan*_input`, `power*_input`, labels), `/sys/class/thermal` | fan write helper | 🟡 | 🟢 |
| D7 | Battery/power source | ExtendedTools power forecast, `pwrgrid.c` | Battery, AC, charge, cycles, health, power | IOKit `AppleSmartBattery` properties + `IOPSCopyPowerSourcesInfo`/`IOPSGetPowerSourceDescription`; SMC `PPBR`/`PDTR` for power where present | `/sys/class/power_supply/*` (capacity, status, power_now, voltage_now, cycle_count, health), RAPL `/sys/class/powercap/*/energy_uj` | none | 🟢 | 🟢 |
| D8 | Hardware/device tree, properties, driver info | HardwareDevices `devicetree.c`, `deviceprops.c` | Device classes, enable/disable/restart/uninstall, driver search, registry keys | IOKit registry (`IOServiceGetMatchingServices`, `IORegistryEntryCreateCFProperties`, `IORegistryEntryGetChildIterator`), `IOKit` planes; DiskArbitration; `KextManager` for driver bundle info; no enable/disable UI: macOS has no supported per-device toggle (USB/PCI power is driver-managed) → show state and properties, disable unsupported action with reason | `/sys/devices`, `/sys/bus/{pci,usb,platform}`, udev properties, driver symlink; bind/unbind via sysfs (root), `finit_module` for modules | helper for bind/unbind | 🟢 (read) / 🟡 (actions) | 🟢 (read) / 🟡 (actions) |
| D9 | GPU/NPU details, firmware, SMBIOS, ACPI, TPM, WBCL | ExtendedTools `smbios.c`, `acpitable.c`, `firmware.c`, `tpm.c`, `wbcl.c` | System firmware/security pages | IOKit `IODeviceTree`, `IOPlatformExpertDevice` properties (model, serial, board, boot args); firmware version via `sysctl kern.osversion`/`hw.model`; ACPI tables not exposed without root/private → show unavailable; TPM: Secure Enclave has no TPM; show “not present”; no WBCL | `/sys/class/dmi/id/*` (SMBIOS), `/sys/firmware/acpi/tables` (root), `/sys/class/tpm/tpm0`, EFI vars | root/helper for ACPI/TPM | 🟡 | 🟡 |
| D10 | Windows / window explorer | WindowExplorer `wnddlg.c`, `wndprop.c`, `wndprp.c` | Window list, properties, highlighting, message-only/UIA | `CGWindowListCopyWindowInfo` (owner, bounds, layer, alpha; titles need Screen Recording TCC), Accessibility `AXUIElement*` for hierarchy/actions; `NSRunningApplication` for activation; highlight overlay via transparent window + TCC | X11 `x11rb` (`_NET_CLIENT_LIST`, `_NET_WM_NAME`, `_NET_WM_PID`, geometry, `_NET_ACTIVE_WINDOW`) + actions; Wayland `ext-foreign-toplevel-list-v1` where supported (GNOME unavailable) | TCC (macOS); Wayland compositor support | 🟡 | 🟡 |
| D11 | Users & sessions | `usrlist.c`, session columns | User/session list and per-process session | `getpwent`/`getgrouplist`, `getutxent`; audit sessions via `audit_session_self`, `audit_token_to_asid` (helper for other tasks); SystemConfiguration console user | `getpwent`, `getutxent`, logind D-Bus, `/proc/<pid>/loginuid`, cgroup | helper for other audit tokens | 🟡 | 🟢 |

### 6.5 UX/platform features

| # | Feature | SI evidence | SI behavior | macOS | Linux | Priv | macOS | Linux |
|---|---|---|---|---|---|---|---|---|
| U1 | Tray icon graphs (CPU/IO/mem/commit/text) | `notifico.c:362-371`, `notifico.c:1647-1720`, `taskbar.c:61-120` | Multiple dynamic graph icons, taskbar overlay | `tray-icon 0.27`/`NSStatusItem` (verified main-thread in GPUI); `tiny-skia` raster → `Icon::from_rgba`; title text; menu | `ksni 0.3.8` StatusNotifierItem: ARGB32 pixmap + title + D-Bus menu; requires an SNI host (KDE, GNOME AppIndicator extension, etc.); detect and report absence | none | 🟢 | 🟡 |
| U2 | Toolbar + status bar graphs | `plugins/ToolStatus/graph.c:118-155`, `statusbar.c:20-42` | Four toolbar histories, configurable status items | gpui `AreaChart`/`LineChart`; `StatusBar`; same item set | same | none | 🟢 | 🟢 |
| U3 | Notifications, filters, log | `notifico.c`, `notiftoast.cpp`, ExtendedNotifications `main.c:121-124,331-352` | Toast/balloon, include/exclude filters, log file | `UNUserNotificationCenter` (in-app/system), rule engine, JSONL log; no CLI | `org.freedesktop.Notifications` D-Bus, rule engine, JSONL | none | 🟢 | 🟢 |
| U4 | Run as / admin task | `runas.c`, `runaspkg.c`, `admintask.c`, `phsvc/` | Elevation and run-as-user | Helper `posix_spawn` with `setuid/setgid`/`POSIX_SPAWN_SETUID`, `AuthorizationCreate/CopyRights` for one-shot admin; NSWorkspace open for files | Helper `posix_spawn` + `setresuid/setresgid`; polkit authorization; portal for open | helper | 🟡 | 🟡 |
| U5 | Online checks (VirusTotal, etc.) | `plugins/OnlineChecks/api.c`, `main.c:518-582` | Upload/hash file/process/module | `reqwest`/rustls in-process, explicit confirmation, hash-only default, no silent upload | same | none | 🟢 | 🟢 |
| U6 | User notes + per-executable defaults | `plugins/UserNotes/db.c`, `main.c:329-332` | Notes DB, IFEO priority defaults | SQLite notes keyed by executable cdhash/path. Per-executable priority defaults are applied by the helper’s event subscription when a matching process exec is observed (ES/kqueue/poll); without the helper only the note is stored | SQLite notes; priority defaults via helper eBPF/event watcher; without helper note only | helper for applying | 🟢 (notes) | 🟢 (notes) |
| U7 | Update check/download/install | `plugins/Updater/main.c` | Signed updater | Signed appcast + Ed25519; download via HTTP; verify code signature/notarization; replace bundle (helper if root-owned); relaunch | Signed repo metadata + Ed25519; replace binary/package (helper if root); relaunch | helper for system install | 🟡 | 🟡 |
| U8 | Agent/MCP server | `plugins/AgentTools/server.c`, `mcp.c`, `snapshot.c` | Local MCP tools/snapshots | In-process JSON-RPC MCP server over stdio/loopback; read-only snapshots + approval-gated actions | same | none | 🟢 | 🟢 |
| U9 | .NET/managed runtime tools | `plugins/DotNetTools/clrsup.c`, `perfpage.c`, `counters.c` | CLR assemblies, counters, stacks, .NET page | 🔴 Windows CLR APIs (ICorDebug, profiling API, ETW CLR rundown) have no cross-platform equivalent. Nearest substitute: optional EventPipe diagnostics for .NET processes, read-only, clearly labeled; not a parity claim | same (CoreCLR diagnostics IPC exists but not the SI feature set) | — | 🔴 | 🔴 |
| U10 | Registry/object manager/registry editor | `findobj.c`, `objmgr.c`, `options.c` registry pages | NT registry/object namespace | No registry. Substitute: read-only plist/sysctl/IOKit-property/launchd-plist browsers. Writes happen only through typed service/priority actions, never arbitrary file writes | `/etc`, sysfs, udev, systemd unit drop-ins read-only; service changes via typed D-Bus/polkit actions | none (read); helper for typed service actions | 🟡 | 🟡 |
| U11 | GDI/USER handles, WOW64, VDM, WSL, Hyper-V, AppContainer | `proctree.c` columns, `SystemInformer/prpgvdm.c`, `phlib/hvsocketcontrol.c`, `phlib/wslsup.c` | Windows-only subsystems | 🔴 Windows-only. No macOS/Linux equivalent; do not fake columns. Closest: fd/port counts, architecture, namespaces/cgroups | 🔴 same | — | 🔴 | 🔴 |

---

## 7. Design conclusions taken from System Informer

1. **Provider-first, UI-second.** Every list is fed by a domain provider that owns identity, incremental updates and history; the UI only renders snapshots. unix-informer keeps this split (`uninformer-sampler` vs `uninformer-ui`).
2. **Stable identity is mandatory.** System Informer tracks process start time/sequence to survive PID reuse; unix-informer keys processes by `(pid, start_time)` and keeps expansion/selection across refreshes.
3. **Dense, configurable columns win.** The full column catalog is retained per page, with a small default set and persistent column sets.
4. **State is explicit.** SI distinguishes unknown/denied/unavailable states (protected processes, KPH level, verification unknown). unix-informer makes this a first-class `FieldState<T>` so a missing privilege never renders as `0`.
5. **Graphs are everywhere but cheap.** Toolbar sparklines, per-row history columns, property-page graphs, tray icons and taskbar overlay all share one ring-buffer + raster path.
6. **The tray is a data view, not an afterthought.** Icon choice, graph vs text, size and click behavior are preferences; updates run off the UI thread in SI. unix-informer keeps a dedicated 1 Hz tray model and main-thread AppKit updates.
7. **Privilege is a capability, not a mode.** SI works with and without KPH, showing what is unavailable. unix-informer exposes a `CapabilitySet` and renders per-feature “requires helper” states rather than failing the app.
8. **Plugins are a liability.** SI’s DLL plugin system is replaced by built-in modules with the same contribution points (pages, columns, actions, samplers, settings), compiled and tested together.
