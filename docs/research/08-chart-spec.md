# 08 — System Informer chart rendering: verified specification

Date: 2026-11-30
Reference: System Informer `b6d6255`, clone at `/tmp/systeminformer`. All `path:line`
citations are relative to that checkout.

This document replaces assumptions about SI charts with the behavior in
`phlib/graph.c`, `phlib/include/graph.h`, `phlib/graphstyle.{c,h}`,
`SystemInformer/sysinfo.c`, `syssccpu.c`, `sysscmem.c`, `sysscio.c`,
`SystemInformer/prpgperf.c`, `SystemInformer/proctree.c`, and the ToolStatus/tray
update paths. It then specifies a Rust abstraction for `uninformer-ui`, including
acceptance tests. It does not modify app code.

Corrections to `07-si-interactions-settings.md` are listed in §7.

---

## 1. Fill, baseline, alpha, grid

**The area under every line is filled.** A series is not a bare polyline. Each
series has a fill color (`LineBackColor1/2`) and the renderer fills from the
baseline up to that series' line (`PH_GRAPH_USE_LINE_2` fills a second band from
line 1 to line 1+line 2). Evidence: `phlib/graph.c:613-630` (fill loops),
`graph.c:150-190` (`PhpGetGraphPoint` returns h1 and h1+h2).

Fill modes (`phlib/include/graphstyle.h:28-36`, used at `graph.c:353-397`):

| Mode | Fill alpha / color | Evidence |
|---|---|---|
| `PhGraphFillGradient` (default) | Per-row alpha from **0.30 at the baseline to 1.00 at the line**, over the fill color; on dark backgrounds the ramp is curved, on light backgrounds linear | `graph.c:220-221`, `236-245`, `376-395` |
| `PhGraphFillTranslucent` | Flat **0.25** of the line color over the background | `graph.c:222`, `369-375`; `1899-1906` |
| `PhGraphFillSolid` | Opaque fill color | `graph.c:391-395`, `630-643` |
| `PhGraphFillNone` | Stroke only | `graph.c:630`, `1915-1919` |

Exact gradient formula (`PhpGraphSmoothFillOpacity`, `graph.c:236-245`):

```
t = (row + 0.5) / height              // row 0 is the baseline (bottom)
dark background:  alpha = 0.30 + 0.70 * t^(3/2)
light background: alpha = 0.30 + 0.70 * t
```

So halfway up a dark chart the fill alpha is `0.30 + 0.70 * 0.3536 = 0.547`.
The curve branch is selected by Rec. 601 luma of the background
(`graph.c:228-232`): luma `< 128` is dark.

**Fill color is derived from the line color**, not an independent setting
(`PhGsDeriveFillColor`, `phlib/graphstyle.c:334-346`):

```
dark or transparent background: fill = line / 2 per channel
light background:               fill = min(2 * channel + 125, 255) per channel
```

Both renderers agree on the gradient state (`graph.c:1899-1930`): `Solid` uses
opacity 1.0, `Translucent` 0.25, `None` 0, gradient uses the formula above. Built-in
styles: Default Light/Dark are smooth + motion + gradient + text box 88 %; Classic
is solid; Microsoft is translucent; Hacker is solid (`graphstyle.c:69-112`).

**Baseline and second series.** Line 1 is filled from the bottom baseline to the
line-1 value. With `PH_GRAPH_USE_LINE_2`, line 2's value is *added* to line 1
(`PhpGetGraphPoint`: `f2 = f1 + LineData2[i]`, clamped to 0..1,
`graph.c:150-190`), and the region between line 1 and line 2 is filled with the
second fill color (`graph.c:613-626`). This is a stacked area, not an overlay.

**Grid.** Enabled by `PH_GRAPH_USE_GRID_X | PH_GRAPH_USE_GRID_Y`
(`graph.c:416-470`, `634-700`):

- Vertical line every **20 px** (`GridWidth = 20`, `graph.c:2517`).
- Horizontal line every **0.25 of normalized height** (`GridHeight = 0.25`,
  `graph.c:2518`), suppressed when closer than **10 px**
  (`GridYThreshold = 10`, `graph.c:2520`).
- Default grid color `RGB(0xc7,0xc7,0xc7)` (`graph.c:2516`), overridden per graph
  style (`PhSiSetGraphStyleColors`, `sysinfo.c:1332-1355`).
- Classic renderer paints the grid over the fill (`graph.c:634-700`); the smooth
  renderer blends the grid through the fill so it stays **35 % visible**
  (`PH_GRAPH_SMOOTH_GRID_UNDER_FILL = 0.35`, `graph.c:224`, `1899-1906`,
  `2038-2050`).
- There are **no numeric X-axis labels**; vertical lines are not labelled with time.

The graph's current-value text box is separate from the plot and is drawn over the
fill with per-style opacity (`TextBoxOpacity` 0..100 → alpha =
`opacity * 255 / 100`, `SystemInformer/graphstyles.c:299`); the default is 88 %
= 224/255 (`graph.c:127`, `graphstyle.c:69`).

---

## 2. Series by graph

Colors below are the default `COLORREF` values (`SystemInformer/settings.c:503-508`),
written as RGB.

| Graph | Series (in order) | Stacked? | Default colors | Evidence |
|---|---|---|---|---|
| System CPU | Kernel, User | **Yes**: kernel band 0→K, user band K→K+U | kernel `RGB(0,255,0)` green; user `RGB(255,0,0)` red | `syssccpu.c:143-156`, `sysinfo.c:1350-1352` |
| Per-CPU graphs | Kernel, User per logical CPU | Yes, same as system | same | `syssccpu.c:780-890` |
| System memory | One series: used physical pages (total − available), or commit charge when "show commit in summary" | No | private `RGB(255,119,0)`; physical `RGB(0,128,255)` | `sysscmem.c:320-420`; colors `settings.c:507-508` |
| System I/O (summary) | **One combined series**: read + other + write | No (the three counters are summed before drawing) | `RGB(255,255,0)` for read+other | `sysscio.c:123-180` |
| Process CPU (Performance tab) | Kernel, User | Yes | same as system CPU | `prpgperf.c:180-260` |
| Process memory (Performance tab) | One series: private bytes | No | `RGB(255,119,0)` | `prpgperf.c:278-340` |
| Process I/O (Performance tab) | Read+other, Write | **Yes** | read+other `RGB(255,255,0)`, write `RGB(255,0,119)` | `prpgperf.c:329-395` |
| Process list history cells | CPU: kernel/user stacked; memory: one; I/O: read+other/write stacked | Yes where noted | same | `proctree.c:5150-5360` |
| Disk (ExtendedTools section) | Read, Write | Yes | I/O read/write colors | `plugins/ExtendedTools/etwsys.c:160-230` |
| Tray/toolbar/mini-info | CPU kernel/user; I/O read/write; commit; physical | Yes / single as above | same | `notifico.c:1647-1720`, `plugins/ToolStatus/graph.c` |
| Network (ExtendedTools section) | Receive, Send | **Yes** (Send stacked on Receive) | receive `RGB(255,255,0)`, send `RGB(255,0,119)` (I/O colors) | `plugins/ExtendedTools/etwsys.c:1055-1105` |

Consequences:

- SI never draws kernel and user as two independent overlaid lines; they are one
  stacked total with two bands. The tooltip is the only place both raw values are
  listed separately.
- There is no memory "cache/compressed" series. The system memory chart is used
  memory only, normalized to installed RAM (or commit to commit limit).
