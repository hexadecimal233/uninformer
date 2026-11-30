//! Minimal libxpc client for the privileged helper Mach service.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use block2::RcBlock;

use crate::{IpcError, IpcResult, RpcTransport, MAX_FRAME_BYTES};

type XpcObject = *mut c_void;
type XpcConnection = *mut c_void;

pub const MACH_SERVICE: &str = "com.unixinformer.helper";

unsafe extern "C" {
    fn xpc_connection_create_mach_service(
        name: *const c_char,
        targetq: *mut c_void,
        flags: u64,
    ) -> XpcConnection;
    fn xpc_connection_set_event_handler(connection: XpcConnection, handler: *mut c_void);
    fn xpc_connection_resume(connection: XpcConnection);
    fn xpc_connection_cancel(connection: XpcConnection);
    fn xpc_connection_send_message(connection: XpcConnection, message: XpcObject);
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
    fn xpc_copy_description(object: XpcObject) -> *mut c_char;
    fn xpc_release(object: XpcObject);
}

// SAFETY: libxpc connections and data objects are safe to use from any thread;
// the worker owns this transport exclusively after construction.
unsafe impl Send for XpcTransport {}

pub struct XpcTransport {
    connection: XpcConnection,
    replies: Receiver<Result<Vec<u8>, String>>,
    write_buffer: Vec<u8>,
    read_buffer: VecDeque<u8>,
    timeout: Duration,
}

impl XpcTransport {
    pub fn connect(timeout: Duration) -> IpcResult<Self> {
        let service = CString::new(MACH_SERVICE)
            .map_err(|_| IpcError::Protocol("invalid Mach service name".to_string()))?;
        let connection =
            unsafe { xpc_connection_create_mach_service(service.as_ptr(), std::ptr::null_mut(), 0) };
        if connection.is_null() {
            return Err(IpcError::HelperUnavailable(
                "xpc_connection_create_mach_service returned NULL".to_string(),
            ));
        }
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |object: XpcObject| {
            if object.is_null() {
                let _ = tx.send(Err("XPC connection returned a null object".to_string()));
                return;
            }
            if is_connection(object) {
                return;
            }
            if is_error(object) {
                let _ = tx.send(Err(xpc_description(object)));
                return;
            }
            let mut len = 0usize;
            let data = unsafe { xpc_dictionary_get_data(object, c"frame".as_ptr(), &mut len) };
            if data.is_null() || len == 0 || len > MAX_FRAME_BYTES {
                let _ = tx.send(Err("XPC reply has no valid frame".to_string()));
                return;
            }
            let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, len) }.to_vec();
            let _ = tx.send(Ok(bytes));
        });
        unsafe {
            xpc_connection_set_event_handler(
                connection,
                RcBlock::as_ptr(&handler) as *mut c_void,
            );
            xpc_connection_resume(connection);
        }
        std::mem::forget(handler);
        Ok(Self {
            connection,
            replies: rx,
            write_buffer: Vec::new(),
            read_buffer: VecDeque::new(),
            timeout,
        })
    }

    fn send_frame(&mut self, frame: &[u8]) -> io::Result<()> {
        let dict = unsafe { xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        if dict.is_null() {
            return Err(io::Error::other("xpc_dictionary_create returned NULL"));
        }
        unsafe {
            xpc_dictionary_set_data(
                dict,
                c"frame".as_ptr(),
                frame.as_ptr() as *const c_void,
                frame.len(),
            );
            xpc_connection_send_message(self.connection, dict);
            xpc_release(dict);
        }
        Ok(())
    }
}

impl RpcTransport for XpcTransport {
    fn set_timeouts(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        if let Some(timeout) = timeout {
            self.timeout = timeout;
        }
        Ok(())
    }
}

impl Write for XpcTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut consumed = 0usize;
        while self.write_buffer.len().saturating_sub(consumed) >= 4 {
            let len = u32::from_be_bytes([
                self.write_buffer[consumed],
                self.write_buffer[consumed + 1],
                self.write_buffer[consumed + 2],
                self.write_buffer[consumed + 3],
            ]) as usize;
            if len == 0 || len > MAX_FRAME_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid outgoing frame length",
                ));
            }
            if self.write_buffer.len().saturating_sub(consumed) < 4 + len {
                break;
            }
            let frame = self.write_buffer[consumed..consumed + 4 + len].to_vec();
            self.send_frame(&frame)?;
            consumed += 4 + len;
        }
        if consumed > 0 {
            self.write_buffer.drain(..consumed);
        }
        Ok(())
    }
}

impl Read for XpcTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.read_buffer.is_empty() {
            match self.replies.recv_timeout(self.timeout) {
                Ok(Ok(bytes)) => self.read_buffer.extend(bytes),
                Ok(Err(reason)) => {
                    return Err(io::Error::other(reason));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "helper reply timed out",
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("helper connection closed"));
                }
            }
        }
        let count = buf.len().min(self.read_buffer.len());
        for (slot, byte) in buf.iter_mut().zip(self.read_buffer.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

impl Drop for XpcTransport {
    fn drop(&mut self) {
        if !self.connection.is_null() {
            unsafe {
                xpc_connection_cancel(self.connection);
                xpc_release(self.connection);
            }
        }
    }
}

fn is_connection(object: XpcObject) -> bool {
    type_name(object).is_some_and(|name| name == "connection")
}

fn is_error(object: XpcObject) -> bool {
    type_name(object).is_some_and(|name| name == "error")
}

fn type_name(object: XpcObject) -> Option<String> {
    let kind = unsafe { xpc_get_type(object) };
    if kind.is_null() {
        return None;
    }
    let name = unsafe { xpc_type_get_name(kind) };
    if name.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned())
}

fn xpc_description(object: XpcObject) -> String {
    let description = unsafe { xpc_copy_description(object) };
    if description.is_null() {
        return "XPC connection error".to_string();
    }
    let text = unsafe { CStr::from_ptr(description) }
        .to_string_lossy()
        .into_owned();
    unsafe { libc::free(description as *mut c_void) };
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_is_bounded() {
        let (_sender, replies) = mpsc::channel();
        let mut transport = XpcTransport {
            connection: std::ptr::null_mut(),
            replies,
            write_buffer: Vec::new(),
            read_buffer: VecDeque::new(),
            timeout: Duration::from_millis(20),
        };
        let mut buf = [0u8; 4];
        let error = transport.read(&mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn xpc_transport_connect_is_typed_when_service_is_missing() {
        match XpcTransport::connect(Duration::from_millis(100)) {
            Ok(_) => {}
            Err(IpcError::HelperUnavailable(_))
            | Err(IpcError::HelperNotApproved(_))
            | Err(IpcError::PermissionDenied(_))
            | Err(IpcError::Timeout { .. }) => {}
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
}
