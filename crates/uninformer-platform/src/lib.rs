#![deny(clippy::disallowed_types, clippy::disallowed_methods)]
//! Platform abstraction boundary.
//!
//! Sources are stateful and owned by one sampler thread. They compute deltas
//! from the previous sample internally, so the sampler never performs OS calls
//! on the UI thread.

use std::time::Instant;

use uninformer_model::{CapabilitySet, ProcessRecord, SystemSample};

pub trait ProcessSource: Send + 'static {
    fn sample(&mut self, now: Instant) -> Vec<ProcessRecord>;
}

pub trait SystemSource: Send + 'static {
    fn sample(&mut self) -> SystemSample;
}

pub trait Platform: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> CapabilitySet;
    fn process_source(&self) -> Box<dyn ProcessSource>;
    fn system_source(&self) -> Box<dyn SystemSource>;
}

/// Empty source used for explicit unavailable platform combinations.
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
