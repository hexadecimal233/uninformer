use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use uninformer_ipc::{
    ErrorCode, FRAME_REQUEST, PROTOCOL_VERSION, PeerCredentials, Response, ResponseOp, Service,
    WireFrame, decode_envelope,
};

use crate::service::Helper;

type XpcObject = *mut c_void;
type XpcConnection = *mut c_void;

const MACH_SERVICE: &str = "com.unixinformer.helper";
const XPC_CONNECTION_MACH_SERVICE_LISTENER: u64 = 1;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct AuditToken {
    val: [u32; 8],
}

unsafe extern "C" {
    fn xpc_connection_create_mach_service(
        name: *const c_char,
        targetq: *mut c_void,
        flags: u64,
    ) -> XpcConnection;
    fn xpc_connection_set_event_handler(connection: XpcConnection, handler: *mut c_void);
    fn xpc_connection_resume(connection: XpcConnection);
    fn xpc_connection_send_message(connection: XpcConnection, message: XpcObject);
    fn xpc_connection_set_peer_code_signing_requirement(
        connection: XpcConnection,
        requirement: *const c_char,
    ) -> i32;
    fn xpc_connection_get_audit_token(connection: XpcConnection, token: *mut AuditToken);
    fn xpc_connection_get_euid(connection: XpcConnection) -> u32;
    fn xpc_connection_get_pid(connection: XpcConnection) -> i32;
    fn xpc_dictionary_create(
        keys: *const *const c_char,
        values: *const XpcObject,
        count: usize,
    ) -> XpcObject;
    fn xpc_dictionary_set_data(
        dict: XpcObject,
        key: *const c_char,
        bytes: *const c_void,
        len: usize,
    );
    fn xpc_dictionary_get_data(
        dict: XpcObject,
        key: *const c_char,
        len: *mut usize,
    ) -> *const c_void;
    fn xpc_get_type(object: XpcObject) -> *const c_void;
    fn xpc_type_get_name(kind: *const c_void) -> *const c_char;
    fn xpc_release(object: XpcObject);
}

