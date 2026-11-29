# 06 — Native macOS Collector Probe

Date: 2026-11-30
Host: macOS 27.3 (26C5047e), Mac17,5, Apple A18 Pro, arm64, 8 GB
Prototype: `/tmp/mac-collectors` (standalone cargo bin; in-process only, no CLI shell-outs in collector code)
Build: `cargo build` clean (no warnings); `cargo run` exit 0; full output saved at `/tmp/mac-collectors-output.txt`.

This is a probe report for the code that will become `crates/uninformer-platform-macos`. The prototype is intentionally a flat set of modules, not the final crate.

---

## 1. Prototype layout and dependencies

```
/tmp/mac-collectors/
  Cargo.toml
  src/main.rs
  src/util.rs        CoreFoundation + IOKit helpers
  src/disk.rs        IOBlockStorageDriver / getmntinfo
  src/net.rs         NET_RT_IFLIST2 / getifaddrs
  src/sockets.rs     libproc per-PID TCP/UDP
  src/gpu.rs         IOAccelerator
  src/battery.rs     AppleSmartBattery
  src/launchd.rs     launch_msg + plist roots
  src/codesign.rs    SecStaticCode / SecCodeCopySigningInformation
  src/sensors.rs     IOReport / IOHID / SMC probe
  src/arch.rs        PROC_PIDARCHINFO / P_TRANSLATED / proc_translated
```

```toml
[dependencies]
libc = "0.2"
io-kit-sys = "0.5"
core-foundation = "0.10"
core-foundation-sys = "0.8"
libproc = "0.15"
smc = "0.2"
```

`security-framework` was not needed: its public API does not expose `SecCodeCopySigningInformation`, so the prototype declares the Security FFI directly and links `Security.framework`. `security-framework-sys` also lacks that symbol/constants in the installed version.

All collectors are ordinary functions returning `Result`; unsafe is confined to FFI shims and documented at each call. No `Command`, no subprocess, no `launchctl`, no `csrutil`, no `smartctl`, no `netstat`.

---

## 2. Exact run output

The values below are from the verified run; counters move between runs.

### Disk

```
## Disk
  IOBlockStorageDriver: read=15.7 TiB write=5.7 TiB ops_read=590853590 ops_write=120353923 errors=0
  matched IOBlockStorageDriver services: 1
  mounted filesystems: 12
    / [apfs] from=/dev/disk3s1s1 size=460.4 GiB free=69.1 GiB
    /dev [devfs] from=devfs size=215.5 KiB free=0 B
    /System/Volumes/VM [apfs] from=/dev/disk3s6 size=460.4 GiB free=69.3 GiB
    /System/Volumes/Preboot [apfs] from=/dev/disk3s2 size=460.4 GiB free=69.1 GiB
    /System/Volumes/Update [apfs] from=/dev/disk3s4 size=460.4 GiB free=69.3 GiB
    /System/Volumes/xarts [apfs] from=/dev/disk1s2 size=550.0 MiB free=526.6 MiB
    /System/Volumes/iSCPreboot [apfs] from=/dev/disk1s1 size=550.0 MiB free=526.6 MiB
    /System/Volumes/Hardware [apfs] from=/dev/disk1s3 size=550.0 MiB free=526.6 MiB
    /System/Volumes/Data [apfs] from=/dev/disk3s5 size=460.4 GiB free=69.1 GiB
    /System/Volumes/Data/home [autofs] from=map auto_home size=0 B free=0 B
    /nix [apfs] from=/dev/disk3s7 size=460.4 GiB free=69.1 GiB
    /Users/hexzii/Library/Developer/CoreDevice/DeviceFS [devicefs] from=devices -- file:///Users/hexzii/Library/Containers/com.apple.CoreDevice.CoreDeviceService/Data/ size=1.0 TiB free=1.0 TiB
```

### Network interfaces

