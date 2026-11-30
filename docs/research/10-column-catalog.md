# 10 — System Informer process column catalog and portable mapping

Date: 2026-11-30
Reference: System Informer `b6d6255` (2026-11-27, `master`), shallow clone at `/tmp/systeminformer`.
Every `path:line` in this document is relative to that checkout unless stated otherwise. Model
citations are relative to this repository. This document is research only; no app code is changed.

## 0. Summary

- SI defines **110 process-tree columns** (`PHPRTLC_*` ids 0–109; `PHPRTLC_MAXIMUM` = 110 is the
  sentinel). They are registered in `SystemInformer/proctree.c:124-241`.
- **Seven** are visible by default: Name, PID, CPU, I/O total rate, Private bytes, User name,
  Description (`proctree.c:124-130`). Everything else is off until enabled from the column menu.
- There is **no default sort**. `SETTING_PROCESS_TREE_LIST_SORT` defaults to `"0,0"`, i.e. column 0
  with `NoSortOrder` (`SystemInformer/settings.c:265`). Name is a fixed column by default
  (`settings.c:266`).
- **62 of 110** columns have a usable equivalent on both macOS and Linux; **82** have one on at
  least one platform. 43 are omitted on macOS and 33 on Linux; 28 are Windows-only on both.
- The portable subset maps onto **existing** `ProcessRecord` fields for identity, CPU time, memory,
  I/O bytes/rates, threads, FDs, start time, architecture, parent, cwd, command line, signing and
  service/unit. Peak memory, shared/private WS split, context switches, I/O operation counts,
  file metadata, build id, elevation and mitigation flags are **missing** and must be added
  (section 5).
- Two model semantics need correction before these columns are honest:
  1. `cpu_percent` is “percent of one CPU”; SI's CPU column is “percent of the whole machine”.
  2. macOS stores `phys_footprint` in `memory_bytes`; SI's Working set is resident size and Private
     bytes is commit/footprint. Both columns cannot be rendered correctly until `resident_bytes`
     is stored separately.
- Recommended default visible set: 13 columns (section 6), SI's seven plus Threads, Start time,
  Architecture, Parent PID, Services/Unit and a distinct memory column.

---

## 1. How SI defines the process-tree columns

Initialization is `PhInitializeProcessTreeList` (`SystemInformer/proctree.c:114-241`):

- `TreeNew_SetMaxId(hwnd, PHPRTLC_MAXIMUM - 1)` (`:121`), then `PhAddTreeNewColumn[Ex|Ex2]` calls
  (`:124-241`) register every column with: id, default-visible flag, label, width in pixels,
  alignment, initial order index, text flags, and (for `Ex`) numeric/sortable metadata.
- The Name column width is fixed when `SETTING_PROCESS_TREE_LIST_NAME_DEFAULT` is 1
  (`:124`, `settings.c:266`); the tree indentation lives in that column.
- Customizable columns are registered `FALSE` (hidden). They become visible through the TreeNew
  column menu (`PhCmInitializeManager`, `:243`; `SystemInformer/appsup.c:1857-2060`).
- Widths are pixel widths for TreeNew, not logical units. Alignment is per column
  (`PH_ALIGN_LEFT` for text/paths, `PH_ALIGN_RIGHT` for counters and sizes).
- I/O history, private-bytes history, CPU history and Timeline are custom-drawn sparklines
  (`PhAddTreeNewColumnEx2`, `:174-176`, `:223`) and carry `TN_COLUMN_FLAG_SORTDESCENDING`.
- Cell text is cached per node (`TextCache`, `proctree.h:184`); numeric columns aggregate child
  processes when SI's aggregate option is on (`PhpAggregateFieldIfNeeded`, e.g. CPU `:3479`,
  I/O `:3515`, private bytes `:3540`, threads `:3704`).
- Registration order is not numeric order: `PHPRTLC_IOTOTALBYTES` is id 108 but is added with the
  other I/O columns at `:190`. A column chooser must preserve registration order, not id order.

No column is sorted at startup. “Sort” in the table below is only the default direction flag
(`desc*` = first click sorts descending); `—` means ascending/no flag.

---

## 2. Full catalog (all 110 columns)

`Def` = visible in a fresh SI profile. `SI source` = `proctree.c` add-line / `TreeNewGetCellText`
case-line. “omit Wn” is an omission with the reason code defined in section 3, not a missing
research item.