- The system I/O summary chart is a single total; the process I/O chart and the
  disk section are the ones that split read vs write.
- The Network section comes from ExtendedTools, not the core: one Receive/Send
  stacked chart, auto-scaled to the observed max with a 1 MiB floor
  (`plugins/ExtendedTools/etwsys.c:1055-1105`). unix-informer should keep the
  same RX-bottom/TX-top order and colors.

---

## 3. CPU percentage, normalization, history

### 3.1 System CPU

Time-based path (`procprv.c:1880-1925`): Windows reports kernel time *including*
idle, so SI first subtracts idle:

```
K' = KernelTime - IdleTime
total = ΔK' + ΔU + ΔI
kernel = ΔK' / total
user   = ΔU  / total
```

`kernel + user <= 1`, and idle is the remainder. Values stored in the history are
**fractions 0..1**, multiplied by 100 only for display/tooltips
(`syssccpu.c:205-215`, `prpgperf.c:255-260`).

Cycle-based path, used when "Enable cycle-based CPU usage" is on
(`procprv.c:2054-2115`, default on at `settings.c:49`):

```
base = 1 - ΔIdleCycles / ΔTotalCycles
totalTimeDelta = ΔK' + ΔU
if totalTimeDelta != 0:
    kernel = base * ΔK' / totalTimeDelta
    user   = base * ΔU / totalTimeDelta
else:
    kernel = user = base / 2
```

The comment block at `procprv.c:2060-2090` explains why per-CPU cycle usage is
not rescaled: the math could exceed 100 %, so per-CPU values stay time-based and
guaranteed `<= 1`. Per-CPU values are `ΔK'i / (ΔK'i+ΔUi+ΔIi)` and
`ΔUi / (same)` (`procprv.c:1905-1918`).

Process CPU (`procprv.c:2980-3020`):

```
kernel = processΔK' / sysTotalTime
user   = processΔU  / sysTotalTime
cpu    = kernel + user
```

`sysTotalTime` is the sum across all logical processors (`procprv.c:2615-2620`,
`2845-2852`), so one busy core on an 8-core machine is ~12.5 % in the CPU column.
The optional "CPU (relative)" column multiplies by the process affinity
population (`proctree.c:4574-4582`), which is why it can read ~100 % for one core.
The process Performance graph uses the same fractions; therefore a multi-threaded
process that saturates all cores totals ~1.0, and a single-core process is a low
band unless fixed scaling is enabled.

### 3.2 Scaling (the graph's y-domain)

| Graph | Default normalization | Optional normalization |
|---|---|---|
| System CPU | 1.0 = 100 % of all cores, fixed | "Enable fixed graph scaling" (`PhCsEnableGraphMaxScale`) divides by the observed maximum of K+U, so the peak fills the chart; labels use the same max | `syssccpu.c:157-197` |
| Process CPU | 1.0 = 100 % of all cores, fixed | same max-scaling option; without it a one-core process is a thin band | `prpgperf.c:198-245` |
| Per-row CPU cell | same fixed 0..1 | same option | `proctree.c:5160-5205` |
| System memory | used / installed pages (or commit / commit limit), fixed full scale | none | `sysscmem.c:355-400` |
| Process memory | value / `PeakPagefileUsage` (fixed per process) | observed max when max-scale is on | `prpgperf.c:286-320` |
| Process list memory cell | value / `max(peakPagefile, commitLimit*PAGE_SIZE/4)` to keep rows comparable | none | `proctree.c:5240-5270` |
| System I/O | value / observed max, floor **1 MiB** | none | `sysscio.c:138-170` |
| Process I/O | value / observed max of (read+other+write) | none | `prpgperf.c:340-380` |
| Per-row I/O cell | value / `max(process peak sum, current system total I/O)` so rows are not all saturated | none | `proctree.c:5275-5345` |
| Disk section | read+write / observed max, floor **1 MiB** | none | `etwsys.c:180-230` |
| Network section | receive+send / observed max, floor **1 MiB** | none | `etwsys.c:1070-1105` |

There is **no per-chart zoom, pan, or user-selectable y-max**. The only control is
the global max-scale toggle.

### 3.3 History length and visible window

- One global history length: `SETTING_SAMPLE_COUNT`, default **200**
  (`settings.c:285`). "Automatic" derives `screen width / 2`, capped at **4096**
  (`main.c:1601-1611`), and is on by default (`settings.c:286`).
- Every provider tick appends one sample to fixed-size circular buffers
  (`procprv.c:2160-2175`; per-process histories at `procprv.c:2975-3012`).
  Default tick is 1 s (`settings.c:352`).
- A graph displays at most
  `PH_GRAPH_DATA_COUNT(width, step) = ceil(width/step) + 1` samples, step = **2 px**
  (`phlib/include/graph.h:373`, `graph.c:2507`, `3569-3575`). At 600 px that is
  301 samples ≈ 5 minutes at 1 Hz; at 1200 px ≈ 10 minutes.
- Newest is at the **right**; the draw loop runs right-to-left
  (`graph.c:466-500`). There is no time-range selector; "window" is a function of
  widget width and sample count.
- When the source has more samples than the widget, the oldest are dropped from
  the draw (`min(DataCount, PH_GRAPH_DATA_COUNT(...))`), not downsampled.

---

## 4. Hover behavior

**No crosshair, no hover dot, no scrub, no legend, no pinned cursor.** The chart
control uses a native tooltip and nothing else:

- `Graph_SetTooltip` creates a `TOOLTIPS_CLASS` window; `WM_MOUSEMOVE` is relayed
  to it (`graph.c:3263-3310`, `3410-3460`).
- On `TTN_GETDISPINFO` the hovered index is
  `(clientWidth - cursorX - 1) / 2` (`graph.c:3233-3245`); the same formula is used
  for mouse events (`graph.c:3352`). Because drawing is right-to-left, index 0 is
  the newest sample at the right edge.
- The page callback fills the tooltip string for that index. Tooltip text is
  cached per index (`GraphState.TooltipIndex`) and only rebuilt when the index
  changes (`prpgperf.c:420-490`).
- Left click is delivered as `GCN_MOUSEEVENT`; System Information uses it to enter
  a section (`sysinfo.c:1028-1038`). Plugin charts use double-click on a point to
  open the process that caused a peak (`plugins/ExtendedTools/etwsys.c:735-750`).
  Dragging does nothing.
- There is no legend. Identity is conveyed by the tooltip strings and the color
  pickers in Options → Graphs. (A legend is a unix-informer addition; see §6.)

Exact tooltip contents:

| Chart | Text | Evidence |
|---|---|---|
| System CPU | `"%.2f% (K: %.2f%, U: %.2f%)"` + `"\n<max-CPU process name (pid): %.2f%>"` + `"\n<time> <date>"` | `syssccpu.c:198-219`, `plugins/ToolStatus/graph.c` max string |
| Per-CPU graph | same, for that CPU | `syssccpu.c:900-940` |
| Process CPU | `"%.2f% (K: %.2f%, U: %.2f%)\n<time> <date>"` | `prpgperf.c:420-438` |
| System memory | `"<size>\n<time> <date>"` (used bytes or commit bytes) | `sysscmem.c:400-430` |
| Process memory | `"<size>\n<time> <date>"` | `prpgperf.c:440-460` |
| System I/O | `"R: <size>\nW: <size>\nO: <size>"` + `"\n<max-I/O process>"` + `"\n<time> <date>"` | `sysscio.c:180-205` |
| Process I/O | `"R: <size>\nW: <size>\nO: <size>\n<time> <date>"` | `prpgperf.c:465-490` |
| Disk | `"R: <size>"` / `"W: <size>"` per point + time | `etwsys.c:708-733` |
| Network | `"R: <size>\nS: <size>"` + `"\n<max-network process>"` + `"\n<time> <date>"` | `etwsys.c:1120-1140` |

