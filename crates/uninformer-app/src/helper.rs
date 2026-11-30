//! Background helper lifecycle: registration status, capability probe and
//! privileged actions. Never blocks the UI or sampler threads.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use uninformer_ipc::{
    CapabilityState, DefaultWorker, HelperCapabilities, HelperClient, HelperWorker, LaunchdAction,
    OpCapability, PrivilegedOp, RequestOp, ResponseOp, ServiceAction, ServiceScope, SmartInfo,
};
use uninformer_model::{
    FieldState, ProcessState, ThreadRecord,
};
use uninformer_sampler::Stores;
use uninformer_model::{
    HelperAction, HelperActionKind, HelperCapabilityRow, HelperSnapshot, HelperSourceRow,
    HelperState,
};
use uninformer_sampler::{HelperOps, HelperTaskSample};

pub trait HelperBackend: Send + 'static {
    fn status(&mut self) -> Result<String, String>;
    fn install(&mut self) -> Result<String, String>;
    fn uninstall(&mut self) -> Result<String, String>;
    fn open_approval(&mut self) -> Result<(), String>;
    fn connect(&mut self) -> Result<HelperCapabilities, String>;
}

struct SystemBackend {
    worker: Option<Arc<DefaultWorker>>,
}

impl SystemBackend {
    fn new(worker: Option<Arc<DefaultWorker>>) -> Self {
        Self { worker }
    }
}

impl HelperBackend for SystemBackend {
    fn status(&mut self) -> Result<String, String> {
        uninformer_helper::HelperAdmin::status().map(|state| match state {
            uninformer_helper::HelperState::Installed => "Enabled".to_string(),
            uninformer_helper::HelperState::RequiresApproval => "RequiresApproval".to_string(),
            uninformer_helper::HelperState::NotInstalled => "NotFound".to_string(),
            uninformer_helper::HelperState::Unknown(text) => text,
        })
    }

    fn install(&mut self) -> Result<String, String> {
        uninformer_helper::HelperAdmin::install()
    }

    fn uninstall(&mut self) -> Result<String, String> {
        uninformer_helper::HelperAdmin::uninstall()
    }

    fn open_approval(&mut self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.LoginItems-Settings.extension")
                .status()
                .map_err(|err| format!("open Login Items: {err}"))?;
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            std::process::Command::new("systemctl")
                .arg("daemon-reload")
                .status()
                .map_err(|err| format!("systemctl daemon-reload: {err}"))?;
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err("no approval UI on this platform".to_string())
        }
    }

    fn connect(&mut self) -> Result<HelperCapabilities, String> {
        let worker = self.worker.as_ref().ok_or("helper worker is unavailable")?;
        match worker.call_default(RequestOp::Capabilities) {
            Ok(ResponseOp::Capabilities { capabilities }) => Ok(capabilities),
            Ok(ResponseOp::Error { code, message }) => Err(format!("{code:?}: {message}")),
            Ok(other) => Err(format!("unexpected capabilities response: {other:?}")),
            Err(err) => Err(err.to_string()),
        }
    }
}

struct PrivilegedHandle {
    connected: std::sync::atomic::AtomicBool,
    worker: Option<Arc<DefaultWorker>>,
}

fn call(worker: &Option<Arc<DefaultWorker>>, op: RequestOp) -> Result<ResponseOp, String> {
    let worker = worker.as_ref().ok_or("helper worker is unavailable")?;
    worker.call_default(op).map_err(|err| err.to_string())
}

impl PrivilegedHandle {
    fn ready(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl HelperOps for PrivilegedHandle {
    fn task_threads(&self, pid: u32, start: u64) -> Result<Vec<ThreadRecord>, String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        match call(&self.worker, RequestOp::TaskThreads { pid, start_time: start })? {
            ResponseOp::Threads(threads) => Ok(threads
                .into_iter()
                .map(|thread| ThreadRecord {
                    id: u64::from(thread.id),
                    name: FieldState::unavailable("Thread name requires task port metadata"),
                    state: match thread.run_state {
                        2 => ProcessState::Running,
                        3 => ProcessState::Sleeping,
                        _ => ProcessState::Sleeping,
                    },
                    user_time_ns: thread.user_time_ns,
                    system_time_ns: thread.system_time_ns,
                    cpu_percent: 0.0,
                    priority: 0,
                })
                .collect()),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected task threads response: {other:?}")),
        }
    }

    fn task_info(&self, pid: u32, start: u64) -> Result<HelperTaskSample, String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        match call(&self.worker, RequestOp::TaskPort { pid, start_time: start })? {
            ResponseOp::TaskInfo(info) => Ok(HelperTaskSample {
                user_time_ns: info.user_time_ns,
                system_time_ns: info.system_time_ns,
                resident_bytes: info.resident_size,
                footprint_bytes: info.footprint,
                virtual_bytes: info.virtual_size,
                thread_count: info.thread_count,
            }),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected task info response: {other:?}")),
        }
    }

