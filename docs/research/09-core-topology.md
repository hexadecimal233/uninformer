# 09 — Performance/efficiency core topology: what is actually observable

Date: 2026-11-30
Scope: decide whether `uninformer` can label logical CPUs as Performance (P) or
Efficiency (E) from real platform data on macOS Apple Silicon and Linux, and specify the
classification algorithm, confidence levels, model shape and UI presentation. Research only;
no app code is modified.

Citation convention: `path:line` for kernel/tool sources names the upstream file at the version
noted next to it. Local probes were run on this workstation (`darwin 27.3.0`, arm64) and are quoted
verbatim. Where a conclusion is inference rather than a directly observed contract, it is marked
**[inferred]**.

---

## 0. Answer

| Platform | Per-core P/E knowable? | Best source | Confidence |
|---|---|---|---|
| macOS Apple Silicon, M1–M4 | **Yes** | IORegistry `/device-tree/cpus/cpuN` → `cluster-type` (`E`/`P`) + `logical-cpu-id` | High (observed on M1 Pro and this A18 Pro; stable across M1–M6 reports) |
| macOS Apple Silicon, M5/M6 (3 tiers) | **Yes, with care** | Same, plus `hw.perflevelN.name` and `cpus` node counts; letters become `E`/`M`/`P` | High for mapping, Medium for letter→tier name on unseen chips |
| macOS Intel | No | `hw.nperflevels` absent | Unknown (must stay Unknown) |
| Linux arm64 big.LITTLE / DynamIQ | **Yes** | `/sys/devices/system/cpu/cpuN/cpu_capacity` (from DT `capacity-dmips-mhz`, normalised) | High |
| Linux x86 Intel hybrid | **Yes** | Hybrid PMU `cpus` masks (`cpu_core`/`cpu_atom`), cross-checked with `CPUID.1A.EAX[31:24]` (`0x20` Atom/E, `0x40` Core/P) | High |
| Linux x86 AMD hybrid/density | Kernel-internal only | `CPUID.0x80000026.EBX` type nibble decoded by the kernel; no stable user ABI | Medium/experimental — do not guess |
| Linux non-hybrid x86, RISC-V, s390 | No | no differing capacities | Unknown |
| VM/container without topology passthrough | No | missing files / one perflevel | Unknown |

The existing model already has `CoreKind::{Performance, Efficiency, Unknown}` and
`SystemSample::core_kinds` / `core_kinds_resolved` (`crates/uninformer-model/src/lib.rs:75`,
`:246`). That shape is too small for the evidence below: it cannot express a third tier
(Super), a confidence level, the mapping source, or "counts known, per-core mapping unknown".
Section 7 proposes the replacement.

**Critical correction to a common assumption:** on Apple Silicon the logical-CPU order is *not*
"performance first". Both a public MacBookPro18,1 (M1 Pro) dump and this A18 Pro host enumerate
Efficiency cores first, then Performance cores. Any code that assumes P-first from
`hw.perflevel0.logicalcpu` mislabels every core on those machines.

---

## 1. Terms and confidence levels

| Term | Meaning here |
|---|---|
| **Tier** | A cluster reported by the platform: `Performance`, `Efficiency`, `Super` (M5/M6), `Low power` (Linux 3-tier) |
| **Per-core mapping** | A function logical CPU index → tier. Counts alone are not a mapping. |
| **High** | Platform gives a per-logical-CPU type, and the counts cross-check with an independent source |
| **Medium** | Type known per cluster/group but the index→cluster join relies on documented/observed ordering, or only some CPUs have data |
| **Low** | Only aggregate counts or a frequency heuristic; UI must label the result "inferred" |
| **Unknown** | No evidence; render `?`, never a default tier |

---

## 2. macOS Apple Silicon: evidence

### 2.1 `hw.perflevelN` sysctl interface

Observed on this host (macOS 27.3, `hw.model` Mac17,5, Apple A18 Pro; the same sysctl interface
is used on M-series Macs):

