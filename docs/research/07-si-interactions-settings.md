# 07 — System Informer: interactive and configurable surface

Date: 2026-11-30
Reference: System Informer `b6d6255` (2026-11-27, `master`), shallow clone at `/tmp/systeminformer`.
Citation convention: every `path:line` is relative to that System Informer checkout, not to this
repository. Line ranges name the block that implements the behavior; where a behavior is spread over
several files, all are cited.

This document is the interaction/settings companion to `01-systeminformer.md` (feature matrix) and
`03-architecture.md` (module and UI plan). It states what System Informer actually does, which parts
are Windows-only idioms to reject, and how each surviving interaction maps onto gpui-kit 0.11 and
`crates/uninformer-ui`. It does not modify code.

---

## 1. Terms used below

| Term | Meaning in this document |
|---|---|
| **Page** | A top-level tab in the main window: Processes, Services, Network (`SystemInformer/mainwnd.c:696-710`). |
| **Section** | A titled group inside a page (System Monitor sections, module-list sections). |
| **Column set** | A named, persisted subset/order/width of columns (`SystemInformer/colsetmgr.c`). |
| **Filter** | The live search box; a row predicate applied to all pages (`plugins/ToolStatus/filter.c`). |
| **Find** | The separate modeless Find dialog with next/previous navigation (`plugins/ToolStatus/find.c`). |
| **Rule** | A built-in semantic highlight (new object, suspended, unsigned, …) with one color and one enable flag (`SystemInformer/options.c:3828-3892`). |
| **State** | `Value`, `Unavailable(reason)`, or absent. The prototype's `FieldState<T>` is the UI analogue; SI's equivalent is "disabled menu item" plus an operation error, not a zero. |

---

## 2. Main window

### 2.1 Menu bar

SI builds the menu at runtime from `PH_EMENU` trees; the resource file only carries accelerators
(`SystemInformer/SystemInformer.rc:2680-2696`). The main menu is System / View / Tools / Users / Help
(`SystemInformer/mainwnd.c:3876-3905`), converted to a Win32 menu and installed at
`mainwnd.c:3916-3930`. Submenus are delay-loaded with a placeholder item and populated on first open
(`mainwnd.c:3880-3904`, `PhMwpInitializeSubMenu` at `mainwnd.c:4367-4488`).

**System menu** (`mainwnd.c:3650-3699`):

| Item | Shortcut | Behavior |
|---|---|---|
| Run… | Ctrl+R | `PhShowRunFileDialog` (`mainwnd.c:1265-1269`). |
| Run as… | Ctrl+Shift+R | Elevated/other-user run (`runas.c`). |
| Run as package… | Ctrl+Shift+P | Packaged-app launch (`runaspkg.c`). |
| Show details for all processes | — | Elevates/restarts the UI at a higher privilege level; when already elevated the item is destroyed at runtime (`mainwnd.c:4383-4389`). |
| Save… | Ctrl+S | Save current page as `.txt`/`.csv` (`mainwnd.c:1302-1348`). |
| Find handles or DLLs… | Ctrl+F | System-wide object/handle search, not the list filter (`findobj.c`). |
| Options… | — | Options sheet. |
| Computer ▸ | — | Lock, log off, sleep, hibernate, update+restart, restart, advanced/firmware boot options, shut down, hybrid, native/critical variants (some gated by settings) (`mainwnd.c:3645-3694`). |
| Exit | — | Quit. |

**View menu** (`mainwnd.c:3712-3751`):

| Item | Shortcut | Behavior |
|---|---|---|
| System information | Ctrl+I | Opens the System Information window (`sysinfo.c`). |
| Tray icons ▸ | — | Notifications menu, notification settings menu, separator, one checked item per registered tray icon (`mainwnd.c:4406-4450`). |
| `<section placeholder>` | — | Replaced per active page by page-contributed items (see 2.10). |
| Always on top | — | Toggle window topmost. |
| Opacity ▸ | — | 10 %, 20 %, … 90 %, Opaque (`mainwnd.c:3725-3735`). |
| Refresh | F5 | One-shot provider refresh. |
| Refresh interval ▸ | — | Fast (0.5 s), Normal (1 s), Below normal (2 s), Slow (5 s), Very slow (10 s) (`mainwnd.c:3741-3748`). |
| Refresh automatically | F6 | Pause/resume all sampling; checked while running (`mainwnd.c:3749`). |

**Tools menu** (`mainwnd.c:3757-3797`): Create service…, Create live dump…, Inspect executable
file…, Search thread stacks, Zombie processes, Pagefiles, Environment variables, Process monitor
(disabled unless the kernel driver is at medium level; `mainwnd.c:3773-3776`), Start Task
Manager/Resource Monitor/Performance Monitor, Terminate WSL processes, Permissions ▸ (power scheme, SCM,
RDP listener, WMI root, COM access/launch permissions and restrictions, desktop, window station).

**Users menu** (`mainwnd.c:3804-3828`): one item per session plus "User list…" (disabled when not
elevated).

**Help menu** (`mainwnd.c:3833-3842`): Log (Ctrl+L), Debug console, About.

Rules that matter for copying:

- Menu items carry their shortcut in the label after `\b` (`"&Refresh\bF5"`); shortcuts are part of
  the menu text, not a separate tooltip.
- Items are disabled with a visible reason through a modal `PhShowStatus` after an attempted action,
  or pre-disabled when the capability is absent (Process monitor, User list, virtualization, window
  submenu for multi-selection).
- Some items are *removed* at runtime rather than disabled when the concept does not exist (Freeze/Thaw
  before Windows 11, `mwpgproc.c:791-796`). unix-informer must not copy the removal; use enabled-state
  with a reason (see §7.3).

### 2.2 Toolbar

The toolbar is a Win32 rebar with a toolbar band, a search band, and graph bands
(`plugins/ToolStatus/toolbar.c:300-420`). Buttons are a fixed table with "default (displayed)" then
"available (hidden)" entries (`toolbar.c:19-34`):

| Default visible | Hidden by default |
|---|---|
| Refresh, Options, separator, Find handles or DLLs, System information, separator, Find window, Find window thread, Kill window, separator, Show details for all processes | Always on top, Power menu (drop-down), Find dialog |

Each button is `BTNS_AUTOSIZE | BTNS_SHOWTEXT`, 16×16 image list (`toolbar.c:8-16, 55-75`). Text
visibility is a persisted display style (`SETTING_NAME_TOOLBARDISPLAYSTYLE`), not a per-button choice.

**Customization** is entered by right-clicking the toolbar; the context menu contains "Main menu
(auto-hide)", "Search box", graph toggles (each graph's name, checked when enabled, suffixed
" (Unavailable)" when the backend is missing), "Lock the toolbar", "Customize…"
(`plugins/ToolStatus/main.c:200-240`, graph list at `graph.c:495-524`). The Customize dialog is a
dual-list: Available buttons / Current buttons with Add, Remove, Move up, Move down; Text options;
Search box display options; "Enable modern icons"; auto-hide menu; Reset (`ToolStatus.rc:77-100`).
The layout persists as a stable-id list, with migration from historic ids (`toolbar.c:1019-1135`).

Search box display modes (`toolstatus.h:95-100`): Always show, Hide when inactive. Ctrl+K toggles
focus; Tab leaves the search box and returns focus to the list (`main.c:1090-1115`).

Window/toolbar facts worth copying: the toolbar can be locked; graphs can be individually enabled;
unavailable graph entries remain visible and labeled rather than disappearing.

### 2.3 Tab strip

Created with `TNS_TOP | TNS_MULTILINE | TNS_FIXEDWIDTH | TNS_REORDER`
(`SystemInformer/mainwnd.c:639-651`). `TNS_REORDER` means **Ctrl+drag reorders tabs**
(`phlib/include/tabnew.h:29-37`). The three built-in pages are created in order Processes, Services,
Network (`mainwnd.c:696-710`). Ctrl+Tab / Ctrl+Shift+Tab select next/previous
(`SystemInformer.rc:2688-2689`, `mainwnd.c:2743-2764`).

Layout (order, widths, selected page) is saved on close and restored on start
(`mainwnd.c:4573-4644`, `PhTabNew_SaveLayout`/`RestoreLayout`). "Remember last selected window"
restores the active page (`SETTING_MAIN_WINDOW_TAB_RESTORE_ENABLED`). Tabs have no close affordance;
pages are permanent. Plugins append pages through the same API.

### 2.4 Column headers

Every list is a TreeNew with a real header control:

- **Sort**: clicking a header sorts. The sort is **tri-state**: ascending → descending → none
  (`phlib/treenew.c:4989-5045`). A newly clicked column starts ascending unless the column is declared
  `SortDescending` (CPU and history columns are; `proctree.c:124-231`). The default sort is
  `0,0` = column 0, NoSortOrder (`SystemInformer/settings.c:264-265`), so the process list starts as an
  **unsorted parent/child tree**.
- **Indicator**: the header paints an arrow for the active column; callback can supply header text
  (e.g. totals) via `TreeNewGetHeaderText` (`proctree.c:5560-5650`).
- **Resize**: drag a divider. `HDS_FULLDRAG` gives live resizing (`treenew.c:837-841`). Double-click a
  divider to size that column to its content (`treenew.c:2440-2460`); Ctrl+`+` sizes all columns
  (`treenew.c:6892-6905`).
- **Reorder**: drag a header; `HDS_DRAGDROP` (`treenew.c:896-898`). The fixed name column cannot be
  reordered.
- **Right-click header**: menu with "Size column to fit", "Size all columns to fit", "Hide column",
  "Reset sort" (only when the current sort differs from the page default), separator, "Choose
  columns…". "Hide column" is disabled when the column is fixed or when hiding it would leave fewer
  than the minimum (1, or 2 when a fixed column exists) (`SystemInformer/appsup.c:1853-1930`).
- **Choose columns…** opens a modal with a message, two owner-drawn list boxes (Inactive, Active),
  a search edit above each, Show >, < Hide, Move up, Move down, OK/Cancel
  (`SystemInformer/chcol.c:71-90`, `SystemInformer.rc:805-823`). The active list preserves order;
  applying sets visibility and the order array (`chcol.c:1198-1230`).
- **Persistence**: columns and sort serialize to a DPI-scaled string
  (`@<dpi>|id,displayIndex,width|…`) and are reloaded with width rescaling
  (`SystemInformer/colmgr.c:391-560`, `proctree.c:329-362`). If the sort column becomes hidden, the
  view falls back to the page default, then to the first visible column (`appsup.c:1932-1985`).