| # | SI column | Meaning | w | Def | Sort | SI source (add/case) | macOS equivalent | Linux equivalent |
|---:|---|---|---:|:--:|:--:|---|---|---|
| 0 | Name | Process image name | 200 | Y | — | 124/3468 | `pbi_name`/`pbi_comm` → `name` | `stat.comm` → `name` |
| 1 | PID | Process identifier | 50 | Y | — | 125/3471 | `pid` → `key.pid` | `pid` → `key.pid` |
| 2 | CPU | CPU usage, % of machine | 45 | Y | — | 126/3479 | `host_processor_info` tick delta → `cpu_percent` | tick delta → `cpu_percent` |
| 3 | I/O total rate | Read+write+other I/O rate | 70 | Y | — | 127/3515 | `ri_diskio_bytesread+written`; no other | `io.read_bytes+write_bytes`; no other |
| 4 | Private bytes | Private commit charge | 70 | Y | — | 128/3540 | `ri_phys_footprint` (best proxy; model uses it as `memory_bytes`) | `smaps_rollup` Private_* → `private_bytes` |
| 5 | User name | Owning user | 140 | Y | — | 129/3553 | `pbi_uid` → `user` | `status.uid` → `user` |
| 6 | Description | Executable description | 180 | Y | — | 130/3558 | CFBundleDisplayName (missing) | .desktop Name/Comment (missing) |
| 7 | Company name | Company/vendor | 180 | — | — | 133/3563 | Team ID/authority (partial: `signature.team`) | package maintainer/vendor (missing) |
| 8 | Version | File version | 100 | — | — | 134/3568 | CFBundleShortVersionString (missing) | package version (missing) |
| 9 | File name | Image file name | 180 | — | — | 135/3573 | basename of `exe` | basename of `exe` |
| 10 | Command line | Full command line | 180 | — | — | 136/3586 | `KERN_PROCARGS2` → `cmdline` | `cmdline` |
| 11 | Peak private bytes | Peak private commit | 70 | — | — | 137/3591 | omit W6 | no private peak (`VmPeak` is virtual) |
| 12 | Working set | Resident working set | 70 | — | — | 138/3600 | `pti_resident_size` (missing; model `memory_bytes` is footprint) | `statm` RSS → `memory_bytes` |
| 13 | Peak working set | Peak resident working set | 70 | — | — | 139/3613 | omit W6 | `status.VmHWM` (missing) |
| 14 | Private WS | Private working set | 70 | — | — | 140/3619 | footprint only, not private (partial) | `smaps_rollup` Private_* → `private_bytes` |
| 15 | Shared WS | Shared working set | 70 | — | — | 141/3632 | omit W6 | `smaps_rollup` Shared_* (missing) |
| 16 | Shareable WS | Shareable working set | 70 | — | — | 142/3639 | omit W6 | omit no exact equivalent |
| 17 | Virtual size | Virtual address space | 70 | — | — | 143/3646 | `pti_virtual_size` → `virtual_bytes` | `stat.vsize` → `virtual_bytes` |
| 18 | Peak virtual size | Peak virtual size | 70 | — | — | 144/3659 | omit W6 | `status.VmPeak` (missing) |
| 19 | Page faults | Page faults, total | 70 | — | — | 145/3665 | `pti_faults` → `faults` | `minflt+majflt` → `faults` |
| 20 | Session ID | Windows session ID | 45 | — | — | 146/3678 | POSIX session (`getsid`), not Windows session | `stat.session` (POSIX, not Windows session) |
| 21 | Priority class | Priority class | 100 | — | — | 147/3684 | QoS class + nice; no class | nice + policy; no priority class |
| 22 | Base priority | Base priority | 45 | — | — | 148/3698 | `pti_priority` → `priority` | `stat.priority` → `priority` |
| 23 | Threads | Thread count | 45 | — | — | 151/3704 | `pti_threadnum` → `threads` | `stat.num_threads` → `threads` |
| 24 | Handles | Handle count | 45 | — | — | 152/3718 | open fds (`PROC_PIDLISTFDS`); not kernel handles | fd count → `handles` (FDs, not handles) |
| 25 | GDI handles | GDI handle count | 45 | — | — | 153/3732 | omit W2 | omit W2 |
| 26 | USER handles | USER handle count | 45 | — | — | 154/3747 | omit W2 | omit W2 |
| 27 | I/O read+other rate | Read+other I/O rate | 70 | — | — | 155/3762 | diskio read only (no other) | `io.read_bytes` (no other) |
| 28 | I/O write rate | Write I/O rate | 70 | — | — | 156/3785 | `ri_diskio_byteswritten` | `io.write_bytes` |
| 29 | Integrity | Integrity level | 100 | — | — | 157/3807 | hardened runtime/entitlements (missing) | SELinux/AppArmor label + `CapEff` (missing) |
| 30 | I/O priority | I/O priority | 70 | — | — | 158/3825 | omit W6 | `ionice` (missing) |
| 31 | Page priority | Page priority | 45 | — | — | 159/3838 | omit W6 | omit W6 |
| 32 | Start time | Process start time | 100 | — | — | 160/3851 | `pbi_start_tvsec` → `start_time_secs` | `stat.starttime` → `start_time_secs` |
| 33 | Total CPU time | User+kernel CPU time | 90 | — | — | 161/3863 | `ri_user_time+ri_system_time` → `cpu_time_ns` | `utime+stime` → `cpu_time_ns` |
| 34 | Kernel CPU time | Kernel CPU time | 90 | — | — | 162/3887 | `ri_system_time` → `system_time_ns` | `stime` → `system_time_ns` |
| 35 | User CPU time | User CPU time | 90 | — | — | 163/3911 | `ri_user_time` → `user_time_ns` | `utime` → `user_time_ns` |
| 36 | Verification status | Signature verification result | 70 | — | — | 164/3935 | codesign status only (no verdict) | omit no system-wide signature verification (IMA optional) |
| 37 | Verified signer | Signer name | 100 | — | — | 165/3943 | Team ID (partial: `signature.team`) | omit no equivalent |
| 38 | ASLR | ASLR enabled | 50 | — | — | 166/3951 | Mach-O `MH_PIE` (missing) | ELF `ET_DYN`/PIE (missing) |
| 39 | Relative start time | Start time relative to now | 180 | — | — | 167/3961 | derived from start time | derived |
| 40 | Bits | Image bitness | 50 | — | — | 168/4001 | `arch` label | `arch`/ELF class |
| 41 | Elevation | Elevation state | 60 | — | — | 169/4010 | euid 0 (missing) | euid 0 or `CapEff` (missing) |
| 42 | Window title | Main window title | 120 | — | — | 170/4021 | omit W5 (AX API exists but not per-process stable) | omit X11/Wayland only, not portable |
| 43 | Window status | Window responsiveness | 60 | — | — | 171/4028 | omit W5 | omit W5 |
| 44 | Cycles | CPU cycles consumed | 110 | — | — | 172/4038 | `ri_cycles` (missing) | per-pid `perf_event` (privileged; missing) |
| 45 | Cycles delta | Cycles since last sample | 90 | — | — | 173/4051 | derived | omit perf only |
| 46 | CPU history | CPU sparkline | 100 | — | desc* | 174/5144 | derived per-process ring (missing) | derived per-process ring (missing) |
| 47 | Private bytes history | Private-bytes sparkline | 100 | — | desc* | 175/5145 | derived | derived |
| 48 | I/O history | I/O sparkline | 100 | — | desc* | 176/5146 | derived | derived |
| 49 | DEP | DEP/NX enabled | 100 | — | — | 177/4064 | omit W7 (ARM64 NX always on) | `PT_GNU_STACK` NX (missing) |
| 50 | Virtualized | Virtualized / container | 80 | — | — | 178/4096 | omit W5 | `container` + cgroup |
| 51 | Context switches | Context switches, total | 100 | — | — | 179/4106 | omit wakeups exist, context switches do not | `status.voluntary_ctxt_switches+nonvoluntary` (missing) |
| 52 | Context switches delta | Context switches since sample | 80 | — | — | 180/4118 | omit W6 | derived |
| 53 | Page faults delta | Page faults since sample | 70 | — | — | 181/4133 | derived from `faults` | derived from `faults` |
| 54 | I/O reads | Read operation count | 70 | — | — | 184/4146 | omit W6 | `io.syscr` (missing) |
| 55 | I/O writes | Write operation count | 70 | — | — | 185/4159 | `ri_logical_writes` (writes, not ops) | `io.syscw` (missing) |
| 56 | I/O other | Other operation count | 70 | — | — | 186/4172 | omit W6 | `io.cancelled_write_bytes` (partial) |
| 57 | I/O read bytes | Bytes read | 70 | — | — | 187/4185 | `ri_diskio_bytesread` → `io_read_bytes` | `io.read_bytes` → `io_read_bytes` |
| 58 | I/O write bytes | Bytes written | 70 | — | — | 188/4198 | `ri_diskio_byteswritten` → `io_write_bytes` | `io.write_bytes` → `io_write_bytes` |
| 59 | I/O other bytes | Other I/O bytes | 70 | — | — | 189/4211 | omit W6 | `io.cancelled_write_bytes` (partial) |
| 60 | I/O reads delta | Read ops since sample | 70 | — | — | 191/4239 | derived | derived |
| 61 | I/O writes delta | Write ops since sample | 70 | — | — | 192/4252 | derived | derived |
| 62 | I/O other delta | Other ops since sample | 70 | — | — | 193/4265 | derived | derived |
| 63 | OS context | OS subsystem/loader context | 100 | — | — | 196/4278 | omit W3 | omit W3 (ELF interpreter is a partial substitute) |
| 64 | Paged pool | Paged pool | 70 | — | — | 197/4304 | omit W6 | omit W6 |
| 65 | Peak paged pool | Peak paged pool | 70 | — | — | 198/4317 | omit W6 | omit W6 |
| 66 | Non-paged pool | Non-paged pool | 70 | — | — | 199/4323 | omit W6 | omit W6 |
| 67 | Peak non-paged pool | Peak non-paged pool | 70 | — | — | 200/4336 | omit W6 | omit W6 |
| 68 | Minimum working set | Minimum working-set limit | 70 | — | — | 201/4345 | omit W6 | omit W6 |
| 69 | Maximum working set | Maximum working-set limit | 70 | — | — | 202/4358 | omit W6 | omit W6 |
| 70 | Private bytes delta | Private bytes since sample | 70 | — | — | 203/4371 | derived | derived |
| 71 | Subsystem | PE subsystem | 110 | — | — | 204/4400 | omit W9 | omit W9 (ELF type/interpreter instead) |
| 72 | Package name | Package identity | 160 | — | — | 205/4429 | `bundle_id` | package owner (missing) |
| 73 | App ID | AppUserModelID | 160 | — | — | 206/4434 | `bundle_id` (same field) | .desktop app id (missing, low value) |
| 74 | DPI awareness | DPI awareness | 110 | — | — | 207/4440 | omit W5 | omit W5 |
| 75 | CF Guard | Control Flow Guard | 70 | — | — | 208/4464 | omit W7 | omit W7 |
| 76 | Time stamp | Image build timestamp | 140 | — | — | 209/4476 | Mach-O UUID/build version (missing) | ELF `build-id` (missing) |
| 77 | File modified time | File modified time | 140 | — | — | 210/4493 | stat(exe).mtime (missing) | stat(exe).mtime (missing) |
| 78 | File size | File size | 70 | — | — | 211/4507 | stat(exe).size (missing) | stat(exe).size (missing) |
| 79 | Subprocesses | Child process count | 70 | — | — | 212/4518 | derived from `ppid` | derived from `ppid` |
| 80 | Job Object ID | Job object ID | 50 | — | — | 213/4527 | omit W4 | cgroup (partial; not a job object) |
| 81 | Protection | Protection level | 105 | — | — | 214/4536 | hardened runtime/entitlements (missing) | seccomp/no_new_privs/caps (missing) |
| 82 | Desktop | Desktop name | 80 | — | — | 215/4550 | omit W5 | omit W5 |
| 83 | Critical | Critical process | 80 | — | — | 216/4556 | omit no equivalent | omit no equivalent |
| 84 | PID (Hex) | PID in hexadecimal | 50 | — | — | 217/4566 | format `pid` | format `pid` |
| 85 | CPU (relative) | CPU share by cycles | 45 | — | — | 218/4574 | cycles share via `ri_cycles` (missing) | omit perf only |
| 86 | CET | CET shadow stack | 45 | — | — | 219/4604 | omit W7 | GNU property SHSTK/IBT (static, missing) |
| 87 | Image coherency | Image coherency | 70 | — | — | 220/4612 | `signature.cdhash` | omit IMA only |
| 88 | Error mode | Error mode | 70 | — | — | 221/4659 | omit W9 | omit W9 |
| 89 | Code page | Code page | 70 | — | — | 222/4665 | omit W9 | omit W9 |
| 90 | Timeline | Process lifetime timeline | 100 | — | desc* | 223/5374 | derived: start + samples | derived |
| 91 | Power throttling | Power throttling | 70 | — | — | 224/4676 | omit no per-process flag | cgroup `cpu.max` (partial) |
| 92 | Architecture | Process architecture | 70 | — | — | 225/4686 | `arch` | `arch` |
| 93 | Parent PID | Parent PID | 50 | — | — | 226/4748 | `pbi_ppid` → `ppid` | `stat.ppid` → `ppid` |
| 94 | Parent console PID | Console host PID | 50 | — | — | 227/4761 | omit W8 | omit W8 |
| 95 | Shared commit | Shared commit | 70 | — | — | 228/4771 | omit W6 | omit W6 |
| 96 | Priority boost | Priority boost | 45 | — | — | 229/4780 | omit W10 | omit W10 |
| 97 | CPU (average) | Average CPU usage | 50 | — | — | 230/4790 | derived | derived |
| 98 | CPU (kernel) | Kernel CPU percentage | 50 | — | — | 231/4817 | derived from `system_time_ns` | derived from `system_time_ns` |
| 99 | CPU (user) | User CPU percentage | 50 | — | — | 232/4844 | derived from `user_time_ns` | derived from `user_time_ns` |
| 100 | Granted access (symbolic) | Granted access mask | 50 | — | — | 233/4871 | omit W1 | omit W1 |
| 101 | Thread local storage | Thread-local storage | 50 | — | — | 234/4877 | omit W3 | omit W3 |
| 102 | References | Reference count | 50 | — | — | 235/4920 | omit W1 | omit W1 |
| 103 | PID (LXSS) | WSL1 PID | 50 | — | — | 236/4931 | omit W8 | omit W8 |
| 104 | Start key | Registry start key | 120 | — | — | 237/4940 | omit W9 | omit W9 |
| 105 | Mitigation policies | Mitigation flags | 180 | — | — | 238/4950 | hardened runtime/entitlements (missing) | seccomp/no_new_privs/caps/PIE (missing) |
| 106 | Services | Hosted services | 180 | — | — | 239/4960 | `launchd_label` | `systemd_unit` |
| 107 | Short user name | Short user name | 140 | — | — | 240/4970 | same as `user` (no domain) | same as `user` |
| 108 | I/O total bytes | Total I/O bytes | 70 | — | — | 190/4224 | read+write bytes | read+write bytes |
| 109 | Current directory | Current working directory | 180 | — | — | 241/4980 | `PROC_PIDVNODEPATHINFO` → `cwd` | `/proc/pid/cwd` → `cwd` |

