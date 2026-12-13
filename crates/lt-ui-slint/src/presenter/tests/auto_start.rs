//! Auto-start of the last profile at app start.

use lt_engine::api::StartRequest;
use tokio::sync::mpsc;

use crate::presenter::Core;
use crate::presenter::run_control::{Command, RunControl, Source};
use crate::testing::{CONFIG, Env, Ui};

fn config(auto_start: bool) -> String {
    format!("auto_start = {auto_start}\nlast_profile = \"video\"\n{CONFIG}")
}

/// The starts auto-start hands to the dispatcher.
async fn starts(auto_start: bool) -> Vec<(StartRequest, Source)> {
    let env = Env::with(&config(auto_start));
    let ui = Ui::new(env.engine());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let core = Core {
        control: RunControl {
            tx,
            closed: std::sync::Arc::default(),
        },
        ..ui.core.clone()
    };
    core.auto_start().await;
    let mut starts = Vec::new();
    while let Ok(command) = rx.try_recv() {
        match command {
            Command::Start(request, source) => starts.push((request, source)),
            Command::Stop(_)
            | Command::Close(_)
            | Command::Generation(_)
            | Command::MarkPendingRestart { .. }
            | Command::CancelRestart { .. }
            | Command::RestartIf { .. } => panic!("auto-start stops"),
        }
    }
    starts
}

#[tokio::test]
async fn auto_start_off_does_not_start() {
    assert_eq!(starts(false).await, []);
}

#[tokio::test]
async fn auto_start_on_starts_the_last_profile_once() {
    assert_eq!(
        starts(true).await,
        [(StartRequest::Last, Source::AutoStart)]
    );
    let env = Env::with(&config(true));
    let ui = Ui::new(env.engine());
    ui.core.auto_start().await;
    ui.until_view(|v| v.running() == Some("video")).await;
}

#[tokio::test]
async fn auto_start_while_another_process_runs_shows_its_pid() {
    let env = Env::with(&config(true));
    let other = env.engine();
    other
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    let ui = Ui::new(env.engine());
    ui.core.auto_start().await;
    let view = ui.until_view(|v| v.error.is_some()).await;
    let pid = std::process::id();
    assert_eq!(
        view.error.unwrap().message,
        format!("profile `video` runs in process {pid}")
    );
}
