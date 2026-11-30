//! Platform abstraction boundary.
//!
//! Sources are stateful and owned by one sampler thread. They compute deltas
//! from the previous sample internally, so the sampler never performs OS calls
//! on the UI thread. Optional domains have empty defaults so a platform can
//! expose them without pretending unavailable hardware exists.

use std::time::Instant;

use uninformer_model::{
    CapabilitySet, DiskSnapshot, GpuSnapshot, NetworkSnapshot, NpuSnapshot, ProcessAction,
    ProcessDetails, ProcessRecord, SensorSnapshot, ServiceSnapshot, SystemSample,
};

pub trait ProcessSource: Send + 'static {
    fn sample(&mut self, now: Instant) -> Vec<ProcessRecord>;
}

pub trait SystemSource: Send + 'static {
    fn sample(&mut self) -> SystemSample;
}

pub trait NetworkSource: Send + 'static {
    fn sample(&mut self) -> NetworkSnapshot;
}

pub trait ServiceSource: Send + 'static {
    fn sample(&mut self) -> ServiceSnapshot;
}

pub trait DiskSource: Send + 'static {
    fn sample(&mut self) -> DiskSnapshot;
}

pub trait GpuSource: Send + 'static {
    fn sample(&mut self) -> GpuSnapshot;
}

pub trait SensorSource: Send + 'static {
    fn sample(&mut self) -> SensorSnapshot;
}

pub trait NpuSource: Send + 'static {
    fn sample(&mut self) -> NpuSnapshot;
}

pub trait Platform: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> CapabilitySet;
    fn process_source(&self) -> Box<dyn ProcessSource>;
    fn system_source(&self) -> Box<dyn SystemSource>;

    /// Detailed, on-demand view of one process. The sampler calls this from a
    /// dedicated thread, never from the render path.
    fn process_details(&self, key: uninformer_model::ProcessKey) -> ProcessDetails {
        let _ = key;
        ProcessDetails::default()
    }

    /// Native action with PID-reuse validation. Platforms that cannot perform
    /// an action return an exact reason rather than pretending success.
    /// Enable/disable expensive code-signature scans. Hidden signature
    /// columns must not trigger executable scans.
    fn set_signature_checks(&self, _enabled: bool) {}

    /// Typed service action. User-scope actions must run in the user session;
    /// system scope may be unsupported here and routed through the helper.
    fn service_action(
        &self,
        _action: uninformer_ipc::ServiceAction,
        _name: &str,
        _scope: uninformer_ipc::ServiceScope,
    ) -> Result<(), String> {
        Err("Service actions are not implemented on this platform".to_string())
    }

    fn process_action(
        &self,
        _key: uninformer_model::ProcessKey,
        _action: ProcessAction,
    ) -> Result<(), String> {
        Err("Process actions are not implemented on this platform".to_string())
    }

    fn network_source(&self) -> Box<dyn NetworkSource> {
        Box::new(EmptyNetworkSource)
    }

    fn service_source(&self) -> Box<dyn ServiceSource> {
        Box::new(EmptyServiceSource)
    }

    fn disk_source(&self) -> Box<dyn DiskSource> {
        Box::new(EmptyDiskSource)
    }

    fn gpu_source(&self) -> Box<dyn GpuSource> {
        Box::new(EmptyGpuSource)
    }

    fn sensor_source(&self) -> Box<dyn SensorSource> {
        Box::new(EmptySensorSource)
    }

    fn npu_source(&self) -> Box<dyn NpuSource> {
        Box::new(EmptyNpuSource)
    }
}

pub struct EmptyProcessSource;

impl ProcessSource for EmptyProcessSource {
    fn sample(&mut self, _now: Instant) -> Vec<ProcessRecord> {
        Vec::new()
    }
}

pub struct EmptySystemSource;

impl SystemSource for EmptySystemSource {
    fn sample(&mut self) -> SystemSample {
        SystemSample::default()
    }
}

pub struct EmptyNetworkSource;

impl NetworkSource for EmptyNetworkSource {
    fn sample(&mut self) -> NetworkSnapshot {
        NetworkSnapshot {
            unavailable: Some("Network enumeration is not implemented on this platform".into()),
            ..NetworkSnapshot::default()
        }
    }
}

pub struct EmptyServiceSource;

impl ServiceSource for EmptyServiceSource {
    fn sample(&mut self) -> ServiceSnapshot {
        ServiceSnapshot {
            unavailable: Some("Service enumeration is not implemented on this platform".into()),
            ..ServiceSnapshot::default()
        }
    }
}

pub struct EmptyDiskSource;

impl DiskSource for EmptyDiskSource {
    fn sample(&mut self) -> DiskSnapshot {
        DiskSnapshot {
            unavailable: Some("Disk enumeration is not implemented on this platform".into()),
            ..DiskSnapshot::default()
        }
    }
}

pub struct EmptyGpuSource;

impl GpuSource for EmptyGpuSource {
    fn sample(&mut self) -> GpuSnapshot {
        GpuSnapshot {
            unavailable: Some("GPU enumeration is not implemented on this platform".into()),
            ..GpuSnapshot::default()
        }
    }
}

pub struct EmptyNpuSource;

impl NpuSource for EmptyNpuSource {
    fn sample(&mut self) -> NpuSnapshot {
        NpuSnapshot {
            sampled_at: Some(Instant::now()),
            unavailable: Some("NPU sampling is not implemented on this platform".to_string()),
            ..NpuSnapshot::default()
        }
    }
}

pub struct EmptySensorSource;

impl SensorSource for EmptySensorSource {
    fn sample(&mut self) -> SensorSnapshot {
        SensorSnapshot {
            unavailable: Some("Sensor enumeration is not implemented on this platform".into()),
            ..SensorSnapshot::default()
        }
    }
}
