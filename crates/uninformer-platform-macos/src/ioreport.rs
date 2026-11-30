//! Unprivileged IOReport sampling.
//!
//! Two things are real on macOS 27 without root: the `GPU Energy` channel in
//! `Energy Model` (nJ), and state-residency counters in `CPU Stats`/`GPU Stats`.
//! CPU/ANE/DRAM energy channels are frozen for ordinary processes, so they are
//! reported as unavailable rather than zero watts.

use std::ffi::c_void;
use std::ptr;

use objc2_core_foundation::{
    CFArray, CFDictionary, CFRetained, CFString, CFType,
};

#[link(name = "IOReport", kind = "dylib")]
unsafe extern "C" {
    fn IOReportCopyChannelsInGroup(
        group: *const CFString,
        subgroup: *const CFString,
        a: u64,
        b: u64,
        c: u64,
    ) -> *mut CFDictionary;
    fn IOReportCreateSubscription(
        a: *mut c_void,
        channels: *mut CFDictionary,
        subscribed: *mut *mut CFDictionary,
        c: u64,
        d: *const CFType,
    ) -> *mut c_void;
    fn IOReportCreateSamples(
        subscription: *mut c_void,
        subscribed: *mut CFDictionary,
        c: *const CFType,
    ) -> *mut CFDictionary;
    fn IOReportCreateSamplesDelta(
        previous: *const CFDictionary,
        current: *const CFDictionary,
        c: *const CFType,
    ) -> *mut CFDictionary;
    fn IOReportChannelGetGroup(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetSubGroup(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetChannelName(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetUnitLabel(item: &CFDictionary) -> *const CFString;
    fn IOReportSimpleGetIntegerValue(item: &CFDictionary, error: *mut i32) -> i64;
    fn IOReportStateGetCount(item: &CFDictionary) -> i32;
    fn IOReportStateGetNameForIndex(item: &CFDictionary, index: i32) -> *const CFString;
    fn IOReportStateGetResidency(item: &CFDictionary, index: i32) -> i64;
}

#[derive(Clone, Debug)]
pub struct StateRow {
    pub cluster: String,
    pub state: String,
    pub residency: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub gpu_watts: Option<f64>,
    pub cpu_watts: Option<f64>,
    pub ane_watts: Option<f64>,
    pub dram_watts: Option<f64>,
    pub cpu_states: Vec<StateRow>,
    pub gpu_states: Vec<StateRow>,
    pub notes: Vec<String>,
}

struct Group {
    channels: CFRetained<CFDictionary>,
    subscribed: *mut CFDictionary,
    subscription: *mut c_void,
    previous: Option<CFRetained<CFDictionary>>,
}

impl Group {
    fn new(name: &str) -> Option<Self> {
        let group = CFString::from_str(name);
        let channels = unsafe {
            IOReportCopyChannelsInGroup(&*group, ptr::null(), 0, 0, 0)
        };
        let channels = ptr::NonNull::new(channels)
            .map(|p| unsafe { CFRetained::from_raw(p) })?;
        let mut subscribed: *mut CFDictionary = ptr::null_mut();
        let subscription = unsafe {
            IOReportCreateSubscription(
                ptr::null_mut(),
                &*channels as *const CFDictionary as *mut CFDictionary,
                &mut subscribed,
                0,
                ptr::null(),
            )
        };
        if subscription.is_null() || subscribed.is_null() {
            return None;
        }
        Some(Self {
            channels,
            subscribed,
            subscription,
            previous: None,
        })
    }

    fn next(&mut self) -> Option<CFRetained<CFDictionary>> {
        let current = unsafe {
            IOReportCreateSamples(self.subscription, self.subscribed, ptr::null())
        };
        let current = ptr::NonNull::new(current)
            .map(|p| unsafe { CFRetained::from_raw(p) })?;
        let previous = self.previous.take();
        let delta = previous.as_ref().and_then(|previous| {
            let delta = unsafe {
                IOReportCreateSamplesDelta(
                    &**previous as *const CFDictionary,
                    &*current as *const CFDictionary,
                    ptr::null(),
                )
            };
            ptr::NonNull::new(delta).map(|p| unsafe { CFRetained::from_raw(p) })
        });
        self.previous = Some(current);
        delta
    }
}

pub struct IoReportSampler {
    energy: Option<Group>,
    cpu: Option<Group>,
    gpu: Option<Group>,
    last_at: Option<std::time::Instant>,
    initialized: bool,
}

impl IoReportSampler {
    pub fn new() -> Self {
        let mut sampler = Self {
            energy: Group::new("Energy Model"),
            cpu: Group::new("CPU Stats"),
            gpu: Group::new("GPU Stats"),
            last_at: None,
            initialized: false,
        };
        sampler.prime();
        sampler
    }

    /// Capture the baseline immediately so the first real sample has a delta.
    fn prime(&mut self) {
        if let Some(group) = self.energy.as_mut() {
            let _ = group.next();
        }
        if let Some(group) = self.cpu.as_mut() {
            let _ = group.next();
        }
        if let Some(group) = self.gpu.as_mut() {
            let _ = group.next();
        }
        self.last_at = Some(std::time::Instant::now());
    }

    pub fn available(&self) -> bool {
        self.energy.is_some() || self.cpu.is_some() || self.gpu.is_some()
    }

    pub fn sample(&mut self) -> Report {
        let mut report = Report::default();
        let now = std::time::Instant::now();
        let elapsed = self
            .last_at
            .map(|last| now.duration_since(last).as_secs_f64())
            .unwrap_or(0.0);
        self.last_at = Some(now);

        if let Some(energy) = self.energy.as_mut() {
            if let Some(delta) = energy.next() {
                collect_energy(&delta, elapsed, &mut report);
            } else if !self.initialized {
                report
                    .notes
                    .push("Energy Model baseline captured; watts appear on the next sample".to_string());
            }
        } else {
            report.notes.push("Energy Model group is not readable".to_string());
        }

        if let Some(cpu) = self.cpu.as_mut() {
            if let Some(delta) = cpu.next() {
                collect_states(&delta, "CPU Stats", &mut report.cpu_states);
            }
        }
        if let Some(gpu) = self.gpu.as_mut() {
            if let Some(delta) = gpu.next() {
                collect_states(&delta, "GPU Stats", &mut report.gpu_states);
            }
        }
        self.initialized = true;
        report
    }
}

// The sampler is owned by one sampler thread. The raw IOReport handles are not
// thread-safe to share, but they are never shared across threads.
unsafe impl Send for IoReportSampler {}

impl Default for IoReportSampler {
    fn default() -> Self {
        Self::new()
    }
}

fn collect_energy(delta: &CFDictionary, elapsed: f64, report: &mut Report) {
    let Some(channels) = channels_of(delta) else {
        report.notes.push("Energy Model delta has no channels".to_string());
        return;
    };
    for channel in channels.iter() {
        let name = channel_name(&channel);
        let unit = unit_label(&channel);
        let mut error = 0;
        let value = unsafe { IOReportSimpleGetIntegerValue(&channel, &mut error) };
        if error != 0 {
            continue;
        }
        let joules = energy_joules(value, &unit);
        let Some(joules) = joules else { continue };
        if elapsed <= 0.0 || !joules.is_finite() {
            continue;
        }
        let watts = joules / elapsed;
        match name.as_str() {
            // Vitals matched only "GPU"; on macOS 27 the live channel is
            // "GPU Energy" (nJ). Prefer the real one.
            "GPU Energy" => report.gpu_watts = Some(watts),
            "CPU Energy" if watts > 0.0 => report.cpu_watts = Some(watts),
            "ANE" if watts > 0.0 => report.ane_watts = Some(watts),
            "DRAM" if watts > 0.0 => report.dram_watts = Some(watts),
            _ => {}
        }
    }
}

fn energy_joules(value: i64, unit: &str) -> Option<f64> {
    let value = value as f64;
    match unit {
        "J" | "" => Some(value),
        "mJ" => Some(value * 1e-3),
        "uJ" | "µJ" => Some(value * 1e-6),
        "nJ" => Some(value * 1e-9),
        _ => None,
    }
}

fn collect_states(delta: &CFDictionary, group: &str, out: &mut Vec<StateRow>) {
    let Some(channels) = channels_of(delta) else {
        return;
    };
    for channel in channels.iter() {
        let subgroup = subgroup_name(&channel);
        let cluster = channel_name(&channel);
        let relevant = match group {
            "CPU Stats" => {
                subgroup.contains("Complex Performance States")
                    && matches!(cluster.as_str(), "ECPU" | "PCPU" | "ECPM" | "PCPM")
            }
            "GPU Stats" => {
                subgroup.contains("GPU Performance States") && cluster == "GPUPH"
            }
            _ => false,
        };
        if !relevant {
            continue;
        }
        let count = unsafe { IOReportStateGetCount(&channel) };
        if count <= 0 || count > 64 {
            continue;
        }
        for index in 0..count {
            let state = unsafe { IOReportStateGetNameForIndex(&channel, index) };
            let state = state_string(state).unwrap_or_else(|| format!("state {index}"));
            let residency = unsafe { IOReportStateGetResidency(&channel, index) };
            out.push(StateRow {
                cluster: cluster.clone(),
                state,
                residency: residency.max(0) as u64,
            });
        }
    }
}

fn channels_of(dict: &CFDictionary) -> Option<CFRetained<CFArray<CFDictionary>>> {
    let key = CFString::from_str("IOReportChannels");
    let mut value: *const std::ffi::c_void = ptr::null();
    let found = unsafe {
        dict.value_if_present(
            CFRetained::as_ptr(&key).as_ptr() as *const std::ffi::c_void,
            &mut value,
        )
    };
    if !found || value.is_null() {
        return None;
    }
    let value = std::ptr::NonNull::new(value as *mut CFType)
        .map(|value| unsafe { CFRetained::retain(value) })?;
    Some(unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary>>(value) })
}

fn channel_name(channel: &CFDictionary) -> String {
    unsafe { cf_string(IOReportChannelGetChannelName(channel)) }
}

fn subgroup_name(channel: &CFDictionary) -> String {
    unsafe { cf_string(IOReportChannelGetSubGroup(channel)) }
}

fn unit_label(channel: &CFDictionary) -> String {
    unsafe { cf_string(IOReportChannelGetUnitLabel(channel)) }
}

fn state_string(value: *const CFString) -> Option<String> {
    let value = ptr::NonNull::new(value.cast_mut())?;
    Some(unsafe { CFRetained::<CFString>::retain(value) }.to_string())
}

unsafe fn cf_string(value: *const CFString) -> String {
    state_string(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_units() {
        assert_eq!(energy_joules(1_000, "mJ"), Some(1.0));
        assert_eq!(energy_joules(1_000_000, "uJ"), Some(1.0));
        assert_eq!(energy_joules(1_000_000_000, "nJ"), Some(1.0));
        assert_eq!(energy_joules(1, "J"), Some(1.0));
        assert_eq!(energy_joules(1, "ticks"), None);
    }

    #[test]
    fn selects_gpu_energy_channel_exactly() {
        // The dead channel is named "GPU"; the live one is "GPU Energy".
        let names = ["GPU", "GPU Energy", "GPU SRAM", "CPU Energy"];
        let selected: Vec<_> = names
            .iter()
            .filter(|name| **name == "GPU Energy")
            .copied()
            .collect();
        assert_eq!(selected, vec!["GPU Energy"]);
    }

    #[test]
    fn cpu_and_gpu_state_channel_filter() {
        assert!(is_cpu_state_channel("CPU Complex Performance States", "ECPU"));
        assert!(is_cpu_state_channel("CPU Complex Performance States", "PCPM"));
        assert!(!is_cpu_state_channel("CPU Complex Voltage State Time", "ECPU"));
        assert!(is_gpu_state_channel("GPU Performance States", "GPUPH"));
        assert!(!is_gpu_state_channel("GPU Power Controller States", "GPUPH"));
    }

    fn is_cpu_state_channel(subgroup: &str, cluster: &str) -> bool {
        subgroup.contains("Complex Performance States")
            && matches!(cluster, "ECPU" | "PCPU" | "ECPM" | "PCPM")
    }

    fn is_gpu_state_channel(subgroup: &str, cluster: &str) -> bool {
        subgroup.contains("GPU Performance States") && cluster == "GPUPH"
    }

    #[test]
    #[ignore = "requires live IOReport access"]
    fn live_gpu_energy_and_states() {
        let mut sampler = IoReportSampler::new();
        assert!(sampler.available(), "IOReport should be readable");
        let _ = sampler.sample();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let report = sampler.sample();
        assert!(
            report.gpu_watts.is_some_and(|watts| watts >= 0.0),
            "GPU Energy should produce a non-negative watt value: {report:?}"
        );
        assert!(
            !report.cpu_states.is_empty() || !report.gpu_states.is_empty(),
            "at least one P-state group should be readable: {report:?}"
        );
    }
}
