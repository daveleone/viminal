//! Probe available ConPTY exports without changing the PTY used by a session.
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConPtySource {
    Bundled,
    SystemKernel32,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConPtyBackendInfo {
    pub source: ConPtySource,
    pub dll_path: Option<PathBuf>,
    /// Capability estimates. Creation flags are not independently exported.
    pub has_resize_quirk: bool,
    pub has_win32_input: bool,
}

const UNSUPPORTED: ConPtyBackendInfo = ConPtyBackendInfo {
    source: ConPtySource::Unsupported,
    dll_path: None,
    has_resize_quirk: false,
    has_win32_input: false,
};

#[cfg(not(windows))]
pub fn detect_conpty_backend() -> ConPtyBackendInfo {
    UNSUPPORTED
}

#[cfg(windows)]
pub fn detect_conpty_backend() -> ConPtyBackendInfo {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
    };

    fn probe(path: PathBuf, source: ConPtySource) -> Option<ConPtyBackendInfo> {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path and symbol names are terminated, and the module
        // remains loaded through every lookup. No function pointer escapes.
        let (required, release) = unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            if module.is_null() {
                return None;
            }
            let has =
                |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr().cast()).is_some();
            let required = has(c"CreatePseudoConsole")
                && has(c"ResizePseudoConsole")
                && has(c"ClosePseudoConsole");
            let release = has(c"ReleasePseudoConsole");
            FreeLibrary(module);
            (required, release)
        };
        // ReleasePseudoConsole is optional on older implementations. Use
        // its presence as a conservative signal for newer creation flags.
        required.then_some(ConPtyBackendInfo {
            source,
            dll_path: Some(path),
            has_resize_quirk: release,
            has_win32_input: release,
        })
    }

    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("conpty.dll"))
        .filter(|path| path.is_file())
        .and_then(|path| probe(path, ConPtySource::Bundled))
        .or_else(|| probe("kernel32.dll".into(), ConPtySource::SystemKernel32))
        .unwrap_or(UNSUPPORTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn unavailable_off_windows() {
        assert_eq!(detect_conpty_backend(), UNSUPPORTED);
    }

    #[cfg(windows)]
    #[test]
    fn probe_is_repeatable_and_reports_the_selected_library() {
        let info = detect_conpty_backend();
        assert_eq!(info, detect_conpty_backend());
        match info.source {
            ConPtySource::Bundled => assert_eq!(
                info.dll_path.unwrap(),
                std::env::current_exe()
                    .unwrap()
                    .with_file_name("conpty.dll")
            ),
            ConPtySource::SystemKernel32 => {
                assert_eq!(info.dll_path.unwrap(), PathBuf::from("kernel32.dll"))
            }
            ConPtySource::Unsupported => assert_eq!(info, UNSUPPORTED),
        }
    }
}