```text
hw.ncpu: 6
hw.physicalcpu: 6
hw.logicalcpu: 6
hw.nperflevels: 2
hw.perflevel0.name: Performance
hw.perflevel0.physicalcpu: 2
hw.perflevel0.logicalcpu: 2
hw.perflevel0.l2cachesize: 16777216
hw.perflevel0.l1icachesize: 196608
hw.perflevel0.l1dcachesize: 131072
hw.perflevel0.cpusperl2: 2
hw.perflevel1.name: Efficiency
hw.perflevel1.physicalcpu: 4
hw.perflevel1.logicalcpu: 4
hw.perflevel1.l2cachesize: 4194304
hw.perflevel1.cpusperl2: 4
machdep.cpu.brand_string: Apple A18 Pro
```

`sysctl -d` documents the keys tersely: `hw.nperflevels` = "Number of performance levels
supported by this system", `hw.perflevelN.name` = "Name of perflevelN". The *ordering* semantic
(perflevel0 = highest capability, last = lowest) is not stated by the sysctl description; it is
established by the names and by the implementations below (macmon's `tiers_from_perflevels`
comment: "perflevel0 is Apple's highest-capability CPU cluster, the last perflevel is the lowest",
`src/sources.rs:933-947` at macmon `main`).

Limits: these keys give **counts**, cache sizes and names only. They do not say which logical CPU
belongs to which tier, and `hw.ncpu` is the only cross-check on the total.

### 2.2 IORegistry gives the per-CPU mapping

The device-tree `cpus` node contains one child per logical CPU. A public `ioreg -l` dump from a
MacBookPro18,1 (M1 Pro: 8P + 2E) shows:

```text
+-o cpu0@0   ... "cluster-type" = <"E"> ... "logical-cpu-id" = 0 ... "cpu-id" = <00000000>
+-o cpu1@1   ... "cluster-type" = <"E"> ... "logical-cpu-id" = 1
+-o cpu2@100 ... "cluster-type" = <"P"> ... "logical-cpu-id" = 2
...
+-o cpu9@203 ... "cluster-type" = <"P"> ... "logical-cpu-id" = 9
+-o cpus     ... "p-core-count" = 8, "e-core-count" = 2
```

Source: gist `ThomasKaiser`/`freedomtan` MacBookPro18,4 ioreg dump, `/cpus` section
(gist file lines 753–1279); `cluster-type` and `logical-cpu-id` are per-child properties, and the
parent `cpus` node carries `p-core-count`/`e-core-count` as 32-bit little-endian data.

The same structure was reproduced on this A18 Pro host:

```text
cpu0@0  E  logical-cpu-id 0   cpu4@100 P  logical-cpu-id 4
cpu1@1  E  logical-cpu-id 1   cpu5@101 P  logical-cpu-id 5
cpu2@2  E  logical-cpu-id 2
cpu3@3  E  logical-cpu-id 3
cpus: "p-core-count" = 2, "e-core-count" = 4, "max_cpus" = 6
```

Ordering here is **E first** (0–3), P second (4–5) — the opposite of the usual assumed order and
the opposite of `perflevel0` order. M-series Macs behave the same way in the public M1 Pro dump
(E cores 0–1, P cores 2–9).

On M5/M6 there is a third letter. A real M6 Mac (12 cores, 2 Super + 4 Performance + 6 Efficiency)
reports, via `ioreg -r -c AppleARMPE -l | grep cluster-type`:

```text
"cluster-type" = <"E">  x6
"cluster-type" = <"P">  x2
"cluster-type" = <"M">  x4
```

Source: comment thread of exelban/stats issue #3668, "Feature Request: M6 Support" (ioreg output
pasted by the reporter and re-queried by the maintainer). macmon encodes the same observation:
"the M6 lists its cpus as E, S, P (cluster-type EEEEEEPPMMMM)"; its `tiers_from_perflevels` maps
perflevel counts `[2, 4, 6]` to `E=6, P=4, S=2` (`src/sources.rs:933-960`, `:1455-1460`).
SystemKit (the CPU reader used by Stats) maps, for M5-generation and newer,
`E → efficiency`, `M → performance`, `P → super` (`Kit/plugins/SystemKit.swift:419-440`).
So the letter meaning is generation-dependent; letters alone are not a stable tier name. In
particular, never map `P` to Performance when the machine has a Super tier — on M5/M6 `P` means
Super and `M` means Performance.