Notes on semantics that matter for portability:

- **CPU (%)** is machine-normalised in SI (all processes plus idle sum to 100; see
  `SystemInformer/procprv.c:2985`, where process cycle delta is divided by `sysTotalCycleTime`). The model's
  `cpu_percent` is percent of one core (`crates/uninformer-model/src/lib.rs:143`). Divide by the
  logical CPU count for SI parity, or label the column “CPU (per core)”. Do not silently change
  what the number means between platforms.
- **Private bytes** is Windows commit charge (`VmCounters.PagefileUsage`, `proctree.c:3540`), not
  RSS. **Working set** is resident pages (`:3600`). They are different quantities; do not map both
  to one field.
- **Handles** counts Windows object-manager handles (`:3718`). The closest POSIX quantity is open
  file descriptors; label it “FDs” so the number is not misread.
- **I/O reads/writes** are operation counts; **I/O read/write bytes** are byte counters; **other**
  is a third Windows class with no POSIX equivalent (`:4146-4211`). macOS exposes only disk byte
  counters and `ri_logical_writes`; Linux exposes `rchar/wchar` (all I/O), `read_bytes/write_bytes`
  (block I/O), `syscr/syscw` (ops) and `cancelled_write_bytes` (nearest “other”).
- Verification/signer columns depend on SI's own signature stage
  (`PhEnableProcessQueryStage2`, `:3935-3949`); they are not an OS verdict field.
