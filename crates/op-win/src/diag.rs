//! Diagnostics output. OxidePanel is a windows-subsystem app with no
//! console, so log lines go to the debugger stream (`OutputDebugStringW`),
//! readable with a debugger or Sysinternals DebugView. Nothing is written to
//! disk and nothing leaves the machine.

/// Writes one line to the debugger stream. Cheap; safe on any thread.
pub fn debug_output(line: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
        use windows::core::PCWSTR;
        let wide: Vec<u16> = line
            .encode_utf16()
            .chain(Some(u16::from(b'\n')))
            .chain(Some(0))
            .collect();
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string that outlives
        // the call.
        unsafe { OutputDebugStringW(PCWSTR(wide.as_ptr())) };
    }
    #[cfg(not(windows))]
    let _ = line;
}