### 2.3 `host_processor_info` order and the join to `logical-cpu-id`

XNU's `host_processor_info(PROCESSOR_CPU_LOAD_INFO)` walks `processor_array[i]` in index order and
appends one `processor_info` record per processor (`osfmk/kern/host.c:1177-1240`); the same array
is used by `HOST_CPU_LOAD_INFO` (`host.c:511-530`). `processor_array` is indexed by `cpu_id`:
`processor_array[cpu_id] = processor` (`osfmk/kern/processor.c:400`). Thus the `i`-th per-core tick
record corresponds to XNU CPU number `i`.

The device-tree property is literally named `logical-cpu-id`. The working assumption, validated by
two widely used macOS tools, is that it equals that XNU CPU number:

- SystemKit enumerates the `AppleARMPE` children, parses `cpuN`, reads `cluster-type`, records
  `core_s(id: N, type: ...)`, then **sorts by id and renumbers ids `0..n-1`**
  (`Kit/plugins/SystemKit.swift:380-489`).
- Stats reads per-core usage from `host_processor_info` into `usagePerCore[i]`
  (`Modules/CPU/readers.swift:45-95`) and computes cluster averages by indexing
  `usagePerCore[core.id]` for the cores whose type matches
  (`readers.swift:127-155`).

This repo has also tested the join empirically: the comment above `mac_core_kinds`
(`crates/uninformer-platform-macos/src/lib.rs:1119-1125`) records that a single busy thread raised
load on `host_processor_info` indices 4 and 5, matching the `P` suffix of `cpu4`/`cpu5` on this
host.

Confidence: **High** when `cluster-type` and `logical-cpu-id` are both present and the counts equal
`hw.perflevelN.logicalcpu`. It is not an Apple-published ABI; treat it as a stable implementation
detail that must degrade gracefully.

### 2.4 What macOS does not provide

- No per-CPU type in `sysctl`, `host_statistics`, `host_processor_info`, or any public libproc call.
- No guarantee that `logical-cpu-id` exists in every macOS release or VM. macmon reads only
  `cluster-type` and counts; SystemKit derives the id from the `cpuN` name. Code must handle both.
- VMs: a macOS VM exposes one perflevel named `Standard` and generally no meaningful `cluster-type`
  (macmon comment, `src/sources.rs:941-946`). Everything must be Unknown.
- Intel Macs: no `hw.perflevel*`; all cores are the same type. Unknown is correct, not "Efficiency".
- Hotplug is not a concern on Apple Silicon, but offline cores (rare) would break an index join;
  validate `cpu_count == hw.ncpu` and drop to counts-only on mismatch.
- `hw.perflevelN.logicalcpu` may be absent on some older releases; fall back to `physicalcpu`, then
  to the `cpus` node counts.
- Three tiers must not be forced into two: on M5/M6, perflevel0 is Super, perflevel1 Performance,
  perflevel2 Efficiency. The current `mac_core_kinds` reads only perflevel0/1 and assumes E-first
  (`crates/uninformer-platform-macos/src/lib.rs:1126-1149`), so it mislabels M5/M6 and hides the
  Super tier. It is correct on the two-tier M1–M4/A-series case only when the E-first order observed on
  M1 Pro and this A18 Pro holds; treat that as Low confidence, not as a rule.

---

## 3. macOS classification algorithm