- Rows 42–43, 63–69, 74–75, 82–83, 88–89, 94–96, 100–104 are Windows UI/loader/kernel idioms.
  Porting them would produce misleading numbers.

---

## 3. Omission reasons

| Code | Windows mechanism | Why there is no macOS/Linux equivalent |
|---|---|---|
| W1 | Object-manager handles and granted access | POSIX has fds, not typed kernel objects or access masks |
| W2 | GDI/USER handle tables | Windows GUI subsystem only; macOS uses CoreGraphics/AppKit, Linux X11/Wayland |
| W3 | PE loader context (WOW64, TLS bitmap, OS context) | ELF/Mach-O loaders have no counterpart; bitness/arch columns cover the useful part |
| W4 | Job objects | Linux cgroups are the analogue but are not a job object; macOS has no job object |
| W5 | Window manager, desktops, DPI awareness, window status | Not per-process on macOS without Accessibility APIs; Linux depends on the display server |
| W6 | Windows memory manager: commit, paged/non-paged pool, working-set limits, page priority | macOS/Linux do not expose these accounting classes |
| W7 | Code Integrity / CFG / CET / DEP / mitigation policy flags | macOS has hardened runtime/entitlements, Linux has seccomp/no_new_privs/caps; different model |
| W8 | Console host and WSL1 PID | No console-host process on POSIX; Linux PIDs are already native |
| W9 | PE subsystem/version resource, registry start key, error mode, code page | Mach-O/ELF metadata and POSIX locale do not carry these |
| W10 | Scheduler priority boost/priority class | POSIX nice/priority/QoS only; macOS has QoS classes |
| W11 | ETW/perf history buffers | Per-process history must be sampled by the app |
| W12 | MSIX/AppContainer packaging identity | macOS bundle id and Linux desktop id are different identity models |

