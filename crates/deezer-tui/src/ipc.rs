//! Cross-platform local IPC between the TUI client (or CLI commands) and the
//! background daemon.
//!
//! - **Unix**: Unix domain socket at `<config_dir>/daemon.sock`.
//! - **Windows**: local Named Pipe at `\\.\pipe\deezer-tui-<hash>`.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[cfg(unix)]
mod platform {
    use super::*;
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};

    pub type IpcReadHalf = tokio::net::unix::OwnedReadHalf;
    pub type IpcWriteHalf = tokio::net::unix::OwnedWriteHalf;

    /// Get the Unix socket path for daemon IPC.
    pub fn socket_path() -> PathBuf {
        deezer_core::Config::dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("daemon.sock")
    }

    pub fn endpoint_display() -> String {
        socket_path().display().to_string()
    }

    pub struct IpcListener {
        inner: UnixListener,
        path: PathBuf,
    }

    impl IpcListener {
        pub fn bind() -> io::Result<Self> {
            let path = socket_path();
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let inner = UnixListener::bind(&path)?;
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(Self { inner, path })
        }

        pub async fn accept(&mut self) -> io::Result<IpcStream> {
            let (stream, _addr) = self.inner.accept().await?;
            Ok(IpcStream(stream))
        }

        pub fn cleanup(&self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub struct IpcStream(UnixStream);

    impl IpcStream {
        pub async fn connect() -> io::Result<Self> {
            UnixStream::connect(socket_path()).await.map(Self)
        }

        pub fn into_split(self) -> (IpcReadHalf, IpcWriteHalf) {
            self.0.into_split()
        }

        #[cfg(test)]
        pub fn test_pair() -> io::Result<(Self, Self)> {
            let (a, b) = UnixStream::pair()?;
            Ok((Self(a), Self(b)))
        }
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    /// Check if we can connect to the daemon socket (synchronous).
    pub fn is_daemon_running() -> bool {
        let path = socket_path();
        if !path.exists() {
            return false;
        }
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(_stream) => true,
            Err(_) => {
                // Stale socket file — clean up
                let _ = std::fs::remove_file(&path);
                false
            }
        }
    }

    pub fn cleanup_stale() {
        let _ = std::fs::remove_file(socket_path());
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };

    const ERROR_PIPE_BUSY: i32 = 231;

    pub type IpcReadHalf = tokio::io::ReadHalf<IpcStream>;
    pub type IpcWriteHalf = tokio::io::WriteHalf<IpcStream>;

    /// Deterministic local Named Pipe path scoped to this user's config dir.
    pub fn pipe_name() -> String {
        let seed = deezer_core::Config::dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| std::env::var("USERNAME").unwrap_or_else(|_| "default".into()));
        // FNV-1a 64-bit hash — only needs a valid, user-scoped pipe identifier.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in seed.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        format!(r"\\.\pipe\deezer-tui-{hash:016x}")
    }

    pub fn endpoint_display() -> String {
        pipe_name()
    }

    pub struct IpcListener {
        server: NamedPipeServer,
        pipe_name: String,
    }

    impl IpcListener {
        /// Create a Named Pipe server instance restricted to the current user
        /// (`D:P(A;;GA;;;OW)` — protected DACL granting full access only to the owner).
        fn create_restricted_pipe(name: &str, first: bool) -> io::Result<NamedPipeServer> {
            use windows::core::w;
            use windows::Win32::Foundation::{LocalFree, HLOCAL};
            use windows::Win32::Security::Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            };
            use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

            let mut sd = PSECURITY_DESCRIPTOR::default();
            // Protected DACL: Owner (current user) gets Generic All; no other local users.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    w!("D:P(A;;GA;;;OW)"),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
            };

            let mut opts = ServerOptions::new();
            opts.reject_remote_clients(true);
            if first {
                opts.first_pipe_instance(true);
            }

            if ok.is_ok() && !sd.0.is_null() {
                let mut sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd.0,
                    bInheritHandle: false.into(),
                };
                let res = unsafe {
                    opts.create_with_security_attributes_raw(
                        name,
                        (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
                    )
                };
                unsafe {
                    let _ = LocalFree(HLOCAL(sd.0));
                }
                res
            } else {
                opts.create(name)
            }
        }

        pub fn bind() -> io::Result<Self> {
            let name = pipe_name();
            let server = Self::create_restricted_pipe(&name, true)?;
            Ok(Self {
                server,
                pipe_name: name,
            })
        }

        /// Wait for the next client connection. Cancellation-safe: if dropped
        /// before completion, `self.server` retains its pending connect state.
        pub async fn accept(&mut self) -> io::Result<IpcStream> {
            self.server.connect().await?;
            let next = match Self::create_restricted_pipe(&self.pipe_name, false) {
                Ok(n) => n,
                Err(e) => {
                    // Disconnect the connected pipe so `self.server` is not left
                    // in a permanently connected state on the next `accept()`.
                    let _ = self.server.disconnect();
                    return Err(e);
                }
            };
            let connected = std::mem::replace(&mut self.server, next);
            Ok(IpcStream(WindowsStream::Server(connected)))
        }

        pub fn cleanup(&self) {
            // Named pipes are automatically removed by Windows once all server
            // handles close.
        }
    }

    enum WindowsStream {
        Client(NamedPipeClient),
        Server(NamedPipeServer),
        #[cfg(test)]
        Duplex(tokio::io::DuplexStream),
    }

    pub struct IpcStream(WindowsStream);

    impl IpcStream {
        pub async fn connect() -> io::Result<Self> {
            let addr = pipe_name();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                match ClientOptions::new().open(&addr) {
                    Ok(client) => return Ok(Self(WindowsStream::Client(client))),
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                        if tokio::time::Instant::now() >= deadline {
                            return Err(e);
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        pub fn into_split(self) -> (IpcReadHalf, IpcWriteHalf) {
            tokio::io::split(self)
        }

        #[cfg(test)]
        pub fn test_pair() -> io::Result<(Self, Self)> {
            let (a, b) = tokio::io::duplex(64 * 1024);
            Ok((
                Self(WindowsStream::Duplex(a)),
                Self(WindowsStream::Duplex(b)),
            ))
        }
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match &mut self.0 {
                WindowsStream::Client(s) => Pin::new(s).poll_read(cx, buf),
                WindowsStream::Server(s) => Pin::new(s).poll_read(cx, buf),
                #[cfg(test)]
                WindowsStream::Duplex(s) => Pin::new(s).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match &mut self.0 {
                WindowsStream::Client(s) => Pin::new(s).poll_write(cx, buf),
                WindowsStream::Server(s) => Pin::new(s).poll_write(cx, buf),
                #[cfg(test)]
                WindowsStream::Duplex(s) => Pin::new(s).poll_write(cx, buf),
            }
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match &mut self.0 {
                WindowsStream::Client(s) => Pin::new(s).poll_flush(cx),
                WindowsStream::Server(s) => Pin::new(s).poll_flush(cx),
                #[cfg(test)]
                WindowsStream::Duplex(s) => Pin::new(s).poll_flush(cx),
            }
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match &mut self.0 {
                WindowsStream::Client(s) => Pin::new(s).poll_shutdown(cx),
                WindowsStream::Server(s) => Pin::new(s).poll_shutdown(cx),
                #[cfg(test)]
                WindowsStream::Duplex(s) => Pin::new(s).poll_shutdown(cx),
            }
        }
    }

    /// Check whether a Named Pipe server is accepting connections (synchronous),
    /// matching Unix's `try_connect_sync` semantics.
    fn is_pipe_available(name: &str) -> bool {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
        {
            Ok(_pipe) => true,
            Err(e) => e.raw_os_error() == Some(ERROR_PIPE_BUSY),
        }
    }

    pub fn is_daemon_running() -> bool {
        is_pipe_available(&pipe_name())
    }

    #[cfg(test)]
    pub(crate) fn test_is_pipe_available(name: &str) -> bool {
        is_pipe_available(name)
    }

    #[cfg(test)]
    pub(crate) fn test_bind_pipe(name: String) -> io::Result<IpcListener> {
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        Ok(IpcListener {
            server,
            pipe_name: name,
        })
    }

    #[cfg(test)]
    pub(crate) async fn test_connect_pipe(name: &str) -> io::Result<IpcStream> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            match ClientOptions::new().open(name) {
                Ok(client) => return Ok(IpcStream(WindowsStream::Client(client))),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub fn cleanup_stale() {
        // Nothing to unlink on Windows.
    }
}

pub use platform::{
    cleanup_stale, endpoint_display, is_daemon_running, IpcListener, IpcStream, IpcWriteHalf,
};

#[cfg(all(test, windows))]
mod tests {
    use crate::protocol::{read_line, send_line, Command};
    use tokio::io::BufReader;

    #[tokio::test]
    async fn named_pipe_round_trip_and_multi_client() {
        let pipe = format!(
            r"\\.\pipe\deezer-tui-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );

        assert!(!super::platform::test_is_pipe_available(&pipe));

        let mut listener = super::platform::test_bind_pipe(pipe.clone()).unwrap();
        assert!(super::platform::test_is_pipe_available(&pipe));

        let server_task = tokio::spawn(async move {
            let mut received = 0;
            while received < 2 {
                let tick = tokio::time::sleep(std::time::Duration::from_millis(20));
                tokio::select! {
                    stream = listener.accept() => {
                        let stream = stream.unwrap();
                        let (r, _w) = stream.into_split();
                        let mut reader = BufReader::new(r);
                        // Probe connections close immediately with EOF (Ok(None));
                        // real clients send a Command line.
                        if let Ok(Some(cmd)) = read_line::<Command, _>(&mut reader).await {
                            if received == 0 {
                                assert!(matches!(cmd, Command::GetSnapshot));
                            } else {
                                assert!(matches!(cmd, Command::Shutdown));
                            }
                            received += 1;
                        }
                    }
                    _ = tick => {}
                }
            }
            drop(listener);
        });

        // Let the server select! loop cancel and re-poll accept() several times
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(super::platform::test_is_pipe_available(&pipe));

        let mut c1 = super::platform::test_connect_pipe(&pipe).await.unwrap();
        send_line(&mut c1, &Command::GetSnapshot).await.unwrap();
        drop(c1);

        let mut c2 = super::platform::test_connect_pipe(&pipe).await.unwrap();
        send_line(&mut c2, &Command::Shutdown).await.unwrap();
        drop(c2);

        server_task.await.unwrap();
        assert!(!super::platform::test_is_pipe_available(&pipe));
    }
}