```
## Network interfaces
  lo0: up=true loopback=true mtu=16384 rx_pkts=4676642 tx_pkts=4676642 rx_bytes=623839232 tx_bytes=623839232 rx_errs=0 tx_errs=0 drops=0
  gif0: up=false loopback=false mtu=1280 rx_pkts=0 tx_pkts=0 rx_bytes=0 tx_bytes=0 rx_errs=0 tx_errs=0 drops=0
  stf0: up=false loopback=false mtu=1280 rx_pkts=0 tx_pkts=0 rx_bytes=0 tx_bytes=0 rx_errs=0 tx_errs=0 drops=0
  ap1: up=true loopback=false mtu=1500 rx_pkts=0 tx_pkts=773 rx_bytes=0 tx_bytes=294912 rx_errs=0 tx_errs=0 drops=0
  en0: up=true loopback=false mtu=1500 rx_pkts=53860555 tx_pkts=41183650 rx_bytes=2885295104 tx_bytes=2060196864 rx_errs=0 tx_errs=0 drops=0
  awdl0: up=true loopback=false mtu=1500 rx_pkts=7102 tx_pkts=2051 rx_bytes=2277376 tx_bytes=634880 rx_errs=0 tx_errs=0 drops=0
  llw0: up=true loopback=false mtu=1500 rx_pkts=0 tx_pkts=0 rx_bytes=0 tx_bytes=0 rx_errs=0 tx_errs=0 drops=0
  utun0: up=true loopback=false mtu=1280 rx_pkts=0 tx_pkts=0 rx_bytes=0 tx_bytes=0 rx_errs=0 tx_errs=0 drops=0
  utun1: up=true loopback=false mtu=1500 rx_pkts=0 tx_pkts=1 rx_bytes=0 tx_bytes=0 rx_errs=0 tx_errs=0 drops=0
  utun2: up=true loopback=false mtu=1380 rx_pkts=0 tx_pkts=48 rx_bytes=0 tx_bytes=3072 rx_errs=0 tx_errs=0 drops=0
  utun3: up=true loopback=false mtu=2000 rx_pkts=0 tx_pkts=48 rx_bytes=0 tx_bytes=3072 rx_errs=0 tx_errs=0 drops=0
  utun4: up=true loopback=false mtu=1000 rx_pkts=0 tx_pkts=48 rx_bytes=0 tx_bytes=3072 rx_errs=0 tx_errs=0 drops=0
  addr lo0: 127.0.0.1 up=true loopback=true
  addr lo0: ::1 up=true loopback=true
  addr lo0: fe80::1 up=true loopback=true
  addr ap1: fe80::2864:68ff:fece:a34b up=true loopback=false
  addr en0: fe80::405:1db:ba65:6b2c up=true loopback=false
  addr en0: 192.168.1.10 up=true loopback=false
  addr awdl0: fe80::b85a:b4ff:fef9:4a3a up=true loopback=false
  addr llw0: fe80::b85a:b4ff:fef9:4a3a up=true loopback=false
  addr utun1: fe80::93:fddc:f250:6bc5 up=true loopback=false
  addr utun2: fe80::cb5a:2e97:31f5:9c59 up=true loopback=false
  addr utun3: fe80::526d:4d62:3d90:31d2 up=true loopback=false
  addr utun4: fe80::ce81:b1c:bd2c:69e up=true loopback=false
  addr utun5: 198.18.0.1 up=true loopback=false
  addr utun5: fe80::287c:f632:1220:c45 up=true loopback=false
  addr utun5: fdfe:dcba:9876::1 up=true loopback=false
  addresses: 15
```

### TCP/UDP sockets with PID attribution

```
## TCP/UDP sockets (libproc per-PID)
  pid=978 udp 0.0.0.0:0 -> 0.0.0.0:0
  pid=978 udp 0.0.0.0:0 -> 0.0.0.0:0
  pid=978 udp 0.0.0.0:0 -> 0.0.0.0:0
  pid=997 udp 0.0.0.0:0 -> 0.0.0.0:0
  pid=997 udp 0.0.0.0:49342 -> 0.0.0.0:0
  pid=1300 tcp 198.18.0.1:62772 -> 198.18.0.62:443 state=Established
  pid=964 tcp 0.0.0.0:7000 -> 0.0.0.0:0 state=Listen
  pid=964 tcp [::]:7000 -> [::]:0 state=Listen
  pid=964 tcp 0.0.0.0:5000 -> 0.0.0.0:0 state=Listen
  pid=964 tcp [::]:5000 -> [::]:0 state=Listen
  printed 10 sockets from 179 inspected PIDs
```

### GPU

```
## GPU (IOAccelerator)
  AGXAcceleratorG17P: device=23% renderer=23% tiler=6% in_use=428.0 MiB alloc=2.7 GiB
  matched IOAccelerator services: 1
```

### Battery

```
## Battery / power (AppleSmartBattery)
  charge=80% current=Some(80) max=Some(100) design=Some(9516) voltage_mv=Some(4148) amperage_ma=Some(0)
  temperature_raw=None cycles=Some(217) external=Some(true) charging=Some(false) fully_charged=Some(false) time_remaining_min=Some(65535)
  instantaneous_power=0.00 W (4148 mV * 0 mA)
```