Columns marked `omit` must be **absent from the chooser on that platform**, not rendered as zero
or as “N/A” rows of blank cells. A disabled-with-reason entry is acceptable only in a diagnostics
view.

---

## 4. Portable subset → `uninformer-model`

Current record: `crates/uninformer-model/src/lib.rs:123-175` (the struct was extended while this
research was in progress; fields below are the ones present at the time of writing). Status:
`yes` = field exists and has the right meaning; `partial` = field exists but semantics differ or
one platform is missing; `missing` = no field; `derived` = computed by the UI.

| SI # | Column | Model field | Status | Notes |
|---:|---|---|---|---|
| 0 | Name | `name` | yes | tree label |
| 1 | PID | `key.pid` | yes |  |
| 2 | CPU | `cpu_percent` | yes | model is % of one core; SI shows % of machine → divide by logical CPU count or relabel |
| 3 | I/O total rate | `disk_read_bps`+`disk_write_bps` | partial | SI includes I/O other; neither platform exposes it |
| 4 | Private bytes | `private_bytes` | partial | Linux ✓ (smaps private); macOS stores phys_footprint in `memory_bytes`, `private_bytes` is Unavailable |
| 5 | User name | `user` | yes |  |
| 6 | Description | — | missing | mac CFBundleDisplayName / Linux .desktop Name |
| 7 | Company name | `signature.team` | partial | Team ID is not a company name; Linux package maintainer |
| 8 | Version | — | missing | CFBundleShortVersionString / package version |
| 9 | File name | `exe` | yes | basename |
| 10 | Command line | `cmdline` | yes | `KERN_PROCARGS2` / `/proc/pid/cmdline` |
| 12 | Working set | `memory_bytes` | partial | Linux RSS ✓; macOS field is phys_footprint, resident_size is not stored |
| 14 | Private WS | `private_bytes` | partial | Linux ✓; macOS no private-WS split |
| 17 | Virtual size | `virtual_bytes` | yes |  |
| 19 | Page faults | `faults` | yes |  |
| 20 | Session ID | `session` | partial | POSIX session, not a Windows session id |
| 21 | Priority class | `qos` (macOS) / `nice`,`priority` (Linux) | partial | no priority-class enum; macOS QoS is a per-thread policy surface |
| 22 | Base priority | `priority` | yes |  |
| 23 | Threads | `threads` | yes |  |
| 24 | Handles | `handles` | partial | fd count, not object-manager handles; label “FDs” |
| 27 | I/O read+other rate | `disk_read_bps` | partial | no “other” term |
| 28 | I/O write rate | `disk_write_bps` | yes |  |
| 29 | Integrity | — | missing | SELinux/AppArmor + capabilities on Linux; hardened runtime on macOS |
| 32 | Start time | `start_time_secs` | yes |  |
| 33 | Total CPU time | `cpu_time_ns` | yes |  |
| 34 | Kernel CPU time | `system_time_ns` | yes | kernel time |
| 35 | User CPU time | `user_time_ns` | yes |  |
| 36 | Verification status | `signature.signed` | partial | no verification verdict (valid/invalid/unsigned) |
| 37 | Verified signer | `signature.team` | partial | no signer chain |
| 38 | ASLR | — | missing | Mach-O MH_PIE / ELF ET_DYN |
| 40 | Bits | `arch` | yes |  |
| 41 | Elevation | — | missing | euid/capabilities |
| 44 | Cycles | — | missing | macOS `ri_cycles`; Linux needs perf_event |
| 51 | Context switches | — | missing | Linux status counters; macOS has no per-process count |
| 54 | I/O reads | — | missing | `io.syscr` |
| 55 | I/O writes | — | missing | `io.syscw`; macOS only `ri_logical_writes` |
| 56 | I/O other | — | missing | `cancelled_write_bytes` is the nearest Linux field |
| 57 | I/O read bytes | `io_read_bytes` | partial | macOS disk bytes / Linux block bytes, not logical reads |
| 58 | I/O write bytes | `io_write_bytes` | partial | same |
| 59 | I/O other bytes | — | missing |  |
| 72 | Package name | `bundle_id` (macOS) | partial | Linux package owner not collected |
| 73 | App ID | `bundle_id` (macOS) | partial | same value; Linux desktop id missing |
| 76 | Time stamp | — | missing | Mach-O UUID / ELF build-id |
| 77 | File modified time | — | missing | stat(exe) |
| 78 | File size | — | missing | stat(exe) |
| 79 | Subprocesses | `ppid` tree | derived | UI builds the child count |
| 80 | Job Object ID | `cgroup` (Linux) | partial | not a job object; macOS has none |
| 81 | Protection | — | missing | seccomp/no_new_privs/entitlements |
| 85 | CPU (relative) | — | missing | cycles share; optional |
| 87 | Image coherency | `signature.cdhash` | yes | macOS only |
| 92 | Architecture | `arch` | yes |  |
| 93 | Parent PID | `ppid` | yes |  |
| 105 | Mitigation policies | — | missing | see 81 |
| 106 | Services | `launchd_label`/`systemd_unit` | yes | label the column “Service / unit” |
| 108 | I/O total bytes | `io_read_bytes`+`io_write_bytes` | partial | no other term |
| 109 | Current directory | `cwd` | yes |  |

Additional existing fields that are **not** SI process-tree columns and should be offered as
Uninformer extras, not as SI parity: `net_rx_bps`, `net_tx_bps`, `connections`, `ports`,
`energy_nj`, `gpu_percent`, `compressed_bytes`, `swap_bytes`, `pageins`, `wakeups`, `bundle_id`,
`launchd_label`, `systemd_unit`, `tty`, `pgid`, `uid`/`gid`, `ppid_valid`.

---