```
read_topology():
  n      = sysctl("hw.nperflevels")            # 0 on Intel
  ncpu   = sysctl("hw.ncpu")                   # fallback: hw.logicalcpu
  tiers  = for i in 0..n: (name[i], logicalcpu[i], l2[i])
         # name normalised: "Super"/"Performance"/"Efficiency" (unknown strings kept)

  cpus   = enumerate IODeviceTree node "cpus" (or AppleARMPE children named /^cpu[0-9]+$/)
           for each: id = "logical-cpu-id" ?? parse("cpuN")
                     letter = "cluster-type" (E/M/P) ?? ""
  if cpus.is_empty() or ncpu == 0:
      return CountsOnly(tiers)                 # no per-core mapping

  # 1. Verify the join
  if max(id) >= ncpu or |cpus| != ncpu:
      return CountsOnly(tiers)

  # 2. Assign tiers by count matching (letters are generation-dependent)
  groups = group cpus by letter, dropping empty letters
  if sorted(counts(groups)) == sorted(counts(tiers)):
       for each group:
           candidates = tiers with logicalcpu == group.count
           if |candidates| == 1: kind[group] = candidates[0].name
           else:               kind[group] = Unknown   # equal-size tiers, cannot join
       if any kind Unknown:
           # only fall back to letter semantics when the names make it unambiguous
           if n == 2 and names == {Performance, Efficiency} and letters ⊆ {E,P}:
               E→Efficiency, P→Performance
           if n == 3 and names == {Super, Performance, Efficiency} and letters ⊆ {E,M,P}:
               E→Efficiency, M→Performance, P→Super
           # a Super tier exists but names are missing: leave those cores Unknown
  else:
       return CountsOnly(tiers)                 # mismatch: do not guess

  # 3. Emit
  confidence = High if every group matched a unique tier count else Medium
  for each cpu: CoreInfo { kind, confidence, cluster: letter,
                           source: IORegistry, logical_id: id }
  unresolved tiers: per-core Unknown, counts still shown
```

`CountsOnly(tiers)` means: the cluster summary ("2P · 4E") is shown with Medium confidence, but the
per-core grid is `?`. **Do not** invent an E-first or P-first per-core order when the device tree
is unreadable. If a fallback must exist for a known two-tier Mac, mark those cores
`Low / inferred`, and show an "inferred" marker in the UI; never mark them High.

Confidence rules:

| Condition | Confidence |
|---|---|
| `cluster-type` + `logical-cpu-id` present, counts equal perflevels, unique high-tier match | High |
| `cluster-type` present but tier assignment needed the M5/M6 letter heuristic | Medium |
| Only perflevels/counts; no per-CPU property | Medium for counts, per-core Unknown |
| Per-core order assumed from a heuristic | Low ("inferred") |
| Any file/sysctl missing, VM, Intel Mac | Unknown |

Optional corroboration (not available without root): `sudo powermetrics --samplers cpu_power -n 1`
prints `E-Cluster`/`P-Cluster` residency, and IOReport channels expose cluster/CPU complexes
(macmon uses `voltage-statesN-sram` and channel names). Both are useful for a diagnostic command,
not for the app's default path.

---

## 4. Linux: evidence

### 4.1 `cpu_capacity` (arm64 big.LITTLE / DynamIQ)

The testing ABI documents `/sys/devices/system/cpu/cpuX/cpu_capacity` as "information about CPUs
heterogeneity … capacity of cpuX" (`Documentation/ABI/testing/sysfs-devices-system-cpu:587-592`,
v6.18). The file is created per online CPU by `arch_topology.c`
(`drivers/base/arch_topology.c:209-254`, v6.12):

```c
static ssize_t cpu_capacity_show(...) {
    struct cpu *cpu = container_of(dev, struct cpu, dev);
    return sysfs_emit(buf, "%lu\n", topology_get_cpu_scale(cpu->dev.id));
}
```

The value originates from the device-tree property `capacity-dmips-mhz`, parsed per CPU
(`arch_topology.c:311-325`), then normalised so the largest capacity becomes
`SCHED_CAPACITY_SCALE` (1024):

```c
capacity = raw_capacity[cpu] * (per_cpu(capacity_freq_ref, cpu) ?: 1);
capacity = div64_u64(capacity << SCHED_CAPACITY_SHIFT, capacity_scale);
```

(`arch_topology.c:285-307`; `SCHED_CAPACITY_SHIFT` is 10, hence 0–1024). The scheduler documents
the asymmetric-capacity model and big.LITTLE as its motivating case
(`Documentation/scheduler/sched-capacity.rst:18-30,59-72`, v6.18).

Notes for a classifier:
- Equal capacities mean "same tier as far as the scheduler is concerned", not necessarily the same
  microarchitecture.