### launchd

```
## launchd services (launch_msg)
  jobs returned: 563 (collected 563)
    application.app.msime.inputmethod.MetasequoiaIME.45865407.45865413
    application.com.apple.MediaRemoteUIService.1152921500312103917.1152921500312103922
    application.com.apple.chrono.WidgetRenderer-Activities.1152921500312113607.1152921500312113612
    application.com.apple.musicrecognition.mac.1152921500312104734.1152921500312104739
    application.com.cmuxterm.app.47575893.47575922
    application.com.cmuxterm.cua.47578426.47578432.543232DD-3A08-423A-BEF6-F95952CFEE4D
    application.com.cmuxterm.cua.47578426.47578432.ED6F325B-0B5E-4F27-9C18-BBAC4FCA35ED
    application.com.coteditor.CotEditor.43121155.43121161
    application.com.deeix.winc.50320496.50320655
    application.com.figma.agent.20964652.46986921
    ... 553 more
  /Library/LaunchDaemons: 6 plists
    io.github.clash-verge-rev.clash-verge-rev.service.plist
    io.macfuse.app.launchservice.daemon.plist
    org.nixos.darwin-store.plist
  /Library/LaunchAgents: 0 plists
  /System/Library/LaunchDaemons: 426 plists
    bootps.plist
    com.apple.AirPlayXPCHelper.plist
    com.apple.AppSSOAgent.login.plist
  /System/Library/LaunchAgents: 491 plists
    com.apple.AMPArtworkAgent.plist
    com.apple.AMPDeviceDiscoveryAgent.plist
    com.apple.AMPDevicesAgent.plist
  /Users/hexzii/Library/LaunchAgents: 3 plists
    com.jetbrains.toolbox.plist
    com.valvesoftware.steamclean.plist
    io.github.clash-verge-rev.clash-verge-rev.plist
  total plists in scanned roots: 926
```

### Code signature

```
## Code signature (SecStaticCode)
  pid 1 /sbin/launchd: validity_status=0 team=- identifier=com.apple.xpc.launchd cdhash=2257d67142fec286e4c91159811e6d15d921c153 signing_info_status=0
  pid 48127 /private/tmp/mac-collectors/target/debug/mac-collectors: validity_status=0 team=- identifier=mac_collectors cdhash=cd546e23a8b2eb931038aa2ede74724061ee1a0c signing_info_status=0
  path /bin/ls: validity_status=0 team=- identifier=com.apple.ls cdhash=932716c601e5ee104146772516d1b49a2afbd6a9 signing_info_status=0
  app /Applications/Bitwarden.app/Contents/MacOS/Bitwarden: validity_status=0 team=LTZ2PFU5D6 identifier=com.bitwarden.desktop cdhash=699663a227ca31433aa3a289e5e243635ccfb202 signing_info_status=0
```

### Sensors

```
## Sensors
  AppleSMC: present
    fans: SMC read failed: KeyNotFound(FourCharCode("FNum"))
    temperature sensors: SMC read failed: NotPrivileged
  IOReport:
    all channels: 7177
    groups: AFKEPDCPEXTEndpoint1, AFKEPDCPEXTEndpoint10, ...
    channel CPU Stats/CPU Complex Voltage States: ECPU [24Mticks]
    channel CPU Stats/CPU Core Performance States: ECPU0 [24Mticks]
    channel CPU Stats/CPU Core Performance States: ECPU1 [24Mticks]
    channel CPU Stats/CPU Core Performance States: ECPU2 [24Mticks]
    channel CPU Stats/CPU Core Performance States: ECPU3 [24Mticks]
    channel CPU Stats/CPU Complex Voltage State Time: ECPM v1 [us]
    subscription created with 96 selected channels
    sample CPU Stats/ECPU residency [V0=1619550 V1=262084 V2=557197 V3=906127]
    sample CPU Stats/ECPU0 residency [IDLE=773638 V0P5=1179399 V1P4=171890 V2P3=491873]
    sample CPU Stats/ECPU1 residency [IDLE=1258562 V0P5=855772 V1P4=155531 V2P3=457244]
    sample CPU Stats/ECPU2 residency [IDLE=1616043 V0P5=695370 V1P4=130477 V2P3=399945]
    sample CPU Stats/ECPU3 residency [IDLE=1862396 V0P5=625144 V1P4=108509 V2P3=391182]
    sample CPU Stats/ECPM v1 = 63301 us
    sample CPU Stats/ECPM v1 idle = 3482 us
    sample CPU Stats/ECPM v2 = 10204 us
    sample CPU Stats/ECPM v2 idle = 723 us
    sample CPU Stats/ECPM v3 = 22796 us
    sample CPU Stats/ECPM v3 idle = 452 us
    sample CPU Stats/ECPM v4 = 36840 us
  IOHIDEventSystemClient:
    services: 60
    service 0: product=Some("PMU2 ildo1") transport=None usage_page=Some(65288) usage=Some(2)
    service 1: product=Some("PMU2 ildo0") transport=None usage_page=Some(65288) usage=Some(2)
    service 2: product=Some("PMU tdev1") transport=None usage_page=Some(65280) usage=Some(5)
    service 3: product=Some("PMU2 vldo3") transport=None usage_page=Some(65288) usage=Some(3)
    service 4: product=None transport=None usage_page=Some(65280) usage=Some(23)
    service 5: product=Some("PMU tdie2") transport=None usage_page=Some(65280) usage=Some(5)
```