## 5. Missing fields and collection work

### 5.1 Model (`uninformer-model`)

Add, each as `FieldState<T>` where the platform can fail:

| Field | Type | Needed by |
|---|---|---|
| `resident_bytes` | `FieldState<u64>` | Working set (macOS `pti_resident_size`; Linux RSS already in `memory_bytes`) |
| `peak_rss_bytes` | `FieldState<u64>` | Peak working set (Linux `VmHWM`) |
| `peak_virtual_bytes` | `FieldState<u64>` | Peak virtual size (Linux `VmPeak`) |
| `shared_bytes` | `FieldState<u64>` | Shared WS (Linux `smaps_rollup` Shared_*) |
| `io_read_ops` / `io_write_ops` / `io_other_ops` | `FieldState<u64>` | I/O reads/writes/other (Linux `syscr/syscw`; macOS writes via `ri_logical_writes`) |
| `io_other_bytes` | `FieldState<u64>` | I/O other bytes (Linux `cancelled_write_bytes`, partial) |
| `ctx_switches` | `FieldState<u64>` | Context switches (Linux `status`) |
| `cycles` | `FieldState<u64>` | Cycles / CPU (relative) (macOS `ri_cycles`) |
| `file_size`, `file_mtime_secs` | `FieldState<u64>` | File size / modified time |
| `file_version`, `company`, `description` | `FieldState<String>` | Image metadata |
| `build_id` | `FieldState<String>` | Time stamp / coherency (Mach-O UUID, ELF build-id) |
| `elevated` | `FieldState<bool>` | Elevation (euid 0 / root) |
| `capabilities` | `FieldState<Vec<String>>` | Integrity/protection on Linux |
| `mitigations` | `FieldState<Vec<String>>` | seccomp, no_new_privs, hardened runtime, PIE |
| `package_name` | `FieldState<String>` | Package name (macOS bundle id exists; Linux package owner missing) |
| `aslr` | `FieldState<bool>` | ASLR/PIE |

Also:

- Rename/split `session` documentation: it is a POSIX session id, not a Windows session. Either
  keep it as “Session (POSIX)” or add a separate `windows_session` that stays Unavailable on
  POSIX. Do not label it “Session ID”.
- Add a verification verdict to `SignatureInfo` (`valid | invalid | unsigned | unknown`); `signed`
  is not a verification result.
- Consider `gdi_handles`/`user_handles` only if a Windows backend is ever added; do not add
  placeholders for POSIX.

### 5.2 macOS collection

| Need | API |
|---|---|
| Working set | `proc_pidinfo(PROC_PIDTASKINFO).pti_resident_size` |
| Private/phys footprint | already `ri_phys_footprint` via `proc_pid_rusage(RUSAGE_INFO_V6)`; surface separately from resident |
| Cycles | `rusage_info_v6.ri_cycles` |
| Write count | `rusage_info_v6.ri_logical_writes` |
| Virtual size, faults, pageins, threads, priority | `proc_taskinfo` (already) |
| File size/mtime | `stat(exe)` |
| Description/version/company | `CFBundleDisplayName`/`CFBundleShortVersionString` and signing authority; Team ID is not a company name |
| Build id | Mach-O `LC_UUID` (and `LC_BUILD_VERSION` timestamp) |
| PIE/ASLR | Mach-O `MH_PIE` |
| Elevation | `geteuid() == 0` (no Windows-style elevation token) |
| Mitigations | code-signing flags (hardened runtime, library validation), entitlements |
| Signature verdict | Security framework static-code validation; `cdhash` alone is not a verdict |

Do **not** claim private/shared working-set split or peak working set on macOS: there is no public
per-process API for them (`crates/uninformer-platform-macos/src/lib.rs:873-881` correctly marks
private/compressed/swap Unavailable).

### 5.3 Linux collection

| Need | `/proc/<pid>/...` |
|---|---|
| Peak RSS / peak virtual | `status` `VmHWM`, `VmPeak` |
| Shared memory | `smaps_rollup` `Shared_Clean`, `Shared_Dirty` |
| I/O ops / other | `io` `syscr`, `syscw`, `cancelled_write_bytes` |
| Context switches | `status` `voluntary_ctxt_switches`, `nonvoluntary_ctxt_switches` |
| File size/mtime | `stat(exe)` |
| Build id | ELF `NT_GNU_BUILD_ID`; PIE = `ET_DYN` |
| Protection | `status` `Seccomp`, `NoNewPrivs`, `CapEff`; `attr/current` for LSM label |
| I/O priority | `ionice` / `ioprio` |
| Package | `dpkg-query -S <exe>` / `rpm -qf` (cache; do not run per sample) |
| Desktop metadata | matching `.desktop` file (`Name`, `Comment`, `Icon`) |

`/proc/<pid>/smaps_rollup` is permission- and `hidepid`-sensitive; keep the existing
Unavailable-with-reason behaviour. Page-in counters are not exposed per process; do not map
`pageins` to something else.

### 5.4 UI

- Replace the fixed `PROCESS_COLUMNS` array (`crates/uninformer-ui/src/lib.rs:1444-1453`) with a
  column registry: `id`, label, width, alignment, default visibility, sortable (numeric vs text),
  platform availability, renderer (text/bytes/rate/duration/sparkline), aggregatable.
- Add the column chooser (checkbox list in registration order, grouped), persisted per user.
- Right-aligned numeric columns; monospace for PID/arch/hex; “—” plus tooltip for Unavailable,
  never 0 or an empty string. Preserve `FieldState` reasons into the cell tooltip.
- The Name column is the tree column (indent, expander, icon); it stays fixed-width by preference
  and cannot be hidden.
- SI parity choice: default sort **none** (current UI sorts CPU by default,
  `crates/uninformer-ui/src/lib.rs:1962`). If a default sort is desired for product reasons, say so
  in the column header state rather than silently diverging from SI.
