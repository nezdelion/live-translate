use std::process::ExitCode;
use std::time::Instant;

use lt_bootstrap::Locations;
use lt_ui_slint::instance;

#[cfg(target_os = "linux")]
const USAGE: &str = "usage: live-translate [--hidden | --install-desktop]";
#[cfg(not(target_os = "linux"))]
const USAGE: &str = "usage: live-translate [--hidden]";

fn main() -> ExitCode {
    let launched = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hidden = match args.as_slice() {
        [] => false,
        [flag] if flag == "--hidden" => true,
        #[cfg(target_os = "linux")]
        [flag] if flag == "--install-desktop" => {
            return match lt_ui_slint::desktop::install_from_env() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: installing the desktop files: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let locations = match Locations::from_env() {
        Ok(locations) => locations,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    lt_ui_slint::init_log(&locations);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: starting the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let dir = match instance::dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("error: single-instance lock: {e}");
            return ExitCode::FAILURE;
        }
    };
    let owner = match instance::acquire(&dir) {
        Ok(Some(owner)) => owner,
        Ok(None) => {
            let deadline = tokio::time::Instant::from_std(launched + instance::CLIENT_DEADLINE);
            return match runtime.block_on(instance::activate(&dir, deadline)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: the running instance did not answer: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Err(e) => {
            eprintln!("error: single-instance lock: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Bootstrap spawns engine tasks and initialises the keyring: inside the runtime.
    let engine = {
        let _guard = runtime.enter();
        lt_bootstrap::engine(&locations)
    };
    match engine {
        Ok(engine) => lt_ui_slint::run(&runtime, engine, owner, &locations, hidden),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