    fn smart(&self, device: &str) -> Result<String, String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        let device = device.trim_start_matches("/dev/");
        match call(&self.worker, RequestOp::SmartRead { device: device.to_string() })? {
            ResponseOp::Smart(info) => Ok(format_smart(&info)),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected SMART response: {other:?}")),
        }
    }

    fn smc_write(&self, key: &str, data: &[u8]) -> Result<(), String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        match call(&self.worker, RequestOp::SmcWrite { key: key.to_string(), data: data.to_vec() })? {
            ResponseOp::SmcWritten { .. } => Ok(()),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected SMC response: {other:?}")),
        }
    }

    fn service_action(&self, action: &str, name: &str, system: bool) -> Result<(), String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        let action = match action {
            "start" => ServiceAction::Start,
            "stop" => ServiceAction::Stop,
            "restart" => ServiceAction::Restart,
            "load" => ServiceAction::Load,
            "unload" => ServiceAction::Unload,
            other => return Err(format!("unknown service action: {other}")),
        };
        let scope = if system { ServiceScope::System } else { ServiceScope::User };
        match call(&self.worker, RequestOp::ServiceAction { action, name: name.to_string(), scope })? {
            ResponseOp::ServiceActionDone { .. } => Ok(()),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected service action response: {other:?}")),
        }
    }

    fn launchd_action(&self, action: &str, label: &str) -> Result<i32, String> {
        if !self.ready() {
            return Err("helper is not connected".to_string());
        }
        let action = match action {
            "start" => LaunchdAction::Start,
            "stop" => LaunchdAction::Stop,
            "load" => LaunchdAction::Load,
            "unload" => LaunchdAction::Unload,
            other => return Err(format!("unknown launchd action: {other}")),
        };
        match call(&self.worker, RequestOp::LaunchdAction { action, label: label.to_string() })? {
            ResponseOp::LaunchdAction { status, .. } => Ok(status),
            ResponseOp::Error { message, .. } => Err(message),
            other => Err(format!("unexpected launchd response: {other:?}")),
        }
    }
}

fn format_smart(info: &SmartInfo) -> String {
    let mut parts = Vec::new();
    if let Some(model) = &info.model {
        parts.push(model.clone());
    }
    if let Some(healthy) = info.healthy {
        parts.push(if healthy { "Healthy".into() } else { "Failing".into() });
    }
    if let Some(temp) = info.temperature_c {
        parts.push(format!("{temp:.0} °C"));
    }
    if let Some(used) = info.percentage_used {
        parts.push(format!("{used}% used"));
    }
    if parts.is_empty() {
        format!("SMART available ({})", info.source)
    } else {
        parts.join("\n")
    }
}

fn op_label(op: PrivilegedOp) -> &'static str {
    match op {
        PrivilegedOp::TaskPort => "Task ports",
        PrivilegedOp::ReadTaskMemory => "Memory read",
        PrivilegedOp::SmcRead => "SMC read",
        PrivilegedOp::SmcWrite => "SMC write/fan",
        PrivilegedOp::SmartRead => "SMART",
        PrivilegedOp::PacketCapture => "Packet capture",
        PrivilegedOp::EndpointSecurity => "EndpointSecurity",
        PrivilegedOp::LaunchdSystem => "launchd system",
        _ => "Unknown operation",
    }
}

fn state_text(state: &CapabilityState) -> (&'static str, bool, String) {
    match state {
        CapabilityState::Available => ("available", true, String::new()),
        CapabilityState::Denied { reason } => ("denied", false, reason.clone()),
        CapabilityState::Unsupported { reason } => ("unsupported", false, reason.clone()),
    }
}

fn source_rows(cap: &OpCapability) -> Vec<HelperSourceRow> {
    cap.sources
        .iter()
        .map(|source| {
            let (state, available, detail) = state_text(&source.state);
            HelperSourceRow {
                source: source.source.clone(),
                state: state.to_string(),
                detail: if detail.is_empty() {
                    source.detail.clone()
                } else {
                    detail
                },
                available,
            }
        })
        .collect()
}