- Aggregation: if “include child processes” is offered, aggregate CPU, I/O, private bytes,
  threads like SI (`PhpAggregateFieldIfNeeded`); document that peak/derived columns are not
  additive.

---

## 6. Recommended default visible set

Thirteen columns: SI's seven defaults plus six high-value identity/resource columns. This keeps
the SI look while making the macOS/Linux identity model legible. “Description” depends on the new
metadata field (section 5); until it is collected, either hide it by default or show “—” with a
tooltip.

| Order | SI # | Column | Recommended width (px) | SI width (px) |
|---:|---:|---|---:|---:|
| 1 | 0 | Name | 240 | 200 |
| 2 | 1 | PID | 62 | 50 |
| 3 | 2 | CPU | 58 | 45 |
| 4 | 4 | Private bytes | 84 | 70 |
| 5 | 12 | Working set | 84 | 70 |
| 6 | 3 | I/O total rate | 96 | 70 |
| 7 | 5 | User name | 140 | 140 |
| 8 | 6 | Description | 180 | 180 |
| 9 | 23 | Threads | 60 | 45 |
| 10 | 32 | Start time | 120 | 100 |
| 11 | 92 | Architecture | 88 | 70 |
| 12 | 93 | Parent PID | 64 | 50 |
| 13 | 106 | Services | 160 | 180 |

Widths sum to ≈ 1.5k px at 100% scale; they follow SI's proportions but widen the numeric columns
for multi-digit GB/s and percentage values. The tree Name column gets the remaining space.

Full chooser: every row of section 2 whose macOS or Linux cell is not `omit` (82 columns), plus
the Uninformer extras listed in section 4. The manifest below is the portable part in SI
registration order, with default visibility and per-platform availability.

---

## 7. Chooser manifest (portable columns, SI order)

`✓` = implementable with the APIs in sections 4–5; `—` = omit on that platform. `Def` = default
visible in the recommended set. Columns marked Wn in section 2 are absent entirely.

| SI # | Column | w | Def | macOS | Linux |
|---:|---|---:|:--:|:--:|:--:|
| 0 | Name | 200 | Y | ✓ | ✓ |
| 1 | PID | 50 | Y | ✓ | ✓ |
| 2 | CPU | 45 | Y | ✓ | ✓ |
| 3 | I/O total rate | 70 | Y | ✓ | ✓ |
| 4 | Private bytes | 70 | Y | ✓ | ✓ |
| 5 | User name | 140 | Y | ✓ | ✓ |
| 6 | Description | 180 | Y | ✓ | ✓ |
| 7 | Company name | 180 | — | ✓ | ✓ |
| 8 | Version | 100 | — | ✓ | ✓ |
| 9 | File name | 180 | — | ✓ | ✓ |
| 10 | Command line | 180 | — | ✓ | ✓ |
| 11 | Peak private bytes | 70 | — | — | ✓ |
| 12 | Working set | 70 | — | ✓ | ✓ |
| 13 | Peak working set | 70 | — | — | ✓ |
| 14 | Private WS | 70 | — | ✓ | ✓ |
| 15 | Shared WS | 70 | — | — | ✓ |
| 17 | Virtual size | 70 | — | ✓ | ✓ |
| 18 | Peak virtual size | 70 | — | — | ✓ |
| 19 | Page faults | 70 | — | ✓ | ✓ |
| 20 | Session ID | 45 | — | ✓ | ✓ |
| 21 | Priority class | 100 | — | ✓ | ✓ |
| 22 | Base priority | 45 | — | ✓ | ✓ |
| 23 | Threads | 45 | — | ✓ | ✓ |
| 24 | Handles | 45 | — | ✓ | ✓ |
| 27 | I/O read+other rate | 70 | — | ✓ | ✓ |
| 28 | I/O write rate | 70 | — | ✓ | ✓ |
| 29 | Integrity | 100 | — | ✓ | ✓ |
| 30 | I/O priority | 70 | — | — | ✓ |
| 32 | Start time | 100 | — | ✓ | ✓ |
| 33 | Total CPU time | 90 | — | ✓ | ✓ |
| 34 | Kernel CPU time | 90 | — | ✓ | ✓ |
| 35 | User CPU time | 90 | — | ✓ | ✓ |
| 36 | Verification status | 70 | — | ✓ | — |
| 37 | Verified signer | 100 | — | ✓ | — |
| 38 | ASLR | 50 | — | ✓ | ✓ |
| 39 | Relative start time | 180 | — | ✓ | ✓ |
| 40 | Bits | 50 | — | ✓ | ✓ |
| 41 | Elevation | 60 | — | ✓ | ✓ |
| 44 | Cycles | 110 | — | ✓ | ✓ |
| 45 | Cycles delta | 90 | — | ✓ | — |
| 46 | CPU history | 100 | — | ✓ | ✓ |
| 47 | Private bytes history | 100 | — | ✓ | ✓ |
| 48 | I/O history | 100 | — | ✓ | ✓ |
| 49 | DEP | 100 | — | — | ✓ |
| 50 | Virtualized | 80 | — | — | ✓ |
| 51 | Context switches | 100 | — | — | ✓ |
| 52 | Context switches delta | 80 | — | — | ✓ |
| 53 | Page faults delta | 70 | — | ✓ | ✓ |
| 54 | I/O reads | 70 | — | — | ✓ |
| 55 | I/O writes | 70 | — | ✓ | ✓ |
| 56 | I/O other | 70 | — | — | ✓ |
| 57 | I/O read bytes | 70 | — | ✓ | ✓ |
| 58 | I/O write bytes | 70 | — | ✓ | ✓ |
| 59 | I/O other bytes | 70 | — | — | ✓ |
| 108 | I/O total bytes | 70 | — | ✓ | ✓ |
| 60 | I/O reads delta | 70 | — | ✓ | ✓ |
| 61 | I/O writes delta | 70 | — | ✓ | ✓ |
| 62 | I/O other delta | 70 | — | ✓ | ✓ |
| 70 | Private bytes delta | 70 | — | ✓ | ✓ |
| 72 | Package name | 160 | — | ✓ | ✓ |
| 73 | App ID | 160 | — | ✓ | ✓ |
| 76 | Time stamp | 140 | — | ✓ | ✓ |
| 77 | File modified time | 140 | — | ✓ | ✓ |
| 78 | File size | 70 | — | ✓ | ✓ |
| 79 | Subprocesses | 70 | — | ✓ | ✓ |
| 80 | Job Object ID | 50 | — | — | ✓ |
| 81 | Protection | 105 | — | ✓ | ✓ |
| 84 | PID (Hex) | 50 | — | ✓ | ✓ |
| 85 | CPU (relative) | 45 | — | ✓ | — |
| 86 | CET | 45 | — | — | ✓ |
| 87 | Image coherency | 70 | — | ✓ | — |
| 90 | Timeline | 100 | — | ✓ | ✓ |
| 91 | Power throttling | 70 | — | — | ✓ |
| 92 | Architecture | 70 | — | ✓ | ✓ |
| 93 | Parent PID | 50 | — | ✓ | ✓ |
| 97 | CPU (average) | 50 | — | ✓ | ✓ |
| 98 | CPU (kernel) | 50 | — | ✓ | ✓ |
| 99 | CPU (user) | 50 | — | ✓ | ✓ |
| 105 | Mitigation policies | 180 | — | ✓ | ✓ |
| 106 | Services | 180 | — | ✓ | ✓ |
| 107 | Short user name | 140 | — | ✓ | ✓ |
| 109 | Current directory | 180 | — | ✓ | ✓ |