- **Column sets**: View → `<page>` → Organize column sets…, Save column set…, Load column set ▸
  (`mwpgproc.c:145-160`). Sets are named and stored as a delimited settings string
  (`colsetmgr.c:17-90`). This is the "workspace" feature that keeps a large column catalog usable.

### 2.5 Row interactions

TreeNew selection and mouse semantics (`phlib/treenew.c:1560-1930`):

| Gesture | Behavior |
|---|---|
| Left click on row | Focus row; plain click replaces selection; Ctrl toggles one row; Shift extends from the selection mark. |
| Left click on plus/minus box | Expands/collapses that node; selection is not changed. |
| Left click on empty area | Clears selection; begins drag-selection if the pointer moves. |
| Drag on empty area | Rubber-band/drag selection across rows (`TN_FLAG_ITEM_DRAG_SELECT`, set in `proctree.c:112-121`). |
| Double click row | Page-defined; process list opens Properties (`proctree.c:5498-5503`). |
| Right click row | Selects the row if not selected, then opens the context menu at the pointer (`treenew.c:1687-1815`, `proctree.c:5501-5507`). |
| Middle click | Reported as `TreeNewMiddleClick`; the process list has no handler. |
| Ctrl+drag row | Row reorder only where `TN_STYLE_DRAG_REORDER_ROWS` is enabled (`treenew.c:1451`, `1616-1680`); the process list does not enable it. |
| Hover | After the tooltip delay, a row tooltip appears (see 2.13). |

There is no triple-click gesture and no inline cell editing in the list. Selection is by row, never
by cell, except where a page explicitly supports cell mode.

New and removed rows are animated/tinted for the highlighting duration: `PhCsColorNew` /
`PhCsColorRemoved`, default 1000 ms (`settings.c:171`, `proctree.c:460-470`, `574-581`).

### 2.6 Keyboard map (main window)

From the accelerator table (`SystemInformer.rc:2680-2696`) plus list callbacks
(`proctree.c:5438-5463`, `treenew.c:6540-6905`):

| Key | Action |
|---|---|
| Up / Down | Move focus one row; Shift extends range; Ctrl moves without changing selection. |
| Home / End | First / last row. |
| Page Up / Page Down | Page movement, clamped. |
| Left | Collapse the focused node, else select its parent. |
| Right | Expand the focused node, else select its first child. |
| Space | With no modifier: nothing in the list (used by checkbox-style pages). Ctrl+Space toggles; Shift+Space extends range. |
| Ctrl+`+` | Size all columns to fit. |
| Enter | Properties (Ctrl held: open file location) (`proctree.c:5455-5462`). |
| Delete | Terminate (Shift: terminate tree) (`proctree.c:5446-5454`). |
| Ctrl+C | Copy selected rows. |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous page. |
| F5 | Refresh. |
| F6 or Pause | Toggle automatic refresh. |
| Ctrl+I | System information. |
| Ctrl+F | Find handles or DLLs (not the search box). |
| Ctrl+K | Focus the page search box (`main.c:1104-1108`). |
| Ctrl+L | Log window. |
| Ctrl+R / Ctrl+Shift+R | Run / Run as. |
| Ctrl+S | Save page. |
| Esc | If search box focused: clear it and return focus to the list; else hide window when "Hide when closed", or exit when "Close on Escape" is set (`mainwnd.c:1252-1264`, `main.c:1094-1110`). |
| Typing printable characters | Incremental search in the list: buffer accumulates for 1 s after the last keystroke, ≤1023 chars, finds the next node whose first visible cell starts with the buffer; beeps on no match; single-character mode wraps and repeats (`treenew.c:6910-7060`, constants at `phlib/include/treenew.h:425-426`). |

Note: the incremental search and the toolbar filter are independent features. The filter remains
applied while incremental search merely moves focus.

### 2.7 Search, filter, and find

**Toolbar filter** (`plugins/ToolStatus/filter.c`, `phlib/searchmatch.c`,
`SystemInformer/main.c:886-916`):

- Live: every change re-applies the predicate to Processes, Services, and Network simultaneously.
- Matching modes are three independent toggles on the search control: **case-sensitive**, **regex
  (PCRE2)**, **fuzzy** (`searchmatch.c:32-77`, `138-190`). Regex compiles with `PCRE2_CASELESS` unless
  case-sensitive; DOTALL is always on. An invalid pattern clears the match handle, so nothing is
  filtered and the control shows the error state.
- Plain mode is a **substring** search, not whole-word and not tokenized. Multiple words are not ANDed
  by the matcher; each field is tested against the whole string. (Whole-word and wildcard matching
  exist only in the Find dialog.)
- Fields searched for processes (`filter.c:24-150`): name, file name, command line, company, file
  description, file version, product name, user name, integrity string, verified signer, PID decimal,
  PID hex, package full name, priority class, verification status keywords (`NoSignature`, `Trusted`,
  `Expired`, `Revoked`, `Distrust`, `SecuritySettings`, `BadSignature`, `Unknown`), elevation
  (`Limited`, `Full`), and boolean keywords `IsBeingDebugged`, `IsDotNet`, `IsElevated`, `IsInJob`,
  `IsInSignificantJob`, `IsPacked`, `IsSuspended`, `IsWow64`, `IsImmersive`, `IsPackagedProcess`,
  `IsProtectedProcess`, `IsSecureProcess`, `IsPicoProcess`; hosted service names/display names/PIDs are
  searched too. Network adds process/owner names, local/remote address, port and host strings,
  protocol and TCP state. Services add type/state/start type/error control, display name, signer,
  binary path, load-order group, description, key-modified text.
- When the filter becomes non-empty, SI **expands all process nodes, deselects everything**, and
  applies the filter; when it is cleared, it optionally restores the previous selection
  (`main.c:886-916`, `SETTING_NAME_RESTOREROWAFTERSEARCH` default on).
- Empty result: the list shows its empty state; no matches are highlighted inside cells. SI does not
  paint match ranges in the list (range APIs exist in `searchmatch.c` but are used by other dialogs,
  not TreeNew).
- Search box is hidden when inactive if that display mode is chosen; losing focus removes the band
  only when there is no active filter (`main.c:1079-1092`).

**Find dialog** (`plugins/ToolStatus/find.c`): modeless system Find/Replace dialog, always
"search down", with Match case and Match whole word options; wildcards `*`, `?`, DOS_STAR/DOS_QM/DOS_DOT
are supported and wildcard mode ignores whole-word (`find.c:40-110`). It searches the visible columns
of the current list, wraps, and remembers the last match index; changing text/case/whole-word resets
the start index (`find.c:22-27`, `380-455`). The dialog is a single instance brought to front.

**Implication for unix-informer**: SI's filter is a *predicate*, not a Google-style query language.
The richer `pid:`, `uid:`, `state:`, `signed:` tokens sketched for unix-informer are an extension; if
added they must be parsed before the substring fallback and must show inline syntax errors, because
SI users expect a plain substring to keep working.

### 2.8 Sorting, grouping, tree order

- Default view is a **tree with no sort** (`settings.c:264-265`). Parent/child links come from the
  provider; PID reuse is disambiguated by start time in the provider, not the UI.
- Clicking a column enters sorted mode. Unless **View → Processes → Sort child processes** is checked,
  a sorted view is **flat**: nodes report themselves as leaves and the flat list is sorted globally
  (`proctree.c:3448-3460`; sorted-global branch at `proctree.c:3280-3305`).
- **Sort root processes** sorts only the root level when child sorting is on
  (`proctree.c:3257-3290`).
- The tree can be recursively expanded or collapsed from View → Processes (`mwpgproc.c:114-116`,
  `mainwnd.c:1427-1435`, `proctree.c:6316-6336`).
- Additional page-level toggles: hide processes from other users, hide signed processes, hide system
  processes, scroll to new processes, show CPU below 0.01 % (disabled without cycle-based CPU)
  (`mwpgproc.c:119-141`).
- Grouping exists only inside pages built on a list view: Statistics groups (CPU, Memory, I/O, Other,
  Energy), Highlighting groups, plugin lists. The process grid has no "group by" feature.

### 2.9 Expand/collapse

- Mouse: click the disclosure box (never the row) (`treenew.c:1680-1685`).
- Keyboard: Left / Right / Space semantics in 2.6.
- Recursive: Collapse all / Expand all menu commands.
- Expansion survives data refresh because it is node state keyed by stable process identity; SI keeps
  nodes and mutates records (`mwpgproc.c:60-78`). New processes are inserted expanded.
- On filtering, everything expands so matches are visible.

### 2.10 Freeze / refresh

SI has no "freeze view" separate from pause. "Refresh automatically" (F6 / Pause key) stops the
provider updates; the View menu item is checkable, and the toolbar Refresh button forces one refresh.
Refresh interval options are fixed presets (0.5, 1, 2, 5, 10 s) (`mainwnd.c:3741-3748`); the default is
1000 ms (`settings.c:352`). The System Monitor has its own Pause (`sysinfo.c:881-884`).

### 2.11 Status bar

Default items: CPU usage, Physical memory, Free physical memory. Available but hidden: Commit charge,
number of processes, threads, handles, visible items, selected items, interval status, I/O read+other,
I/O write, max-CPU process, max-I/O process, selected working set, selected private bytes, KSI counter
(`plugins/ToolStatus/statusbar.c:20-42`). The list is ordered and persisted as
`count|id|id|…` (`statusbar.c:63-140`).

Right-clicking the status bar shows only "Customize…" (`statusbar.c:198-228`), which opens the
dual-list Customize Status Bar dialog (Available / Current, Add, Remove, Move up, Move down, Reset)
(`ToolStatus.rc:101-116`). Double-clicking an item opens the matching System Monitor section: CPU →
CPU, Physical memory → Memory, I/O → I/O (`main.c:1535-1580`). Items are formatted with a label and a
value (`"CPU usage: 12%"`), not icons.

### 2.12 Mini info

A pin-able popup with a section selector and Graphs / CPU / Commit charge / Physical memory / I/O
sections (`SystemInformer/miniinfo.c:605-630`). It supports five pin sources with independent counts
(manual, icon, active, hover, child control), delayed pin/unpin (350 ms on icon leave, 2 s hover
unpin), a pin button, an options menu, and persisted position (`miniinfo.c:24-60`, `124-300`,
`554-570`). It is opened from tray hover/click and from the main window's tray-icon command
(`mainwnd.c:516`), **not** from process rows in this revision. Row hover shows a cached text tooltip
instead (2.13).

### 2.13 Tooltips