The `groups:` line is truncated in this report; the raw run lists all 7,177 channel groups.

### Architecture / Rosetta

```
## Architecture / Rosetta translation
  host arch=aarch64 cpu_type=0x0100000c
  self sysctl.proc_translated=Some(0) (self-only; not per-PID)
  self PROC_PIDARCHINFO=Some(ProcArchInfo { p_cputype: 16777228, p_cpusubtype: 0 })
  scanned PIDs: arm64=424 x86=0 translated=0
  no Rosetta-translated process currently running
  self kinfo_proc.p_flag=0x4004 P_TRANSLATED=false
  PROC_PIDTASKINFO/rusage carry no translated/arch field in current SDK
```

---

## 3. Per-collector API quirks

### Disk

- `IOServiceMatching("IOBlockStorageDriver")` matched exactly one service on this host; `Statistics` is a `CFDictionary` of 64-bit `CFNumber` values. Read `Bytes (Read)`, `Bytes (Write)`, `Operations (Read)`, `Operations (Write)`, `Errors (Read)`, `Errors (Write)`.
- `IOObjectCopyClass` gives the concrete driver class; keep the `CFString` wrapper under create rule.
- `getmntinfo(&mut ptr, MNT_NOWAIT)` returns a borrowed `statfs` array; `f_mntonname`, `f_mntfromname`, `f_fstypename` are fixed C char arrays. Capacity = `f_blocks * f_bsize`; available = `f_bavail * f_bsize`.
- APFS exposes multiple volumes with the same container size; dedupe by `f_mntfromname` or device if the UI wants per-disk totals.

### Network

- `NET_RT_IFLIST2` requires two `sysctl` calls (size probe, then data). The buffer is `Vec<u8>` and is **not 8-byte aligned**; casting to `if_msghdr2` directly trips Rust’s misaligned-pointer check. Use `std::ptr::read_unaligned` after checking `ifm_type` at byte offset 3 (`RTM_IFINFO2 == 0x12`).
- The buffer contains interleaved `if_msghdr2` and `ifma_msghdr2` messages; skip non-IFINFO2 by `ifm_msglen` instead of breaking.
- `ifm_data` is `if_data64`; `ifi_ibytes`/`ifi_obytes`/`ifi_ipackets`/`ifi_opackets` are 64-bit. `ifm_index` maps to a name with `if_indextoname` (declare it; libc does not expose the binding on this target).
- `getifaddrs` gives addresses and `ifa_flags`; convert `sockaddr_in.sin_addr.s_addr` with `u32::from_be` and `sockaddr_in6.sin6_addr.s6_addr` directly. `freeifaddrs` must be called.
- These counters are cumulative since boot; the UI needs deltas.

### Sockets

