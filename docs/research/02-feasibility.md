# 02 — Feasibility, privilege model, and fallback behaviour

Date: 2026-11-30
Targets: macOS 27.3 arm64 (primary; host `Mac17,5`, 6 cores, 8 GB, Metal 4) and Linux (x86_64/aarch64, systemd-based desktop).
Companion documents: `01-systeminformer.md` (feature matrix), `03-architecture.md` (crate/API plan), `04-platform-recon.md` (verified gpui/tray/native probes), `05-reference-tools.md` (comparative UX/data-source study).

This document is deliberately concrete: every privileged feature names the syscall/framework, why it needs privilege, the helper operation, and what the user sees when privilege is absent. Nothing is deferred; a red verdict means the platform has no equivalent, with the reason stated.

---

## 1. Verdict summary

| Verdict | Representative areas |
|---|---|
| 🟢 Green (user-level, in-process) | Process enumeration/tree, most process columns for own user, system CPU/memory/VM, interfaces/routes/DNS, connection tables (system-wide), disk counters, GPU utilization (IOKit), battery, hardware tree (read), users, search/filter/highlighting, mini info, toolbar/status graphs, notifications, notes, online checks, updates (user install), agent/MCP, code-signature inspection, file→process search (`proc_listpidspath`), kext list (`KextManagerCopyLoadedKextInfo`), launchd user/gui listing (`launch_msg`), user-domain service actions |
| 🟡 Yellow (helper/entitlement/TCC/private API with fallback) | Other users' detailed process data, task ports, threads/modules/memory/handles/Mach ports, kill/priority/I/O-priority of other users, process dump, event monitor (ES), BPF/PKTAP capture, per-process network (NetworkStatistics private; helper fallback), SMART, SMC fan write, GPU power/private channels, device bind/unbind, launchd system-domain control, kext load/unload, window titles (TCC), accessibility actions, run-as, system-wide install/update, Linux eBPF/perf/raw sockets/cgroup/module ops |
| 🔴 Red (no platform equivalent) | .NET/CLR-specific inspection (SI `DotNetTools` uses Windows CLR/ETW APIs), and Windows-only subsystems (token privilege editing, job objects as such, GDI/USER handles, WOW64/VDM/WSL/Hyper-V/AppContainer, NT object manager/registry). Nearest substitutes are listed and are implemented instead. |

Nothing is marked “later” or “v2”. The helper is optional at runtime: every yellow feature has either a user-level path (with less data) or a clean, explicit unavailable state. No feature silently returns zeros.

---

## 2. Per-platform verdict table

The detailed evidence and SI paths are in `01-systeminformer.md` §6. This table is the decision view: what ships, on which platform, with which privilege.

### 2.1 macOS