- Row tooltip content is built once per process with a validity of one hour (`itemtips.c:100-110`):
  optional command line (multiline, only when "command-line tooltips" is enabled), file version block,
  known-command-line interpretation (service group, RunDll target, COM target), sorted services, tasks,
  drivers, WMI providers, and plugin additions. It is a plain multi-line tooltip, not a card.
- "Show tooltips instantly" removes the initial delay (`proctree.c:342-345`,
  `SETTING_ENABLE_INSTANT_TOOLTIPS`).
- Cell tooltips are used for unavailable values; the prototype already does this.
- Graph tooltips are per-point text supplied by the section callback, positioned at the hovered index
  (`phlib/graph.c:3200-3260`; see 5.2).

### 2.14 Notifications

Event types: process create/delete, service create/delete/start/stop/modify, device arrive/remove
(`mainwnd.c:4103-4158`). The notify mask is a single bitmask setting; **default `0x0c` = service
create + service delete**, not process events (`settings.c:180`). Each event shows a balloon/toast via
`PhShowIconNotification(title, text)` with a 10 s timeout (`mainwnd.c:5345-5355`); clicking the balloon
selects the process/service in the main window (`mainwnd.c:5416-5450`), unless "ignore balloon click"
is set.

The tray "Notifications" submenu has Enable all, Disable all, then one checkable item per event type
(`mainwnd.c:4095-4158`); "Settings" repeats tray options (delay start, persistent layout, transparent
icons, single click, reset layout) (`mainwnd.c:4233-4266`). ExtendedNotifications adds ordered
include/exclude wildcard filters per object class and a log file
(`plugins/ExtendedNotifications/ExtendedNotifications.rc:51-111`, matching at `main.c:361-390`).

---

## 3. Context menus

### 3.1 Common grammar

All object menus are built fresh per invocation and shown with `PhShowEMenu`
(e.g. `mwpgproc.c:1087-1140`). Conventions:

- Destructive verbs first in the process menu (Terminate / tree, Suspend / tree, Resume / tree,
  Freeze/Thaw, Restart), then separators and inspection groups; the default item is Properties
  (`mwpgproc.c:1112-1115`).
- Shortcuts are embedded in labels (`"T&erminate\bDel"`).
- Multi-select: all items are disabled first, then an explicit allow-list is re-enabled
  (`Terminate`, `Suspend`, `Resume`, `Reduce working set`, `Copy`), and the Priority and I/O priority
  *submenus* are enabled without radio checks because the processes may differ (`mwpgproc.c:820-890`).
- Selection count 0 disables everything; count 1 applies per-object checks and per-state removals;
  count >1 applies the multi allow-list.
- Special objects: fake/system-idle processes leave only Properties and Search online (plus an enabled
  Miscellaneous parent with disabled children) (`mwpgproc.c:700-725`). Service-host processes lose
  Restart. A process with no children loses the three tree verbs. Missing executable disables Open
  file location.
- Cell-aware copy: if the right-click was on a cell, a `Copy "<column>"` item is inserted after Copy,
  disabled for custom-drawn columns (`SystemInformer/appsup.c:2198-2243`).

### 3.2 Process menu

Exact inventory (`SystemInformer/mwpgproc.c:948-1085`, plus `PhMwpInitializeProcessMenu`
`mwpgproc.c:681-946` for state):

| Group | Items | Notes |
|---|---|---|
| Signal | Terminate (Del), Terminate tree (Shift+Del), Suspend, Suspend tree, Resume, Resume tree, Freeze, Thaw, Restart | Tree verbs disabled without children; Suspend or Resume removed depending on current state; Freeze/Thaw removed before Win11; Restart disabled for service hosts. |
| Dump | Create dump file ▸ Minimal…, Limited…, Normal…, Full…, separator, Custom… | System process gets "Create live kernel dump file" with Minimal disabled before Win11 and the whole submenu disabled when not elevated. |
| Debug | Debug | |
| Scheduling | Affinity, Priority ▸ (Real time, High, Above normal, Normal, Below normal, Idle), I/O priority ▸ (High, Normal, Low, Very low), Page priority ▸ (Normal, Below normal, Medium, Low, Very low) | Priority/I/O/page use radio checks for one selection; multi-select enables the parents with no checks. |
| Miscellaneous | Activity moderation, Critical, Detach from debugger, Efficiency mode, Execution required, GDI handles…, Heaps…, Locks…, Flush heaps, Modified pages…, Reduce working set, Run as…, Run as this user…, Virtualization | Eco mode and Execution required are checkable; Critical is checkable via break-on-termination; Virtualization disabled when the token disallows it. |
| Window | Bring to front, Restore, Minimize, Maximize, separator, Close | Parent disabled unless exactly one process and a top-level window (or attached console) exists; the already-current state is disabled. |
| Inspect | Search online (Ctrl+M), Open file location (Ctrl+Enter), Properties (Enter) | Properties is bold/default. |
| Clipboard | Copy (Ctrl+C) | Plus cell-specific copy when applicable. |

The property sheet's Options button exposes the same action set in a smaller menu
(`procprp.c:534-627`), so actions are reachable without returning to the list.

### 3.3 Thread menu

Inspect (Enter), Terminate (Del), Suspend, Resume, Freeze, Thaw, separator, Analyze, Affinity, Boost,
Critical, Permissions, Registers, Shadow stack, Token, Priority ▸ (Time critical … Idle), I/O priority ▸,
Page priority ▸, separator, Copy (`SystemInformer/prpgthrd.c:518-570`). Per-state: Freeze/Thaw removed
based on handle presence; Token disabled unless a token can be opened; Critical checked when set; Boost
checked when the thread is boosted (`prpgthrd.c:114-340`).

### 3.4 Module menu

Unload (Del), Open file location (Ctrl+Enter), Properties, separator, Copy; cell-aware copy inserted
(`prpgmod.c:100-140`). Unload is confirmed with a warning when warnings are enabled.

### 3.5 Handle menu

Object-dependent insertions before the standard Copy/Close/Properties block
(`SystemInformer/hndlmenu.c:20-80`): File → File properties, Open file location; DLL/Mapped file/Mapped
image → Open file location; Key → Open key; Process → Go to process…, Process properties; Section →
Read/Write memory; Thread → Go to thread…. The base menu then offers Close (Del), Properties, Security,
and Copy (`hndllist.c:760-830`).

### 3.6 Service menu

Start, Continue, Pause, Stop, Delete (Del), separator, Go to process, separator, Open key, Open file
location (Ctrl+Enter), Properties (Enter, default), separator, Copy. State machine
(`mwpgsrv.c:306-381`): Running disables Start/Continue and enables Pause/Stop only if the service
accepts those controls; Paused enables Continue; Stopped disables Continue/Pause/Stop; pending states
disable all four; Pause/Continue are removed entirely when the service does not accept them.
Multi-select enables Start/Continue/Pause/Stop/Copy only.

### 3.7 Network menu

Go to process (Enter, default), Go to service, separator, Close, separator, Copy; cell-aware copy
inserted (`mwpgnet.c:314-330`). Go to process/service are disabled when unowned.

### 3.8 Copy and save formats

- **Copy rows**: selected rows only, visible columns in display order, cells joined with `", "`,
  empty cells omitted, rows terminated `CRLF` (`phlib/cpysave.c:311-370`). No header row.
- **Copy cell**: the single cell text of the column under the cursor.
- **Save page**: `.txt`/`.log` → tab-separated, `.csv` → comma-separated; UTF-8 with BOM; the file name
  defaults to `System Informer <Page>.txt` (`mainwnd.c:1302-1350`).
- **Export table helper**: `PhGetGenericTreeNewLines` writes a header row followed by every node, with
  mode `TABS` or `CSV` (`cpysave.c:373-470`), which is what list pages use for "Save…".

### 3.9 Destructive confirmations

`PhShowConfirmMessage(owner, verb, object, message, warning)` builds a TaskDialog:

- Main instruction: `Do you want to <verb> <object>?`
- Content (optional): `<message> Are you sure you want to continue?`
- Icon: warning or information.
- Buttons: verb-as-button (`Terminate`) and `Cancel`; default is the verb.
- Window title: application name; dialog positioned relative to the owner when visible.
  (`phlib/util.c:1563-1645`.)

Callers pass specific objects: for one process the executable name; two processes "A and B"; more
"the selected processes" (`actions.c:1624-1745`). Danger escalation adds content:

- system process: "You are about to terminate one or more system processes."
- critical process: "… critical processes. This will shut down the operating system immediately."

Warnings can be turned off globally (`SETTING_ENABLE_WARNINGS`), except variants that pass
`Warning = TRUE` and are documented to always warn (native/critical power actions,
`actions.c:647-700`). "Enable process progress dialog" replaces the tree-terminate confirmation with a
progress dialog for long operations (`actions.c:2205-2225`). Illegal/unsupported operations surface a
`PhShowStatus` error naming the verb and object (`actions.c:1821-1885`).

Confirmation is **not** shown for every action. Ordinary terminate, suspend and resume use
`PhpShowContinueMessageProcesses(..., WarnOnlyIfDangerous = TRUE, ...)`: they run immediately unless
the selection contains a system process or a process with break-on-termination, in which case the
danger escalation above appears (`actions.c:1819-1825`, `2251-2258`, `1624-1745`). Terminate-tree
always asks (when warnings are enabled) because it affects descendants (`actions.c:2205-2225`).
Restart, critical, dump, module load/unload, service delete and run-as ask directly. The prototype's
audit in §9 reflects this distinction: what it lacks is the dangerous-process escalation, not a
confirmation on every kill.

### 3.10 Run as, affinity, dump, online search

- **Run as**: separate dialog; choose user, load profile, desktop, elevation. "Run as this user"
  appears in Miscellaneous. Both go through `runas.c`; when the UI is unelevated, privileged operations
  are delegated to the phsvc service (`admintask.c`).
- **Affinity**: dialog with one checkbox per logical CPU and "All CPUs"/"One CPU" shortcuts; applies
  per process/thread.
- **Dump**: file dialog with format choice (minimal/limited/normal/full/custom); custom exposes
  per-stream toggles. Writes on a worker with progress.
- **Search online**: look up the executable name/hash in the configured search engine
  (`SETTING_SEARCH_ENGINE`).
- **Open location**: reveal the image in Explorer; Ctrl+Enter shortcut.
- **Properties**: opens the property sheet (4).
- **Highlighting**: no per-row "Highlight" verb. Highlighting is entirely rule-driven by semantic
  predicates configured in Options (5.4).

---

## 4. Process properties window

### 4.1 Mechanics

