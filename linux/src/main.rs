#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    use mova_switch_linux::daemon;

    match std::env::args().nth(1).as_deref() {
        None | Some("run") => match daemon::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                daemon::log(&format!("{error:#}"));
                ExitCode::FAILURE
            }
        },
        Some("check") => match daemon::check() {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(error) => {
                eprintln!("mova-switch: {error:#}");
                ExitCode::FAILURE
            }
        },
        Some("stats") => match daemon::stats() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("mova-switch: {error:#}");
                ExitCode::FAILURE
            }
        },
        Some("--version") => {
            println!("mova-switch {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(_) => {
            eprintln!("usage: mova-switch [run | check | stats | --version]");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("mova-switch: this binary runs on Linux with Hyprland; use the macOS app instead");
    std::process::exit(1);
}
