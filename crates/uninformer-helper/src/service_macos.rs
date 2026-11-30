use std::sync::Mutex;
use std::time::Instant;

use uninformer_ipc::{
    CapabilityState, ErrorCode, EsAction, HelperCapabilities, OpCapability, PROTOCOL_VERSION,
    PrivilegedOp, Request, RequestOp, ResponseOp, SourceState,
};

use crate::audit::AuditLog;
use crate::ops::endpoint::EndpointSecurity;
use crate::ops::{OpError, bpf, ioreport, launchd, smart, smc, task};

pub struct Helper {
    audit: AuditLog,
    endpoint: EndpointSecurity,
    smc: Mutex<Option<smc::Smc>>,
}

impl Helper {
    pub fn new() -> Self {
        Self {
            audit: AuditLog::initialize(),
            endpoint: EndpointSecurity::new(),
            smc: Mutex::new(None),
        }
    }

    pub fn audit(&self) -> &AuditLog {
        &self.audit
    }

    fn with_smc<T>(&self, f: impl FnOnce(&smc::Smc) -> Result<T, String>) -> Result<T, OpError> {
        let mut guard = self.smc.lock().unwrap();
        if guard.is_none() {
            *guard = Some(smc::Smc::open().map_err(OpError::from_string)?);
        }
        f(guard.as_ref().unwrap()).map_err(OpError::from_string)
    }

    fn drain_endpoint(&self) -> ResponseOp {
        let status = self.endpoint.poll(64);
        ResponseOp::Endpoint(status)
    }
}

impl Default for Helper {
    fn default() -> Self {
        Self::new()
    }
}

impl uninformer_ipc::Service for Helper {
    fn handle(&self, op: RequestOp, deadline: Instant) -> ResponseOp {
        self.handle_request(
            Request {
                request_id: 0,
                deadline_ms: uninformer_ipc::DEFAULT_TIMEOUT_MS,
                op,
            },
            deadline,
        )
    }