- Some systems have no DT capacity (older ARM32, x86); then the file may exist with 1024 for all
  CPUs → treat all-equal as Unknown.
- `capacity_freq_ref` scales by max frequency, so a down-clocked big cluster can look closer to
  LITTLE; still, grouping by value is the documented signal.
- Three or more distinct values are common (1+3+4). Classify the maximum group as Performance and
  all lower groups as Efficiency; if a distinct "low power" label is desired, keep it as a
  non-default third kind rather than calling the middle group Performance.

### 4.2 Intel hybrid: PMU `cpus` masks and CPUID leaf 0x1A

The kernel stores the CPUID word and decodes it exactly:

```c
/* arch/x86/include/asm/processor.h:112-118 */
union {
    u32 hw_cpu_type;
    struct {
        u32 intel_native_model_id : 24;  // CPUID.1A.EAX[23-0]
        u32 intel_type           : 8;    // CPUID.1A.EAX[31-24]
    };
    ...
};
```

The type values are fixed by the kernel's own enum
(`arch/x86/include/asm/intel-family.h:225-229`):

```c
enum intel_cpu_type {
    INTEL_CPU_TYPE_UNKNOWN,
    INTEL_CPU_TYPE_ATOM = 0x20,   // efficiency
    INTEL_CPU_TYPE_CORE = 0x40,   // performance
};
```

Detection is per logical processor: `arch/x86/kernel/cpu/topology_common.c:171-178` reads
`cpuid_eax(0x1a)` into `hw_cpu_type` for every CPU, and
`get_topology_cpu_type()` maps `ATOM → TOPO_CPU_TYPE_EFFICIENCY`,
`CORE → TOPO_CPU_TYPE_PERFORMANCE` (`topology_common.c:35-51`). The kernel uses the same type to
pick the hybrid PMU (`arch/x86/events/intel/core.c:6415-6461`), and the hybrid PMU names are
`cpu_atom` / `cpu_core` (`intel/core.c:7847-7850`).

Consequence for userspace: a small helper can bind a thread to each logical CPU
(`sched_setaffinity`) and execute `CPUID.1A`, then `type = eax >> 24`. `0x40` → P, `0x20` → E,
anything else → Unknown. This is real per-core data, no root, no heuristics. Guard: only run on
Intel (`CPUID.0` vendor) and only when `CPUID.0.EAX >= 0x1A`.

Two real user-space maps exist (both mainline):

1. **Hybrid PMU masks.** `cpu_atom` and `cpu_core` expose a `cpus` attribute that prints
   `x86_hybrid_pmu.supported_cpus` (`arch/x86/events/intel/core.c:7739-7762`, v6.18; the
   `DEVICE_ATTR(cpus, S_IRUGO, intel_hybrid_get_attr_cpus, NULL)` is added by
   `hybrid_group_cpus`). The documented paths are
   `/sys/bus/event_source/devices/cpu_core/cpus` and
   `/sys/bus/event_source/devices/cpu_atom/cpus`
   (`tools/perf/Documentation/intel-hybrid.txt:10-22`, v6.18), with example values `0-15` and
   `16-23`. The value is a cpulist such as `0-3,8-11`. This is High-confidence per-core data and
   the cheapest read. `/sys/devices/cpu_core/cpus` is the same device's sysfs path on many
   kernels, but it is not the documented name; try it only as a fallback.
2. **CPUID.1A** as above, useful as a cross-check and if the sysfs path moves.

Do **not** expect `/sys/devices/system/cpu/cpuN/topology/core_type`: mainline Linux does not
export a per-CPU core-type attribute. The 2020 "CPU type sysfs interface" series (proposal:
`/sys/devices/system/cpu/types/<type>/{cpulist,cpumap}`) is not in `drivers/base/cpu.c`,
`drivers/base/topology.c`, or the v6.18 ABI. The generic `<pmu>/cpumask` attribute is scope-based
(`PERF_PMU_SCOPE_*`) and is *not* the hybrid map; the hybrid `cpus` attribute above is.