- Opened on a dedicated thread per invocation (`PhShowProcessProperties`, `procprp.c:2109-2115`), so
  the list does not block while stage-2 data loads.
- Modal property sheet (`PhPropSheetNewShowModal`, `procprp.c:2085`), resizable, with a Close button,
  centred on the owner, saving placement and the active page
  (`PH_PROPSHEETNEW_RESIZABLE | CENTER | SAVE_PLACEMENT | SAVE_ACTIVE_PAGE | CLOSE_BUTTON`,
  `procprp.c:2062-2075`; flag meanings `phlib/include/graphprp.h:24-30`).
- Page set and order added synchronously, but each page shows "Loading…" until its data arrives
  (`procprp.c:38`, page contexts); pages fill independently.
- Position/size and active page persist under `SETTING_PROC_PROP_POSITION/SIZE/PAGE`
  (`procprp.c:2076-2080`). "Threads" becomes the start page when opened from a thread command.
- No "one window per process" guarantee: each invocation creates a new modal sheet; the prototype's
  reuse-per-ProcessKey is a deliberate, better rule (03-architecture §5.4).
- There is no "follow process" mode and no automatic close on process exit; pages simply stop updating
  or show stale data.

### 4.2 Tabs and per-tab behavior

Order (`procprp.c:1878-2040`):

| Tab | Content and interactions |
|---|---|
| General | Read-only property grid: image icon/name, company, version, description, file name, command line, current directory, start time, parent (with "View parent console"), mitigation policies, protection, image type, integrity, permissions link, Terminate button. Refreshes once per second (`prpggen.c:726`), and on show. |
| Statistics | Grouped read-only list: CPU, Memory, I/O, Other, Energy; each row label + value; values refresh on provider ticks; copy available (`prpgstat.c:150-230`). No sorting/filtering UI. |
| Performance | Three graphs (CPU, Private bytes, I/O) with tooltips enabled (`prpgperf.c:94-118`); updated from the provider-updated callback, not a local timer (`prpgperf.c:22-35`, `592-600`). |
| Threads | TreeNew: TID, CPU, priority, start address/module, state, user/kernel time, context switches; search box; context menu in 3.3; double-click opens thread stack/analysis (`prpgthrd.c`). |
| Token | User/SID, groups, privileges, integrity, virtualization; editable checks where permitted; per-row context menu. |
| Modules | TreeNew with search, filter-options button, columns including base, size, version, signer, ASLR/CFG, timestamp, entry point; context menu 3.4; Save… exports; Load module… confirms (`prpgmod.c:960-1120`). |
| Memory | Region list with base/type/size/protection/use/working set; protection change, read/write, search, dump to text/CSV (`prpgmem.c:423-425`). |
| Monitor | Real-time event list; present only with the kernel driver at medium level (`procprp.c:1951-1960`). |
| Environment | Process and user environment trees; copy; highlight rules for process/user/system/CMD variables. |
| Handles | Type, name, granted access, attributes, object address, handle value; close/properties/security; context menu 3.5. |
| Job | Job limits, process list, terminate, add process; requires driver (`procprp.c:1963-1985`). |
| Services | Services hosted by this process; start/stop/continue. |
| WMI providers | Provider list for WMI/service hosts. |
| Plugin pages | .NET assemblies/counters, GPU, etc. |

Per-tab interaction pattern to copy: a compact search box plus an options button on list tabs; header
sort/resize/reorder/chooser as in the main list; context menu built from the same action catalog as the
main page; Save… exports the whole table (not only selection).

### 4.3 Charts in the properties sheet

Hover only: the graph control tracks the pointer, maps x to a data index, asks the page for tooltip
text for that index, and shows a normal tooltip. There is no crosshair, no drag-to-scrub, no zoom, no
legend toggle, no pause in this sheet (`prpgperf.c:101-113`, `phlib/graph.c:3263-3320`).

---

## 5. System monitor, tray, notifications, highlighting

### 5.1 System Information window

One top-level resizable window (`IDD_SYSINFO`, `SystemInformer.rc:654-661`), with two views:

- **Summary view**: all sections in a vertical list (order user-changeable), each a graph panel with
  inline labels.
- **Section view**: one section expanded, entered by clicking its graph (`sysinfo.c:1028-1038`,
  `1145-1155`); a Back control and Backspace/Alt+Left return to summary
  (`SystemInformer.rc:2697-2708`, `sysinfo.c:871-875`).

Built-in sections: CPU, Memory, I/O (`sysinfo.c:655-657`); plugins append GPU, Disk, Network, etc.
Section view is a left rail of 48 px graphs with ~75 px title/value panels, one selected item, Back at
the bottom, and a right composite pane for the active section; there are no tabs. The core
GPU/Disk/Network sections are aggregated; per-device rail entries come from the HardwareDevices
plugin. Full layout, formulas and source citations: `08-chart-spec.md` §8.
Section order is a comma-separated name list persisted in `SETTING_SYSINFO_SECTION_ORDER`; right-click
a section gives Move Up / Move Down with ends disabled (`sysinfo.c:103-160`, `200-270`).

Accelerators: digits 1–9 activate sections, Backspace/Alt+Left back, F5 refresh, F6/Pause toggle,
F11 full screen (`SystemInformer.rc:2697-2709`, handlers `sysinfo.c:871-920`).

CPU section details: utilization, speed, virtualization, system/CPU/topology/hardware panels, and a
"Show one graph per CPU" checkbox (`SystemInformer.rc:1190-1248`). Memory and I/O right panes are
composites: Memory has two stacked graphs (commit, physical) plus a composition bar, I/O has three
stacked graphs (read, write, other); both end in label/value panels. Labels are 8-pt dialog text;
values are right-aligned statics. There is no descriptive prose pane.

### 5.2 Graph behavior

The reusable graph control (`phlib/graph.c`):

- Hover: mouse move relays to a tooltip; the section receives `GCN_GETTOOLTIPTEXT` with the hovered
  index and total count and returns a string; the tooltip is positioned at the cursor
  (`graph.c:3200-3260`, `3263-3310`).
- Click: a left-button event is delivered as `GCN_MOUSEEVENT` with the point and computed data index;
  the System Information window uses this to enter a section (`graph.c:3325-3360`).
- There is **no** drag scrubbing, no zoom, no selection of a historical window, and no "pause on
  hover". History length is a global sample count, default 200 with "Automatic" on; automatic derives
  `screen width / 2` capped at 4096 (`main.c:1601-1611`, `settings.c:285-286`).
- Rendering options are per graph style: smooth vs classic, motion, fill mode (gradient, none,
  translucent, solid), text box opacity, three surface backgrounds (panel, icon, cell), grid/text/
  label colors, and nine series colors (`phlib/include/graphstyle.h:28-69`,
  `phlib/include/graph.h:24-30`).
- In summary view, grids and max labels are suppressed; in section view they are enabled and the max
  label is clipped away from the fade edge (`sysinfo.c:1050-1080`).
- Other graph surfaces: tray icons, taskbar overlay, toolbar bands, per-row history cells, mini info,
  and property pages all use the same renderer.

### 5.3 Tray icon and menu

Registered icon catalog (`SystemInformer/notifico.c:362-371`): CPU usage, CPU history, I/O history,
commit history, physical memory history, and text variants for CPU/IO/commit/physical, plus a static
application icon. Each icon is drawn by a callback into an `HICON`; updates run on a dedicated icon
thread, and the taskbar overlay can show the same graph (`notifico.c:1407-1500`,
`plugins/ToolStatus/taskbar.c:61-120`).

Click behavior:

- Single-click mode on → click activates the main window (`notifico.c:537-545`).
- Single-click off → click shows mini info after the double-click time; double-click activates the
  main window; right click always opens the tray menu (`notifico.c:550-612`).
- Hover opens mini info, with a 1 s delay workaround on Windows 11 22H2+; closing uses a 350 ms delay
  (`notifico.c:627-662`).
- Balloon click selects the source object in the main window (`notifico.c:621-625`,
  `mainwnd.c:5416-5450`).

Tray menu (`mainwnd.c:4341-4358`): Show/Hide, System information, Notifications ▸, Settings ▸,
Processes ▸ (up to N quick processes, default 15), separator, Computer ▸, Exit. The Processes submenu
is rebuilt on each open with live CPU values (`PhMwpAddIconProcesses`).

Tray preferences (`SystemInformer.rc:4254-4264`): Lazy start, Persist tray icon layout, Transparent
tray icons, Single-click tray icons, Reset layout; plus a grouped checkable list of notification events
and tray icons (`options.c:4254-4380`). Some changes require restart and say so
(`PhShowOptionsRestartRequired`, `options.c:1708`).

### 5.4 Highlighting rules

SI's highlighting is a **fixed catalog** of semantic rules, not a user-authored predicate language.
Each entry has: a stable setting name, a group, a display name, a one-sentence description, a color,
and an enable flag (`SystemInformer/options.c:3828-3892`). Groups: Processes and threads, Threads,
Network, Environment, WMI, Token, Memory, Modules, Images and DLLs, Handles, Services. Examples:
Own processes, System processes, Service processes, Background processes, Job processes, 32-bit
processes, Debugged, Elevated, UIAccess, Pico, Immersive, Suspended, Partially suspended, .NET, Packed,
Low image coherency, GUI threads, thread wait reasons (suspended, delay execution, user request, alert
by thread ID, queue, executive), network unknown/subsystem process, environment scopes, WMI default
namespace, token enabled/disabled/elevated/dangerous, memory private/system/CFG/execute pages, module
untrusted/low coherency/.NET/immersive/relocated/known/system/mapped, protected/inheritable/filtered
handles, untrusted services, disabled services, power efficiency.

UI: Highlighting options page (`SystemInformer.rc` block for `IDD_OPTHIGHLIGHTING`) has highlight
duration, New objects color, Removed objects color, a grouped checkable list (double-click a row to
pick color), "Enable all", "Disable all". Applying is immediate; `New`/`Removed` colors apply to
transient row states for the configured duration. Default duration 1000 ms (`settings.c:171`).
Overlay application order in the process tree: plugin color, then built-in semantic colors
(`proctree.c:4993-5057`).

unix-informer's rule editor with a predicate builder is an extension beyond SI; it must render the SI
defaults as read-only starter rules with the same names/semantics, and user rules must sit above them
in priority order, never replacing them silently.

---

## 6. Options and settings

### 6.1 Window structure