Timestamp = localized time, a space, localized date
(`PhFormatDateTime`, `phlib/util.c:2831-2862`), e.g. `14:03:22 11/30/2026`.

Peak label is **not** hover: when `PH_GRAPH_LABEL_MAX_Y` is set the renderer finds
the maximum over the visible samples and draws one label there. Smooth styles draw
a pill above-left of the peak plus a 7 px dot with a background ring
(`graph.c:900-1030`); classic styles draw right-aligned text at the peak height
(`graph.c:1030-1045`). Position is clamped to stay inside the chart and clear of
the top-left value box. There are no other axis labels.

Per-core: with "Show one graph per CPU" checked, SI creates N separate small graph
controls, each its own kernel/user stacked chart (`syssccpu.c:620-770`, `780-890`).
There is **no per-core strip** in SI; a strip is a unix-informer design choice.

---

## 5. Axes and labels

- **No x-axis labels or ticks.** Vertical grid lines only, every 20 px.
- **No y-axis ticks.** A single peak label (plus peak dot) when enabled; otherwise
  none. Values of the hovered point exist only in the tooltip.
- Grid is optional per style (`ShowGrid`) and per chart flags; System Information
  summary view **removes** grid and max label (`sysinfo.c:1050-1080`), section
  view keeps them.
- Domain policy is fixed for CPU and memory (0..1), auto-peak for I/O/disk, and
  optional peak-normalization for CPU/memory via the global "fixed graph scaling"
  toggle. Peak labels format through `PhSiDoubleLabelYFunction` (`value*100` with
  `%`) or `PhSiSizeLabelYFunction` (human size, `settings.c` max-unit)
  (`sysinfo.c:1395-1448`).
- Data-to-pixel mapping: `h = (ULONG)(clamp(v,0,1) * (height - 1))`, i.e. the top
  pixel is reachable at 1.0; classic rounds down (`graph.c:150-190`). Smooth uses
  `v * (height - 1) + 0.5`.
- Stroke width is effectively 1 px classic; smooth coverage radius is 0.75 px for
  charts taller than 40 px, 0.5 px for small/tray/cell charts (`graph.c:1925-1930`).

---

## 6. Rust chart abstraction for gpui-kit

### 6.1 Model

`crates/uninformer-ui/src/widgets/chart.rs` (new module; doc only):

```rust
pub struct Sample {
    pub at: i64,              // unix ms
    pub values: Box<[f32]>,   // raw units; one per series
}

#[derive(Clone, Copy, PartialEq)]
pub enum FillStyle { Gradient, Translucent, Solid, None }

#[derive(Clone)]
pub struct Series {
    pub id: &'static str,
    pub name: SharedString,
    pub color: Hsla,
    /// Fill is derived from `color` exactly like SI: dark bg -> /2, light -> 2c+125.
    pub fill: FillStyle,
    /// true = stacked on the previous visible series; false = own baseline.
    pub stack: bool,
    /// false = stroke only (e.g. a reference line); still participates in stacking math.
    pub area: bool,
}

#[derive(Clone, Copy)]
pub enum YDomain {
    /// CPU: 0..1, fixed.
    Unit,
    /// Memory: 0..total_bytes, fixed.
    Fixed(f32),
    /// I/O, network: 0..observed peak with a floor (SI: 1 MiB).
    AutoPeak { floor: f32 },
}

pub struct ChartModel {
    pub id: ElementId,
    pub series: Vec<Series>,
    pub history: VecDeque<Sample>,   // capacity = history_samples setting
    pub y: YDomain,
    pub window: TimeWindow,          // 60/300/900/3600 s; default 300
    pub hidden: HashSet<&'static str>,
    pub hover: Option<usize>,        // resolved sample index in the visible slice
    pub cursor: Option<usize>,       // scrubbed index; None = live
}
```

Rendering contract:

1. **Slice**: visible = last `min(window_samples, ceil(px_width/2)+1)` samples,
   newest at the right edge. Do not downsample; drop oldest. This matches SI's
   `PH_GRAPH_DATA_COUNT` and right-to-left draw (`graph.h:373`, `graph.c:3569`).
2. **Normalize**: `n = clamp(raw / domain_max, 0, 1)`, NaN -> 0. Fixed domains never
   rescale; `AutoPeak` computes `max(sum of all visible series)` once per frame,
   rounds up to a human step (1/2/5 × 10^k), and applies `floor`.
3. **Stack**: iterate visible series in declaration order; `cum += n`; band for a
   stacked series is `[prev_cum, cum]`, for a non-stacked series `[0, n]` (SI's
   line-2 is always stacked, so unix-informer must be explicit).
4. **Paint order** (bottom to top): background; horizontal grid; vertical grid;
   for each series, fill band; for each series, stroke the cumulative top edge
   (1 px, opaque line color). Grid must remain 35 % visible through fills when
   `FillStyle::Gradient`, matching `PH_GRAPH_SMOOTH_GRID_UNDER_FILL`.
5. **Fill gradient**: baseline alpha 0.30, top alpha 1.00; dark background uses
   `t^(3/2)`, light uses linear. If gpui's `paint_path` cannot take per-vertex
   alpha, paint the band in 8 horizontal slices with alpha sampled at slice
   midpoints (maximum error < 0.02), or use a `canvas` scanline fill like SI. A
   single flat alpha is **not** acceptable: it loses the signature SI look.
6. **Peak label**: find max of the cumulative top over the visible slice; draw a
   7 px dot plus a 1 px ring and a pill with the formatted value (smooth styles)
   or right-aligned text (classic). Skip entirely when the max is zero.
7. **Hover**: nearest sample by x; tooltip lists timestamp (`%H:%M:%S %x`) and
   each visible series' raw formatted value; no tooltip outside the plot area.
8. **Scrub**: on mouse-down in the plot, freeze `cursor` at the nearest index;
   sampling continues in the background; the cursor line and tooltip show the
   frozen sample; `Live`/End or pointer leaving the right edge clears it.
9. **Legend** (extension): chips from `series`; toggling removes a series from the
   visible set and recomputes stacking; at least one series stays visible.
10. **Time window** (extension): `window` only changes the visible slice; the
    ring buffer and sampler are untouched.

Per-row sparkline variant (`widgets/sparkline.rs`):

```rust
pub struct Sparkline {
    pub values: Vec<f32>,        // 1 or 2 series, already normalized or normalize by peak
    pub colors: [Hsla; 2],
    pub stacked: bool,
    pub scroll_offset: f32,      // 0..2 px animation, optional
}
```

Contract: 2 px per sample, `width - 1` leaves one sample of scroll-in space
(`proctree.c:5138-5145`), no grid, no labels, no tooltip inside the cell, height
14 px, 1 px stroke, gradient fill at small size (SI still fills; `fillCurve` only
changes gamma). Render without allocation per frame: reuse a `Vec<Point<Pixels>>`
owned by the cell state or paint directly into a `canvas` closure.