- Chose libproc per-PID over `pcblist_n`: it provides PID attribution directly and does not depend on private `xinpgen`/`xsocket_n` layouts. `/proc` equivalent is not available on macOS; `PROC_PIDLISTFDS` + `PROC_PIDFDSOCKETINFO` is the stable route.
- `pidinfo::<BSDInfo>(pid, 0).pbi_nfiles` sizes `listpidinfo::<ListFDs>`; only `ProcFDType::Socket` entries are inspected.
- TCP: `SocketInfoKind::Tcp`, `psi.soi_proto.pri_tcp.tcpsi_ini`, `tcpsi_state` (`TcpSIState`). Ports are network-order; `u16::from_be(value as u16)`. IPv4 is `u32::from_be(s_addr)`; IPv6 is the 16-byte `s6_addr`.
- UDP is `SocketInfoKind::In` with `soi_protocol == IPPROTO_UDP`; use `pri_in`. Unbound UDP sockets show `0.0.0.0:0`; filter those for a useful UI.
- Unprivileged scan can read same-user processes and some system daemons; `pidinfo`/`pidfdinfo` fail for other users and SIP-protected processes. At 179 inspected PIDs the probe still found established and listening sockets.
- `soi_kind` is a C int; convert with `SocketInfoKind::from`. Do not access the wrong union member.

### GPU

- `IOServiceMatching("IOAccelerator")` matches `AGXAcceleratorG17P` on this host. `PerformanceStatistics` keys verified:
  - `Device Utilization %` (integer percent)
  - `Renderer Utilization %`
  - `Tiler Utilization %`
  - `In use system memory` (bytes)
  - `Alloc system memory` (bytes)
- The values are read without root or entitlements; per-process GPU attribution is a separate private `AppUsage`/IOReport path and is not in this collector.

### Battery

- `IOServiceMatching("AppleSmartBattery")` returns one service. Read scalar properties directly (`CurrentCapacity`, `MaxCapacity`, `DesignCapacity`, `Voltage`, `Amperage`, `CycleCount`, `ExternalConnected`, `IsCharging`, `FullyCharged`, `TimeRemaining`).
- On this host `Temperature` is absent (not in the top level or `BatteryData`), `Amperage` is 0 on AC, and `TimeRemaining` is `65535` (unknown sentinel). Do not render sentinel values as minutes.
- `Voltage` is mV and `Amperage` is mA; `Voltage * Amperage / 1e6` gives watts. The value can be negative when discharging.

### launchd

- `launch_msg(launch_data_new_string("GetJobs"))` works in-process and returned **563 jobs**. The request is a `launch_data_t` string, not a dictionary. Response type is `LAUNCH_DATA_DICTIONARY`; `launch_data_dict_iterate` yields labels.
- `launch_msg` and `launch_data_*` are deprecated since 10.10 but still exported by libSystem and present in the SDK `<launch.h>`. Header comment explicitly says there is no replacement for listing/starting/stopping jobs. This is the no-CLI route.
- `launch_data_free` must be called for request and response. The callback runs synchronously; collect labels into a `Vec<String>` via the callback context.
- Plist roots are read directly (`/Library/LaunchDaemons`, `/Library/LaunchAgents`, `/System/Library/...`, `~/Library/LaunchAgents`); counts: 6, 0, 426, 491, 3 = 926. Definitions and runtime jobs are different sets; merge by label.
- The system-domain private XPC protocol remains the route for mutation; `launch_msg` is enough for the listing collector here.

### Code signature

- `SecStaticCodeCreateWithPath` accepts a `CFURL`; `SecStaticCodeCheckValidity(code, 0, NULL)` returns `0` for valid signatures without a requirement. This is useful for “is the signature intact?”; policy checks need a requirement.
- `SecCodeCopySigningInformation(code, kSecCSSigningInformation /* 1<<1 */, &dict)` is **not** wrapped by `security-framework 3.7` or `security-framework-sys 2.17`. Declare it and the `kSecCodeInfo*` CFString constants directly and link `Security.framework`.
- Keys: `kSecCodeInfoTeamIdentifier` (`teamid`), `kSecCodeInfoIdentifier` (`identifier`), `kSecCodeInfoCdHashes` (`cdhashes`, CFArray of CFData). Apple platform binaries have an empty team ID; Developer ID apps show one (Bitwarden: `LTZ2PFU5D6`).
- CDHash is the first `cdhashes` array element, 20 bytes on this OS. Hex-encode; do not assume SHA-1 vs SHA-256, read the array.
- Use `proc_pidpath(pid)` for PIDs and a direct path for files. For a running process, `SecCodeCopyGuestWithAttributes` with `kSecGuestAttributePid` is the dynamic route; the probe used static code at the executable path.

### Sensors