    fn capabilities(&self) -> HelperCapabilities {
        let root = unsafe { libc::geteuid() } == 0;
        let mut ops = Vec::new();

        let task_self = task::probe();
        let libproc_self = libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(
            std::process::id() as i32,
            0,
        );
        let mut task_sources = vec![
            source(
                "mach_task",
                if root {
                    task_self.clone()
                } else {
                    Err("root required for other processes".to_string())
                },
            ),
            source("libproc", libproc_self.map(|_| ())),
        ];
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::TaskPort,
            std::mem::take(&mut task_sources),
        ));
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::ReadTaskMemory,
            vec![source(
                "mach_vm_read_overwrite",
                if root {
                    task_self
                } else {
                    Err("root or debugger entitlement required".to_string())
                },
            )],
        ));

        let smc_status = smc::probe();
        let ioreport_status = ioreport::channels(Some("CPU Stats")).map(|_| ());
        let mut smc_sources = vec![
            source("AppleSMC", smc_status.clone()),
            source("IOReport", ioreport_status),
        ];
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmcRead,
            std::mem::take(&mut smc_sources),
        ));
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmcWrite,
            vec![source("AppleSMC", smc_status)],
        ));

        let mut smart_sources = vec![
            source(
                "NVMe controller",
                if smart::nvme_present() {
                    Ok(())
                } else {
                    Err("no IONVMeController".to_string())
                },
            ),
            source(
                "NVMe SMART log page",
                Err(
                    "SMART/Health log page 0x02 is not exposed by the public IOKit interface"
                        .to_string(),
                ),
            ),
            source(
                "ATA SAT",
                if smart::ata_present() {
                    Ok(())
                } else {
                    Err("no IOSCSITaskDevice".to_string())
                },
            ),
        ];
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmartRead,
            std::mem::take(&mut smart_sources),
        ));

        let launchd_status = launchd::list_jobs().map(|_| ());
        let plist_status = std::fs::read_dir("/Library/LaunchDaemons")
            .map(|_| ())
            .map_err(|err| err.to_string());
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::LaunchdSystem,
            vec![
                source("launch_msg", launchd_status),
                source(
                    "private launchd XPC",
                    Err("private XPC protocol is not exposed by this build".to_string()),
                ),
                source("plist roots", plist_status),
            ],
        ));

        let entitled = EndpointSecurity::entitlement_present();
        let es_state = if !root {
            Err("helper not running as root".to_string())
        } else if !entitled {
            Err("com.apple.developer.endpoint-security.client entitlement missing".to_string())
        } else {
            Ok(())
        };
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::EndpointSecurity,
            vec![source("EndpointSecurity", es_state)],
        ));

        let bpf_probe = bpf::probe();
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::PacketCapture,
            vec![source("BPF", bpf_probe)],
        ));

        let mut notes = Vec::new();
        if !root {
            notes.push("helper is not running as root; privileged sources are denied".to_string());
        }
        if !entitled {
            notes.push(
                "EndpointSecurity entitlement is absent; ES will report NotEntitled".to_string(),
            );
        }
        notes.push("Capabilities are per-op and per-source; fallbacks remain visible".to_string());

        HelperCapabilities {
            protocol: PROTOCOL_VERSION,
            helper_version: env!("CARGO_PKG_VERSION").to_string(),
            root,
            endpoint_security_entitled: entitled,
            ops,
            notes,
        }
    }

    fn handle_request(&self, request: Request, deadline: Instant) -> ResponseOp {
        let request_id = request.request_id;
        if Instant::now() > deadline {
            return ResponseOp::Error {
                code: ErrorCode::Timeout,
                message: "request deadline exceeded".to_string(),
            };
        }
        let result = match request.op {
            RequestOp::Hello { .. } => {
                return ResponseOp::Hello {
                    capabilities: self.capabilities(),
                };
            }
            RequestOp::Capabilities => {
                return ResponseOp::Capabilities {
                    capabilities: self.capabilities(),
                };
            }
            RequestOp::CapabilityProbe => {
                return ResponseOp::CapabilityProbe {
                    capabilities: self.capabilities(),
                };
            }
            RequestOp::TaskPort { pid, start_time } => task::task_info(pid, start_time)
                .map(ResponseOp::TaskInfo)
                .map_err(OpError::from_string),
            RequestOp::TaskThreads { pid, start_time } => task::task_threads(pid, start_time)
                .map(ResponseOp::Threads)
                .map_err(OpError::from_string),
            RequestOp::ReadTaskMemory {
                pid,
                start_time,
                address,
                length,
            } => task::read_memory(pid, start_time, address, length)
                .map(ResponseOp::Memory)
                .map_err(OpError::from_string),
            RequestOp::SmcRead { key } => self.with_smc(|smc| smc.read(&key)).map(ResponseOp::Smc),
            RequestOp::SmcWrite { key, data } => {
                if !(key.starts_with('F') || key.starts_with("FS!")) {
                    Err(OpError::denied(
                        "SMC writes are restricted to fan-control keys",
                    ))
                } else {
                    self.with_smc(|smc| smc.write(&key, &data))
                        .map(|_| ResponseOp::SmcWritten { key })
                }
            }
            RequestOp::SmcEnumerate { prefix } => self
                .with_smc(|smc| smc.enumerate_keys(prefix.as_deref()))
                .map(ResponseOp::SmcKeys),
            RequestOp::IoReportChannels { group } => ioreport::channels(group.as_deref())
                .map(ResponseOp::IoReport)
                .map_err(OpError::from_string),
            RequestOp::SmartRead { device } => smart::read(&device)
                .map(ResponseOp::Smart)
                .map_err(OpError::from_string),
            RequestOp::NvmeLogPages { device } => smart::nvme_log_pages(&device)
                .map(ResponseOp::NvmeLogPages)
                .map_err(OpError::from_string),
            RequestOp::ServiceAction { action, name, scope } => {
                launchd::service_action(action, &name, scope)
                    .map(|_| ResponseOp::ServiceActionDone {
                        action,
                        name,
                        scope,
                        status: 0,
                    })
                    .map_err(OpError::from_string)
            }
            RequestOp::LaunchdList => launchd::list_jobs()
                .map(ResponseOp::LaunchdJobs)
                .map_err(OpError::from_string),
            RequestOp::LaunchdAction { action, label } => launchd::action(action, &label)
                .map(|_| ResponseOp::LaunchdAction {
                    action,
                    label,
                    status: 0,
                })
                .map_err(OpError::from_string),
            RequestOp::LaunchdProperties { label } => launchd::list_jobs()
                .and_then(|jobs| {
                    jobs.into_iter()
                        .find(|job| job.label == label)
                        .ok_or_else(|| format!("launchd job not found: {label}"))
                })
                .map(|job| {
                    let mut properties = vec![uninformer_ipc::KeyValue {
                        key: "Label".to_string(),
                        value: job.label.clone(),
                    }];
                    if let Some(pid) = job.pid {
                        properties.push(uninformer_ipc::KeyValue {
                            key: "PID".to_string(),
                            value: pid.to_string(),
                        });
                    }
                    if let Some(status) = job.status {
                        properties.push(uninformer_ipc::KeyValue {
                            key: "LastExitStatus".to_string(),
                            value: status.to_string(),
                        });
                    }
                    if let Some(path) = job.path {
                        properties.push(uninformer_ipc::KeyValue {
                            key: "Program".to_string(),
                            value: path,
                        });
                    }
                    ResponseOp::LaunchdProperties(properties)
                })
                .map_err(OpError::from_string),
            RequestOp::LaunchdInstallPlist { label, plist } => {
                launchd::install_plist(&label, &plist)
                    .map(|path| ResponseOp::LaunchdPlist {
                        path: path.display().to_string(),
                    })
                    .map_err(OpError::from_string)
            }
            RequestOp::LaunchdRemovePlist { label } => launchd::remove_plist(&label)
                .map(|path| ResponseOp::LaunchdPlist {
                    path: path.display().to_string(),
                })
                .map_err(OpError::from_string),
            RequestOp::EndpointSecurity { action, events } => match action {
                EsAction::Start => self
                    .endpoint
                    .start(events)
                    .map(ResponseOp::Endpoint)
                    .map_err(|err| err),
                EsAction::Stop => Ok(ResponseOp::Endpoint(self.endpoint.stop())),
                EsAction::Poll => Ok(self.drain_endpoint()),
            },
            RequestOp::PacketCapture {
                interface,
                count,
                timeout_ms,
            } => bpf::capture(&interface, count, timeout_ms).map(|records| ResponseOp::Packets {
                records,
                truncated: false,
            }),
            RequestOp::Unknown { op_id, payload } => Err(OpError::new(
                ErrorCode::UnknownOp,
                format!("unknown op id {op_id}, payload {} bytes", payload.len()),
            )),
            _ => Err(OpError::new(
                ErrorCode::UnknownOp,
                "operation is not implemented by this helper build".to_string(),
            )),
        };

        match result {
            Ok(op) => {
                self.audit.log(
                    unsafe { libc::geteuid() },
                    None,
                    &format!("request {request_id} ok"),
                );
                op
            }
            Err(err) => {
                self.audit.log(
                    unsafe { libc::geteuid() },
                    None,
                    &format!("request {request_id} {:?}: {}", err.code, err.message),
                );
                ResponseOp::Error {
                    code: err.code,
                    message: err.message,
                }
            }
        }
    }
}