### 6.2 gpui-kit mapping

| Concern | API | Notes |
|---|---|---|
| Plot + fill + grid | `gpui::canvas` (`PathBuilder`, `paint_path`) or `component::chart::AreaChart` | AreaChart gives one fill color, hover tooltip and crosshair but no per-series stacked bands or gradient alpha; use canvas for parity, AreaChart for simple single-series charts |
| Hover tooltip | `AreaChart::interactive(true).tooltip_title/.tooltip_value` for simple charts; custom `on_mouse_move` + absolute tooltip div for full parity | SI has no crosshair; crosshair is our addition |
| Legend | `h_flex` of `Button`/`Tag` chips with color dot | not in SI |
| Range selector | `component::button` segmented group | not in SI |
| Time formatting | `chrono`/`time` local time, seconds precision | SI shows time then date |
| Scrub | `on_mouse_down`/`on_mouse_up` + shared `ScrubState` | sampling never pauses |

### 6.3 Acceptance tests and visual checks

| # | Test | Expected |
|---|---|---|
| 1 | 600 px chart, 1 s samples, 300 s window | exactly 300 points; newest at `x = width - 0.5`; point 1 at `x = width - 2.5` |
| 2 | CPU kernel 0.30, user 0.20, `Unit` | kernel top at 30 % height; user top at 50 %; user band fills 30–50 %; total never > 100 % |
| 3 | CPU 1.0 at 200 px height | line at `y = 1` (top pixel), not clipped |
| 4 | `AutoPeak` with visible peak 3.7 MiB | domain 5 MiB (nice round); peak label reads `3.70 MB`; lowering the peak later does not rescale until the window leaves the old peak |
| 5 | Gradient fill on dark bg at t=0.5 | alpha 0.547 ± 0.02; at baseline 0.30 ± 0.02; at top 1.00 |
| 6 | Grid visibility through gradient | grid pixel differs from fill by ≥ 30 % of its unfilled contrast (35 % rule) |
| 7 | Hover at `x = width-1`, `width-3`, left of oldest | indices 0, 1, None; no tooltip outside plot |
| 8 | Tooltip values | raw values, not normalized; timestamp equals sample `at` formatted local time |
| 9 | Hide "User" via legend | user band removed, kernel band keeps its own value and baseline; total recomputed; cannot hide the last series |
| 10 | Scrub | sampling counter increases while cursor frozen; `Live` returns to newest; status shows `SCRUB hh:mm:ss` |
| 11 | Range change 5 m → 1 h | point count changes, sampler generation unchanged, no gap at the join |
| 12 | Sparkline 90 points, 180 px | 2 px/sample, no grid/labels/tooltip, render < 200 µs, zero heap allocations per frame |
| 13 | 2× DPI screenshot | 1 px strokes are crisp; no banding in the gradient (≤ 1 visible step); peak pill stays inside bounds |
| 14 | Accessibility | chart exposes a label such as `"CPU, last 5 minutes, current 23.4%, peak 91.2%"`; tooltip text is reachable as text |
| 15 | Empty/NaN | empty history shows the empty state; NaN samples render as 0 without breaking the path |

---

## 7. Corrections to document 07

These statements in `07-si-interactions-settings.md` are superseded by the source
above:

1. **No crosshair or hover dot in SI.** §8.5's row "Hover crosshair + tooltip"
   should read: SI has a tooltip only (`graph.c:3233-3245`); the crosshair,
   shared-series hover and scrub are unix-informer additions.
2. **No legend in SI.** §8.5's "Legend / series toggle" is an addition; SI conveys
   series identity only through tooltip text and the color settings.
3. **Per-core is N separate graphs, not a strip.** §8.5's "Per-core strip" row
   should cite `syssccpu.c:620-770` ("Show one graph per CPU" creates one control
   per CPU), and the strip is our own design.
4. **Network is a stacked RX/TX chart, provided by ExtendedTools.** §5.1's
   "plugins append … Network" is correct; the chart is Receive bottom, Send top,
   auto-scaled with a 1 MiB floor (`etwsys.c:1055-1105`), not a flat table-only
   feature.
5. **System I/O summary is one combined series**, not read/write stacked
   (`sysscio.c:123-180`). The process I/O chart and the Disk section are the
   stacked ones (`prpgperf.c:329-395`, `etwsys.c:160-230`).
6. **SI has no y-axis ticks**, only a single peak label + dot in smooth styles and
   right-aligned text in classic (`graph.c:900-1045`). Any axis labels in our UI
   are an addition and must not be described as SI parity.
7. **The Statistics window has no tabs.** It has a summary stack and a rail + right
   composite; see §8. Any "section tabs" wording is superseded.
8. **Fill is not a flat 18 % tint.** Default is a 0.30→1.00 alpha gradient whose
   color is derived from the line color (`graph.c:236-245`,
   `graphstyle.c:334-346`). §8.5's `.fill(color.opacity(0.18))` produces a
   different look; either accept the deviation explicitly or implement the SI
   gradient.

---

## 8. System Informer "Statistics" window layout (verified)

The System Information / Statistics UI is **not** a tabbed page. It is one top-level
resizable window (`IDD_SYSINFO` is an empty dialog template, `SystemInformer.rc:654-661`)
whose contents are dynamically created graph controls and per-section child dialogs. The
window runs on its own thread and is a singleton: `PhShowSystemInformationDialog` reuses
the existing window and sends it an activate message (`sysinfo.c:277-306`).

There are two views, `SysInfoSummaryView` and `SysInfoSectionView` (`sysinfo.c:62-64`).

### 8.1 Summary view (the landing state)

Every section is a **full-width graph stacked vertically**, all sharing the available
height equally. There are no tabs, no left rail, and no separate description column. A
text panel is drawn *inside* the left side of each graph over a fade-out, not beside it:

- Layout: `PhSipLayoutSummaryView`, `sysinfo.c:2381-2465`:
  `graphHeight = (availableHeight - GraphPadding*(N-1)) / N`; each graph is
  `(WindowPadding, y, availableWidth, graphHeight)`; y advances by
  `graphHeight + GraphPadding`.
- The graph is created with `GC_STYLE_FADEOUT | GC_STYLE_DRAW_PANEL` and
  `FadeOutWidth = PanelWidth + 50` (`sysinfo.c:1619-1645`, `include/sysinfop.h:20`).
- The panel callback supplies only a **title** and **subtitle**:
  CPU → `"CPU"` / `"23.4%"`; Memory → `"Memory"` / `"61%\n9.8 / 16.0 GB"`;
  I/O → `"I/O"` / `"R+O: 1.2 MB/s\nW: 300 KB/s"`; per-device panels supply device name
  and current rates (`syssccpu.c:220-236`, `sysscmem.c:453-500`, `sysscio.c:198-218`,
  `plugins/HardwareDevices/diskgraph.c:881-905`, `netgraph.c:900-925`).
- Rendering of the panel: `PhSipDefaultDrawPanel`, `sysinfo.c:2080-2190`: title in the
  medium font, subtitle in the small font, `DT_END_ELLIPSIS` in section view and
  free overflow in summary; smooth styles put a chip behind the title block.
- Summary view **removes grid lines and the max label** from every graph
  (`sysinfo.c:1050-1080`) and uses the chart's normal fill/stroke (see §1-§5).
