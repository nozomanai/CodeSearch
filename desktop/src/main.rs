#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod canvas;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod logo;
#[cfg(windows)]
mod model;
#[cfg(windows)]
mod probe;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod window;

#[cfg(not(windows))]
fn main() {
    eprintln!("The CodeSearch desktop panel requires Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    // A client may use the exact same portable EXE as its stdio bridge.
    // Keep this path free of windows, dialogs, indexes and single-instance checks.
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        anyhow::ensure!(arg == "connect", "usage: CodeSearchPanel.exe [connect desktop]");
        let name = args.next().unwrap_or_else(|| model::PIPE.into());
        anyhow::ensure!(args.next().is_none(), "expected one pipe name");
        return codesearch::mcp::shared::connect(&name.to_string_lossy());
    }
    if let Err(error) = window::run() {
        shell::error(None, &error);
        return Err(error);
    }
    Ok(())
}