- **AppleSMC is present on this host**, contrary to the earlier `ioreg -c AppleSMC` check: `IOServiceMatching("AppleSMC")` returns a service. However, `smc::SMC::new()` succeeds but `all_temperature_sensors()` returns `NotPrivileged`; `fans()` returns `KeyNotFound("FNum")`. So the service exists, user-space read is root-gated on this machine, and fan keys are absent.
- IOReport is the useful no-root path: `IOReportCopyAllChannels(0, 0)` returned **7,177 channels**. `IOReportCopyChannelsInGroup` was not needed; select by unit/group from the all-channel dictionary.
- `IOReportCreateSubscription` needs a mutable copy of the channel dictionary with `IOReportChannels` replaced by the selected CFArray. 96 selected channels subscribed successfully.
- For state channels (`IOReportStateGetCount > 0`) use `IOReportStateGetNameForIndex` + `IOReportStateGetResidency`; `IOReportSimpleGetIntegerValue` on a state channel returns `i64::MIN` (invalid). For simple channels use `IOReportSimpleGetIntegerValue` and the unit label (`us`, `mJ`, `nJ`, etc.).
- Delta sample: `IOReportCreateSamples` twice, then `IOReportCreateSamplesDelta`; the 250 ms delta gave plausible ECPU residency and ECPM microsecond values. Release samples and subscription; CF objects are not Rust-managed.
- IOHID: `IOHIDEventSystemClientCreateSimpleClient(NULL)` returned 60 services; `IOHIDServiceClientCopyProperty` gave `Product` names like `PMU tdie2`/`PMU2 ildo1`, usage pages/usages. These are PMU/thermal-adjacent services, not an ambient temperature API. Reading an actual temperature event requires `IOHIDServiceClientCopyEvent` + `IOHIDEventGetFloatValue` with the correct event type, which is a follow-up adapter in the platform crate, not a simple property.
- `smc` 0.2.4 is old; Apple Silicon key coverage is partial. It is acceptable only as a root/helper SMC backend for Intel-style keys, with IOReport as the primary Apple Silicon path.

### Architecture / Rosetta (macOS)

- `sysctl.proc_translated` (self) returned `0`; it is a **self** query. It cannot tell you whether another PID is translated. Do not use it for a process row.
- `proc_pidinfo(pid, PROC_PIDARCHINFO /* 19 */, 0, &proc_archinfo, 8)` works per PID. `struct proc_archinfo` is two `int`s: `p_cputype`, `p_cpusubtype`. Self returned `p_cputype = 16777228 = 0x0100000c` (CPU_TYPE_ARM64). Scanned 424 arm64 processes; no x86 process.
- `kinfo_proc.kp_proc.p_flag & P_TRANSLATED` (`0x00020000`) is the documented kernel signal. `kproc_info_raw(pid)` gives it without root. Self `p_flag=0x4004`, `P_TRANSLATED=false`.
- `PROC_PIDTASKINFO` (flavor 4) and `proc_pid_rusage` (`rusage_info_v6`) contain no arch/translated field in this SDK; `rusage_info_v6` starts with UUID and CPU/memory/IO counters. They cannot detect Rosetta on their own.
- No Rosetta-translated process was available to print. `/Library/Apple/usr/libexec/oah` exists, but `/usr/bin/arch -x86_64 /bin/sleep 8` fails with `arch: posix_spawnp: /bin/sleep: Bad CPU type in executable`; a custom x86_64 `/tmp/sleep_x86` also fails with `Bad CPU type in executable`. This host cannot execute x86_64 in the current Rosetta state, so only the API shape is verified.
- Recommended per-PID test: `PROC_PIDARCHINFO` (primary), `kinfo_proc.p_flag & P_TRANSLATED` (secondary), and `proc_pidpath`/Mach-O header as a cross-check. Translated if host arm64 and `p_cputype` is `CPU_TYPE_X86_64`/`CPU_TYPE_I386`, or `P_TRANSLATED` is set. A native x86_64 binary on an Intel host is not “translated”.

---

## 4. Linux emulation detection (design, not run on this macOS host)

There is no single `/proc` field equivalent to `PROC_PIDARCHINFO`; combine binfmt_misc, the ELF header, `/proc/<pid>/exe`, and personality. All reads are in-process file reads; no `file`, `readelf`, or `uname` subprocess.

### 4.1 binfmt_misc registry

- Registry: `/proc/sys/fs/binfmt_misc/status` (`enabled`/`disabled`) and one file per handler, e.g. `qemu-x86_64`, `qemu-aarch64`, `box64`, `FEX-x86_64`.
- Each handler file contains:
  ```
  enabled
  interpreter /usr/libexec/qemu-binfmt/x86_64-binfmt-P
  flags: OCF
  offset 0
  magic 7f454c4602010100000000000000000002003e00...
  mask fffffffffffefeff...
  ```
  Parse `interpreter` (real path), `flags`, `magic`, `mask`, `offset`. The handler name and interpreter basename identify qemu/box64/FEX.