- Clicking anywhere on a summary row enters that section: the graph reports
  `GCN_MOUSEEVENT` on left down (`sysinfo.c:1028-1038`, `1145-1155`), and the graph's
  `WM_NCLBUTTONDOWN` also calls `PhSipEnterSectionView` (`sysinfo.c:2877-2889`).

```
Summary (no tabs, no rail)
┌ System Information ─────────────────────────────────────────────┐
│ ┌─────────────────────────────────────────────────────────────┐ │
│ │ CPU        [kernel+user stacked graph, full width]           │ │
│ │ 23.4%      title + value over fade                           │ │
│ ├─────────────────────────────────────────────────────────────┤ │
│ │ Memory     [one used-memory graph, full width]               │ │
│ │ 61%       9.8 / 16.0 GB                                      │ │
│ ├─────────────────────────────────────────────────────────────┤ │
│ │ I/O        [one combined R+O+W graph, full width]            │ │
│ │ R+O: …    W: …                                               │ │
│ └─────────────────────────────────────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────┘
```

### 8.2 Section view (the selected-item layout)

Clicking a section switches to section view. This is the layout with a **left column of
small graphs + short labels, exactly one current section, and a large composite pane on
the right**. There is no top tab strip and no right-side prose.

Geometry (`PhSipLayoutSectionView`, `sysinfo.c:2472-2585`):

```
WindowPadding = 7 px, SmallGraphWidth = 48 px, SmallGraphPadding = 5 px,
SeparatorWidth = 2 px, PanelWidth = 10 * average character width of the medium font
(≈70-80 px at 96 DPI), all DPI-scaled (include/sysinfop.h:20-29, sysinfo.c:1545-1573).

rail graph height = (availableHeight - SmallGraphPadding*N) / (N + 1)
                    capped at SectionViewGraphHeight
SectionViewGraphHeight = 3 + MediumFontHeight + 3 + FontHeight + 2 + FontHeight + 3 + 2
= MediumFontHeight + 2*FontHeight + 13   (sysinfo.c:1563-1575)
```

For each section, two windows are placed per row:

- graph at `(WindowPadding, y)`, size `SmallGraphWidth × graphHeight` (48 px wide);
- panel at `(WindowPadding + SmallGraphWidth, y)`, size
  `SmallGraphPadding + PanelWidth × graphHeight` (≈75 px wide);
- `y += graphHeight + SmallGraphPadding` for the next entry;
- the Back control occupies one more row at the bottom (`RestoreSummaryControl`);
- a 2 px separator is placed at `WindowPadding + 48 + 5 + PanelWidth + WindowPadding - 7`;
- the **right container** starts after the separator and hosts the current section's
  child dialog at full remaining width (`sysinfo.c:2538-2585`).

```
Section view (the real SI Statistics layout)
┌ System Information ─────────────────────────────────────────────────────────┐
│ 48px   5    ~75px        2px │ right container (rest of window)             │
│ ┌────┐ ┌─────────────┐       │ ┌ CPU ────────────────────── <CPU name> ───┐ │
│ │CPU │ │ CPU         │       │ │  [one large CPU graph]                   │ │
│ │graf│ │ 23.4%       │       │ │  (or N per-CPU graphs in a grid when     │ │
│ ├────┤ ├─────────────┤       │ │   "Show one graph per CPU" is checked)   │ │
│ │MEM │ │ Memory      │       │ ├──────────────────────────────────────────┤ │
│ │graf│ │ 61%         │       │ │ System | CPU | Topology | Hardware       │ │
│ │    │ │ 9.8/16.0 GB │       │ │ label/value groups (no prose)            │ │
│ ├────┤ ├─────────────┤       │ └──────────────────────────────────────────┘ │
│ │I/O │ │ I/O         │       │                                              │
│ │graf│ │ R+O … W …   │       │  (right pane is the current section's own    │
│ └────┘ └─────────────┘       │   dialog: graphs + numeric panels)          │
│ ┌──────────────────────┐     │                                              │
│ │        Back          │     │                                              │
│ └──────────────────────┘     │                                              │
└──────────────────────────────────────────────────────────────────────────────┘
```

Selection and hover (`sysinfo.c:1992-2045`, `2598-2618`, `2851-2888`):

- Exactly one `CurrentSection`; it is drawn with the theme's `TREIS_SELECTED` state.
- Hovering the small graph sets `GraphHot`; hovering the panel sets `PanelHot`; the
  current item under the pointer uses `TREIS_HOTSELECTED`, other hovered items `TREIS_HOT`.
- Without theme support: current = window brush, hot = `COLOR_HOTLIGHT`.
- Focus (`HasFocus`, keyboard focus ring) is separate from selection; arrow keys move
  focus without changing `CurrentSection`; Space/Enter activates the focused item.
- Clicking a rail **graph** calls `PhSipEnterSectionView` (`WM_NCLBUTTONDOWN`, `sysinfo.c:2877-2889`); the panel itself has no click-to-enter handler. Space/Enter on a focused panel does activate its section (`sysinfo.c:2970-2982`). The right pane's previous dialog is hidden and the new section's dialog is created lazily on first activation (`sysinfo.c:2654-2684`).

Back: the Back control at the bottom of the rail, plus Backspace and Alt+Left
(`SystemInformer.rc:2697-2708`, `sysinfo.c:871-875`, `2960-2982`) restore summary view.
Right-clicking a rail section opens Move Up / Move Down (`sysinfo.c:200-270`,
`2890-2898`); order is stored in `SysInfoSectionOrder` (`sysinfo.c:103-160`).

Keyboard: digits 1–9 activate the Nth section (`sysinfo.c:922-930`); Up/Left and
Down/Right move focus through the rail and to the Back control
(`sysinfo.c:2803-2832`, `2970-3000`); Space/Enter enter the focused section.

### 8.3 What the right pane contains, per item

The right pane is a **composite**, not always a single chart. It is the section's own
dialog template, stretched into the container:

