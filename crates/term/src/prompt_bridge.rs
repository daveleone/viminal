//! Out-of-band per-pane IPC channel for the inline Vim prompt editor.
//!
//! - **Windows:** Per-pane Named Pipe (`\\.\pipe\viminal-<pid>-<short_nonce>`) consumed natively
//!   by PowerShell's `.NET` `System.IO.Pipes.NamedPipeClientStream`.
//! - **Unix (macOS / Linux):** Per-pane `0600` FIFO inside a `0700` runtime directory consumed
//!   natively by Zsh, Bash, and Fish via built-in `read -r` (zero external tools required).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

/// Request received from the active shell widget via nonce-authenticated `OSC 7777;...;edit-start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptEditRequest {
    pub req_id: u64,
    pub cursor: usize,
    pub buffer: String,
}

/// Action sent back to the blocked shell widget over the per-pane IPC channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptEditResponse {
    Replace { cursor: usize, buffer: String },
    Execute { cursor: usize, buffer: String },
    Cancel,
}

impl PromptEditResponse {
    /// Encode as a single UTF-8 line terminated by `\n` so every shell parses it effortlessly.
    pub fn encode_line(&self) -> String {
        match self {
            Self::Replace { cursor, buffer } => {
                format!("replace {cursor} {}\n", base64_encode(buffer.as_bytes()))
            }
            Self::Execute { cursor, buffer } => {
                format!("execute {cursor} {}\n", base64_encode(buffer.as_bytes()))
            }
            Self::Cancel => "cancel\n".to_string(),
        }
    }
}

/// RFC 4648 standard base64 encoder.
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// RFC 4648 standard base64 decoder (ignores ASCII whitespace).
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        } else if chunk[3] != b'=' {
            return None;
        }
    }
    Some(out)
}

/// Per-pane IPC responder shared between `TerminalSession` and `TerminalView`.
pub struct PromptBridge {
    /// Value exported via `VIMINAL_IPC` to the child shell (pipe name on Windows, FIFO path on Unix).
    env_value: String,
    pending_req: AtomicU64,
    inner: Arc<Mutex<PlatformBridge>>,
}

impl PromptBridge {
    pub fn create(nonce: &str) -> std::io::Result<Self> {
        let short = &nonce[..nonce.len().min(16)];
        let (env_value, platform) = PlatformBridge::create(short)?;
        Ok(Self {
            env_value,
            pending_req: AtomicU64::new(0),
            inner: Arc::new(Mutex::new(platform)),
        })
    }

    /// String passed to the child shell in `VIMINAL_IPC`.
    pub fn env_value(&self) -> &str {
        &self.env_value
    }

    /// Mark an incoming `edit-start` request as active so `Drop` knows whether to unblock the shell.
    pub fn note_pending(&self, req_id: u64) {
        self.pending_req.store(req_id, Ordering::Release);
    }

    /// Send a response line to the waiting shell widget on a short-lived background thread
    /// so the UI thread never blocks even if the shell crashed mid-request.
    pub fn respond(&self, req_id: u64, response: PromptEditResponse) {
        let _ = self
            .pending_req
            .compare_exchange(req_id, 0, Ordering::AcqRel, Ordering::Acquire);
        let line = response.encode_line();
        let inner = self.inner.clone();
        let _ = std::thread::Builder::new()
            .name("viminal-ipc-reply".into())
            .spawn(move || {
                let mut guard = inner.lock();
                guard.write_line(line.as_bytes());
            });
    }

    /// Synchronous response helper (used in tests and on Drop cleanup).
    pub fn respond_sync(&self, req_id: u64, response: PromptEditResponse) {
        let _ = self
            .pending_req
            .compare_exchange(req_id, 0, Ordering::AcqRel, Ordering::Acquire);
        let line = response.encode_line();
        let mut guard = self.inner.lock();
        guard.write_line(line.as_bytes());
    }
}