- Associate a PID:
  - `readlink("/proc/<pid>/exe")`; if its basename equals a registered interpreter basename (`qemu-x86_64`, `qemu-aarch64`, `box64`, `FEXLoader`), the process is emulated by that handler.
  - `/proc/<pid>/maps` normally shows the interpreter path and the guest executable mapping; scan for the interpreter path.
  - `/proc/<pid>/cmdline`: for qemu-user the first argv is the emulator and the second is the guest; for FEX/box64 similar. Treat as corroboration, not proof (argv can be overwritten).
- binfmt_misc can be disabled or unmounted; container namespaces may hide the registry. Fall back to ELF analysis.

### 4.2 ELF header and PT_INTERP

Read `/proc/<pid>/exe` (for a native process this is the executable; for an emulator it is the emulator) and/or the guest executable path from `cmdline`/`AT_EXECFN`.

ELF header offsets (byte offsets, endian from `e_ident[EI_DATA]`):

| Field | ELF32 | ELF64 |
|---|---|---|
| `e_ident[EI_CLASS]` | 4 | 4 |
| `e_ident[EI_DATA]` | 5 | 5 |
| `e_type` | 16 (u16) | 16 (u16) |
| `e_machine` | 18 (u16) | 18 (u16) |
| `e_phoff` | 28 (u32) | 32 (u64) |
| `e_phentsize` | 42 (u16) | 54 (u16) |
| `e_phnum` | 44 (u16) | 56 (u16) |

- Program header: `p_type` at 0; `p_offset` at 4 (ELF32) or 8 (ELF64); `p_filesz` at 16 (ELF32) or 32 (ELF64). `PT_INTERP = 3`; read the NUL-terminated string at `p_offset..p_offset+p_filesz`.
- Machine values: `EM_386=3`, `EM_X86_64=62`, `EM_ARM=40`, `EM_AARCH64=183`, `EM_RISCV=243`.
- If `PT_INTERP` contains `qemu`, `box64`, or `FEX`, the binary is emulated/loaded by that runtime even when `e_machine` matches the host.
- Compare guest `e_machine` with the runtime host arch from `libc::uname` (`struct utsname.machine`: `x86_64`, `aarch64`, `riscv64`) or `std::env::consts::ARCH`. A mismatch is an emulated/foreign-arch process; a match with a qemu/box64/FEX interpreter is still emulated.
- For qemu-user, the guest ELF is not `/proc/<pid>/exe` (that is qemu). Resolve the guest path from `/proc/<pid>/cmdline` argv[1] (normal case) or `AT_EXECFN`; if argv was overwritten, use the first executable file mapping in `/proc/<pid>/maps` that is not the interpreter.

### 4.3 personality and ABI

- `/proc/<pid>/personality` is a hex value.
- `PER_LINUX32 = 0x0008` indicates the 32-bit Linux personality; `PER_LINUX = 0x0000` is the normal 64-bit personality. Other bits (`ADDR_NO_RANDOMIZE=0x0040000`, `ADDR_LIMIT_32BIT=0x0200000`, `ADDR_LIMIT_3GB=0x8000000`) are unrelated to emulation but useful for the UI.
- 32-bit compat: `personality & PER_LINUX32 != 0` or `EI_CLASS == ELFCLASS32`. On x86_64 this is native i386 compat, not Rosetta-style emulation; on arm64 it may be a 32-bit emulation/compat layer. Report “32-bit ABI” separately from “emulated”.
- x32 ABI: `EI_CLASS == ELFCLASS32` **and** `e_machine == EM_X86_64 (62)`. It is not the same as i386; detect it explicitly.
- `personality` does not identify qemu/box64/FEX; combine with binfmt/PT_INTERP.

### 4.4 auxv corroboration

