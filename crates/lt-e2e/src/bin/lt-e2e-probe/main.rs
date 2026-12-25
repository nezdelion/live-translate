//! The probe, which exists only on Linux; elsewhere an empty program.

#[cfg(target_os = "linux")]
mod probe;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    probe::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {}
