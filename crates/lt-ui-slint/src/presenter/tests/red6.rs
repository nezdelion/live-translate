//! Red tests for review round 6 findings.

use lt_engine::api::StartRequest;
use tokio::sync::oneshot;

use crate::presenter::run_control::Source;
use crate::testing::{Env, Ui, speak};

#[tokio::test]
async fn red6_stop_queued_before_quit_is_drained_while_write_waits() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    speak(&env).await;
    ui.until_view(|v| v.running() == Some("video")).await;

    let (entered, waiting) = oneshot::channel();
    let (release, blocked) = oneshot::channel();
    ui.core.write(
        async move {
            let _ = entered.send(());
            let _ = blocked.await;
            Ok::<_, ()>(())
        },
        |_| {},
    );
    waiting.await.unwrap();

    // A current-thread runtime cannot poll the dispatcher between these calls.
    ui.core.control.stop();
    ui.core.control.close();
    ui.core.control.close_and_drain().await;
    let status = ui.core.engine.status().await;
    let _ = release.send(());
    assert!(
        status.run.is_none(),
        "Stop queued before Quit must finish before drain returns, even while a write is blocked: {status:?}"
    );
}