| Capability | Verdict | Privilege / API | Why / limitation | User-level fallback |
|---|---|---|---|---|
| Process list, identity, parentage, state, start time | 🟢 | `proc_listpids`, `proc_pidinfo(PROC_PIDTBSDINFO/PROC_PIDT_SHORTBSDINFO)`, `sysctl KERN_PROC_ALL` | none | — |
| Process name, path, uid/gid | 🟢 | `proc_name`, `proc_pidpath`, `PROC_PIDTBSDINFO` | Other users' full path may be denied; short BSD info is exempt | show name/uid/ppid, mark path unavailable |
| Command line / environment | 🟡 | `sysctl KERN_PROCARGS2`; helper for other users | same-user kernel policy; env of others gated | own args/env; others show lock |
| CPU time, memory, disk I/O per process | 🟡 | `proc_pid_rusage(RUSAGE_INFO_V6)`, `PROC_PIDTASKINFO`; helper for other users | same-user policy; task ports not needed | own processes + system totals; others show lock in per-process columns |
| Threads, stacks, start addresses | 🟡 | `task_for_pid` + `task_threads`/`thread_info`/`thread_get_state` | root/debugger entitlement; SIP blocks Apple platform binaries | own threads via `mach_thread_self`; system thread counts |
| Modules/libraries | 🟡 | `task_info(TASK_DYLD_INFO)` + remote dyld info; own `_dyld_*` | task port; SIP | own images; other rows lock |
| Memory regions/read/write/protect | 🟡 | `mach_vm_region_recurse`, `mach_vm_read_overwrite`, `mach_vm_write`, `mach_vm_protect` | task port; SIP-protected binaries cannot be read even as root | own process memory |
| Handles (FDs) | 🟡 | `PROC_PIDLISTFDS` + `proc_pidfdinfo` | same-user; root for others | own FDs; open-file search via `proc_listpidspath` |
| Mach ports | 🟡 | `mach_port_space_info` via task port | task port/root | own ports |
| Credentials/entitlements page | 🟢 read | `PROC_PIDTBSDINFO`, `SecTaskCopyValueForEntitlement` | editing POSIX credentials needs root | read-only |
| Services (launchd) list | 🟡 | `launch_msg(LAUNCH_KEY_GETJOBS/GETJOB)` + plist parsing; helper for the system domain | verified: 560 jobs returned unprivileged on macOS 27.3 (GUI domain); system daemons require root/helper; header deprecated but no replacement (`launch.h`) | user/gui jobs listed; system-domain rows appear after helper install |
| Services control | 🟡 | `launch_msg(STARTJOB/STOPJOB/SUBMITJOB/REMOVEJOB)` | system domain requires root; user domain does not | user-domain start/stop; system actions disabled with reason |
| Kext listing | 🟢 | `KextManagerCopyLoadedKextInfo` + IOKit registry | read unprivileged | — |
| Kext load/unload | 🟡 | `KextManagerLoadKextWithIdentifier`/`Unload` | root; third-party kexts on Apple Silicon require reduced boot security + SIP disabled; Apple kexts blocked | list only |
| Drivers/devices | 🟢 read | IOKit registry (`IOServiceGetMatchingServices`, `IORegistryEntryCreateCFProperties`) | per-device enable/disable has no supported macOS API | properties/state read-only; action explains why |
| Network connections | 🟢 | `sysctl net.inet.tcp.pcblist_n`/`udp.pcblist_n`; `NetworkStatistics` (private) for rich flow metadata | pcblist is public; NetworkStatistics is private but in-process and is what `nettop` uses | pcblist + fd scan |
| Per-process network rates | 🟡 | `NetworkStatistics` cumulative byte keys; fallback helper `PROC_PIDFDSOCKETINFO` + counters | private framework may change; no public per-PID byte API | flow counts; rates only for flows with counters |
| Interface/route/ARP/DNS | 🟢 | `getifaddrs`, `NET_RT_IFLIST2`, `NET_RT_DUMP`, `NET_RT_FLAGS`, SystemConfiguration | SSID needs Location TCC | SSID omitted without permission |
| Packet capture / DPI | 🟡 | `/dev/bpf*`, `pcap 2.5`, PKTAP; helper | `/dev/bpf*` root/wheel by default; no TCC | live connection table without payloads |
| Ping/traceroute/whois | 🟡 | ICMP datagram socket; raw socket/PKTAP helper; TCP/43; hickory DNS | raw ICMP/traceroute needs root; datagram ICMP may be allowed | TCP-connect latency probe; whois/DNS always |
| Disk/volume list, capacity | 🟢 | `getfsstat`/`statfs`, DiskArbitration, IOKit | mount/eject needs authorization | read-only; eject via helper |
| Disk I/O counters | 🟢 | IOKit `IOBlockStorageDriver` `Statistics` | none | — |
| SMART/NVMe health | 🟡 | `IONVMeSMARTInterface`, `IOATASMARTInterface` via IOKit user client; helper | root; internal Apple SSD often does not expose it; USB bridges vary | show disk counters; `Unavailable(DeviceNotSupported)` with reason |
| GPU utilization/memory | 🟢 | IOKit `IOAccelerator` `PerformanceStatistics`, Metal | none | — |
| GPU power/temp/per-process | 🟡 | IOReport (private), SMC/IOHID (private), `AGCInfo.fLastSubmissionPID` | private APIs; no public per-process VRAM | whatever keys exist; mark missing |
| Sensors/fans | 🟡 | AppleSMC user client where present; IOHID thermal services; IOReport; fan write helper | **this host has no AppleSMC service**; Apple Silicon support is hardware-specific; fan write root | show only measured sensors; otherwise `Unavailable(NoSensors)` |
| Battery/power | 🟢 | IOKit `AppleSmartBattery`, IOPowerSources, SMC power keys where present | none | — |
| Hardware/firmware/ACPI/TPM | 🟡 | IOKit `IODeviceTree`/`IOPlatformExpertDevice`; ACPI tables need root/private; Secure Enclave has no TPM | no public ACPI table API | model/serial/firmware read-only; ACPI/TPM marked not applicable |
| Windows/window explorer | 🟡 | `CGWindowListCopyWindowInfo`; Accessibility (`AXUIElement*`); Screen Recording TCC for titles/images; Accessibility TCC for actions | TCC grants required for names/actions | window owner/bounds/layer; titles redacted; actions disabled |
| Users/sessions | 🟡 | `getpwent`, `getutxent`, audit sessions; helper for other tasks' ASID | audit token of another task needs task port | current user + utmp sessions |
| Code signature | 🟢 | `SecStaticCode*`, `SecCodeCopySigningInformation`, `SecTaskCopyValueForEntitlement` | none | — |
| Event monitor | 🟡 | EndpointSecurity `es_new_client`/`es_subscribe` (restricted entitlement + root); fallback `kqueue(EVFILT_PROC)` + polling | Apple must grant `com.apple.developer.endpoint-security.client`; without it ES returns `ES_NEW_CLIENT_RESULT_ERR_NOT_ENTITLED` | 1 Hz diff + kqueue for same-user; no file/exec payload metadata |
| Process dump | 🟡 | task port + `mach_vm_read_overwrite` + thread states | SIP blocks Apple binaries; helper | own-process dump |
| Tray icon graph/text | 🟢 | `tray-icon 0.27` → NSStatusItem; `tiny-skia` raster | none | — |
| Notifications | 🟢 | `UNUserNotificationCenter` | app must be bundled/signed for stable identity | in-app toast |
| Run as / admin | 🟡 | helper `posix_spawn` with uid/gid; `AuthorizationCreate` | root for other users/system commands | own-user launch only |
| Online checks/updater | 🟢/🟡 | HTTPS + code-signature verification; helper for `/Applications` install | system install needs root | user-writable install updates itself |
| .NET/CLR tools | 🔴 | Windows CLR APIs only | no equivalent; see §7 | none claimed |
| Windows-only subsystems | 🔴 | — | no macOS equivalent; see §7 | nearest columns (arch, fds, cgroups) |

### 2.2 Linux