Options is a modal-ish property sheet with a left tree (General, Advanced, Highlighting, Tray Icon,
Graphs, Plugins, plus plugin sections), a right container that hosts the selected page, and bottom
buttons Reset, Cleanup, OK (`SystemInformer/options.c:389-460`, `667-725`). The window remembers
position/size (`options.c:470-480`), centers on first use, accepts an initial section name (used by
"Options…" from a specific feature), and notifies the app of changes on destroy
(`options.c:490-520`). Advanced is only visible when advanced options are enabled
(`options.c:4230-4260`).

### 6.2 General page

Controls (`SystemInformer.rc` block `IDD_OPTGENERAL`):

| Control | Setting / effect |
|---|---|
| Search engine | URL template used by "Search online". |
| PE viewer | External program for "Inspect executable file". |
| Symbol path | Debug symbol search path (Windows). |
| Max. size unit | Largest unit used when formatting byte sizes. |
| Icon processes | Number of processes pinned in the tray Processes submenu (default 15). |
| Graph history length + Automatic | Sample count (default 200; automatic = screen width/2 capped 4096). |
| Application font / Monospace | Font pickers; changing them requires restart for the toolbar. |
| "System Informer is the default Task Manager" + Make default… | Registers/replaces Task Manager (Windows-only). |
| Checkable settings list | See table below; clicking the row toggles the checkbox. |

Settings list (`options.c:1586-1619`), with defaults (`settings.c`). The second column is the stable
`SETTING_*` identifier family used by the settings registry (the labels are the exact UI strings):

| Label | Setting | Default |
|---|---|---|
| Allow only one instance | `AllowOnlyOneInstance` | 1 |
| Hide when closed | `HideOnClose` | 0 |
| Hide when minimized | `HideOnMinimize` | 0 |
| Start when I log on | run entry / task presence | — (derived, not a registry value here) |
| Start hidden | `StartHidden` | 0 |
| Enable warnings | `EnableWarnings` | 1 |
| Enable kernel-mode driver | `KsiEnable` | 0 |
| Enable monospace fonts | `EnableMonospaceFont` | 0 |
| Enable plugins | `EnablePlugins` | 1 |
| Enable undecorated symbols | `DbgHelpUndecorate` | 1 |
| Enable AVX extensions (experimental) | `EnableAvxSupport` | 0 |
| Enable column header totals (experimental) | `TreeListEnableHeaderTotals` | 1 |
| Enable cycle-based CPU usage | `EnableCycleCpuUsage` | 1 |
| Enable low-latency mode (experimental) | `EnableHighResolution` | 1 |
| Enable fixed graph scaling (experimental) | `EnableGraphMaxScale` | 0 |
| Enable tray information window | `MiniInfoWindowEnabled` | 1 |
| Enable new memory strings dialog | `EnableMemStringsTreeDialog` | 0 |
| Remember last selected window | `MainWindowTabRestoreEnabled` | 0 |
| Enable theme support (experimental) | `EnableThemeSupport` | 0 |
| Enable start as admin (experimental) | `EnableStartAsAdmin` | 0 |
| Enable streamer mode | `EnableStreamerMode` | 0 |
| Resolve network addresses | `EnableNetworkResolve` | 1 |
| Resolve DNS over HTTPS (DoH) | `EnableNetworkResolveDoh` | 0 |
| Show tooltips instantly | `EnableInstantTooltips` | 0 |
| Check images for coherency | `EnableImageCoherencySupport` | 0 |
| Check images for digital signatures | `EnableStage2` | 1 |
| Check services for digital signatures | `EnableServiceStage2` | 0 |
| Single-click tray icons | `IconSingleClick` | 0 |
| Icon click toggles visibility | `IconTogglesVisibility` | 1 |
| Include usage of collapsed processes | `PropagateCpuUsage` | 0 |
| Enable process monitor (experimental) | `EnableProcessMonitor` | 0 (driver-gated) |
| Show advanced options | `EnableAdvancedOptions` | 0 |

Dependencies enforced in the page: enabling any "hide" option requires at least one tray icon and
shows an explanatory dialog; "start as admin" requires elevation and registers a scheduled task
(`options.c:2110-2170`).

### 6.3 Advanced page

A TreeNew of every registered setting, with a "Search settings…" control (same plain/regex/case modes
as other search controls), and a filter menu: Hide modified, Hide default, Highlight modified,
Highlight default (`options.c:3532-3660`). Rows show name, type, current value, default, description.
Double-click/Edit opens a validator dialog; Reset restores one item; the tree also supports "Reset"
from a context menu. Descriptions and supported values come from the bundled
`resources/settings.schema.json` when present (`options.c:2685-2710`), otherwise the registry metadata.
Invalid input is rejected with the supported-values list (`options.c:2400-2590`).

### 6.4 Highlighting page

Described in 5.4. Persistence is per rule: color setting + use setting, plus duration and the two
transient colors.

### 6.5 Tray Icon page

Checkboxes and grouped list from 5.3; Reset layout clears the persisted icon GUID order and requires
restart (`options.c:4330-4380`).

### 6.6 Graphs page

Style list with live previews for CPU, I/O, and memory; buttons "Use for light mode", "Use for dark
mode", "Duplicate to customize", Duplicate, Rename, Delete; checkbox "Show commit charge instead of
physical memory in summary view" (`SystemInformer.rc:996-1020`, `graphstyles.c`). Styles are stored as
a list of serialized style records with stable ids; built-ins cannot be edited but can be duplicated.
A custom style carries the render options and colors from 5.2.

### 6.7 Plugins page

TreeNew of loaded plugins with name/description/version/status; context menu Disable, Properties;
"Disabled Plugins (n)" button opens a second dialog to re-enable; changes may require restart
(`plugman.c:632-760`, `SystemInformer.rc:1085-1093`). This is rejected for unix-informer (no runtime
loading); the page becomes a read-only module inventory if kept at all.

### 6.8 Persistence

- Storage selection: portable `.settings` next to the executable first, then roaming AppData, then the
  registry `HKCU\Software\SystemInformer`; multiple serialized stores are discovered and the newest /
  highest-priority one is chosen (`phlib/settings.c:2150-2260`).
- Wire format: an XML document of `<setting name="…">value</setting>` elements, plus ignored settings
  that are preserved but not applied (`phlib/settings.c:2100-2140`); older binary formats are still
  readable through the store descriptor table.