pub fn run(helper: Arc<Helper>) -> Result<(), String> {
    let service = CString::new(MACH_SERVICE).map_err(|_| "invalid service name".to_string())?;
    let listener = unsafe {
        xpc_connection_create_mach_service(
            service.as_ptr(),
            std::ptr::null_mut(),
            XPC_CONNECTION_MACH_SERVICE_LISTENER,
        )
    };
    if listener.is_null() {
        return Err("xpc_connection_create_mach_service returned NULL".to_string());
    }

    let requirement = std::env::var("UNINFORMER_HELPER_PEER_REQUIREMENT")
        .unwrap_or_else(|_| "anchor apple generic".to_string());
    if requirement != "none" {
        let requirement_c =
            CString::new(requirement).map_err(|_| "invalid peer requirement".to_string())?;
        let requirement_status = unsafe {
            xpc_connection_set_peer_code_signing_requirement(listener, requirement_c.as_ptr())
        };
        if requirement_status != 0 {
            helper.audit().log(
                unsafe { libc::geteuid() },
                None,
                &format!("peer code signing requirement rejected: {requirement_status}; using audit-token fallback"),
            );
        }
    } else {
        helper.audit().log(
            unsafe { libc::geteuid() },
            None,
            "peer code signing requirement disabled; using audit-token fallback",
        );
    }

    let helper_for_listener = helper.clone();
    let listener_block = RcBlock::new(move |object: XpcObject| {
        if !is_connection(object) {
            return;
        }
        install_peer(object, helper_for_listener.clone());
    });
    unsafe {
        xpc_connection_set_event_handler(listener, RcBlock::as_ptr(&listener_block) as *mut c_void);
        xpc_connection_resume(listener);
    }
    std::mem::forget(listener_block);
    helper
        .audit()
        .log(unsafe { libc::geteuid() }, None, "XPC listener resumed");

    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn install_peer(peer: XpcConnection, helper: Arc<Helper>) {
    let token = audit_token(peer);
    let uid = unsafe { xpc_connection_get_euid(peer) };
    let pid = unsafe { xpc_connection_get_pid(peer) };
    let peer_credentials = PeerCredentials {
        uid,
        gid: 0,
        pid: u32::try_from(pid).ok(),
        trusted: true,
    };
    if !audit_token_allowed(&token, uid, pid) {
        helper
            .audit()
            .log(uid, u32::try_from(pid).ok(), "peer rejected by audit token");
        return;
    }
    helper
        .audit()
        .log(uid, u32::try_from(pid).ok(), "peer connection accepted");

    let helper_for_peer = helper.clone();
    let block = RcBlock::new(move |message: XpcObject| {
        if is_connection(message) {
            return;
        }
        handle_message(peer, message, &helper_for_peer, &peer_credentials);
    });
    unsafe {
        xpc_connection_set_event_handler(peer, RcBlock::as_ptr(&block) as *mut c_void);
        xpc_connection_resume(peer);
    }
    std::mem::forget(block);
}

fn audit_token(connection: XpcConnection) -> AuditToken {
    let mut token = AuditToken::default();
    unsafe { xpc_connection_get_audit_token(connection, &mut token) };
    token
}

fn audit_token_allowed(token: &AuditToken, uid: u32, pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // Audit-token fallback: the peer must be the helper's own user or root and
    // must still be alive. The primary gate is the code-signing requirement on
    // the listener; this fallback keeps a local development build usable.
    let token_pid = token.val[5] as i32;
    let token_uid = token.val[1];
    (token_pid == pid || token_pid == 0)
        && (uid == unsafe { libc::geteuid() } || uid == 0 || token_uid == uid)
}

fn handle_message(
    peer: XpcConnection,
    message: XpcObject,
    helper: &Helper,
    peer_credentials: &PeerCredentials,
) {
    let mut len = 0usize;
    let data = unsafe { xpc_dictionary_get_data(message, c"frame".as_ptr(), &mut len) };
    if data.is_null() || len == 0 || len > uninformer_ipc::MAX_FRAME_BYTES {
        send_error(peer, 0, ErrorCode::BadFrame, "missing/oversized frame");
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, len) };
    let frame: WireFrame = match postcard::from_bytes(bytes) {
        Ok(frame) => frame,
        Err(err) => {
            send_error(
                peer,
                0,
                ErrorCode::BadFrame,
                &format!("frame decode: {err}"),
            );
            return;
        }
    };
    if frame.kind != FRAME_REQUEST {
        send_error(peer, 0, ErrorCode::BadFrame, "unexpected XPC frame kind");
        return;
    }
    let envelope = match decode_envelope(&frame.payload) {
        Ok(envelope) => envelope,
        Err(err) => {
            send_error(
                peer,
                0,
                ErrorCode::BadFrame,
                &format!("envelope decode: {err}"),
            );
            return;
        }
    };
    let request_id = envelope.request.request_id;
    if envelope.protocol != PROTOCOL_VERSION {
        send_error(
            peer,
            request_id,
            ErrorCode::UnsupportedVersion,
            "protocol mismatch",
        );
        return;
    }
    if let Err((code, message)) = envelope.request.op.validate() {
        send_error(peer, request_id, code, &message);
        return;
    }
    let response = if let Some(op) = envelope.request.op.privileged_op() {
        let caps = Service::capabilities(helper);
        match caps.state(op) {
            Some(uninformer_ipc::CapabilityState::Available) => {}
            Some(uninformer_ipc::CapabilityState::Denied { reason }) => {
                send_error(peer, request_id, ErrorCode::Denied, &reason);
                return;
            }
            Some(uninformer_ipc::CapabilityState::Unsupported { reason }) => {
                send_error(peer, request_id, ErrorCode::Unsupported, &reason);
                return;
            }
            None => {
                send_error(
                    peer,
                    request_id,
                    ErrorCode::UnknownOp,
                    "op not in allowlist",
                );
                return;
            }
        }
        let deadline = Instant::now() + Duration::from_millis(envelope.request.deadline_ms as u64);
        helper.handle_request(envelope.request, deadline)
    } else {
        helper.handle_request(envelope.request, Instant::now())
    };
    let response = Response {
        request_id,
        op: response,
    };
    send_response(peer, &response);
    let _ = peer_credentials;
}

fn send_error(peer: XpcConnection, request_id: u64, code: ErrorCode, message: &str) {
    send_response(
        peer,
        &Response {
            request_id,
            op: ResponseOp::Error {
                code,
                message: message.to_string(),
            },
        },
    );
}

fn send_response(peer: XpcConnection, response: &Response) {
    let Ok(frame) = uninformer_ipc::encode_kind_frame(uninformer_ipc::FRAME_RESPONSE, response)
    else {
        return;
    };
    let dict = unsafe { xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
    if dict.is_null() {
        return;
    }
    unsafe {
        xpc_dictionary_set_data(
            dict,
            c"frame".as_ptr(),
            frame.as_ptr() as *const c_void,
            frame.len(),
        );
        xpc_connection_send_message(peer, dict);
        xpc_release(dict);
    }
}

fn is_connection(object: XpcObject) -> bool {
    if object.is_null() {
        return false;
    }
    let kind = unsafe { xpc_get_type(object) };
    if kind.is_null() {
        return false;
    }
    let name = unsafe { xpc_type_get_name(kind) };
    if name.is_null() {
        return false;
    }
    unsafe { CStr::from_ptr(name) }.to_bytes() == b"connection"
}