| Capability | Verdict | Privilege / API | Why / limitation | User-level fallback |
|---|---|---|---|---|
| Process list/tree/columns | 🟢 | `procfs 0.18`, `/proc/<pid>/{stat,status,statm,io,cmdline,environ,maps,fd}`, `pidfd_open` | `hidepid=2` hides other users; `/proc/<pid>/io` may be restricted | own + visible processes; hidden count shown |
| Threads/stacks | 🟢 | `/proc/<pid>/task/*`, `schedstat`, `wchan`, `syscall`; in-process DWARF unwinder | ptrace needed for some stacks; `perf_event_open` for cycles | `/proc` values; stacks where permitted |
| Modules/libraries | 🟢 | `/proc/<pid>/maps`, ELF parsing | none | — |
| Memory regions/read/write | 🟡 | `/proc/<pid>/maps`, `process_vm_readv/writev`, `ptrace` | ptrace_scope/Yama; root for other users | own process; read-only maps |
| Handles (FDs) | 🟢 | `/proc/<pid>/fd`, `fdinfo`, readlink/stat | other users need root/hidepid off | own + visible |
| Credentials/capabilities | 🟢 read | `/proc/<pid>/status` (Uid/Gid/CapEff/CapPrm/NoNewPrivs), `loginuid` | editing needs root/setuid | read-only |
| Services | 🟢 list / 🟡 control | systemd D-Bus (`zbus 6.5`), journal via `sd-journal` | start/stop/enable via polkit; OpenRC has no IPC (see §7) | read-only listing without polkit |
| Kernel modules | 🟡 | `/proc/modules`, `/sys/module`; `finit_module`/`delete_module` | root/CAP_SYS_MODULE | list only |
| Network connections | 🟢 | `NETLINK_SOCK_DIAG` (`inet_diag`, `unix_diag`) | other users' socket→PID mapping may need root; netns scoping | own netns/visible |
| Per-process network bytes | 🟡 | eBPF (`aya`) socket maps; fallback inode scan | CAP_BPF/CAP_PERFMON or root; `unprivileged_bpf_disabled` | connection counts, no byte rates |
| Interfaces/routes/neighbors | 🟢 | rtnetlink, ethtool ioctls, sysfs | none | — |
| Packet capture/DPI | 🟡 | `AF_PACKET` + TPACKET_V3, eBPF socket filter | root/CAP_NET_RAW | connection table only |
| Ping/traceroute | 🟡 | ICMP datagram socket (ping_group_range), UDP TTL traceroute | raw sockets need root/CAP_NET_RAW | TCP-connect latency |
| Disk/volume list | 🟢 | `/proc/mounts`, `statvfs`, `/sys/class/block`, udev | mount/unmount root | read-only |
| Disk I/O | 🟢 | `/proc/diskstats`, `/sys/block/*/stat` | none | — |
| SMART/NVMe | 🟡 | `NVME_IOCTL_ADMIN_CMD`, `SG_IO` ATA | root/CAP_SYS_RAWIO | counters + health if exposed |
| GPU | 🟢 | `/sys/class/drm`, hwmon, fdinfo; NVML for NVIDIA | NVIDIA needs driver; per-process only where fdinfo exposes | device totals |
| Sensors/fans | 🟢 | `/sys/class/hwmon`, `/sys/class/thermal` | none for reads; fan write may need root | — |
| Battery/power | 🟢 | `/sys/class/power_supply`, RAPL | none | — |
| Devices/hardware | 🟢 read / 🟡 actions | sysfs, udev; bind/unbind sysfs | bind/unbind and module ops need root | read-only |
| Windows | 🟡 | X11 `x11rb`; Wayland `ext-foreign-toplevel-list-v1` where supported | Wayland compositors may not expose global windows (GNOME); X11 full | list only where protocol exists |
| Users/sessions | 🟢 | `getpwent`, `getutxent`, logind D-Bus | none | — |
| Event monitor | 🟡 | eBPF tracepoints; netlink proc connector; pidfd/poll | CAP_BPF/root | polling diff |
| Tray | 🟡 | `ksni 0.3.8` StatusNotifierItem over D-Bus | requires an SNI host; GNOME needs AppIndicator extension | no tray item; status page explains; window remains fully functional |
| Notifications | 🟢 | `org.freedesktop.Notifications` | none | in-app toast |
| Run as/admin | 🟡 | helper `posix_spawn` + setresuid/setresgid; polkit | root for other users | own-user launch |
| Updater | 🟡 | signed HTTP; helper for system package | root for `/usr` install | user-local install |
| .NET/CLR tools | 🔴 | Windows CLR APIs only | no equivalent; see §7 | none claimed |

---

## 3. Privileged helper design (macOS)

### 3.1 Shape

- **One binary.** The installed bundle contains `Contents/MacOS/uninformer`. The LaunchDaemon plist runs that same executable with `--helper`; there is no second daemon binary to sign, version or drift.
- **LaunchDaemon**, registered with `SMAppService.daemon(plistName: "io.uninformer.helper.plist")` (macOS 13+). Runs as root. Plist lives in `Contents/Library/LaunchDaemons/io.uninformer.helper.plist`.
- **Mach XPC service**, not a filesystem socket. launchd owns the endpoint; there are no socket file permissions to get wrong. The helper starts on demand and exits after an idle timeout (default 300 s) when no UI is connected, unless a capture/event subscription is active.
- **Peer authentication is enforced by XPC itself**: on the listener, call `xpc_connection_set_peer_code_signing_requirement(listener, requirement)` (macOS 12+). A request from any other signing identity is dropped by libxpc before it reaches application code. Requirement string is built at build time from the team ID:
  `anchor apple generic and identifier "io.uninformer.app" and certificate leaf[subject.OU] = "<TEAMID>"`.
  The helper additionally checks `xpc_connection_get_pid`/`get_euid` for audit logging and rejects root-owned peers.
- **No generic escape hatch.** The protocol has a closed enum of operations. There is no `run command`, `read arbitrary file`, `open path`, or raw `syscall` request. Every argument is typed and bounded.

### 3.2 Files and keys

```
Unix Informer.app/
  Contents/
    MacOS/uninformer                      # GUI when launched normally, helper with --helper
    Library/LaunchDaemons/
      io.uninformer.helper.plist          # Label, BundleProgram, ProgramArguments, MachServices, KeepAlive
    Resources/...
    Info.plist
    _CodeSignature/...
```

`io.uninformer.helper.plist` (essential keys):