- Settings are **per user** (HKCU / user AppData), not per machine. There is no export/import of the
  whole settings file in the UI; "Save…" exports only a page's table. "Reset" resets everything and
  restarts the app after confirmation ("Do you want to reset all settings and restart System
  Informer?"); "Cleanup" removes ignored/unused settings after confirmation
  (`options.c:539-585`).
- Column layouts include a DPI prefix and are rescaled on load; window placements are similarly
  DPI-tagged (`colmgr.c:430-470`, `appsup.c`).
- "Restart required" is always surfaced as a dialog listing the changed settings, never silently
  deferred (`options.c:1708-1740`).

---

## 7. What to copy, what to reject

### 7.1 Copy

1. **Unsorted tree by default**, sorted flat list on demand, with explicit "sort child processes" to
   keep hierarchy while sorting (`proctree.c:3240-3305`, `3448-3460`).
2. **Tri-state header sort** and a "Reset sort" item (`treenew.c:4989-5045`, `appsup.c:1875-1910`).
3. **Full column catalog with small default set**, a searchable two-list chooser with ordering, and
   named column sets (`proctree.c:124-231`, `chcol.c`, `colsetmgr.c`).
4. **Per-page section menu** injected into View, with recursive expand/collapse and filters
   (`mwpgproc.c:101-160`).
5. **Disabled-with-reason** rather than disappearance, for capability gaps (Eco mode before Win10 RS4,
   virtualization disallowed, window submenu for multi-select) (`mwpgproc.c:681-946`).
6. **Multi-select allow-list** and parent-menu-enabled/children-disabled semantics
   (`mwpgproc.c:820-890`).
7. **Default item** in every object menu; Enter opens Properties, Ctrl+Enter opens location.
8. **Copy cell** inserted contextually, disabled for custom-drawn cells (`appsup.c:2198-2243`).
9. **Filter expands all and deselects**, restores selection on clear (`main.c:886-916`).
10. **Search modes as toggles** (case/regex/fuzzy) with a persistent per-list preference
    (`searchmatch.c`, `SETTING_SEARCH_*`).
11. **Column header double-click to fit** and Ctrl+`+` for all columns (`treenew.c:2440-2460`,
    `6892-6905`).
12. **Status-bar items are ordered and user-chosen**, each doubling as a link into the monitor
    (`statusbar.c`, `main.c:1535-1580`).
13. **Graph style as a named, duplicable object**, with light/dark application and live previews
    (`graphstyles.c`, `IDD_OPTGRAPHS`).
14. **Confirmation task dialog grammar**: verb as the affirmative button, object named, danger content
    escalated for system/critical objects (`phlib/util.c:1563-1645`, `actions.c:1624-1745`).
15. **Warnings off** is a single global preference; a few irreversible actions ignore it
    (`actions.c:647-700`).
16. **Export the table**, not just the selection: TSV/CSV with a header row (`cpysave.c:373-470`).
17. **Notification mask is a bitmask of concrete events**, default off for process events
    (`settings.c:180`, `mainwnd.c:4095-4158`).
18. **Filter and incremental search are separate**: filter narrows; typing moves focus without
    changing the visible set (`treenew.c:6910-7060`).
19. **Copy delimiter is visible-column order with empty cells omitted**; this makes pasted output
    match what the user sees (`cpysave.c:311-370`).
20. **All-destructive operations are undoable only by confirmation**, never by a hidden shortcut; the
    two-step "select then confirm" is the norm (`actions.c:1624-1745`).

### 7.2 Reject (Windows-specific or dishonest cross-platform)

| SI idiom | Evidence | Why rejected | Nearest honest substitute |
|---|---|---|---|
| Hard affinity mask | `procprp.c:581`, KPH `KphProcessAffinityMask` | macOS has no hard process affinity; Linux masks are per-thread and often restricted. | "Affinity tags (advisory)" on macOS with a one-line explanation; real `sched_setaffinity` on Linux where permitted, labeled "thread affinity". |
| Job objects / job limits page | `prpgjob.c:82-95` | No job-object analogue. | Read-only resource limits, cgroup membership, session/coalition. |
| Token privileges editing | `tokprp.c` | POSIX credentials cannot be edited inside a live process. | Read uid/gid/capabilities/entitlements; edits only by spawning a new process via the helper. |
| GDI/USER handle counts, WOW64, VDM, Pico, AppContainer, WSL/Hyper-V columns | `proctree.c` columns, `prpgvdm.c`, `hvsocketcontrol.c` | Windows-only subsystems. | fd/port counts, architecture, namespace/cgroup; never fake the column. |
| I/O priority classes and page priority | `procprp.c:592-604` | macOS has only I/O policy; no page priority anywhere. | `setiopolicy_np` on macOS, `ioprio_set` on Linux; drop page priority. |
| Critical process / break-on-termination | `actions.c:3880-3990` | Windows kernel semantics. | Do not expose. "Protected" means SIP/code-signing, not a togglable flag. |
| Process freeze/thaw | `ID_PROCESS_FREEZE`, removed before Win11 | Windows 11-specific handle. | SIGSTOP/SIGCONT on Linux; `task_suspend` on macOS only with a task port, label as suspend, not freeze. |
| Efficiency mode | `actions.c:3959-3990` | Maps to Windows power throttling. | macOS QoS + nice; Linux nice/ioprio; keep the label "Efficiency" only if it actually sets both. |
| Registry key / object manager / ETW session UI | `findobj.c`, `objmgr.c`, `etwmon.c` | NT namespaces do not exist. | Read-only plist/IOKit/sysfs/systemd/launchd browsers; typed service actions only. |
| Runtime plugin loading and plugin pages | `plugin.c`, `plugman.c` | Banned by project policy (no `dlopen`). | Compiled modules with the same contribution points; a read-only module inventory. |
| Modal per-process property sheets, duplicated freely | `procprp.c:2109-2115` | Modal blocks comparison; duplicates waste state. | One non-modal window per `ProcessKey`, reused and focused (`03-architecture.md` §5.4). |
| Tray icon as the only way to reach some features | `notifico.c` | Linux may have no SNI host. | Every tray action also exists in a menu or window; detect absence and say so. |
| Whole-file XML settings registry with per-build keys | `phlib/settings.c` | Opaque, hard to migrate, no schema for users. | Versioned TOML/JSON with explicit migrations and a visible schema (`03-architecture.md` §10). |

### 7.3 "Progressive, not narrowing"

SI demonstrates the principle in five concrete mechanisms:

1. **Small default column set, complete catalog available.** Seven visible process columns; 100+
   registered, all reachable through Choose columns and column sets (`proctree.c:124-231`).
2. **Menu items are present and disabled with context**, not hidden, when the *action* exists but the
   *object* cannot accept it (multi-select, service controls, window submenu)
   (`mwpgproc.c:681-946`, `mwpgsrv.c:306-381`).
3. **Actions are duplicated at the point of use**: the property-sheet Options button, row menus,
   status-bar double-clicks, and tray menu all reach the same capabilities (`procprp.c:534-627`,
   `main.c:1535-1580`).
4. **Advanced settings are hidden behind one toggle**, while the basic page stays short
   (`EnableAdvancedOptions`, `options.c:4230-4260`).
5. **Named column sets and graph styles** let power users keep a dense configuration without forcing
   it on first run (`colsetmgr.c`, `graphstyles.c`).

The one place SI narrows is removing menu items whose concept does not exist on the OS build
(Freeze/Thaw before Win11, `mwpgproc.c:791-796`; Task Manager replacement on non-Windows). That is a
build-capability decision, not a user-capability one.

Rules for unix-informer:

- Every SI feature that survives §7.2 must be reachable from the main window without editing a config
  file: menus, column chooser, status customization, options, tray, and per-object menus.
- If a capability is missing on this host, render the control **disabled with a one-line reason** in a
  tooltip and an inline notice, never omit the row/column silently. The prototype already does this for
  `FieldState::Unavailable` cells and for disabled details tabs (03-architecture §5.4); extend it to
  menu items and settings rows.
- Defaults must be the small set (seven process columns, three status items, three pages); the full
  catalog lives one dialog away.
- No feature flag may hide a feature from the UI; capability detection may only change its enabled
  state and explanation.

---

## 8. gpui-kit 0.11 implementation checklist

Component references are to `gpui-kit` 0.11 / `gpui-component` 0.11 as vendored
(`component::…`). "Current" describes what `crates/uninformer-ui/src/lib.rs` does today; target files
follow the module plan in `03-architecture.md`.

### 8.1 Main window and chrome

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Native app menu (App/File/View/Processes/Tools/Help) | `mainwnd.c:3876-3905` | `component::menu::app_menu_bar::{AppMenuBar, AppMenu}` plus `PopupMenu`; macOS also `native_menu` | `uninformer-ui/src/menubar.rs` | Menu items exist with shortcuts rendered by `Kbd`; disabled items show tooltips with reasons; no item disappears because a backend is unavailable. |
| Compact toolbar | `toolbar.c:19-34` | `component::toolbar` + `Button`/`IconButton`, `.compact().ghost()` | `toolbar.rs` | Refresh, Pause (toggles icon Play/Pause), Monitor, Find, Run, Settings; each has tooltip and shortcut. |
| Toolbar customization | `ToolStatus.rc:77-100` | `component::dialog` + dual `list::List` with Add/Remove/Move up/Move down; `PopupMenu` on right-click | `toolbar.rs`, `widgets/item_chooser.rs` | Right-click toolbar → Customize…; choices persist; Reset restores defaults. |
| Editable search box | `toolbar.c:403-433` | `Input`/`InputState`, suffix buttons for case/regex/fuzzy | `search.rs` | Typing filters live; toggles change matching; invalid regex shows inline error and stops filtering; Esc clears and returns focus to the table. |
| Page tabs | `mainwnd.c:639-651` | `component::tab::{TabBar, Tab}` `.underline()`; custom drag reorder until TabBar supports reordering | `shell.rs` | Processes/Services/Network tabs switch page and reset sort to the page default; order persists; Ctrl+Tab cycles. |
| Status bar with ordered items | `statusbar.c:20-42` | `component::status_bar::StatusBar` `.left()/.right()`; item entities from a settings list | `status.rs` | Default CPU/Memory/Free; double-click opens the matching monitor section; right-click Customize… reorders items and persists. |
| Notices | `mainwnd.c:5345-5355` | `component::notification::{Notification, NotificationType}` and/or inline status text | `status.rs` | Transient 6 s message with tone; click selects source; never a modal for non-destructive info. |
| Details windows | `procprp.c` | `gpui_kit::open_window` + `TabBar` + `DataTable`; `window_manager.rs` keyed by `ProcessKey` | `window_manager.rs`, `process/props/*` | Double-click/Enter opens or focuses one non-modal window per process; closing releases subscriptions; process exit shows a banner. |

### 8.2 Table, columns, selection, keyboard

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Virtualized rows, 20 px | `proctree.c:112-121` | `DataTable::new(&TableState<D>).with_size(Size::Size(px(20.)))` / `uniform_list` fallback | `process/table.rs` | 100k rows scroll at 60 Hz; no per-row allocation in paint. |
| Column click tri-state | `treenew.c:4989-5045` | `TableDelegate::perform_sort` + `ColumnSort`; keep an internal `None` state | `process/table.rs` | Click cycles asc → desc → none; third click restores tree order; header shows ArrowUp/ArrowDown or nothing. |
| Resize / reorder / fit | `treenew.c:837-898`, `2440-2460` | `TableState::col_resizable(true)`, `col_movable(true)`, `TableDelegate::fit_column`, `TableEvent::ColumnWidthsChanged/MoveColumn` | `process/columns.rs` | Drag divider resizes live; drag header reorders; double-click divider fits; Ctrl+`+` fits all; all persist. |
| Column chooser | `chcol.c:71-90` | `component::dialog` with two `List`s and search `Input`s | `widgets/column_chooser.rs` | Searchable inactive/active lists, Show/Hide, Move up/down, OK/Cancel; at least one column remains; applying preserves sort fallback. |
| Column sets | `colsetmgr.c` | `PopupMenu` + name dialog; settings list of `{name, columns, sort}` | `widgets/column_sets.rs` | Save current as named set; Load; Organize (rename/delete); invalid names rejected inline. |
| Row selection semantics | `treenew.c:1687-1815` | `TableState::selection()`, `select_on_modifier_click(true)`, `set_selection(TableSelection::…)` | `process/table.rs` | Plain click replaces; Cmd/Ctrl toggles; Shift selects the anchor range (not toggle); Cmd+A selects all; click empty clears. |
| Drag selection | `treenew.c:1740-1810` | custom drag hit-test in `render_tr` + `on_mouse_down/move/up` | `process/table.rs` | Dragging across rows selects the rectangle; Esc cancels; does not start while over text/icon. |
| Disclosure | `treenew.c:1680-1685` | custom 14×14 hitbox with `IconName::ChevronRight/Down` (10 px) | `process/tree.rs` | Clicking the box toggles only that node; clicking the name selects; expansion survives refresh and filtering expands all. |
| Keyboard navigation | `treenew.c:6540-6905` | `DataTable` binds up/down/home/end/pageup/pagedown; override left/right and Enter/Delete/Space with a focused wrapper (`on_key_down` + `stop_propagation`) | `process/table.rs` | Up/Down move; Shift extends; Home/End; PgUp/PgDn; Left collapses/parent; Right expands/first child; Enter details; Delete terminates after confirmation; Space pauses sampling. |
| Incremental search | `treenew.c:6910-7060` | custom 1 s text buffer + `scroll_to_row`/selection; no input widget | `process/table.rs` | Typing jumps to the next matching name; 1 s idle resets; beep/no-match indicator; never modifies the filter. |

### 8.3 Menus and actions

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Row context menu | `mwpgproc.c:948-1085` | `TableDelegate::context_menu(row_ix, PopupMenu, …)`; `PopupMenuItem::{separator, disabled, checked, submenu, on_click}` | `menus.rs`, `process/actions.rs` | Right-click selects the row if needed and opens a grouped menu; destructive items last, danger-colored, separated. |
| Multi-select rules | `mwpgproc.c:820-890` | `TableState::selection()` size drives item enabled-state | `process/actions.rs` | With >1 selected only Terminate/Suspend/Resume/Reduce WS/Copy are enabled; Priority/I-O parents enabled with no checks; all other items disabled with reason. |
| Default item | `mwpgproc.c:1112-1115` | first item `.action(...)` + bold styling via menu element | `menus.rs` | Enter invokes the same action as double-click; menu marks it visually. |
| Disabled reasons | `mwpgproc.c:681-946` | `PopupMenuItem::disabled(true)` + tooltip on the item element | `menus.rs` | Hovering a disabled item states why ("Requires helper", "Select one process", "No window"); never a silent grey row. |
| Destructive confirmation | `phlib/util.c:1563-1645` | `component::dialog::AlertDialog` with custom button labels and danger variant | `widgets/confirm.rs` | Title = app name; body = "Do you want to terminate <name> (<pid>, started <time>)?"; affirmative button repeats the verb; Cancel focused? No: verb is default only for non-critical; dangerous actions default to Cancel (safer than SI). |
| Cell copy | `appsup.c:2198-2243` | context menu built with the clicked column id | `menus.rs` | "Copy \"CPU\"" copies just that cell; hidden for sparkline/custom cells; Copy rows remains. |
| Run dialog | `runas.c`, `mainwnd.c:1265-1275` | `dialog` + `Input`s + validation text | `dialogs/run.rs` | Absolute path required; argv split errors are inline; no shell; success notice with PID; helper/resolved errors explained. |
| Find handles/DLLs | `findobj.c` | `command::Command` palette or dedicated window with `DataTable` | `pages/find.rs` | Ctrl+F opens a separate search over FDs/ports/modules with its own result table; not the list filter. |

### 8.4 Details window

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Nine tabs | `procprp.c:1878-2040` | `TabBar` (text only, 28 px) | `process/props/mod.rs` | General, Performance, Threads, Modules, Handles, Network, Memory, Environment, Security; platform pages appended; none hidden, unavailable ones disabled with a lock icon + reason. |
| Property grid | `IDD_PROCGENERAL` | `h_flex` rows, 140 px label, 22 px height; `description_list` optional | `process/props/general.rs` | Values update at 1 Hz; unavailable values show an icon + reason tooltip; action buttons right-aligned and small. |
| Statistics groups | `prpgstat.c:150-230` | `DataTable` with group headers or `group_box` sections | `process/props/statistics.rs` | Grouped label/value rows, copy-all, no sorting UI. |
| Performance charts | `prpgperf.c:94-118`, `170-360` | `AreaChart` `.interactive(true).tooltip_*`; 240×100 | `process/props/performance.rs` | Hover shows tooltip with kernel/user (crosshair is our addition); updates on sampler tick; no zoom/scrub. |
| Detail tables | `prpgthrd.c`, `prpgmod.c`, `prpghndl.c` | `DataTable` with search `Input` + filter-options `PopupMenu` + Save | `process/props/{threads,modules,handles}.rs` | Same column behavior as main list; context menus from 8.3; filter options are checkable and persist per tab; Save exports TSV/CSV. |
| Process exit | none (stale) | inline banner + Close button | `process/props/mod.rs` | Window shows "Process exited at <time>" and keeps the last snapshot; no crash; tab actions disabled. |

### 8.5 System monitor

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Section navigation (rail, not tabs) | `sysinfo.c:2381-2585`, `2598-2618`, `2760-3030`; `08-chart-spec.md` §8 | `h_flex`: left `v_flex` rail (48 px graph + ~75 px title/value panel per item, `Back` at bottom) + right composite pane; no `TabBar` | `pages/monitor.rs`, `widgets/rail.rs` | Summary view: full-width stacked graphs with title/value over a fade. Section view: one selected rail item (theme selected), hover-only hot state; click a small graph / Space / Enter activates; arrows move rail focus; Back/Backspace returns to summary; digits 1–9 jump to sections. Right pane shows that item's graphs + numeric panels, not prose. |
| Right-pane composite | `IDD_SYSINFO_CPU/MEM/IO`, `ExtendedTools.rc:131-299`; `08-chart-spec.md` §8.3 | `v_flex` of chart rows + `group_box`/property grid below; CPU 1 or N graphs, Memory 2 + bar, I/O 3, GPU 3 or 6, Disk/Network 1 | `pages/monitor.rs`, `process/props/performance.rs` | No cards/hero numbers; 1 px separators; labels 11 px; per-series colors from theme/graph style; right pane is graphs + numeric groups, never descriptive prose. |
| Hover tooltip (SI: tooltip only; crosshair is our addition) | `graph.c:3200-3310`, `3233-3245` | `AreaChart::interactive(true)` + `.tooltip_title/value`; custom `on_mouse_move` + `CrossLine` for the added crosshair | `widgets/chart.rs` | SI shows a native tooltip for the hovered index and nothing else. unix-informer may add one crosshair for all series at the same x; tooltip lists each series name + raw formatted value; hides over the x-axis gutter. |
| Legend / series toggle (not in SI; our addition) | none; SI conveys series only by tooltip | custom legend chips; `ChartState.hidden` | `widgets/chart.rs` | Clicking a legend chip hides/shows that series in all charts of the section; at least one series stays visible; stacked totals recompute. |
| Time window (our addition; SI has none) | `graph.h:373`, `graph.c:3569-3575`: fixed width-derived window | segmented `Button` group 1 m/5 m/15 m/1 h; `slice_last` | `pages/monitor.rs` | Changing range re-slices without stopping sampling; status bar shows the range; per-window override persisted with a global default. |
| Scrub history | absent in SI | custom overlay: `on_mouse_down` freezes a cursor index; crosshair + values show that index; `Live`/End returns | `widgets/scrub.rs` | Drag scrubs without stopping sampling; sampling continues behind; Live resumes the right edge; Esc cancels. |
| Pause | `sysinfo.c:881-884` | toolbar `Button` toggling Play/Pause | `pages/monitor.rs` | Pauses chart movement only; sampling and status values continue; label says "Paused view". |
| Per-core view (SI uses one graph per CPU; strip is our addition) | `syssccpu.c:620-770` creates N separate graph controls with `IDC_ONEGRAPHPERCPU` | `canvas` bars, one per core | `widgets/sparkline.rs` | SI: one small kernel/user chart per CPU. unix-informer: one 10 px bar per core, tooltip with core index + percent; click isolates a core. |
| Section order | `sysinfo.c:103-160`, `200-270` | `PopupMenu` Move Up/Move Down on the rail item | `pages/monitor.rs`, `widgets/rail.rs` | Order persists by stable item ID; end items disabled. |

Chart grammar. SI's verified grammar is a 0.30→1.00 alpha gradient derived from the line
color, 1 px stroke, grid every 20 px / 25 % height, tooltip only, and a single peak label
(`08-chart-spec.md` §1-§5). For parity use the `ChartModel`/`canvas` contract in
`08-chart-spec.md` §6. A flat `.fill(color.opacity(0.18))` is a deliberate visual deviation,
not SI parity; if used, document it. Y-domain is fixed where meaningful (CPU 0..100, memory
0..total) so the visual scale does not jump. Series identity comes from tooltip text; any
legend is our addition.

### 8.6 Settings, rules, tray

| Interaction | SI evidence | gpui-kit 0.11 | Implementation file | Acceptance behavior |
|---|---|---|---|---|
| Settings window | `options.c:389-460` | `component::setting::{Settings, SettingPage, SettingGroup, SettingItem, SettingField}` with sidebar; `Page.resettable(true)` | `pages/settings.rs` | Sections General, Advanced, Highlighting, Tray, Graphs, Notifications, Modules, About; every item has a description, default, and per-item reset; changes apply live where safe, otherwise show "Restart required". |
| Advanced settings | `options.c:3532-3660` | same `Settings` with a search `Input` and filter menu | `pages/settings/advanced.rs` | Search by name/key/description; hide modified/default; highlight modified; edit validates and shows supported values; Reset per item. |
| Reset all | `options.c:539-570` | `AlertDialog` danger confirm → reset → relaunch or reload | `pages/settings.rs` | Confirmation names what is lost; all settings return to defaults; window geometry preserved? No: full reset includes geometry, stated in the dialog. |
| Highlight rules | `options.c:3828-3927` | `Settings` list + color swatch (`color_picker`) + `Switch`; extension: `rule_editor` predicate builder | `pages/settings/highlighting.rs`, `widgets/rule_editor.rs` | Starter rules mirror SI names/semantics and cannot be deleted; user rules ordered above them; Enable all/Disable all; live preview row. |
| Tray prefs | `options.c:4254-4380` | `Settings` checkboxes + `Select` for display mode; reset-layout button | `pages/settings/tray.rs` | Icon mode (graph/text/both), compact/wide, update rate display, single-click behavior, persist layout, reset; unsupported SNI host shows an inline notice here. |
| Graph styles | `IDD_OPTGRAPHS` | style list + `AreaChart` preview + color pickers | `pages/settings/graphs.rs` | Duplicate/rename/delete; built-ins read-only; "Use for light/dark"; preview updates immediately. |
| Notifications | `ExtendedNotifications.rc:51-111` | `Settings` per class with ordered `List` + include/exclude `Radio`; log path `Input` + Browse | `pages/settings/notifications.rs` | Ordered wildcard filters with include/exclude; first match wins; log file optional; invalid path inline error. |
| Persistence | `phlib/settings.c:2150-2260` | serde + `uninformer-persist` (TOML/JSON, atomic) | `uninformer-persist/src/{settings,layout,rules}.rs` | Settings, rules, window/column layout, tray mode, and column sets survive restart; corrupt file falls back with one notification; schema version + migrations. |

### 8.7 Icon policy

All affordances use `IconName` (Lucide assets), 10–16 px, never Unicode glyphs:

| Meaning | Icon |
|---|---|
| Expand / collapse | `ChevronRight` / `ChevronDown` |
| Sort asc / desc | `ArrowUp` / `ArrowDown` |
| Search / find | `Search` |
| Settings | `Settings` |
| Pause / resume | `Pause` / `Play` |
| Refresh | `RefreshCw` |
| More / overflow | `Ellipsis` |
| Close / clear | `X` |
| Copy | `Copy` |
| Pin | `Pin` |
| Warning / danger | `TriangleAlert` |
| Signed / protected | `ShieldCheck` / `Lock` |
| Unavailable | `Lock` + muted text (not an em dash alone) |
| Open location | `SquareArrowOutUpRight` |
| Run | `Terminal` or `Play` |

Current code still renders the network cell as `↓… ↑…` and uses `—` as the only unavailable marker in
several places; both violate this table and are in the audit (9).

---

## 9. Audit of the current prototype

File: `crates/uninformer-ui/src/lib.rs` (3910 lines, monolith). "Verified" means read in this
revision; no code was modified.

| # | Gap | Evidence in current code | Impact | Target |
|---|---|---|---|---|
| 1 | No persistence at all | Workspace has no `uninformer-persist` member; `Shell::new` hardcodes rules, tray mode, page, sort, window defaults (`lib.rs:266-400`) | Every restart loses rules, page, sort, tray mode; contradicts the settings requirement | `uninformer-persist`, `pages/settings.rs` |
| 2 | Settings window is not specified by a schema | `settings_panel` is a hand-built modal; no page list, no defaults table, no reset, no advanced search | Cannot expose the SI catalog without bespoke code per setting | `pages/settings/*`, `SettingsSchema` |
| 3 | Rules panel is toggle-only | `rules_panel` renders six fixed rules with On/Off and a swatch (`lib.rs:1455-1530`); no predicate builder, no priority, no duration, no new/removed colors | Users cannot express "unsigned and root" or reorder; SI parity incomplete | `widgets/rule_editor.rs` |
| 4 | No column chooser, resize, reorder, or sets | `PROCESS_COLUMNS` are `&'static` with fixed widths (`lib.rs:1240-1290`); header only toggles sort (`table_header`, `lib.rs:1687-1745`); no drag handles | Dense-column workflow impossible; SI's core "full catalog, small default" is missing | `process/columns.rs`, `widgets/column_chooser.rs` |
| 5 | Sort has no "none" state and no persistence | Header click always flips `sort_desc` (`lib.rs:1710-1725`); `sort_ui_rows` sorts by formatted text for services/network (`lib.rs:1670-1690`) | Cannot restore tree order after sorting; numeric-looking text sorts lexically | `process/table.rs` |
| 6 | Startup is sorted, with no unsorted/tree mode and no per-level sort controls | `sort_column: 2, sort_desc: true` in `Shell::new` (`lib.rs:347-348`); header cycles asc/desc only; no "sort child/root processes" toggle | Users never see the provider's tree order that SI uses by default, and cannot sort within levels while keeping hierarchy | `process/tree.rs`, View section menu |
| 7 | Shift does not range-select | `on_row_click` treats `shift || platform || control` as toggle (`lib.rs:1130-1145`) | Cannot select a contiguous block, the most common bulk operation | `process/table.rs` |
| 8 | No anchor/selection model beyond a `HashSet<String>` | `selected: HashSet<String>` (`lib.rs:236`) | No anchor for Shift, no counts API, no keyboard range | same |
| 9 | Keyboard map is minimal | Only up/down/enter/escape, Cmd+R, Cmd+P (`on_key`, `lib.rs:1155-1200`) | No Home/End/PgUp/PgDn, Left/Right, Delete, Cmd+F/Cmd+K, Cmd+M, Cmd+,, F3, incremental search | `process/table.rs`, `commands.rs` |
| 10 | No page section menu / View menu | No menu bar; tabs and toolbar only (`lib.rs:600-665`, `1194-1250`) | Expand all/collapse all, sort root/child, hide signed/system, column sets, refresh interval are unreachable | `menubar.rs` |
| 11 | Context menu is flat and stateless | `context_menu` builds a 248 px list from `PROCESS_ACTIONS`/`GENERIC_ACTIONS` with hardcoded separators after `resume`, `copy`, `priority-normal` (`lib.rs:1979-2035`); no submenus, checks, disabled reasons | Priority has one item per level but no radio check; no Run as, dump, affinity, properties, open-location grouping; disabled actions look enabled | `menus.rs`, `process/actions.rs` |
| 12 | No dangerous-process escalation and no tree-terminate confirmation | `action_kill`/`action_suspend` call `apply_process_action` directly (`lib.rs:2298-2310`); the only modals are Rules/Settings/Run | Ordinary terminate parity is acceptable, but terminating a system/root process or a subtree gets no warning, unlike SI's danger escalation and tree confirm | `widgets/confirm.rs`, `process/actions.rs` |
| 13 | Details tabs exist but tables are not tables | Nine tabs (`DETAIL_TABS`, `lib.rs:2723-2733`); Threads/Modules/Handles bodies render plain rows (`details_threads` etc.), no sort/filter/context menu/export | SI's per-tab search + options + save absent | `process/props/*` |
| 14 | Monitor has hover but no scrub/pause-cursor | `ChartState` tracks `range`, `hover`, `hidden` and `slice_last` (`lib.rs:2379-2435`); no frozen cursor index or scrub overlay | Cannot inspect a past spike without stopping sampling | `widgets/scrub.rs` |
| 15 | Chart legend state is not surfaced as a control | `ChartState.hidden` exists; no verified legend UI in `chart_element` | Series can only be hidden programmatically | `widgets/chart.rs` |
| 16 | No notification rules, filters, or log | Only a 6 s inline `Notice` (`lib.rs:200-215`, `poll`) | No event toasts, no include/exclude, no log; SI's default mask is service-only | `pages/settings/notifications.rs` |
| 17 | Status bar is fixed | Seven hardcoded strings (`status_bar`, `lib.rs:708-760`); no customization, no double-click link | Users cannot choose SI's item set or jump to a section | `status.rs` |
| 18 | Toolbar is fixed | Five buttons, no customization, no lock, no graph bands (`toolbar`, `lib.rs:600-665`) | SI's toolbar graph and customization parity missing | `toolbar.rs` |
| 19 | Filter syntax is one lowercase substring AND | `ProcessTableDelegate::matches_filter` joins fields and requires every whitespace token to be contained; no tokens, regex, case, fuzzy | `pid:`, `uid:`, `signed:` and quoted phrases unsupported; no match highlighting | `search.rs` |
| 20 | No incremental type-ahead search | No character-buffer handler | Typing in the list does nothing; SI jumps to matching names | `process/table.rs` |
| 21 | No find-handles/DLLs window | Ctrl+F unbound; no `find` page | Cannot locate a file's owner, a headline SI feature | `pages/find.rs` |
| 22 | No column header double-click fit / Ctrl+`+` | No divider hit-testing | Long paths/versions truncate with no quick remedy | `process/columns.rs` |
| 23 | Icon-rule violations | Network cell text uses `↓`/`↑` (`lib.rs:1395-1410`); `—` is the sole unavailable marker in several cells | Inconsistent with standardized icon policy | `process/cells.rs` |
| 24 | Single-window overlay modals for settings/rules/run | `modal_panel` is an in-window absolute overlay (`lib.rs:2209-2280`), not a real window | Blocks the list; cannot compare settings with live data; SI uses a resizable settings window | `window_manager.rs`, `pages/settings.rs` |
| 25 | No details-window position/size restore; monitor geometry not persisted | `open_details`/`open_monitor` use fixed bounds (`lib.rs:470-560`) | Every window reopens at the same spot; SI saves placement and active page | `uninformer-persist/src/layout.rs` |
| 26 | No "process exited" close policy in details | Details render early-returns "This process has exited" without a Close action or timestamp (verified `DetailsView` render branch) | Dead window with no next step | `process/props/mod.rs` |
| 27 | Cross-page sort resets only via tab click | Tab click resets sort to page default and clears selection (`lib.rs:660-680`); no per-page sort memory | Returning to Processes loses the user's sort | `shell.rs` |
| 28 | Tray display mode not persisted and no text-only fallback | `tray_display` is in-memory (`lib.rs:395`), tray sets mode each poll | Mode resets on launch; no "graph unavailable" fallback path | `uninformer-tray`, settings |
| 29 | No capability-reason propagation from actions | `apply_process_action` reports helper errors as notices; disabled actions are not pre-disabled | Same dead end as #11 at execution time | `process/actions.rs`, `widgets/capability.rs` |
| 30 | No accessibility wiring on the synthesized table | Custom `uniform_list` rows/cells; no `cell_label`/`row_label` or table focus ring | VoiceOver cannot read rows; keyboard focus is not visible | `process/table.rs` |

### 9.1 Priority order for closing the interaction gap

1. Persistence + settings schema (items 1–2), because every other preference depends on it.
2. Selection model and keyboard map (7–9, 4–6), because bulk actions and navigation are daily use.
3. Column system (4, 5, 22), because the table is the product.
4. Dangerous-process escalation, tree-terminate confirmation, and menu state (11–12, 29), because they
   prevent irreversible mistakes.
5. Search syntax + incremental search + find window (19–21).
6. Details tables and monitor scrub/legend (13–15, 26).
7. Chrome parity: menu bar, section menu, status/toolbar customization (10, 17–18).
8. Notifications (16) and accessibility (30).

---

## 10. Source index (primary citations)

| Area | Files and ranges |
|---|---|
| Menu construction / accelerators | `SystemInformer/mainwnd.c:3645-3940`; `SystemInformer.rc:2680-2709` |
| Page menu, tree toggles | `SystemInformer/mwpgproc.c:101-160`; `proctree.c:3240-3305`, `3448-3460`, `6316-6336` |
| Columns, sort, header | `proctree.c:124-231`, `329-362`; `phlib/treenew.c:837-898`, `2370-2460`, `4989-5045`, `6892-6905` |
| Column chooser / sets | `SystemInformer/chcol.c:71-1230`; `SystemInformer.rc:805-823`; `colsetmgr.c`; `appsup.c:1853-1985` |
| Selection / keyboard / search | `phlib/treenew.c:1560-1930`, `6540-7060`; `phlib/include/treenew.h:425-426` |
| Filter / find / search modes | `plugins/ToolStatus/filter.c`; `plugins/ToolStatus/find.c`; `phlib/searchmatch.c`; `SystemInformer/main.c:886-1115` |
| Process menu / confirmations | `SystemInformer/mwpgproc.c:681-1140`; `SystemInformer/actions.c:1624-1745`, `2190-2260`; `phlib/util.c:1563-1645` |
| Properties | `SystemInformer/procprp.c:1878-2115`; `prpg*.c`; `phlib/controls/propwnd.c`; `phlib/include/graphprp.h:24-30` |
| Graphs / styles | `phlib/graph.c:3200-3360`; `phlib/include/graph.h:15-60`; `phlib/include/graphstyle.h:28-69`; `SystemInformer/graphstyles.c`; `graphstyledlg.c` |
| System information | `SystemInformer/sysinfo.c:60-280`, `640-700`, `840-1160`; `SystemInformer.rc:654-661`, `1190-1300` |
| Tray / notifications | `SystemInformer/notifico.c:330-700`, `1400-1720`; `mainwnd.c:4095-4360`, `5264-5360`; `plugins/ToolStatus/statusbar.c`; `taskbar.c:61-120` |
| Options / persistence | `SystemInformer/options.c:389-585`, `1530-1620`, `3532-3660`, `3828-4400`; `SystemInformer/settings.c:20-360`; `phlib/settings.c:2100-2260`; `SystemInformer/colmgr.c:391-560` |
| Toolbar / status customization | `plugins/ToolStatus/toolbar.c:19-34`, `403-433`, `1019-1135`; `ToolStatus.rc:50-116`; `plugins/ToolStatus/main.c:200-240`, `1523-1580` |
| Notification filters | `plugins/ExtendedNotifications/main.c:120-390`; `ExtendedNotifications.rc:51-111` |
