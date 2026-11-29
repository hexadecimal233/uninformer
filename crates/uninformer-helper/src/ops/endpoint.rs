use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use uninformer_ipc::{EsEvent, EndpointStatus, ErrorCode};

use super::OpError;

type EsClient = *mut c_void;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct EsProcessPrefix {
    audit_token: [u32; 8],
    ppid: i32,
    original_ppid: i32,
    group_id: i32,
    session_id: i32,
    codesigning_flags: u32,
    is_platform_binary: bool,
    is_es_client: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct EsMessagePrefix {
    version: u32,
    _pad: u32,
    time_sec: i64,
    time_nsec: i64,
    mach_time: u64,
    deadline: u64,
    process: *const EsProcessPrefix,
    seq_num: u64,
    action_type: u32,
    _action: [u8; 36],
    event_type: u32,
}

#[link(name = "EndpointSecurity", kind = "dylib")]
unsafe extern "C" {
    fn es_new_client(client: *mut EsClient, handler: *mut c_void) -> u32;
    fn es_delete_client(client: EsClient) -> u32;
    fn es_subscribe(client: EsClient, events: *const u32, count: u32) -> u32;
}

pub const DEFAULT_EVENTS: &[u32] = &[
    9,  // ES_EVENT_TYPE_NOTIFY_EXEC
    10, // ES_EVENT_TYPE_NOTIFY_OPEN
    11, // ES_EVENT_TYPE_NOTIFY_FORK
    12, // ES_EVENT_TYPE_NOTIFY_CLOSE
    15, // ES_EVENT_TYPE_NOTIFY_EXIT
];

struct State {
    client: Option<EsClient>,
    subscribed: Vec<u32>,
    status: String,
    detail: String,
    events: VecDeque<EsEvent>,
    seq: u64,
}

pub struct EndpointSecurity {
    state: Arc<Mutex<State>>,
}

unsafe impl Send for EndpointSecurity {}
unsafe impl Sync for EndpointSecurity {}

impl Default for EndpointSecurity {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointSecurity {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                client: None,
                subscribed: Vec::new(),
                status: "Stopped".to_string(),
                detail: "EndpointSecurity client not started".to_string(),
                events: VecDeque::new(),
                seq: 0,
            })),
        }
    }

    pub fn start(&self, events: Vec<u32>) -> Result<EndpointStatus, OpError> {
        let events = if events.is_empty() {
            DEFAULT_EVENTS.to_vec()
        } else {
            events
        };
        let mut state = self.state.lock().unwrap();
        if state.client.is_some() {
            return Ok(self.status_locked(&mut state));
        }

        let queue = self.state.clone();
        let block = RcBlock::new(move |_client: *mut c_void, message: *mut c_void| {
            if message.is_null() {
                return;
            }
            let message = unsafe { &*(message as *const EsMessagePrefix) };
            let process = unsafe { message.process.as_ref() };
            let pid = process
                .map(|process| process.audit_token[5])
                .unwrap_or_default();
            let ppid = process.map(|process| process.ppid).unwrap_or_default();
            let mut state = queue.lock().unwrap();
            state.seq = state.seq.wrapping_add(1);
            let seq = state.seq;
            state.events.push_back(EsEvent {
                seq,
                event_type: message.event_type,
                pid,
                ppid: ppid as u32,
                detail: format!("es event {}", message.event_type),
            });
            while state.events.len() > 256 {
                state.events.pop_front();
            }
        });

        let mut client: EsClient = std::ptr::null_mut();
        let result = unsafe { es_new_client(&mut client, RcBlock::as_ptr(&block) as *mut c_void) };
        std::mem::forget(block);
        match result {
            0 if !client.is_null() => {}
            0 => {
                state.status = "Error".to_string();
                state.detail = "es_new_client returned success with NULL client".to_string();
                return Err(OpError::internal(state.detail.clone()));
            }
            3 => {
                state.status = "Denied".to_string();
                state.detail = "EndpointSecurity entitlement missing (ERR_NOT_ENTITLED)".to_string();
                return Err(OpError::new(ErrorCode::NotEntitled, state.detail.clone()));
            }
            4 => {
                state.status = "Denied".to_string();
                state.detail = "Full Disk Access/TCC approval missing (ERR_NOT_PERMITTED)".to_string();
                return Err(OpError::new(ErrorCode::Denied, state.detail.clone()));
            }
            5 => {
                state.status = "Denied".to_string();
                state.detail = "helper is not running as root (ERR_NOT_PRIVILEGED)".to_string();
                return Err(OpError::new(ErrorCode::NotRoot, state.detail.clone()));
            }
            other => {
                state.status = "Error".to_string();
                state.detail = format!("es_new_client failed result {other}");
                return Err(OpError::internal(state.detail.clone()));
            }
        }

        let subscribe = unsafe { es_subscribe(client, events.as_ptr(), events.len() as u32) };
        if subscribe != 0 {
            unsafe { es_delete_client(client) };
            state.status = "Error".to_string();
            state.detail = format!("es_subscribe failed result {subscribe}");
            return Err(OpError::internal(state.detail.clone()));
        }

        state.client = Some(client);
        state.subscribed = events;
        state.status = "Running".to_string();
        state.detail = "EndpointSecurity client subscribed".to_string();
        Ok(self.status_locked(&mut state))
    }

    pub fn stop(&self) -> EndpointStatus {
        let mut state = self.state.lock().unwrap();
        if let Some(client) = state.client.take() {
            unsafe { es_delete_client(client) };
        }
        state.subscribed.clear();
        state.status = "Stopped".to_string();
        state.detail = "EndpointSecurity client stopped".to_string();
        self.status_locked(&mut state)
    }

    pub fn poll(&self, max: usize) -> EndpointStatus {
        let mut state = self.state.lock().unwrap();
        let mut events = Vec::new();
        while events.len() < max.min(64) {
            match state.events.pop_front() {
                Some(event) => events.push(event),
                None => break,
            }
        }
        let mut status = self.status_locked(&mut state);
        status.events = events;
        status
    }

    fn status_locked(&self, state: &mut State) -> EndpointStatus {
        EndpointStatus {
            state: state.status.clone(),
            detail: state.detail.clone(),
            subscribed_events: state.subscribed.clone(),
            events: Vec::new(),
        }
    }

    pub fn entitlement_present() -> bool {
        entitlement_value("com.apple.developer.endpoint-security.client").is_some()
    }
}