```xml
<key>Label</key>                 <string>io.uninformer.helper</string>
<key>BundleProgram</key>         <string>Contents/MacOS/uninformer</string>
<key>ProgramArguments</key>      <array><string>--helper</string></array>
<key>MachServices</key>          <dict><key>io.uninformer.helper</key><true/></dict>
<key>RunAtLoad</key>             <false/>
<key>KeepAlive</key>             <dict><key>SuccessfulExit</key><false/></dict>
<key>ProcessType</key>           <string>Interactive</string>
<key>StandardErrorPath</key>     <string>/var/log/uninformer/helper.err</string>
```

Installation flow (the app must live in `/Applications` or another SMAppService-approved location; `SMJobBless` is not used on macOS 13+):

1. UI calls `SMAppService.daemon(plistName:).register()`.
2. If status is `.requiresApproval`, the UI shows a blocking explanation and a button that calls `SMAppService.openSystemSettingsLoginItems()`; it polls `status` and the helper `Caps` op.
3. If `.enabled`, the UI connects to `io.uninformer.helper` with `xpc_connection_create_mach_service`, performs `Hello`/`Caps`.
4. Uninstall calls `unregister()` and removes local helper state; it never leaves a running root process behind.

### 3.3 XPC implementation notes (Rust)

- `uninformer-ipc/src/xpc.rs` declares the small libxpc surface used: `xpc_connection_create_mach_service`, `xpc_connection_set_event_handler`, `xpc_connection_resume`, `xpc_connection_send_message_with_reply`, `xpc_connection_send_message`, `xpc_connection_get_pid`, `xpc_connection_get_euid`, `xpc_connection_set_peer_code_signing_requirement`, `xpc_dictionary_create`, `xpc_dictionary_set_data`, `xpc_dictionary_get_data`, `xpc_dictionary_create_reply`, `xpc_release`.
- Blocks are created with `block2::RcBlock`; the listener/reply queue is `dispatch2::DispatchQueue::main()` (or a dedicated serial queue for decoding, with all privileged work on worker threads).
- Wire body is a `postcard`-encoded `ipc::Message` in one `xpc_dictionary` data value, versioned by `PROTOCOL_VERSION`. Max body 16 MiB; larger results are streamed as `Chunk` messages with sequence numbers and backpressure.
- The helper verifies at startup that it is running as root, that its own code signature matches the pinned designated requirement, and that it was launched by launchd (parent PID 1); otherwise it exits.

### 3.4 Protocol

```rust
enum Message {
    Hello { protocol: u16, nonce: [u8; 16], client: ClientInfo },
    Welcome { protocol: u16, helper_version: Version, caps: CapabilitySet },
    Request { id: RequestId, op: Op, deadline_ms: u32 },
    Response { id: RequestId, result: Result<Payload, HelperError> },
    Chunk { id: RequestId, seq: u32, data: Vec<u8>, last: bool },
    Cancel { id: RequestId },
    Event { subscription: u64, event: EventPayload },
    Ping, Pong,
}
```

`CapabilitySet` is a bitset plus per-capability `Availability { Available, RequiresApproval, NotEntitled, Unsupported(reason), DisabledByUser }`. The UI stores it and renders lock states directly from it; it never probes by attempting a dangerous operation.

Representative `Op` variants (all typed):

```rust
enum Op {
    TaskPort { pid: i32 },
    ProcRusage { pid: i32 },                  // other users' CPU/memory/disk I/O counters
    ProcArgs { pid: i32 },                    // argv/env/cwd via KERN_PROCARGS2 / PROC_PIDVNODEPATHINFO
    ProcFds { pid: i32 },                     // other users' FDs, sockets, pipes, kqueues
    ReadTaskMemory { pid: i32, address: u64, len: u32 },
    WriteTaskMemory { pid: i32, address: u64, bytes: Vec<u8> },
    ProtectTaskMemory { pid: i32, address: u64, len: u64, prot: u32 },
    SuspendThread { tid: u64 }, ResumeThread { tid: u64 },
    ThreadState { tid: u64 },
    TrimMemory { pid: i32 },
    DumpProcess { pid: i32 },                 // streamed chunks; the UI writes the file
    FirmwareInfo { kind: FirmwareKind },      // SMBIOS/ACPI/TPM, bounded typed data
    DeviceBind { bus: BusKind, address: String, driver: Option<String> }, // Linux bind/unbind
    Kill { pid: i32, signal: i32 },
    SetPriority { pid: i32, nice: i32 },
    SetIoPolicy { pid: i32, policy: IoPolicy },
    SetQos { pid: i32, qos: QosClass },
    SpawnAs { uid: u32, gid: u32, argv: Vec<String>, env: Vec<(String,String)>, cwd: Option<String> },
    SmcRead { key: [u8;4] }, SmcWrite { key: [u8;4], bytes: Vec<u8> },
    SmartRead { bsd_name: String },
    OpenCapture { filter: CaptureFilter, pktap: bool },
    CaptureChunk { capture: u64 }, CloseCapture { capture: u64 },
    SocketOwners { pids: Vec<i32> },
    AuditToken { pid: i32 },
    LaunchdControl { domain: LaunchdDomain, label: String, action: LaunchdAction },
    KextLoad { identifier: String }, KextUnload { identifier: String },
    DiskMount { bsd_name: String, path: Option<String> }, DiskUnmount { bsd_name: String, force: bool }, DiskEject { bsd_name: String },
    InstallUpdate { path: String, manifest: Vec<u8>, signature: Vec<u8> },
}
```

`EventPayload` covers EndpointSecurity notifications (process exec/fork/exit, file open/close, mount/unmount), capture metadata, and helper state changes.

### 3.5 Privileged operation catalogue (macOS)