| Section | Right-pane composition | Evidence |
|---|---|---|
| CPU | Title + CPU name (top right); one large graph, or an N-way grid of per-CPU graphs when "Show one graph per CPU"; bottom panel with four groups: System (processes/threads/handles/uptime), CPU (context switches/interrupts/DPCs/system calls deltas), Topology (cores/sockets/logical/latency), Hardware (L1/L2/L3). | `IDD_SYSINFO_CPU` 316×195, `SystemInformer.rc:1190-1200`; panel `IDD_SYSINFO_CPUPANEL` 506×86, `.rc:1202-1248`; layout `syssccpu.c:410-440`; grid `PhSipLayoutCpuGraphs`, `syssccpu.c:645-740` |
| Memory | Title + "N installed"; **two** full-width stacked graphs with their own labels: commit charge and physical memory, split evenly; a 40 px memory composition bar; bottom panel with Commit charge, Physical memory, Paged pool, Non-paged pool, Memory lists (standby priorities 0-7), Paging, Mapped I/O, Hardware. | `IDD_SYSINFO_MEM` 316×250, `.rc:1397-1405`; `PhSipLayoutMemoryGraphs`, `sysscmem.c:776-860`; panel `IDD_SYSINFO_MEMPANEL` 488×171, `.rc:1294-1395` |
| I/O | Title; **three** full-width stacked graphs with labels: read bytes, write bytes, other bytes; bottom panel with I/O deltas and I/O totals. | `IDD_SYSINFO_IO` 316×187, `.rc:1411-1418`; `sysscio.c` layout; panel `IDD_SYSINFO_IOPANEL` 276×75, `.rc:1424-1458` |
| Disk (ExtendedTools) | Title; one combined read/write graph (stacked bands); 38 px panel with Reads/Writes deltas. | `IDD_SYSINFO_DISK` 315×186, `ExtendedTools.rc:262-270`; `IDD_SYSINFO_DISKPANEL`, `.rc:131-144` |
| Network (ExtendedTools) | Title; one combined receive/send graph (stacked bands); 38 px panel with receive/send deltas. | `IDD_SYSINFO_NET` 315×186, `.rc:289-299`; `IDD_SYSINFO_NETPANEL`, `.rc:274-287` |
| GPU (ExtendedTools) | Title + a **comma-joined name of every adapter**; **three or six vertically stacked full-width graphs** (GPU utilization, dedicated memory, shared memory, and — when supported — power, temperature, fan RPM), each with a one-line label; 38 px panel with Dedicated/Shared current+limit and `Nodes` / `Details` buttons. | `IDD_SYSINFO_GPU` 315×186, `.rc:178-193`; `IDD_SYSINFO_GPUPANEL`, `.rc:195-211`; graph rects `gpusys.c:475-520`; name `EtpGpuGetNameString`, `gpusys.c:1484-1525` |
| Per-device Disk / NIC / GPU / RAPL (HardwareDevices) | Each device is its **own section**, hence its own rail entry and its own right-pane dialog with an `IDC_DEVICENAME` header, device-specific graphs and a device panel. | per-device registration loops `plugins/HardwareDevices/main.c:170-250`; init `diskgraph.c:908-928`, `netgraph.c:932-952`, `gpugraph.c:82-107`; dialogs `IDD_DISKDRIVE_DIALOG` 315×186, `IDD_NETADAPTER_DIALOG` 315×186, `IDD_GPUDEVICE_DIALOG` 315×186, `HardwareDevices.rc:101-113`, `156-212` |

Exact `.rc` control layout (abridged, coordinates in dialog units):

```
IDD_SYSINFO              424x248, empty body                      (SystemInformer.rc:654-661)
IDD_SYSINFO_CPU          316x195
  IDC_CPUNAME            41,4   274x16   right-aligned CPU name
  IDC_TITLE               0,0    37x21   "CPU"
  IDC_GRAPH_LAYOUT        0,22  315x82   invisible layout guide; graph created here
  IDC_LAYOUT              0,105 315x88   invisible layout guide; panel dialog anchored here
IDD_SYSINFO_CPUPANEL     506x86
  Utilization / Speed / Virtualization at y=0..15
  System (0,17 97x55), CPU (101,17 136x55), Topology (241,17 109x55),
  Hardware (354,17 97x55); "Show one graph per CPU" 0,76 96x10
IDD_SYSINFO_MEM          316x250
  IDC_COMMIT_L 111,1; IDC_PHYSICAL_L 111,7; IDC_TOTALPHYSICAL 127,4 188x16
  graph guide 0,22 315x51; panel guide 0,74 315x175
IDD_SYSINFO_IO           316x187
  IDC_IOREAD_L 111,1; IDC_IOWRITE_L 111,7; IDC_IOOTHER_L 111,14
  graph guide 0,22 315x84; panel guide 0,109 315x78
ExtendedTools:
IDD_SYSINFO_GPU          315x186
  IDC_TITLE 0,0 72x21; IDC_GPUNAME 83,4 232x16
  IDC_GRAPH_LAYOUT 0,22 315x121 (3 or 6 stacked graph controls)
  IDC_PANEL_LAYOUT 0,146 315x39; labels GPU/Dedicated/Shared/Power/Temp/Fan at x=73
IDD_SYSINFO_DISK/NET     315x186, one combined graph + 38 px panel
HardwareDevices:
IDD_DISKDRIVE_DIALOG / IDD_NETADAPTER_DIALOG / IDD_GPUDEVICE_DIALOG  315x186,
  device header + graph(s) + device panel, one section per device
```

Important distinction about multiple devices:

- The core/ExtendedTools sections are **aggregated**: one GPU section for all adapters
  (name string joins them, counters are global), one Disk section, one Network section.
  They are *not* one rail entry per adapter (`gpusys.c:1484-1525`).
- The HardwareDevices plugin creates **separate rail entries per present device**:
  every GPU, disk, NIC and RAPL package gets `Pointers->CreateSection`
  (`main.c:170-250`). That is the only SI configuration that matches "separate entries
  for each GPU/NIC/disk". Their `section.Name` is initialized to the static string
  "Unknown" (`diskgraph.c:913`, `netgraph.c:949`); the visible identity comes from the
  panel title (device name) drawn in the rail, and from `IDC_DEVICENAME` in the right
  pane. Move Up/Down and the saved section order therefore operate on entries whose
  internal names collide; unix-informer must use stable unique IDs instead.

### 8.4 Window mechanics

- One singleton window, created on a dedicated thread (`sysinfo.c:277-340`); opened by
  Ctrl+I / toolbar / View, optionally with an initial section name.
- Non-modal, resizable, maximize/minimize, always-on-top option; F11 full screen;
  F5 refresh; F6/Pause toggle update (`SystemInformer.rc:2697-2709`, `sysinfo.c:871-920`).
- Placement and state persist: `SysInfoWindowPosition`, `SysInfoWindowSize`,
  `SysInfoWindowState`, `SysInfoWindowAlwaysOnTop`
  (`include/phsettings.h:517-523`; load `sysinfo.c:735-746`; save `762-772`, `3091-3096`).
- Active section persists by **section name** (`SysInfoWindowSection`): saved on window
  destroy, restored on init, overridden by an explicit open-section request
  (`sysinfo.c:740-750`, `762-770`, `1206-1228`).
- Rail order persists (`SysInfoSectionOrder`, comma-separated names,
  `sysinfo.c:103-160`).
- Other per-window state: `SysInfoScrollEnabled`, `SysInfoMinimumGraphHeight`,
  `SysInfoWindowOneGraphPerCpu`, `SysInfoShowCpuSpeedMhz`,
  `SysInfoShowCpuSpeedPerCpu` (`include/phsettings.h:513-518`).
- No per-section geometry and no per-section time range are persisted.

### 8.5 Process Performance tab: same chart grammar, different layout

`IDD_PROCPERFORMANCE` is 260×260 with three vertically stacked group boxes, each holding
one graph: CPU (7,7,246×74), Private bytes (7,86,246×77), I/O (7,164,246×89); each graph
is `PhGraph` at `(105, y, 50×14)` inside its group box (`SystemInformer.rc:856-868`).
There is **no left graph/description rail** and no sidebar in the process Performance
tab; it is a single column of graph-in-groupbox blocks, with the current numeric value
drawn as the graph's text box (`prpgperf.c:250-430`). It shares the global graph style
and renderer, not a per-tab style.

---

## 9. Persistence model for charts and statistics

### 9.1 What SI actually persists