The repo reads `/sys/devices/cpu_core/cpus` and `/sys/devices/cpu_atom/cpus`
(`crates/uninformer-platform-linux/src/linux.rs:606-642`). The documented path is
`/sys/bus/event_source/devices/cpu_{core,atom}/cpus`; try that first, keep `/sys/devices/...` as a
fallback. The risks are silent failure and a short/overlapping mask. Validate: both files parse,
masks are disjoint, union equals the online CPUs, and both are non-empty. If any check fails, fall
back to CPUID.1A, then to capacity, then to Unknown.

### 4.3 AMD

Recent kernels also decode AMD's type field: `CPUID 0x80000026.EBX` contains
`amd_type : 4` in the highest nibble (`arch/x86/include/asm/processor.h:120-124`), and
`get_topology_cpu_type()` maps the kernel enum
`AMD_CPU_TYPE_PERFORMANCE/EFFICIENCY/LOW_POWER` (`arch/x86/include/asm/topology.h:117-121`;
`topology_common.c:43-48`). There is no stable user-space interface and the raw encoding is not
documented in the ABI. Keep AMD out of the default classifier (Unknown), or ship it behind an
explicit experimental switch after validating on hardware. Do not infer from core counts.

### 4.4 Fallbacks (Low confidence only)

1. `cpufreq/cpuinfo_max_freq`: group CPUs by max frequency; highest group → Performance, lowest
   → Efficiency. Wrong when clusters share a frequency or boost is capped; label "inferred".
2. ARM `/proc/cpuinfo` `CPU part`: e.g. Cortex-A7xx big vs A5xx LITTLE. A hard-coded part table is
   maintenance-heavy and only valid on arm64/arm32; use only if capacity is missing.
3. `lscpu -e` MAXMHZ/MINMHZ: same information as (1), no better.
4. Everything else → Unknown.

Containers/VMs: if `/sys/devices/system/cpu` is masked or all capacities are equal and no hybrid
CPUID is available, report Unknown; never substitute host topology.

---

## 5. Unified classifier

```
classify(cpus):
  1. macOS: IODeviceTree cluster-type + logical-cpu-id  → High
  2. macOS: perflevel counts only                      → counts Medium, per-core Unknown
  3. Linux arm64: cpu_capacity distinct values         → High (max=P, lower=E)
  4. Linux Intel: hybrid PMU `cpus` masks; CPUID.1A cross-check → High
  5. Linux: cpufreq max-frequency groups               → Low (inferred)
  6. Linux: ARM CPU part table                         → Low
  7. otherwise                                          → Unknown
```

Rules:

- Never classify a core by its current load, name, or index alone.
- Always cross-check the number of CPUs against `hw.ncpu` / `sysconf(_SC_NPROCESSORS_ONLN)`.
- Keep the evidence string per core (`IORegistry cluster-type`, `CPUID.1A`, `cpu_capacity`,
  `inferred:max-freq`) so the UI can explain itself.
- Cache the topology; it does not change at runtime except CPU hotplug (Linux). Re-read on hotplug
  events or every N minutes, not per sample.

---

## 6. UI presentation

### 6.1 Counts and summary

- Header chip: `2P · 4E` (M5/M6: `2S · 4P · 6E`; Linux 3-tier: `1P · 3E · 4LP` only if LowPower is
  modelled, otherwise `1P · 7E` with a tooltip noting collapsed tiers).
- Use the tier letters, not words, in dense chips; tooltip expands "2 Performance, 4 Efficiency".
- Show "Core type unavailable" (with reason) when counts are unknown; do not render `0P · 0E`.
- If counts are known but the per-core mapping is not, still show the counts chip, and mark the
  grid header "per-core type unknown".

### 6.2 Per-core strip/grid

- One cell per logical CPU, ordered by logical id by default (matches `host_processor_info` and
  Linux `cpuN`). Optional "group by tier" ordering must be an explicit toggle; do not silently
  reorder.
- Each cell: utilisation bar + a 1-character badge (`P`, `E`, `S`, `LP`, `?`). Badge is always
  present, so colour is never the only channel.
- Tooltip: "Logical CPU 4 · Performance · cluster P · source IORegistry cluster-type ·
  confidence High".
- Unknown: neutral gray cell with dashed border and `?`; it must not inherit a neighbouring
  colour.