| Operation | Mechanism | Why privileged | Fallback when unavailable |
|---|---|---|---|
| Task port for PID | `task_for_pid` | root + debugger entitlement; `taskgated` checks code signature; SIP blocks Apple platform binaries unless the user has disabled SIP/reduced security or Apple grants the entitlement | User-level `proc_pidinfo`/`rusage`; deep pages disabled with `SIPProtected`/`PermissionDenied`; the same op succeeds after a user-performed SIP/reduced-security change |
| Read/write/protect task memory | `mach_vm_read_overwrite`, `mach_vm_write`, `mach_vm_protect` | task port | own-process memory only |
| Threads/stacks/registers | `task_threads`, `thread_info`, `thread_get_state`, `thread_suspend/resume` | task port | own threads |
| Other users' rusage (CPU/memory/disk I/O) | `proc_pid_rusage`, `PROC_PIDTASKINFO` as root | same-user kernel policy otherwise | own-process rusage; other rows lock |
| Other users' argv/env/cwd | `sysctl KERN_PROCARGS2`, `PROC_PIDVNODEPATHINFO` | root for other users | own args/env/cwd |
| Other users' FDs/sockets/pipes | `PROC_PIDLISTFDS` + `PROC_PIDFDVNODEINFO`/`SOCKETINFO`/`PIPEINFO` | root for other users | own FDs; system-wide flow table via NetworkStatistics |
| Memory trim / empty working set | `madvise`/`mach_vm_behavior_set` on own; helper for other tasks | task port / root | own-process trim only |
| Process dump | `mach_vm_read_overwrite` + thread states, streamed | task port; SIP limits | own-process dump |
| Firmware/ACPI/TPM data | typed reads from `/sys/firmware/acpi/tables`, `/sys/class/tpm`, SMBIOS | root for ACPI tables; bounded typed response | show model/firmware/TPM presence without tables |
| Device bind/unbind | sysfs `driver/{bind,unbind}` writes | root | read-only device tree |
| Update install | atomic bundle/binary replacement, signature checked | root for system-owned install | user-writable install updates itself |
| Signals/kill other users | `kill`, `proc_terminate` | root for other users/root-owned | same-user kill |
| Priority/QoS/I-O policy | `setpriority`, `task_policy_set`, `thread_policy_set`, `setiopolicy_np` | root to raise above own/for others | lower own priority; read current values |
| Run as another user | `posix_spawn` with `POSIX_SPAWN_SETUID/SETGID` + `setgroups` | root | launch as self |
| SMC read/write | IOKit `AppleSMC` user client (`IOServiceOpen`, `IOConnectCallStructMethod`) | write (fans) needs root; some reads gated | show only readable keys; `RequiresHelper` for write |
| SMART | `IONVMeSMARTInterface::SMARTReadData`, `IOATASMARTInterface` | root; device-dependent | disk counters + `DeviceNotSupported` |
| Packet capture | `/dev/bpf*` ioctls (`BIOCSETIF`, `BIOCSRTIMEOUT`, `BIOCIMMEDIATE`), optional PKTAP (`pktap` device) | root/wheel by default | connection table |
| Socket owner for other users | `PROC_PIDLISTFDS` + `PROC_PIDFDSOCKETINFO` | root | NetworkStatistics/flow attribution |
| Audit token/session ID | task port + `audit_token_to_asid` | task port | current user's session |
| EndpointSecurity | `es_new_client`, `es_subscribe` | root + restricted entitlement | kqueue/polling |
| launchd system domain | `launch_msg` with system bootstrap | root | user domain only |
| Kext load/unload | `KextManagerLoadKextWithIdentifier`/`Unload` | root; reduced security on Apple Silicon for third-party kexts | list |
| Disk mount/unmount/eject | DiskArbitration `DADiskMount/Unmount/Eject` | root/authorization for system volumes | read-only volume information |
| Install/update in `/Applications` | atomic bundle replace | root if app is system-owned | user-owned install updates itself |

No operation exposes a path-based arbitrary read or a shell. `SpawnAs` is a typed argv vector (no shell), used only by the explicit “Run as…” UI; it is not reachable from the agent/MCP module without user approval.

### 3.6 Code signing, notarization, TCC, SIP

| Item | Decision |
|---|---|
| Signing | Developer ID Application for `uninformer` and the daemon (same binary); same Team ID; hardened runtime on. XPC peer requirement pins the app's signing identity. |
| Notarization | `notarytool submit --wait` + `stapler staple` at build/release time. Runtime never calls notarization tools. |
| App Sandbox | **Off.** System-wide monitoring and the helper model are incompatible with App Sandbox. Distribution is Developer ID direct, not the Mac App Store. |
| App entitlements | Hardened runtime baseline. No JIT or unsigned-executable-memory entitlement is needed (Metal/wgpu compile shaders through Metal APIs). `com.apple.security.network.client` is harmless but unnecessary outside the sandbox. |
| Helper entitlements | `com.apple.security.cs.debugger` for task ports when Apple permits it (does **not** bypass SIP for platform binaries). Optional restricted `com.apple.developer.endpoint-security.client` for ES; without Apple approval the helper reports `NotEntitled` and the polling fallback is used. |
| TCC (Accessibility) | Requested by the **app**, not the helper: `AXIsProcessTrustedWithOptions` + System Settings deep link. Used for window actions/UI hierarchy. |
| TCC (Screen Recording) | Requested by the app for window titles/images and the window-highlight overlay: `CGPreflightScreenCaptureAccess`/`CGRequestScreenCaptureAccess`. |
| TCC (Full Disk Access) | Only if the user browses protected files; core process/network/disk monitoring does not require it. The UI probes by attempting a known protected read and reports status; it never claims FDA when absent. |
| TCC (Location) | Only for Wi-Fi SSID via CoreWLAN on current macOS; without it SSID is omitted. |
| SIP | No CLI probe. The helper detects `task_for_pid` failure (`KERN_FAILURE`/`KERN_PROTECTION_FAILURE`) and reports `SIPProtected` for that process. The UI shows a lock and a one-line explanation; it does not claim to know global SIP state. **SIP-disabled / reduced-security systems are supported**: the same helper op works, and the UI stops showing the lock after a successful explicit probe. The app never asks the user to disable SIP as a condition of installation; it documents the trade-off when the user chooses it. |
| Kexts | The design never requires a kext. Kext load/unload is a user action that reports `RequiresReducedSecurity` on Apple Silicon when boot security does not allow it. |
| Hardened runtime of the app | Yes. The helper is a separate root process; the GUI remains hardened and unprivileged. |

