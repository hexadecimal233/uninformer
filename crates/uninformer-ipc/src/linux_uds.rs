//! Unix-domain socket client for the Linux privileged helper.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use crate::{IpcError, IpcResult, RpcTransport};

pub struct UnixTransport {
    stream: UnixStream,
}

impl UnixTransport {
    pub fn connect(timeout: Duration) -> IpcResult<Self> {
        let mut last = None;
        for path in socket_candidates() {
            match UnixStream::connect(&path) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(timeout))
                        .map_err(IpcError::Io)?;
                    stream
                        .set_write_timeout(Some(timeout))
                        .map_err(IpcError::Io)?;
                    return Ok(Self { stream });
                }
                Err(error) => {
                    last = Some((path, error));
                }
            }
        }
        match last {
            Some((path, error)) if error.kind() == io::ErrorKind::PermissionDenied => {
                Err(IpcError::PermissionDenied(format!("{}: {error}", path.display())))
            }
            Some((path, error)) if error.kind() == io::ErrorKind::TimedOut => Err(IpcError::Timeout {
                operation: format!("connect {}", path.display()),
                ms: timeout.as_millis() as u32,
            }),
            Some((path, error)) => Err(IpcError::HelperUnavailable(format!(
                "{}: {error}",
                path.display()
            ))),
            None => Err(IpcError::HelperUnavailable(
                "no helper socket path is available".to_string(),
            )),
        }
    }
}

impl RpcTransport for UnixTransport {
    fn set_timeouts(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)?;
        self.stream.set_write_timeout(timeout)
    }
}

impl Read for UnixTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf)
    }
}

impl Write for UnixTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub fn socket_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    paths.push(PathBuf::from("/run/uninformer/helper.sock"));
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        paths.push(PathBuf::from(runtime).join("uninformer/helper.sock"));
    }
    paths.push(PathBuf::from(format!(
        "/tmp/uninformer-{}/helper.sock",
        unsafe { libc::geteuid() }
    )));
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_socket_is_a_typed_unavailable_error() {
        let error = match UnixTransport::connect(Duration::from_millis(50)) {
            Ok(_) => return,
            Err(error) => error,
        };
        assert!(matches!(
            error,
            IpcError::HelperUnavailable(_)
                | IpcError::PermissionDenied(_)
                | IpcError::Timeout { .. }
        ));
    }
}
