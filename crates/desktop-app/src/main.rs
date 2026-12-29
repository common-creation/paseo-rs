//! Thin executable entry point for the reusable desktop shell.
#![forbid(unsafe_code)]
#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

use paseo_desktop_app::RUN_DAEMON_FLAG;

fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    let result = if args.next_if_eq(RUN_DAEMON_FLAG).is_some() {
        let home = args.next().ok_or_else(|| "the home is missing".to_owned());
        home.and_then(|home| paseo_desktop_app::run_daemon(home.into()))
    } else {
        paseo_desktop::start_with(
            args.map(|arg| arg.to_string_lossy().into_owned()),
            paseo_desktop_app::host(),
        )
    };
    if let Err(error) = result {
        eprintln!("paseo-desktop: {error}");
        std::process::exit(2);
    }
}