### 3.7 Helper lifecycle and failure modes

- **Not installed**: `Caps` unavailable; UI shows “Limited mode” chip and a per-page “Install helper” action with a plain-language list of what improves. All green features remain fully live.
- **Requires approval**: `SMAppServiceStatusRequiresApproval`; UI explains the System Settings step and keeps polling; no silent retry loops.
- **Installed but not entitled** (ES): capability `NotEntitled`; event monitor uses polling/kqueue; notification copy says “Real-time file/exec events need Apple’s Endpoint Security entitlement”.
- **Helper crashed/stopped**: XPC connection invalidation handler flips capabilities to `Unavailable`; UI keeps last-known data marked stale and offers “Restart helper”. In-flight requests fail with `HelperUnavailable`, never hang.
- **Protocol mismatch**: `Welcome.protocol` mismatch → UI refuses to send ops and shows “Helper update required”; the app can still run user-level.
- **Timeout/cancel**: every request carries `deadline_ms`; helper cancels at a safe point; streaming ops support `Cancel`. Default UI deadlines: 2 s control, 10 s memory/dump, unlimited for capture until cancelled.
- **Audit**: helper writes `os_log` (subsystem `io.uninformer.helper`) and a 0600 JSONL file with timestamp, caller PID/uid/cdhash, op, argument hash, result and duration. No secrets, no file contents. Rotation 10 MiB × 5.
- **Rate limits**: 200 ops/s per connection, 4 concurrent heavy ops (memory dump, capture, SMART, ES), 16 MiB frame cap, 1 GiB total streaming per request unless the user confirms a larger dump.

---

## 4. Privileged helper design (Linux)

- **Same binary, `--helper`.** systemd unit `uninformer-helper.service` runs `/usr/bin/uninformer --helper` as root; socket unit `uninformer-helper.socket` owns `/run/uninformer/helper.sock` with `SocketMode=0660`, `SocketUser=root`, `SocketGroup=uninformer` (created by the package; the desktop user is added at install time by the package script). If the group is not available, use `SocketMode=0666` plus the peer verification below; the helper tolerates both.
- **IPC**: length-prefixed `postcard` frames over `UnixStream`; `SO_PEERCRED` gives pid/uid/gid. The helper resolves `/proc/<pid>/exe` and verifies it is the installed `uninformer` binary (root-owned, immutable) and matches the hash/version pinned in the helper build. This prevents an arbitrary local program from impersonating the app. Read-only ops are then allowed; mutating/destructive ops additionally run a polkit check for `io.uninformer.helper.control` with `AllowUserInteraction=1` via zbus (`org.freedesktop.PolicyKit1.Authority.CheckAuthorization`), so the desktop shows the standard authentication dialog.
- **Capabilities**: same `CapabilitySet`; Linux adds `CAP_BPF`, `CAP_PERFMON`, `CAP_NET_RAW`, `CAP_SYS_ADMIN`, `CAP_SYS_MODULE` availability as separate flags, with reasons when the container/sandbox lacks them.
- **Operations**: `task`-equivalent ops are `process_vm_readv/writev`, `ptrace` attach, `pidfd_send_signal`, `sched_setaffinity`, `setpriority`, `ioprio_set`, `sched_setscheduler`; `spawn_as` uses `posix_spawn` + `setresuid/setresgid`; SMART uses NVMe admin passthrough/`SG_IO`; capture uses `AF_PACKET`/TPACKET_V3; modules use `finit_module`/`delete_module`; device bind/unbind writes sysfs. **systemd service control is app-direct over D-Bus/polkit**, not a helper op, because the desktop’s polkit agent is the correct authentication UI; the helper is reserved for operations with no D-Bus/polkit interface (eBPF, raw capture, module/device writes, `spawn_as`, SMART).
- **No shell, no `Command`.** Even module load uses the `finit_module` syscall with a file descriptor, not `modprobe`.
- **Packaging**: `.deb`/`.rpm` install the unit, socket, polkit policy, and a `uninformer` group; AppImage/Flatpak cannot install a root helper without portal integration, so the app runs in limited mode there and says why (Flatpak sandbox blocks system-wide monitoring; that is a packaging limitation, not a missing feature).
- **Uninstall**: `systemctl disable --now uninformer-helper.socket uninformer-helper.service`, remove unit/socket/policy; the app detects missing helper and returns to limited mode.

---

## 5. What the user sees when privilege is unavailable

The data model never uses `0` for “unknown”. Every potentially gated value is:

```rust
enum FieldState<T> {
    Value(T),
    Loading,
    Unavailable(UnavailableReason),
}
enum UnavailableReason {
    RequiresHelper,
    HelperNotInstalled,
    HelperRequiresApproval,
    PermissionDenied,
    SipProtected,
    NotEntitled(&'static str),
    DeviceNotSupported,
    PrivateApiUnavailable,
    NotApplicable(&'static str),
    Stale { since: Instant },
}
```

Rendering rules:

