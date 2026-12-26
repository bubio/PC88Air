use std::{ffi::OsString, io, process::ExitCode, slice};

use pc88_app::{Launch, SessionMode};
use pc88_mcp::{Handler, stdio};
use pc88_storage::FsStorage;
use pc88air::cli::{USAGE, parse_desktop};

mod automation;
mod desktop;
mod mcp_args;
#[cfg(windows)]
mod performance;

fn launch_error(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("PC88Air: {error}");
    #[cfg(windows)]
    {
        use std::io::IsTerminal;
        use windows_sys::Win32::System::Console::GetConsoleProcessList;
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
        let mut processes = [0u32; 2];
        // Explorer's temporary console closes immediately on exit. Keep CLI
        // diagnostics non-interactive when redirected or attached to a shell.
        // SAFETY: The buffer holds exactly two writable process IDs.
        if io::stderr().is_terminal()
            && unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) } == 1
        {
            let message: Vec<u16> = error.to_string().encode_utf16().chain([0]).collect();
            // SAFETY: Both strings stay NUL-terminated and live through the call.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    windows_sys::w!("PC88Air"),
                    MB_ICONERROR,
                );
            }
        }
    }
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    pc88air::startup_stamp("launcher_begin");
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some((first, rest)) = args.split_first()
        && first == "mcp"
    {
        if rest.len() == 1 && (rest[0] == "--help" || rest[0] == "-h") {
            println!("{}", mcp_args::USAGE);
            return ExitCode::SUCCESS;
        }
        return match run_mcp(rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("PC88Air: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("PC88Air launcher\n\n{USAGE}\n\n{}", mcp_args::USAGE);
        return ExitCode::SUCCESS;
    }
    if !(args.len() == 1 && args[0] == "--sdl-smoke-test") {
        let options = match parse_desktop(&args) {
            Ok(options) => options,
            Err(error) => return launch_error(error),
        };
        let cwd = match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(error) => {
                return launch_error(format!("could not open the working directory: {error}"));
            }
        };
        if let Err(error) = options.resolve(&cwd, &FsStorage) {
            return launch_error(error);
        }
    }
    // SDL is linked statically, so the desktop needs no check before it runs.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        desktop::run(&args)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        launch_error("The desktop is not supported on this operating system yet.")
    }
}

fn run_mcp(args: &[OsString]) -> Result<(), String> {
    let options = mcp_args::parse(args)?;
    let rom_directories = slice::from_ref(&options.rom_directory);
    let mut started = pc88air::open_headless(Launch {
        rom_directories,
        rhythm_directory: &options.rom_directory,
        config: options.config,
        mode: SessionMode::Headless,
        disks: options.disks,
        calendar: None,
    })
    .map_err(|error| error.to_string())?;
    for diagnostic in started.diagnostics {
        eprintln!(
            "PC88Air: {}: {}",
            diagnostic.path.display(),
            diagnostic.reason
        );
    }
    let mut handler = Handler::new(&mut started.session, &FsStorage, rom_directories);
    stdio::serve(&mut handler, io::stdin().lock(), io::stdout().lock())
        .map_err(|error| format!("stdio: {error}"))
}
