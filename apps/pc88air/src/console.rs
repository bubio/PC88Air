//! The console window that Windows opens for a launch outside a shell.

use std::io::{self, IsTerminal};
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Win32::System::Console::{
    FreeConsole, GetConsoleProcessList, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    SetStdHandle,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};

/// Closes the console if this process is the only one using it.
///
/// Windows versions before 11 24H2 ignore the manifest's
/// `consoleAllocationPolicy` and open a console for a launch from Explorer. A
/// console shared with a shell stays, as do redirected streams.
pub fn close_own() {
    let mut processes = [0u32; 2];
    // SAFETY: The buffer holds exactly two writable process IDs.
    if unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) } != 1 {
        return;
    }
    let streams = [
        (STD_INPUT_HANDLE, io::stdin().is_terminal()),
        (STD_OUTPUT_HANDLE, io::stdout().is_terminal()),
        (STD_ERROR_HANDLE, io::stderr().is_terminal()),
    ];
    for (stream, _) in streams.into_iter().filter(|(_, console)| *console) {
        // Later output must not reach a reused handle value; the standard
        // library discards output to a null handle.
        // SAFETY: A null handle is valid here and marks the stream as absent.
        unsafe { SetStdHandle(stream, ptr::null_mut()) };
    }
    // SAFETY: No console handle is in use: the standard streams were cleared.
    unsafe { FreeConsole() };
}

/// Whether standard error leads to a console, a file or a pipe.
pub fn has_stderr() -> bool {
    !io::stderr().as_raw_handle().is_null()
}

/// Shows an error that has no console to go to.
pub fn show_error(message: &str) {
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    // SAFETY: Both strings stay NUL-terminated and live through the call.
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            message.as_ptr(),
            windows_sys::w!("PC88Air"),
            MB_ICONERROR,
        );
    }
}