| State | Scope | Mechanism / evidence |
|---|---|---|
| Graph style (light style id, dark style id, custom style JSON, color mode) | **Global**, all graphs | `GraphStyles`, `GraphStyleLight`, `GraphStyleDark`, `GraphColorMode` (`phsettings.h:701-704`, `graphstyles.c:179-204`) |
| Smooth / motion / fill / text-box opacity / grid / colors | **Global** per style | `PH_GRAPH_STYLE` (`graphstyle.h:48-69`); applied through `PhSiSetColorsGraphDrawInfo` (`sysinfo.c:1332-1391`) |
| History length | **Global** | `SampleCount` + `SampleCountAutomatic`, default 200 / auto screen-width/2 (`settings.c:285-286`, `main.c:1601-1611`) |
| Time window | **None** | Window = widget width / 2 px per sample; no range setting (`graph.h:373`, `graph.c:3569-3575`) |
| System Info window geometry/state/always-on-top | **Per window** (singleton) | `SysInfoWindowPosition/Size/State/AlwaysOnTop` (`phsettings.h:517-523`) |
| Selected Statistics item | **Per window**, by section name | `SysInfoWindowSection`, saved on destroy, restored on open (`sysinfo.c:740-770`) |
| Section order | **Per window** | `SysInfoSectionOrder` (`sysinfo.c:103-160`) |
| CPU one-graph-per-CPU, summary scroll, min graph height | **Per window** | `SysInfoWindowOneGraphPerCpu`, `SysInfoScrollEnabled`, `SysInfoMinimumGraphHeight` (`phsettings.h:513-518`) |
| Process properties geometry + active page | **Global across all process windows**, not per process | `ProcPropPosition/Size/Page` (`phsettings.h:467-469`, `procprp.c:1111-1131`, `2084-2086`) |
| Per-process Performance graphs | Use the **global** style; no per-process style or range | `prpgperf.c:183-200` calls `PhSiSetColorsGraphDrawInfo` |
| Toolbar/tray graph selection | Global | `ToolbarGraphConfig`, tray icon list (`plugins/ToolStatus/graph.c`, `notifico.c`) |

Per-graph render-option overrides exist (`GCM_SETRENDEROPTIONS`, `Graph_SetRenderOptions`,
`graph.h:284`), but the only caller is the style-editor preview (`graphstyledlg.c:354`).
Every application graph follows the global style.

### 9.2 Recommended model for unix-informer

Three tiers, with different keying:

1. **Global defaults** (`config.toml`): chart style (palette, fill mode, grid, stroke
   width, text opacity), history capacity, default time range, legend visibility,
   max-scale policy, per-row sparkline on/off. These are user preferences, not window
   state; changing them updates every chart immediately.
2. **Per-window state** (`layout.json`, key `monitor`): window bounds/state, active
   Statistics item, rail order, per-window time range, paused view, optional per-device
   group expansion. The Statistics window is a singleton, so one key is enough. If
   multiple monitor windows are ever allowed, key by window UUID.
3. **Per-process ephemeral state** (in memory): details-window bounds and active tab
   keyed by `ProcessKey` for the session; process performance graph range. Never write
   `ProcessKey` (pid+start) to disk: PID reuse makes it stale. If a durable per-app
   preference is needed (for example a preferred graph range for a known executable),
   key it by **executable identity** — `path + cdhash` on macOS, `path + inode/dev` on
   Linux — never by PID. SI itself keys notes/defaults by executable identity
   (`plugins/UserNotes`), not by process.

Concrete files:

```toml
# config.toml (global)
[charts]
style = "default-dark"        # named style id
fill = "gradient"             # gradient | translucent | solid | none
smooth = true
motion = true
grid = true
text_opacity = 0.88
history_samples = 200         # 0 = automatic (screen width / 2, cap 4096)
default_range_seconds = 300
max_scale = false
legend = true

# layout.json (per window)
{
  "schema": 1,
  "monitor": {
    "bounds": {"x": 120, "y": 90, "w": 1180, "h": 760},
    "active_item": "cpu",
    "order": ["cpu", "memory", "io", "gpu:0", "disk:0", "nic:en0"],
    "range_seconds": 300,
    "paused": false
  },
  "details": {}
}
```

Rules:

- Global chart style applies to the Statistics window, the details Performance tab, the
  tray icon, and per-row sparklines; no per-chart style overrides in the UI.
- The time range is **our addition**. SI has a fixed history; we expose a dropdown
  (1 m / 5 m / 15 m / 1 h) with a global default and a per-window override, and persist
  only the override. Changing it must never stop sampling or drop the ring buffer.
- Active Statistics item and rail order are per-window; they are saved on window close,
  restored on open, and overridden by an explicit "open CPU" action.
- Device identity in the rail must be a stable string
  (`gpu:<registry-id>`, `disk:<bsd-name>`, `nic:<interface>`), never an index alone;
  SI's per-device "Unknown" names and index-based order are a bug to avoid.
- Details windows: keep bounds/tab in memory keyed by `ProcessKey`; do not restore them
  across launches (03-architecture §5.4). If per-app chart preferences are added later,
  key them by executable identity in `config.toml`, not by process key.

### 9.3 Corrections to the earlier UI spec

The unix-informer System Monitor must use the **rail + right composite** structure
described in §8.2, not a top tab strip. Any prior "section switcher as tabs" statement is
superseded: sections are a left column of small graphs with title/value labels, one
selected item, Back at the bottom, and the right pane shows that item's graphs plus its
numeric panel. A horizontal tab bar is not SI's pattern for this window.


---

## 10. Contradictions and record corrections

The director's paraphrases contained assumptions that the source does not support. The
record, by source:

| Paraphrase | SI reality (evidence) | Status |
|---|---|---|
| "Left sidebar with a graph plus descriptive text; right side a large chart" | Section view has a left rail of 48 px graphs + ~75 px panels containing a **title and a short numeric value** (no prose), and the right pane is the current section's **composite dialog**: 1–6 graphs plus numeric label/value groups (`sysinfo.c:2472-2585`, `2598-2618`; `IDD_SYSINFO_CPU/MEM/IO`, `ExtendedTools.rc:178-211`). Summary view has no rail at all: full-width stacked graphs with the title/value drawn over a fade inside each graph (`sysinfo.c:2381-2465`, `2080-2190`). | Partially correct: "left graph + short label" yes; "description sidebar" and "one large chart" no. |
| "Separate blocks/entries per GPU, NIC, disk" | Core/ExtendedTools expose **one aggregated GPU section, one Disk section, one Network section** (`gpusys.c:1484-1525`, `etwsys.c:77-89`). Separate per-device rail entries exist only when the **HardwareDevices** plugin registers one section per present device (`HardwareDevices/main.c:170-250`, `diskgraph.c:908-928`, `netgraph.c:932-952`, `gpugraph.c:82-107`). | Only true with HardwareDevices; false for the default Statistics window. |
| "Exactly one active item" | Correct: one `CurrentSection`, selected with the theme's selected state; hover is separate (`sysinfo.c:1992-2045`, `2598-2618`). | Correct. |
| "Right side has a large chart/block" | Right pane is a **composite per section**: CPU = 1 graph or N per-CPU grid + 4 panels; Memory = 2 stacked graphs + 40 px bar + 8 panels; I/O = 3 stacked graphs + 2 panels; GPU = 3 or 6 stacked graphs + panel; Disk/Network = 1 combined graph + panel (`sysinfo.c:1563-1575`; `sysscmem.c:776-860`; `sysscio.c`; `gpusys.c:475-520`; `ExtendedTools.rc:131-299`). | "Large block" yes; "single chart" no. |
| "SI has a time-range selector / settings scope like described" | SI has **no time-range control, no zoom, no pan**. Visible window = widget width / 2 px per sample, capped by global `SampleCount` (`graph.h:373`, `graph.c:2507`, `3569-3575`, `settings.c:285-286`). Graph style and history are **global**; window geometry, section order and active section are **per Statistics window**; process property geometry/active page are **global across all process windows**; no per-process chart style or range exists (`phsettings.h:467-469`, `513-523`, `701-704`; `procprp.c:1111-1131`, `2084-2086`). | False for SI. A range dropdown is **our** product choice, persisted as a per-window override with a global default. |
| "The left-side graph + description pattern is Stats.app" | Discarded. The Stats.app clone was consulted only to reject it; every layout claim here is from `/tmp/systeminformer` (`SystemInformer/sysinfo.c`, `.rc`, section callbacks). | Record corrected. |
| "Tabs for Statistics sections" | SI uses no tab strip in this window. Summary stacks full-width graphs; section view is rail + right composite; Back/Backspace returns to summary; digits 1–9 activate sections; arrows move rail focus (`SystemInformer.rc:2697-2709`, `sysinfo.c:922-930`, `2381-2585`, `2760-3030`). | False; tabs are not SI's pattern. |