pub fn capabilities_rows(caps: &HelperCapabilities) -> Vec<HelperCapabilityRow> {
    let mut rows: Vec<_> = caps
        .ops
        .iter()
        .map(|cap| {
            let (state, available, reason) = state_text(&cap.state);
            HelperCapabilityRow {
                op: format!("{op:?}", op = cap.op),
                label: op_label(cap.op).to_string(),
                state: state.to_string(),
                available,
                detail: if reason.is_empty() {
                    cap.detail.clone()
                } else {
                    reason
                },
                sources: source_rows(cap),
            }
        })
        .collect();
    rows.sort_by_key(|row| row.label.to_lowercase());
    rows
}

fn snapshot_for(status: &str, connected: Result<HelperCapabilities, String>) -> HelperSnapshot {
    let lower = status.to_lowercase();
    let mut snapshot = HelperSnapshot {
        status_detail: status.to_string(),
        updated_at: Some(Instant::now()),
        ..HelperSnapshot::default()
    };
    if lower.contains("requiresapproval") || lower.contains("requires approval") {
        snapshot.state = HelperState::RequiresApproval;
        snapshot.remedy =
            "Approve Uninformer in System Settings → General → Login Items & Extensions, then Refresh."
                .to_string();
        return snapshot;
    }
    if lower.contains("notfound") || lower.contains("notregistered") {
        snapshot.state = HelperState::NotInstalled;
        snapshot.remedy =
            "Install the helper from Settings → Helper. The service registers through SMAppService and may require approval."
                .to_string();
        return snapshot;
    }
    if !lower.contains("enabled") {
        snapshot.state = HelperState::Unsupported;
        snapshot.remedy = format!("Helper registration reported: {status}");
        return snapshot;
    }
    match connected {
        Ok(caps) => {
            snapshot.state = HelperState::Connected { root: caps.root };
            snapshot.protocol = Some(caps.protocol);
            snapshot.helper_version = caps.helper_version.clone();
            snapshot.root = caps.root;
            snapshot.endpoint_security_entitled = caps.endpoint_security_entitled;
            snapshot.capabilities = capabilities_rows(&caps);
            snapshot.notes = caps.notes.clone();
            snapshot.status_detail = format!(
                "Connected\nProtocol {}\nHelper {}",
                caps.protocol,
                if caps.helper_version.is_empty() {
                    "unknown"
                } else {
                    &caps.helper_version
                }
            );
            snapshot.remedy.clear();
        }
        Err(reason) => {
            snapshot.state = HelperState::Denied;
            snapshot.status_detail = format!("Registered ({status}) but unreachable: {reason}");
            snapshot.remedy =
                "Restart the helper service or reinstall it from Settings → Helper.".to_string();
        }
    }
    snapshot
}

fn refresh(backend: &mut dyn HelperBackend, store: &Arc<Stores>, ops: &PrivilegedHandle) {
    let status = backend.status();
    let snapshot = match status {
        Ok(status) => {
            let connected = if status.to_lowercase().contains("enabled") {
                backend.connect()
            } else {
                Err("helper is not enabled".to_string())
            };
            snapshot_for(&status, connected)
        }
        Err(reason) => {
            let mut snapshot = HelperSnapshot::default();
            snapshot.state = HelperState::Unsupported;
            snapshot.status_detail = reason.clone();
            snapshot.remedy =
                "Helper status could not be read on this platform; install support is unavailable."
                    .to_string();
            snapshot
        }
    };
    let connected = matches!(snapshot.state, HelperState::Connected { .. });
    ops.connected.store(connected, std::sync::atomic::Ordering::Relaxed);
    let mut caps = (*store.caps.load_full()).clone();
    caps.helper_installed = connected;
    caps.helper_detail = snapshot.status_detail.clone();
    store.caps.store(Arc::new(caps));
    store.helper.store(Arc::new(snapshot));
}

pub fn spawn(store: Arc<Stores>) -> Sender<HelperAction> {
    let (sender, receiver) = mpsc::channel();
    let worker = HelperWorker::connect_default(32).ok().map(Arc::new);
    let backend = SystemBackend::new(worker.clone());
    let ops = Arc::new(PrivilegedHandle {
        connected: std::sync::atomic::AtomicBool::new(false),
        worker,
    });
    let run_ops = ops.clone();
    let ops_store = store.clone();
    std::thread::Builder::new()
        .name("uninformer-helper".into())
        .spawn(move || run(backend, receiver, store, run_ops))
        .expect("spawn helper thread");
    // The callable handle shares the client slot; the monitor fills it on a
    // successful connect and clears it on failure.
    ops_store
        .helper_ops
        .store(Arc::new(Some(ops as Arc<dyn HelperOps>)));
    sender
}

