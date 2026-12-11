use std::process::ExitCode;

use lt_bootstrap::Locations;
use lt_cli::Terminal;

fn main() -> ExitCode {
    let _ = lt_bootstrap::init_log_bridge();
    let user_log = std::env::var("RUST_LOG").ok();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(lt_bootstrap::log_filter(user_log.as_deref()))
        .with_writer(std::io::stderr)
        .try_init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: starting the async runtime: {e}");
            return ExitCode::from(lt_cli::FAILED);
        }
    };
    let engine = || Locations::from_env().and_then(|l| lt_bootstrap::engine(&l));
    let code = runtime.block_on(lt_cli::run(
        std::env::args().collect(),
        engine,
        &mut Terminal,
    ));
    ExitCode::from(code)
}