Product choices, explicitly not SI parity:

1. **Per-device rail entries with stable IDs** (`gpu:<id>`, `disk:<id>`, `nic:<id>`) even
   when the backend aggregates; SI only does this via HardwareDevices and its internal
   names collide ("Unknown").
2. **Time-range dropdown** (1 m/5 m/15 m/1 h) with a global default and per-window
   override; SI has no range control.
3. **Legend and hover crosshair/scrub**; SI has tooltip only, no legend, no scrub, no
   crosshair (§4).
4. **Flat fill option**; SI's default is the 0.30→1.00 gradient. If we choose flat 18 %,
   it is a deviation, not parity.

### 8.6 gpui-kit mapping for the Statistics window

| SI element | SI evidence | gpui-kit 0.11 | Target file | Acceptance behavior |
|---|---|---|---|---|
| Singleton window | `sysinfo.c:277-340` | `gpui_kit::open_window`; `WindowHandle::activate_window` on repeat open | `pages/monitor.rs`, `window_manager.rs` | Ctrl+I / toolbar / rail open focuses the existing window; never a second instance; closing hides, does not quit. |
| Summary view | `sysinfo.c:2381-2465` | `Scrollable` + `v_flex`; one `Chart` per section full width; `h_flex` overlay at left with title + value | `pages/monitor.rs` | Sections share height equally; title/value over a fade; grid and max label hidden in summary; clicking anywhere enters that section. |
| Left rail | `sysinfo.c:2472-2585` | `h_flex`: `v_flex` rail (48 px chart + ~75 px panel per row, `Back` last) + `v_flex` detail pane; `resizable` optional | `pages/monitor.rs`, `widgets/rail.rs` | Graph is 48 px wide; panel shows title + 1–3 short values; exactly one `selected` item; hover is a separate `hot` state; no text wrapping beyond ellipsis. |
| Selection/hover | `sysinfo.c:1992-2045`, `2598-2618` | `Button`/custom row with themed selected and hover backgrounds | `widgets/rail.rs` | Selected uses accent border/background; hover is lighter; selection survives refresh; arrow keys move focus without changing selection until Space/Enter. |
| Active item persistence | `sysinfo.c:740-770` | `cx.spawn` save on window close; `layout.json` | `uninformer-persist/src/layout.rs` | Reopening restores the active item by stable ID; `Open CPU` overrides it; missing item falls back to the first. |
| Back | `sysinfo.c:871-875`, `2960-2982` | ghost `Button` with `IconName::ChevronLeft` + `Kbd` hint | `pages/monitor.rs` | Back/Backspace/Alt+Left returns to summary; focus moves to the previously active rail item. |
| CPU right pane | `IDD_SYSINFO_CPU`, `syssccpu.c:410-440` | `v_flex`: title line + `Chart` (or `grid_layout` of N charts) + 4 `group_box` panels | `pages/monitor.rs`, `panels/cpu.rs` | CPU name top-right; one graph by default; per-CPU grid toggles live; panel values are label/value rows, 11 px, right-aligned values. |
| Memory right pane | `IDD_SYSINFO_MEM`, `sysscmem.c:776-860` | `v_flex`: two `Chart`s, 40 px `canvas` bar, 8 `group_box` panels | `panels/memory.rs` | Two graphs split the graph area evenly; each has its own label; bar shows composition; no prose. |
| I/O right pane | `IDD_SYSINFO_IO`, `sysscio.c` | `v_flex`: three `Chart`s + 2 panels | `panels/io.rs` | Read/write/other stacked vertically; shared y-scale policy must be stated (SI scales each graph independently from the same combined max). |
| GPU right pane | `gpusys.c:475-700`, `IDD_SYSINFO_GPU` | `v_flex`: 3 or 6 `Chart`s + panel with two buttons | `panels/gpu.rs` | Adapter name(s) top-right; graphs share width, height divided by count; Nodes/Details buttons open secondary windows. |
| Disk/Network right pane | `ExtendedTools.rc:131-299` | `Chart` + 38 px `group_box` | `panels/disk.rs`, `panels/network.rs` | One combined stacked chart each; current deltas in the panel. |
| Per-device sections | `HardwareDevices/main.c:170-250` | stable IDs in a `Vec<RailItem>`; title from device name | `widgets/rail.rs`, `uninformer-modules/src/devices.rs` | One rail entry per present device when per-device mode is on; IDs stable across refresh (`gpu:<id>`, `disk:<id>`, `nic:<id>`); no duplicate "Unknown" entries. |
| Section order | `sysinfo.c:103-160`, `200-270` | `PopupMenu` Move Up/Move Down on rail right-click | `widgets/rail.rs` | Order saved by stable ID; end items disabled; order survives device hot-plug (missing IDs skipped). |
| Keyboard | `sysinfo.c:922-930`, `2760-3030`; `SystemInformer.rc:2697-2709` | `KeyBinding` on the monitor context: 1–9, Up/Down/Left/Right, Space/Enter, Backspace, Alt+Left, F5, F6, F11 | `pages/monitor.rs` | Digits select Nth visible item; arrows move focus; Space/Enter activate; Esc returns to summary? (SI uses Backspace/Alt+Left, not Esc); no conflict with the main window bindings. |
| Window state | `phsettings.h:513-523` | serde `MonitorLayout { bounds, state, always_on_top, active_item, order, range_seconds, paused }` | `uninformer-persist/src/layout.rs` | Bounds are clamped to a visible display; state restored; always-on-top applied; schema versioned. |

Acceptance / visual checks:

1. Summary at 1180×760 with CPU/Memory/I/O: three equal-height bands, 4 px gap; title
   and value readable over the graph fade; no grid or peak label.
2. Section view: rail is 7 px from the window edge; each graph exactly 48 px wide; the
   panel starts 5 px after it; the separator is 2 px; the right pane fills the rest.
3. With 10 devices plus 3 core sections: rail scrolls, Back stays pinned at the bottom,
   selected item remains visible; arrow keys reach every item including Back.
4. CPU "Show one graph per CPU" on an 8-core host: 8 graphs arranged in the near-square
   grid SI uses (rows/columns as close as possible), not a horizontal strip.
5. Resize 200 px narrower: graphs shrink before panels; no clipped values; panel ellipsis
   at the end; right pane never overlays the rail.
6. 2× DPI: rail 96 px graph, panel 150 px; text does not truncate at default width.
7. Reopen: active item and order restored; active item missing → first item selected.
8. Relaunch: global style/history restored; per-window range restored; details windows
   are not restored from disk.