fn run(
    mut backend: impl HelperBackend,
    receiver: Receiver<HelperAction>,
    store: Arc<Stores>,
    ops: Arc<PrivilegedHandle>,
) {
    refresh(&mut backend, &store, &ops);
    loop {
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(action) => {
                let result = match action.kind {
                    HelperActionKind::Install => backend.install(),
                    HelperActionKind::Uninstall => backend.uninstall(),
                    HelperActionKind::Approve => {
                        backend.open_approval().map(|()| "opened approval settings".to_string())
                    }
                    HelperActionKind::Refresh => Ok("refreshed".to_string()),
                };
                if let Err(reason) = result {
                    let current = store.helper.load_full();
                    let mut snapshot = (*current).clone();
                    snapshot.status_detail = format!("Action failed: {reason}");
                    snapshot.updated_at = Some(Instant::now());
                    store.helper.store(Arc::new(snapshot));
                }
                refresh(&mut backend, &store, &ops);
            }
            Err(RecvTimeoutError::Timeout) => refresh(&mut backend, &store, &ops),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Test seam: run one action against an arbitrary backend and report the
/// resulting helper state without touching the real service.
pub fn route_action(
    backend: &mut dyn HelperBackend,
    action: HelperActionKind,
) -> Result<String, String> {
    match action {
        HelperActionKind::Install => backend.install(),
        HelperActionKind::Uninstall => backend.uninstall(),
        HelperActionKind::Approve => backend.open_approval().map(|()| "opened approval settings".into()),
        HelperActionKind::Refresh => backend.status(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use uninformer_ipc::{HelperCapabilities, OpCapability, SourceState};

    struct FakeBackend {
        status: String,
        caps: Result<HelperCapabilities, String>,
        calls: Arc<Mutex<Vec<HelperActionKind>>>,
    }

    impl HelperBackend for FakeBackend {
        fn status(&mut self) -> Result<String, String> {
            Ok(self.status.clone())
        }
        fn install(&mut self) -> Result<String, String> {
            self.calls.lock().unwrap().push(HelperActionKind::Install);
            self.status = "RequiresApproval".into();
            Ok("RequiresApproval".into())
        }
        fn uninstall(&mut self) -> Result<String, String> {
            self.calls.lock().unwrap().push(HelperActionKind::Uninstall);
            self.status = "NotFound".into();
            Ok("NotFound".into())
        }
        fn open_approval(&mut self) -> Result<(), String> {
            self.calls.lock().unwrap().push(HelperActionKind::Approve);
            Ok(())
        }
        fn connect(&mut self) -> Result<HelperCapabilities, String> {
            self.caps.clone()
        }
    }

    fn fake(status: &str, caps: Result<HelperCapabilities, String>) -> (FakeBackend, Arc<Mutex<Vec<HelperActionKind>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            FakeBackend {
                status: status.into(),
                caps,
                calls: calls.clone(),
            },
            calls,
        )
    }

    pub(crate) fn caps(root: bool) -> HelperCapabilities {
        HelperCapabilities {
            protocol: 2,
            helper_version: "test".into(),
            root,
            endpoint_security_entitled: false,
            ops: vec![OpCapability {
                op: PrivilegedOp::TaskPort,
                state: CapabilityState::Available,
                sources: vec![SourceState {
                    source: "mach_task".into(),
                    state: CapabilityState::Available,
                    detail: "root".into(),
                }],
                detail: "mach_task: available".into(),
            }],
            notes: Vec::new(),
        }
    }

    #[test]
    fn state_transitions_cover_install_approval_and_root() {
        let (mut backend, _) = fake("NotFound", Err("no".into()));
        let mut s = snapshot_for(&backend.status().unwrap(), backend.connect());
        assert_eq!(s.state, HelperState::NotInstalled);

        let (mut backend, _) = fake("RequiresApproval", Err("no".into()));
        s = snapshot_for(&backend.status().unwrap(), backend.connect());
        assert_eq!(s.state, HelperState::RequiresApproval);
        assert!(s.remedy.contains("Login Items"));

        let (mut backend, _) = fake("Enabled", Ok(caps(true)));
        s = snapshot_for(&backend.status().unwrap(), backend.connect());
        assert_eq!(s.state, HelperState::Connected { root: true });
        assert!(s.can("TaskPort"));

        let (mut backend, _) = fake("Enabled", Ok(caps(false)));
        s = snapshot_for(&backend.status().unwrap(), backend.connect());
        assert_eq!(s.state, HelperState::Connected { root: false });
    }

    #[test]
    fn action_routing_reaches_the_backend_and_refreshes_state() {
        let (mut backend, calls) = fake("NotFound", Err("no".into()));
        assert_eq!(route_action(&mut backend, HelperActionKind::Install).unwrap(), "RequiresApproval");
        assert_eq!(route_action(&mut backend, HelperActionKind::Approve).unwrap(), "opened approval settings");
        assert_eq!(route_action(&mut backend, HelperActionKind::Uninstall).unwrap(), "NotFound");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                HelperActionKind::Install,
                HelperActionKind::Approve,
                HelperActionKind::Uninstall
            ]
        );
    }

    #[test]
    fn denied_capabilities_are_not_gated_open() {
        let mut cap = caps(true).ops[0].clone();
        cap.state = CapabilityState::Denied {
            reason: "root required".into(),
        };
        let caps = HelperCapabilities {
            ops: vec![cap],
            ..caps(true)
        };
        let snapshot = snapshot_for("Enabled", Ok(caps));
        assert!(!snapshot.can("TaskPort"));
        assert_eq!(snapshot.capability("TaskPort").unwrap().state, "denied");
    }
}

#[cfg(test)]
mod memory_helper_tests {
    use super::*;
    use std::time::Instant;
    use uninformer_ipc::{
        memory_pair, serve_connection, PeerCredentials, Request, Service, TaskThreadInfo,
    };

    struct MemoryHelper;

    impl Service for MemoryHelper {
        fn capabilities(&self) -> HelperCapabilities {
            let mut caps = super::tests::caps(true);
            caps.ops.push(OpCapability {
                op: PrivilegedOp::SmartRead,
                state: CapabilityState::Available,
                sources: Vec::new(),
                detail: "fake disk".into(),
            });
            caps
        }

        fn handle(&self, op: RequestOp, _deadline: Instant) -> ResponseOp {
            match op {
                RequestOp::Hello { .. } => ResponseOp::Hello {
                    capabilities: self.capabilities(),
                },
                RequestOp::Capabilities => ResponseOp::Capabilities {
                    capabilities: self.capabilities(),
                },
                RequestOp::TaskThreads { .. } => ResponseOp::Threads(vec![TaskThreadInfo {
                    id: 42,
                    user_time_ns: 10,
                    system_time_ns: 20,
                    run_state: 2,
                    sleep_time: 0,
                }]),
                RequestOp::SmartRead { .. } => ResponseOp::Smart(SmartInfo {
                    device: "disk0".into(),
                    model: Some("Fake".into()),
                    serial: None,
                    firmware: None,
                    healthy: Some(true),
                    temperature_c: Some(30.0),
                    percentage_used: Some(2),
                    data_units_read: None,
                    data_units_written: None,
                    power_on_hours: None,
                    source: "fake".into(),
                }),
                other => ResponseOp::Error {
                    code: uninformer_ipc::ErrorCode::UnknownOp,
                    message: format!("unexpected: {other:?}"),
                },
            }
        }

        fn handle_request(&self, request: Request, deadline: Instant) -> ResponseOp {
            self.handle(request.op, deadline)
        }
    }

    #[test]
    fn typed_ops_round_trip_against_an_in_memory_helper() {
        let (client_stream, mut server_stream) = memory_pair();
        let server = std::thread::spawn(move || {
            serve_connection(
                &MemoryHelper,
                &mut server_stream,
                PeerCredentials::trusted_test(),
            )
        });
        let mut client = uninformer_ipc::FramedClient::new(client_stream);
        let caps = client.handshake().unwrap();
        let rows = capabilities_rows(&caps);
        assert!(rows.iter().any(|row| row.op == "TaskPort" && row.available));

        let threads = client
            .call(RequestOp::TaskThreads { pid: 1, start_time: 2 })
            .unwrap();
        match threads {
            ResponseOp::Threads(rows) => assert_eq!(rows[0].id, 42),
            other => panic!("unexpected threads: {other:?}"),
        }
        let smart = client
            .call(RequestOp::SmartRead { device: "disk0".into() })
            .unwrap();
        match smart {
            ResponseOp::Smart(info) => assert_eq!(format_smart(&info), "Fake\nHealthy\n30 °C\n2% used"),
            other => panic!("unexpected smart: {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }
}