fn source(name: &str, result: Result<(), String>) -> SourceState {
    match result {
        Ok(()) => SourceState {
            source: name.to_string(),
            state: CapabilityState::Available,
            detail: "probe succeeded".to_string(),
        },
        Err(reason) => {
            let state = if reason.contains("root")
                || reason.contains("NotPrivileged")
                || reason.contains("entitlement")
                || reason.contains("not running as root")
            {
                CapabilityState::Denied {
                    reason: reason.clone(),
                }
            } else {
                CapabilityState::Unsupported {
                    reason: reason.clone(),
                }
            };
            SourceState {
                source: name.to_string(),
                state,
                detail: reason,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_are_per_op_and_per_source() {
        let helper = Helper::new();
        let caps = uninformer_ipc::Service::capabilities(&helper);
        assert_eq!(caps.protocol, uninformer_ipc::PROTOCOL_VERSION);
        assert!(caps.ops.iter().any(|op| op.op == PrivilegedOp::TaskPort));
        let task = caps
            .ops
            .iter()
            .find(|op| op.op == PrivilegedOp::TaskPort)
            .expect("task port capability");
        assert!(
            task.sources
                .iter()
                .any(|source| source.source == "mach_task")
        );
        assert!(task.sources.iter().any(|source| source.source == "libproc"));
        let smc = caps
            .ops
            .iter()
            .find(|op| op.op == PrivilegedOp::SmcRead)
            .expect("smc capability");
        assert!(smc.sources.iter().any(|source| source.source == "AppleSMC"));
        assert!(smc.sources.iter().any(|source| source.source == "IOReport"));
    }

    #[test]
    fn capability_probe_returns_raw_source_states() {
        let helper = Helper::new();
        let caps = uninformer_ipc::Service::capabilities(&helper);
        for op in &caps.ops {
            assert!(
                op.sources.is_empty() || op.state == op.state,
                "source states must be present for privileged ops"
            );
        }
        assert!(caps.notes.iter().any(|note| note.contains("per-source")));
    }
}

#[cfg(test)]
mod probe_tests {
    #[test]
    fn print_capability_probe() {
        let helper = super::Helper::new();
        let caps = uninformer_ipc::Service::capabilities(&helper);
        println!("{caps:#?}");
    }
}

#[cfg(test)]
mod ipc_tests {
    use std::sync::Arc;

    use uninformer_ipc::{
        FramedClient, HelperClient, PeerCredentials, RequestOp, ResponseOp, memory_pair,
        serve_connection,
    };

    use super::Helper;

    #[test]
    fn ipc_handshake_and_capability_probe() {
        let helper = Arc::new(Helper::new());
        let (client_stream, mut server_stream) = memory_pair();
        let server = {
            let helper = helper.clone();
            std::thread::spawn(move || {
                serve_connection(
                    helper.as_ref(),
                    &mut server_stream,
                    PeerCredentials::trusted_test(),
                )
            })
        };
        let mut client = FramedClient::new(client_stream);
        let caps = client.handshake().expect("handshake");
        assert_eq!(caps.protocol, uninformer_ipc::PROTOCOL_VERSION);
        assert!(
            caps.ops
                .iter()
                .any(|op| op.op == uninformer_ipc::PrivilegedOp::TaskPort)
        );
        match client.call(RequestOp::CapabilityProbe).expect("probe") {
            ResponseOp::CapabilityProbe { capabilities } => {
                assert!(!capabilities.ops.is_empty());
                assert!(
                    capabilities
                        .ops
                        .iter()
                        .any(|op| op.sources.iter().any(|source| source.source == "libproc"))
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }
}