### 6.3 Aggregates

- Cluster load = arithmetic mean of the member cores' utilisation, labelled "P avg 37%" with a
  tooltip "mean of 2 performance cores". Do not sum percentages (a 2-core cluster would read
  200%). Do not weight by capacity unless the UI says so.
- Charts: one line per tier, same colour/badge legend as the grid; include an "Unknown" series
  only when it has members.

### 6.4 Colour tokens

Proposed semantic tokens (dark / light); letters remain mandatory:

| Tier | Dark | Light | Rationale |
|---|---|---|---|
| Performance | `#E39A3B` | `#A85F00` | warm, distinct from error red |
| Efficiency | `#3AA6A0` | `#006B66` | cool teal |
| Super | `#9B7BD4` | `#5B3F92` | violet, highest tier |
| Low power | `#6C8EBF` | `#3A5F8A` | muted blue |
| Unknown | `#8A8F98` | `#5F646C` | neutral; dashed outline |

Check contrast ≥ 4.5:1 for text/badges; do not use red/green as the only distinction (colour-vision
deficiency); the letter is the fallback. A "colour by tier" legend must be visible whenever three or
more tiers are shown.

### 6.5 Interaction

- Sorting the process table must not reorder the CPU grid; the grid is topology, not a table.
- Hovering a core highlights rows whose last sample ran on that core only if per-process CPU
  affinity is known; otherwise omit that interaction rather than fake it.
- Settings: "Show core types" (default on when confidence ≥ Medium), "Group cores by tier"
  (default off).
- If confidence is Low, prefix the chip with "~" and tooltip "inferred from frequency/counts".

---

## 7. Model changes this requires

Current (`crates/uninformer-model/src/lib.rs`):

```rust
pub enum CoreKind { Performance, Efficiency, Unknown }        // :75
pub struct SystemSample { per_core: Vec<f32>, core_kinds: Vec<CoreKind>,
                          core_kinds_resolved: bool, ... }    // :246
```

Recommended:

```rust
pub enum CoreKind { Performance, Efficiency, Super, LowPower, Unknown }

pub enum CoreKindSource {
    IORegistry,        // macOS cluster-type
    SysctlCounts,      // macOS hw.perflevel* only
    CpuCapacity,       // Linux /sys/.../cpu_capacity
    CpuidHybrid,       // Intel CPUID.1A
    Inferred,          // frequency/part heuristics
    None,
}

pub struct CoreInfo {
    pub logical_id: u32,
    pub kind: CoreKind,
    pub confidence: Confidence,   // High | Medium | Low | Unknown
    pub source: CoreKindSource,
    pub cluster: Option<u8>,      // platform cluster id/letter index
    pub max_freq_mhz: Option<u32>,
    pub l2_bytes: Option<u64>,
}

pub struct CoreTopology {
    pub cores: Vec<CoreInfo>,     // same order as per_core
    pub counts: Vec<(CoreKind, u32)>,
    pub source: CoreKindSource,
    pub resolved: bool,           // per-core kinds are authoritative
}
```

`core_kinds_resolved: bool` cannot distinguish "counts only, per-core Unknown" (Medium) from "no
data" (Unknown); replace it rather than adding another bool. `SystemSample` should carry
`core_topology: CoreTopology` and keep `per_core: Vec<f32>` in the same order.

Platform changes:

- macOS: replace `mac_core_kinds` (`crates/uninformer-platform-macos/src/lib.rs:1126-1149`) with an
  IORegistry reader that returns `CoreInfo`; keep the 2-tier fallback but mark it Medium and support
  `hw.nperflevels > 2`. Do not hard-code E-first for the *mapping* path; derive it from ids.
- Linux: read the hybrid PMU `cpus` masks from the documented
  `/sys/bus/event_source/devices/cpu_{core,atom}/cpus` paths (fallback `/sys/devices/...`;
  `crates/uninformer-platform-linux/src/linux.rs:606-642` currently uses the fallback only) and
  validate them (parse both, disjoint, union == online CPUs). Add CPUID.1A as an independent
  cross-check/fallback. Then:
  1. `cpu_capacity` grouping for arm64 (High when distinct),
  2. frequency/part fallback (Low).