#[cfg(target_os = "macos")]
fn entitlement_value(name: &str) -> Option<bool> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::string::CFString;
    use core_foundation_sys::base::CFTypeRef;
    use core_foundation_sys::string::CFStringRef;

    type SecTaskRef = *mut c_void;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecTaskCreateFromSelf(allocator: *const c_void) -> SecTaskRef;
        fn SecTaskCopyValueForEntitlement(
            task: SecTaskRef,
            entitlement: CFStringRef,
            error: *mut CFTypeRef,
        ) -> CFTypeRef;
    }
    let task = unsafe { SecTaskCreateFromSelf(std::ptr::null()) };
    if task.is_null() {
        return None;
    }
    let key = CFString::new(name);
    let value = unsafe {
        SecTaskCopyValueForEntitlement(task, key.as_concrete_TypeRef(), std::ptr::null_mut())
    };
    unsafe { core_foundation_sys::base::CFRelease(task as CFTypeRef) };
    if value.is_null() {
        return None;
    }
    let value = unsafe { CFType::wrap_under_create_rule(value) };
    value
        .downcast::<CFBoolean>()
        .map(bool::from)
}

#[cfg(test)]
mod tests {
    #[test]
    fn es_attempt_returns_typed_denial_without_entitlement() {
        let es = super::EndpointSecurity::new();
        let result = es.start(Vec::new());
        match result {
            Ok(_) => println!("ES unexpectedly available"),
            Err(ref err) => println!("ES denied as expected: {:?} {}", err.code, err.message),
        }
        assert!(result.is_err(), "unprivileged ES client must not start");
    }
}