impl Drop for PromptBridge {
    fn drop(&mut self) {
        if self.pending_req.swap(0, Ordering::AcqRel) != 0 {
            let mut guard = self.inner.lock();
            guard.write_line_best_effort(b"cancel\n");
        }
        let mut guard = self.inner.lock();
        guard.cleanup();
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX, WriteFile,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    pub struct PlatformBridge {
        handle: HANDLE,
    }

    // SAFETY: Access to `HANDLE` is serialized behind `parking_lot::Mutex`.
    unsafe impl Send for PlatformBridge {}

    impl PlatformBridge {
        pub fn create(short_nonce: &str) -> io::Result<(String, Self)> {
            let pipe_name = format!("viminal-{}-{short_nonce}", std::process::id());
            let full_path = format!(r"\\.\pipe\{pipe_name}");
            let wide: Vec<u16> = full_path.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    65_536,
                    65_536,
                    0,
                    ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok((pipe_name, Self { handle }))
        }

        pub fn write_line(&mut self, bytes: &[u8]) {
            if self.handle.is_null() || self.handle == INVALID_HANDLE_VALUE {
                return;
            }
            unsafe {
                let connected = ConnectNamedPipe(self.handle, ptr::null_mut());
                if connected == 0 {
                    let err = GetLastError();
                    if err != ERROR_PIPE_CONNECTED && err != ERROR_IO_PENDING {
                        return;
                    }
                }
                let mut written = 0u32;
                let _ = WriteFile(
                    self.handle,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    ptr::null_mut(),
                );
                let _ = FlushFileBuffers(self.handle);
                let _ = DisconnectNamedPipe(self.handle);
            }
        }

        pub fn write_line_best_effort(&mut self, bytes: &[u8]) {
            self.write_line(bytes);
        }

        pub fn cleanup(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = DisconnectNamedPipe(self.handle);
                    let _ = CloseHandle(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::ffi::CString;
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;

    pub struct PlatformBridge {
        fifo_path: PathBuf,
    }

    impl PlatformBridge {
        pub fn create(short_nonce: &str) -> io::Result<(String, Self)> {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(format!("viminal-{}", unsafe { libc::geteuid() }));
            fs::create_dir_all(&base)?;
            let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700));
            let fifo_path = base.join(format!("pane-{}-{short_nonce}.fifo", std::process::id()));
            let _ = fs::remove_file(&fifo_path);
            let c_path = CString::new(fifo_path.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid fifo path"))?;
            let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            let env_value = fifo_path.to_string_lossy().into_owned();
            Ok((env_value, Self { fifo_path }))
        }

        pub fn write_line(&mut self, bytes: &[u8]) {
            if let Ok(mut f) = OpenOptions::new().write(true).open(&self.fifo_path) {
                let _ = f.write_all(bytes);
                let _ = f.flush();
            }
        }

        pub fn write_line_best_effort(&mut self, bytes: &[u8]) {
            if let Ok(mut f) = OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.fifo_path)
            {
                let _ = f.write_all(bytes);
                let _ = f.flush();
            }
        }

        pub fn cleanup(&mut self) {
            let _ = fs::remove_file(&self.fifo_path);
        }
    }
}

use platform::PlatformBridge;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for sample in ["", "f", "fo", "foo", "foobar", "echo 'hello 界'\nnext line"] {
            let enc = base64_encode(sample.as_bytes());
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, sample.as_bytes());
        }
        assert!(base64_decode("abc").is_none());
        assert!(base64_decode("ab=c").is_none());
    }

    #[test]
    fn response_encoding() {
        let line = PromptEditResponse::Replace {
            cursor: 5,
            buffer: "echo hi".into(),
        }
        .encode_line();
        assert_eq!(line, format!("replace 5 {}\n", base64_encode(b"echo hi")));
        assert_eq!(PromptEditResponse::Cancel.encode_line(), "cancel\n");
    }

    #[cfg(windows)]
    #[test]
    fn named_pipe_round_trip() {
        use std::fs::OpenOptions;
        use std::io::{BufRead, BufReader};

        let nonce = crate::shell::generate_nonce();
        let bridge = PromptBridge::create(&nonce).unwrap();

        for (req_id, resp, expected) in [
            (
                1u64,
                PromptEditResponse::Replace {
                    cursor: 3,
                    buffer: "git status".into(),
                },
                format!("replace 3 {}\n", base64_encode(b"git status")),
            ),
            (2u64, PromptEditResponse::Cancel, "cancel\n".to_string()),
        ] {
            let pipe_path = format!(r"\\.\pipe\{}", bridge.env_value());
            let reader_handle = std::thread::spawn(move || {
                let f = OpenOptions::new().read(true).open(&pipe_path).unwrap();
                let mut reader = BufReader::new(f);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                line
            });

            bridge.note_pending(req_id);
            bridge.respond_sync(req_id, resp);

            let received = reader_handle.join().unwrap();
            assert_eq!(received, expected);
        }
    }
}