| Surface | Behaviour |
|---|---|
| Table cell | `—` in muted color plus a small lock/info glyph; tooltip gives the reason and the fix (“Install the helper”, “Grant Accessibility”, “This device does not expose SMART”). Sorting places unavailable last; filtering can exclude them. |
| Column header | A lock badge if **all** visible rows are unavailable, with a header tooltip. |
| Chart | Series omitted, legend entry greyed with a reason; y-axis not rescaled to fake zero. If all series unavailable, the chart area shows an inline explanation, not an empty axis. |
| Property page | The page remains present but disabled with a lock and a one-sentence reason; the rest of the sheet works. No spinner that never ends. |
| Status bar | “Limited mode” chip; hover lists the top three missing capabilities and a link to the helper page. |
| Overview page | Cards show available metrics; unavailable cards are replaced by a capability card, not hidden silently. |
| Notifications | A one-time notification when a capability regresses (e.g. helper removed), never a repeating nag. |
| Actions | Disabled with reason; destructive actions are never emulated with weaker semantics. “Terminate” on another user's root process is disabled unless the helper can do it. |
| Tray | Tray always shows the metrics that are available; if a chosen metric becomes unavailable, the icon falls back to CPU and the menu marks the chosen mode with a reason. |

Capability probe order at startup (all cheap, no destructive attempts):

1. `sysctl`/libproc user-level reads (always).
2. App TCC status probes: `AXIsProcessTrusted`, `CGPreflightScreenCaptureAccess`, optional FDA probe.
3. Helper XPC `Hello`/`Caps`; if unavailable, all helper capabilities become `HelperNotInstalled`/`Unavailable`.
4. Per-device probes: `AppleSMC` service presence, `IOAccelerator` presence, NVMe SMART service presence, BPF device access; each result becomes a capability, never a hard failure.
5. Linux: `procfs` availability/hidepid, `sock_diag`, `perf_event_paranoid`, `unprivileged_bpf_disabled`, hwmon/DRM presence, SNI host presence.

The probe result is cached and re-evaluated on helper install/removal, TCC change notifications (`AXObserver`/`distributed notifications`), device hotplug, and a 60 s timer (cheap checks only).

---

## 6. No runtime CLI: enforcement

Hard rule: **no `std::process::Command`, no `popen`, no shell, no `exec` of monitoring tools** anywhere in the workspace. Data comes from syscalls, sysctl, libproc, Mach, IOKit, NetworkStatistics, D-Bus, netlink, procfs, sysfs, eBPF, or in-process crates wrapping those APIs.

Enforcement:

1. `clippy.toml`:
   ```toml
   disallowed-methods = [
     "std::process::Command::new",
     "std::process::Command::output",
     "std::process::Command::spawn",
     "std::process::Command::status",
   ]
   ```
   Every crate has `#![deny(clippy::disallowed_methods)]`.
2. `deny.toml` bans `libloading`, `dlopen2`, `shared_library` and any runtime loader crate. Built-in modules are registered statically; there is no DLL/so loading path.
3. `xtask lint-no-cli` scans source for `Command::`, `popen`, `posix_spawnp`, `execve(` outside the single reviewed `uninformer-helper/src/spawn.rs` module; that module only implements the explicit user-initiated “Run as…” / “Open” actions with `posix_spawn` and has no data-collection callers.
4. Integration tests run the app under a `PATH` containing only a canary shell that writes a file if invoked; the file must not exist after exercising every page. (This catches accidental CLI use even if lint is bypassed.)
5. Code review checklist: any new native data source must name the syscall/framework and the crate; “parse output of X” is rejected.

Crates that are accepted because they are in-process bindings (not CLI wrappers): `libproc`, `libc`, `mach2`, `io-kit-sys`/`objc2-io-kit`, `core-foundation`, `security-framework`, `system-configuration`, `objc2-*`, `plist`, `procfs`, `netlink-*`, `netlink-packet-sock-diag`, `rtnetlink`, `zbus`, `ksni`, `udev`, `nvml-wrapper`, `aya`, `perf-event2`, `pcap` (links libpcap; used only in the helper for BPF, never a CLI), `tray-icon` (macOS only; no GTK path), `gpui-kit`.

Rejected patterns seen in reference tools and not used:

- `syswatch`: `launchctl list`, `ioreg`, `pmset`, `system_profiler`, `nettop`, `lsof`, `ss`, `netstat` (`src/collect/command.rs`).
- `mission-center` macOS: `sw_vers`, `system_profiler`, `ioreg`, `diskutil`, `networksetup`, `netstat`, `launchctl`, `sfltool` (`third_party/magpie/platform-macos/src/*.rs`).
- `RustNet` macOS fallback: `/usr/sbin/lsof` (`crates/rustnet-host/src/macos/process.rs`).
- `btop`: does not shell out for macOS stats; it uses libproc/Mach/sysctl/IOHID/IOReport/AppleSMC (`src/osx/btop_collect.cpp`, `src/osx/smc.cpp`) — the correct model.

---

## 7. Red verdicts and limited areas (with reasons)

### 7.1 Genuinely impossible / no equivalent