- `/proc/<pid>/auxv` is a sequence of native-word pairs: `u64` on 64-bit, `u32` on 32-bit (read `EI_CLASS` of the process image first).
- Types: `AT_PLATFORM=15`, `AT_HWCAP=16`, `AT_HWCAP2=26`, `AT_EXECFN=31`, `AT_BASE=7`, `AT_ENTRY=9`, `AT_PHDR=3`, `AT_PHNUM=5`.
- `AT_PLATFORM` is a pointer to a string in the process address space (e.g. `"x86_64"`, `"aarch64"`), not an inline string. Reading it requires `/proc/<pid>/mem` at that address (same-user/ptrace; Yama may block). If readable, a guest-platform string that differs from the host is strong evidence of emulation.
- `AT_HWCAP`/`AT_HWCAP2` are guest feature bits; qemu synthesizes them. Compare against host capabilities only as corroboration, never as the primary test.
- `AT_EXECFN` is also a pointer; use `/proc/<pid>/cmdline` as the practical guest-path source, and `AT_BASE`/`AT_ENTRY` to see whether an interpreter is loaded.
- `/proc/<pid>/maps` can show the emulator and guest mappings; use as a fallback when `exe` points at qemu.

### 4.5 Recommended in-process algorithm

1. If `/proc/sys/fs/binfmt_misc/status` is `enabled`, load handler entries. Resolve `/proc/<pid>/exe`; if basename matches a handler interpreter, return `Emulated { handler, interpreter }`. Cross-check `/proc/<pid>/maps`.
2. Resolve the guest executable: prefer `/proc/<pid>/cmdline` argv[1] when argv[0] is a known interpreter; otherwise the first non-interpreter executable mapping in `/proc/<pid>/maps`; otherwise `/proc/<pid>/exe`.
3. Parse the guest ELF header and program headers. If `PT_INTERP` names qemu/box64/FEX, return `Emulated { loader }`. If `e_machine` differs from `uname().machine`, return `ForeignArch { machine }`.
4. Read `/proc/<pid>/personality`: set `Compat32` if `PER_LINUX32` or `ELFCLASS32`; set `X32` if `ELFCLASS32 && e_machine == EM_X86_64`.
5. Read `/proc/<pid>/auxv`; if `AT_PLATFORM` can be read from `/proc/<pid>/mem` and differs from the host platform, corroborate `Emulated`; `AT_HWCAP`/`HWCAP2` are secondary.
6. If nothing matches, return `Native { machine }` (or `Unknown` when `/proc/<pid>/exe` is unreadable).

### 4.6 Linux caveats

- `/proc/<pid>/exe` for qemu/box64/FEX points at the emulator, not the guest; parsing it alone gives the emulator arch.
- `cmdline` is mutable and can be overwritten; use it only with a second signal.
- `AT_PLATFORM`/`AT_EXECFN` are pointers; reading them needs `/proc/<pid>/mem` and ptrace permission. Under Yama `ptrace_scope=1`, only a parent can read a child; for arbitrary PIDs this may fail.
- `personality` does not distinguish qemu from native; it only classifies ABI/32-bit.
- `binfmt_misc` may be disabled, unmounted, or namespaced; ELF + maps fallback is required.
- On x86_64, 32-bit i386 compat is native kernel support, not emulation; on arm64, 32-bit ARM compat may be a kernel/emulation feature depending on the host. The UI label should distinguish “32-bit ABI” from “emulated foreign ISA”.
- No CLI tools are needed: all of the above are `readlink`, `open/read`, `stat`, `uname(2)`, and directory reads.

---

## 5. Integration notes for `crates/uninformer-platform-macos`

- Keep the FFI shims in a private module; expose typed structs (`DiskStats`, `InterfaceStats`, `SocketRow`, `GpuStats`, `BatteryState`, `LaunchdJob`, `CodeSignature`, `SensorSample`, `ProcessArch`) and a capability enum.
- Counters are cumulative; the sampling layer should keep previous values and emit per-second deltas. Do not put polling in the collector.
- Process/socket scans are O(PIDs × FDs); batch/cache and skip inaccessible PIDs. The probe stopped at 179 PIDs and found real sockets; production should use the process list already collected by the UI.
- CF objects from IOKit/IOReport/Security are create/get-rule references; wrap or release explicitly. The prototype leaks some IOReport objects at process exit intentionally; the crate must use RAII wrappers.
- `IOReport` and `Security` need explicit `#[link]`; `launch_msg` resolves from libSystem without an extra link flag.
- The helper/root path is required for SMC temperature (`NotPrivileged` here) and for privileged process/socket inspection; IOReport/GPU/disk/battery/launchd/codesign work without root.
- Rosetta detection: use `PROC_PIDARCHINFO` + `P_TRANSLATED`; do not use `sysctl.proc_translated` for other PIDs. Linux: implement the algorithm in §4.5; no shell-outs.