Suggested chooser groups (labels are UI-only):

| Group | Columns |
|---|---|
| Core | Name, PID, Parent PID, User name, Session, Service/unit |
| CPU & time | CPU, Threads, Start time, Total/Kernel/User CPU time, CPU (user/kernel/average), Context switches, Cycles |
| Memory | Private bytes, Working set, Peak working set, Virtual size, Peak virtual size, Private WS, Shared WS |
| I/O | I/O total rate, read/write rate, read/write bytes, total bytes, read/write ops, I/O history |
| Image | Description, Company, Version, File name, Command line, Architecture, Bits, File size, Modified time, Build id |
| Security | Verification status, Signer, ASLR/PIE, Elevation, Integrity/protection, Mitigations, Image coherency |
| Platform | Current directory, Package name, App ID, Virtualized/container, Job/cgroup |
| History | CPU history, Private bytes history, I/O history, Timeline |

---

## 8. Implementation notes and traps

1. **Do not multiply by 100 twice.** SI's CPU column is already a percentage; the model stores
   percent of one core. Normalise once at the presentation boundary.
2. **`memory_bytes` ambiguity.** On macOS it is `phys_footprint`, on Linux it is RSS. SI has two
   columns with different meanings. Add `resident_bytes`, keep `memory_bytes` for the footprint/
   private analogue, and label both.
3. **FDs ≠ handles.** Rename the visible label to “FDs” on POSIX. Sorting still works.
4. **Byte rates.** SI computes rate = delta / elapsed sample time (`proctree.c:3515-3537`); the
   model already carries `_bps` fields. Do not recompute from cumulative bytes in the renderer.
5. **No fake peaks.** If `VmHWM`/peak commit is unavailable, the column is Unavailable; do not use
   current RSS as “peak”.
6. **I/O “other”.** Neither macOS nor Linux exposes a clean third class. Keep it omitted on macOS;
   Linux `cancelled_write_bytes` is partial and must be labelled as such (or omitted).
7. **History requires per-process ring buffers.** `HistoryData` is system-wide only
   (`crates/uninformer-model/src/lib.rs:294-306`); per-process sparklines need a bounded ring in
   the UI/table layer, sampled at the same cadence as the table.
8. **Sorting.** Numeric columns must sort by value, not formatted text (“1.2 GB” vs “900 MB”).
   Missing values sort last regardless of direction.
9. **Column widths are pixels.** gpui uses logical px; SI's widths were tuned at 96 DPI. Use the
   recommended widths, let Name flex, and persist user resizes.
10. **Column order.** Use the section 2 add-line order for the chooser, not numeric id order.
11. **Availability.** A column that exists only on one platform is hidden, with a disabled
    explanatory row in the chooser: “Not available on macOS: no per-process context-switch counter”.
12. **Verification.** Never render `SignatureInfo.signed` as “Verified”. It means a signature is
    present; add a verdict field before the column claims verification.

---

## 9. Verification performed

- Column ids, labels, widths, visibility and registration order extracted mechanically from
  `SystemInformer/include/proctree.h:21-136` and `SystemInformer/proctree.c:124-241`;
  `TreeNewGetCellText` case lines extracted from the same file.
- Default visibility and sort defaults checked in `SystemInformer/settings.c:265-266`.
- macOS APIs checked against `libproc.h`/`sys/proc_info.h` (`PROC_PIDTASKINFO`,
  `PROC_PIDTBSDINFO`, `PROC_PIDLISTFDS`, `PROC_PIDVNODEPATHINFO`, `RUSAGE_INFO_V6`) and the
  existing collector in `crates/uninformer-platform-macos/src/lib.rs`.
- Linux fields checked against the existing parser/collector
  (`crates/uninformer-platform-linux/src/parsers.rs`, `linux.rs:260-345`) and procfs semantics.
- Model fields re-read from `crates/uninformer-model/src/lib.rs` after the in-progress extension;
  statuses in section 4 reflect that snapshot.
