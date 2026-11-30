use std::time::Instant;

use uninformer_ipc::{
    CapabilityState, ErrorCode, HelperCapabilities, OpCapability, PROTOCOL_VERSION, PrivilegedOp,
    Request, RequestOp, ResponseOp, ServiceScope, SourceState,
};

use crate::audit::AuditLog;
use crate::ops::OpError;
use crate::ops::linux;

pub struct Helper {
    audit: AuditLog,
}

impl Helper {
    pub fn new() -> Self {
        Self {
            audit: AuditLog::initialize(),
        }
    }

    pub fn audit(&self) -> &AuditLog {
        &self.audit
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
        let info = linux::system_info();
        let root = info.root;
        let mut ops = Vec::new();

        let pidfd = linux::probe_pidfd();
        let yama = linux::probe_yama();
        let read_memory = if root {
            Ok(())
        } else {
            Err(
                "process_vm_readv for arbitrary processes requires root or a ptrace relationship"
                    .to_string(),
            )
        };
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::TaskPort,
            vec![
                source("pidfd_open", pidfd.clone()),
                source("Yama ptrace_scope", yama.clone()),
            ],
        ));
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::ReadTaskMemory,
            vec![
                source("process_vm_readv", read_memory),
                source("Yama ptrace_scope", yama),
            ],
        ));

        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmcRead,
            vec![source("SMC", Err("AppleSMC is macOS-only".to_string()))],
        ));
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmcWrite,
            vec![source("SMC", Err("AppleSMC is macOS-only".to_string()))],
        ));

        let (nvme, ata) = linux::smart_devices();
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::SmartRead,
            vec![
                source(
                    "NVMe /dev/nvme*",
                    if nvme.is_empty() {
                        Err("no NVMe controller device in /dev".to_string())
                    } else {
                        Ok(())
                    },
                ),
                source(
                    "ATA /dev/sd*",
                    if ata.is_empty() {
                        Err("no SCSI/SATA block device in /dev".to_string())
                    } else {
                        Ok(())
                    },
                ),
                source(
                    "NVMe log page 0x02",
                    Err("requires nvme driver ioctl; probed at read time".to_string()),
                ),
            ],
        ));

        let systemd_system = crate::ops::systemd::probe(ServiceScope::System);
        let systemd_user = crate::ops::systemd::probe(ServiceScope::User);
        ops.push(OpCapability::from_sources(
            PrivilegedOp::LaunchdSystem,
            vec![
                source("systemd system bus", systemd_system),
                source("systemd session bus", systemd_user),
            ],
        ));
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::EndpointSecurity,
            vec![source(
                "EndpointSecurity",
                Err("EndpointSecurity is macOS-only".to_string()),
            )],
        ));

        let packet = linux::probe_capture();
        let perf = linux::probe_perf();
        ops.push(OpCapability::from_sources_primary(
            PrivilegedOp::PacketCapture,
            vec![
                source("AF_PACKET", packet),
                source("SO_ATTACH_FILTER", Ok(())),
                source("perf_event_open", perf),
            ],
        ));

        let mut notes = vec![
            "Linux backend: procfs/pidfd, NVMe/ATA SMART and AF_PACKET capture".to_string(),
            "SMC, launchd, EndpointSecurity and IOReport are unavailable on Linux".to_string(),
            "systemd service control is app-direct over D-Bus; it is not a helper operation"
                .to_string(),
        ];
        if !root {
            notes.push(
                "helper is not root; pidfd/process_vm_readv, AF_PACKET and SMART may be denied"
                    .to_string(),
            );
        }
        if let Some(scope) = info.yama_scope {
            notes.push(format!("Yama ptrace_scope={scope}"));
        }
        if let Some(paranoid) = info.perf_paranoid {
            notes.push(format!("perf_event_paranoid={paranoid}"));
        }
        if let Some(disabled) = info.bpf_disabled {
            notes.push(format!("unprivileged_bpf_disabled={disabled}"));
        }
        if let Some(caps) = info.cap_eff {
            notes.push(format!("CapEff={caps:#x}"));
        }

        HelperCapabilities {
            protocol: PROTOCOL_VERSION,
            helper_version: env!("CARGO_PKG_VERSION").to_string(),
            root,
            endpoint_security_entitled: false,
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
            RequestOp::TaskPort { pid, start_time } => linux::task_info(pid, start_time)
                .map(ResponseOp::TaskInfo)
                .map_err(map_error),
            RequestOp::TaskThreads { pid, start_time } => linux::task_threads(pid, start_time)
                .map(ResponseOp::Threads)
                .map_err(map_error),
            RequestOp::ReadTaskMemory {
                pid,
                start_time,
                address,
                length,
            } => linux::read_memory(pid, start_time, address, length)
                .map(|data| ResponseOp::Memory(uninformer_ipc::MemoryChunk { address, data }))
                .map_err(map_error),
            RequestOp::SmcRead { .. }
            | RequestOp::SmcWrite { .. }
            | RequestOp::SmcEnumerate { .. } => Err(OpError::unsupported("AppleSMC is macOS-only")),
            RequestOp::IoReportChannels { .. } => {
                Err(OpError::unsupported("IOReport is macOS-only"))
            }
            RequestOp::SmartRead { device } => linux::smart_read(&device)
                .map(ResponseOp::Smart)
                .map_err(map_error),
            RequestOp::NvmeLogPages { device } => linux::nvme_log_pages(&device)
                .map(ResponseOp::NvmeLogPages)
                .map_err(map_error),
            RequestOp::PacketCapture {
                interface,
                count,
                timeout_ms,
            } => linux::capture(&interface, count, timeout_ms)
                .map(|records| ResponseOp::Packets {
                    records,
                    truncated: false,
                })
                .map_err(map_error),
            RequestOp::ServiceAction { action, name, scope } => {
                crate::ops::systemd::action(action, &name, scope)
                    .map(|_| ResponseOp::ServiceActionDone {
                        action,
                        name,
                        scope,
                        status: 0,
                    })
                    .map_err(map_error)
            }
            RequestOp::LaunchdList
            | RequestOp::LaunchdAction { .. }
            | RequestOp::LaunchdProperties { .. }
            | RequestOp::LaunchdInstallPlist { .. }
            | RequestOp::LaunchdRemovePlist { .. } => {
                Err(OpError::unsupported("launchd is macOS-only"))
            }
            RequestOp::EndpointSecurity { .. } => {
                Err(OpError::unsupported("EndpointSecurity is macOS-only"))
            }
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

fn map_error(message: String) -> OpError {
    if message.contains("Yama")
        || message.contains("ptrace")
        || message.contains("root")
        || message.contains("denied")
        || message.contains("EPERM")
        || message.contains("EACCES")
    {
        OpError::denied(message)
    } else if message.contains("not present")
        || message.contains("not supported")
        || message.contains("no NVMe")
        || message.contains("no SCSI")
        || message.contains("unsupported")
        || message.contains("authentication")
        || message.contains("not authorized")
        || message.contains("Access denied")
    {
        OpError::unsupported(message)
    } else {
        OpError::internal(message)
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
                || reason.contains("denied")
                || reason.contains("requires root")
                || reason.contains("requires nvme")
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