| Item | Why red | Nearest implemented substitute |
|---|---|---|
| .NET/CLR assembly, counter, thread-stack and .NET process pages (SI `DotNetTools`, `clrsup.c`, `perfpage.c`, `counters.c`) | SI uses Windows CLR profiling/ICorDebug/ETW CLR rundown APIs. macOS/Linux .NET exposes EventPipe/diagnostics IPC, not the same inspection surface, and no cross-platform API can enumerate managed assemblies/thread stacks the way SI does. The feature is not a UI problem; the data source does not exist. | Optional read-only “Managed runtime” page when a .NET process exposes diagnostics IPC, clearly labeled as EventPipe-derived, not SI parity. Not counted as DotNetTools parity. |
| Token privilege editing (adjust privileges, impersonation, integrity level, UAC virtualization) (SI `tokprp.c`, `prpgtok.c`) | POSIX credentials/capabilities are not an NT token; there is no “enable SeDebugPrivilege” or integrity-level label to edit. Linux capabilities can be dropped/raised only by the process itself or a privileged parent; macOS has no capability set. | Read-only credentials/capabilities/entitlements page; helper can change uid/gid at spawn and raise scheduling/I-O priority. |
| Windows job objects (SI `prpgjob.c`) | No macOS equivalent; Linux cgroups v2 is similar in purpose but not the same object model. | Linux cgroup v2 view + limits (helper for writes); macOS resource limits/session/coalition information, read-only. |
| GDI/USER handle columns, window stations/desktops, session IDs as Windows understands them, WOW64/VDM/AppContainer/WSL/Hyper-V | Windows-only kernel/user subsystems. | FD/Mach-port counts, audit session, architecture, namespaces/cgroups, VM/container info where exposed. |
| NT object manager/registry browsing and object security editing (SI `findobj.c`, `objmgr.c`, `secedit.c`) | No NT object namespace or registry. | IOKit registry browser, plist/sysctl/sysfs browsers, launchd plist and systemd unit/drop-in viewers; writes are validated, typed operations only. |
| Kernel dump / live kernel dump (SI `kdump.c`) | macOS kernel memory is protected by SIP/KASLR and no public API exposes a kernel dump; Linux requires `/proc/kcore` root and is not a portable feature. | User-mode process snapshot (`P21`); kernel page shows only public statistics and loaded kexts/modules. |
| Page priority (SI page-priority menu/column) | macOS has no per-page priority; Linux has no equivalent page-priority process attribute. | I/O priority; memory pressure advice; drop the column on these platforms rather than a dead control. |
| Hard CPU affinity on macOS (SI affinity dialog) | XNU does not provide a process CPU mask; only advisory per-thread affinity tags. | “Affinity tags (advisory)” with `THREAD_AFFINITY_POLICY`; Linux real `sched_setaffinity`. |
| Device enable/disable/restart on macOS (HardwareDevices) | macOS has no supported per-device power/enable control; drivers own it. | Read device state/properties; bind/unbind on Linux via sysfs (helper). |
| OpenRC service control (Linux) | OpenRC is a shell-based init with no IPC/API; `rc-service` executes init scripts. The only way to start/stop is to execute shell scripts, which violates the no-CLI rule. | Full listing/status from `/run/openrc` + `/etc/init.d`; control is available only when the system uses systemd (D-Bus). This is a platform/init limitation, stated in the UI. |
| Global window enumeration on Wayland compositors without a foreign-toplevel protocol (e.g. GNOME) | The compositor does not expose other clients' windows; no client-side workaround exists. | X11 full support; Wayland KDE/wlroots via `ext-foreign-toplevel-list-v1`; otherwise page explains “compositor does not expose window list”. |
| SIP status query | No public sysctl/API; the only supported check is the `csrutil` CLI. | Infer per-process protection from `task_for_pid` failure; never claim global SIP state. |

### 7.2 Limited but implemented (not red)

| Area | Limitation | Implementation response |
|---|---|---|
| EndpointSecurity | Restricted entitlement; Apple approval; no ES on unentitled builds | Helper reports `NotEntitled`; event monitor falls back to kqueue + 1 Hz diff; UI labels the reduced fidelity. |
| Per-process GPU on macOS | No public per-process VRAM API; IOAccelerator fields vary by GPU/OS | Show per-device utilization/memory; per-process rows only when `AGCInfo`/`AppUsage` exposes a PID; unavailable otherwise. |
| Sensors on this host | No AppleSMC service (verified in `04-platform-recon.md`); Apple Silicon sensor coverage is model-specific | Capability probe; show only IOReport/IOHID values that exist; never synthesize temperature/fan values. |
| SMART on Apple internal SSD | `IONVMeSMARTInterface` may not be exposed by the internal device | Try the user client; if absent, `DeviceNotSupported`; still show disk I/O/health-neutral counters. |
| NetworkStatistics | Private framework, may change | Weak-link + runtime symbol check; public pcblist + libproc/helper fallback; both paths implemented. |
| launchd listing/control | `launch_msg` is deprecated (header says no replacement); system domain needs root | Use it (verified 560 jobs unprivileged); parse plists for detail; helper for system mutations; if the API disappears, plist inventory + PID matching remains, control reports unavailable. |
| Per-process network on Linux | True byte accounting needs eBPF/root | eBPF when permitted; otherwise connection counts and interface totals, with the UI marking rates unavailable rather than estimating. |
| Task ports / memory of Apple platform binaries | SIP + `taskgated` deny root by default | Per-process page shows `SipProtected`; all user-level data still available. The helper op is implemented and works if the user has disabled SIP/reduced security or Apple grants the entitlement; the UI never claims it will work otherwise. |

---

## 8. Security threat model (summary)

- **Trust boundary**: the GUI is unprivileged; the helper is root. The helper trusts only a peer satisfying the pinned code-signing requirement (macOS) or the installed executable hash + polkit (Linux).
- **No ambient authority in the protocol**: typed ops only; no path reads, no shell, no arbitrary memory write without an explicit task-port request and a user-confirmed UI action. `WriteTaskMemory` is only reachable from the memory editor, whose UI requires selecting a region and confirming.
- **Destructive actions** (kill other users, kext unload, disk eject, module unload, spawn-as-root, capture) require an explicit in-app confirmation naming the object; Linux additionally uses polkit.
- **Capture privacy**: BPF/PKTAP payload capture is opt-in per session, shows a persistent “capturing” indicator, caps buffer size, and saves nothing unless the user exports.
- **Online checks**: hash-only by default; file upload requires a per-file confirmation; no background upload; URLs and responses logged without credentials.
- **Update integrity**: Ed25519 signature over the manifest and payload; macOS additionally verifies code signature/notarization before replacement; rollback protection via monotonic version.
- **Agent/MCP**: binds loopback/stdio only; read-only tools by default; mutating tools require the same confirmation path and are disabled unless the user enables them in settings.
- **Audit**: helper logs every privileged op; the UI shows recent privileged actions in Options → Helper → Activity.
- **Fail closed**: unknown protocol version, failed peer validation, or failed signature check → helper refuses; the app continues in limited mode.