- UI: `PROCESS_COLUMNS` is a fixed 8-entry array (`crates/uninformer-ui/src/lib.rs:1444-1453`);
  the core summary needs its own component, and the process table needs a column registry for the
  catalog in `10-column-catalog.md`. The current `sort_column: 2` default
  (`crates/uninformer-ui/src/lib.rs:1962`) is CPU, unlike SI's default (no sort).

---

## 8. Verification commands

macOS (read-only):

```sh
sysctl hw.ncpu hw.physicalcpu hw.logicalcpu hw.nperflevels hw.perflevel0.name \
       hw.perflevel0.logicalcpu hw.perflevel1.name hw.perflevel1.logicalcpu
ioreg -p IODeviceTree -n cpus -r -l -w0 | grep -E 'cpu[0-9]+@|cluster-type|logical-cpu-id|core-count'
# optional corroboration (root):
sudo powermetrics --samplers cpu_power -n 1 | grep -E 'Cluster|active residency'
```

Linux (read-only):

```sh
for c in /sys/devices/system/cpu/cpu[0-9]*; do
  printf '%s cap=%s max=%s\n' "${c##*/}" \
    "$(cat "$c/cpu_capacity" 2>/dev/null)" \
    "$(cat "$c/cpufreq/cpuinfo_max_freq" 2>/dev/null)"
done
ls /sys/bus/event_source/devices/ | grep -E '^cpu_(core|atom)$'   # hybrid presence only
grep -m1 '^flags' /proc/cpuinfo | grep -o 'hypervisor'             # VM check
```

Per-CPU Intel type (compile once, run without root): pin to each CPU with
`sched_setaffinity`, `__cpuid_count(0x1a, 0, &eax, &ebx, &ecx, &edx)`, print
`eax >> 24`; `0x40` = P, `0x20` = E.

---

## 9. References

1. XNU `osfmk/kern/host.c` (host_processor_info, HOST_CPU_LOAD_INFO), `osfmk/kern/processor.c`
   (processor_array), apple-oss-distributions/xnu `main`.
2. Public ioreg dump, MacBookPro18,4 (M1 Pro), gist `freedomtan/bc416bcc8b5bb03b0f14e810b4b72b51`,
   `/cpus` section.
3. chockenberry gist, "Super vs. Performance vs. Efficiency Cores on Apple Silicon M5": the exact
   `ioreg -l -b -p IODeviceTree -r -n cpus | grep cluster-type|logical-cpu-id` commands.
4. exelban/stats issue #3668 (M6): real `AppleARMPE` child dump, `E×6, P×2, M×4`.
5. macmon `src/sources.rs`: `tiers_from_perflevels` (`:933-980`), `cpu_cluster_types`
   (`:1053-1076`), `acc-clusters`/`voltage-states` discovery (`:771-820`).
6. SystemKit `Kit/plugins/SystemKit.swift` (vendored in exelban/stats): `getCPUCores` `:380-489`.
7. Stats `Modules/CPU/readers.swift`: `host_processor_info` `:45-95`, per-cluster averages
   `:127-155`.
8. Linux `drivers/base/arch_topology.c` (v6.12 `:209-254`, `:285-307`; DT parse `:311-325`).
9. Linux `Documentation/ABI/testing/sysfs-devices-system-cpu` (v6.18 `:587-592`);
   `Documentation/scheduler/sched-capacity.rst` (v6.18 `:18-30`, `:59-72`).
10. Linux `arch/x86/include/asm/processor.h` `:112-129`;
    `arch/x86/include/asm/intel-family.h` `:225-229`;
    `arch/x86/include/asm/topology.h` `:117-121`;
    `arch/x86/kernel/cpu/topology_common.c` `:35-51`, `:171-178`;
    `arch/x86/events/intel/core.c` `:6415-6461`, `:7847-7850`;
    `kernel/events/core.c` (v6.18) `:12869-12900`;
    `tools/perf/Documentation/intel-hybrid.txt` (v6.18) `:10-22` (documented `cpus` paths).
