//! Run commands at the tray and window boundaries.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lt_engine::ports::EndpointKind;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use super::{App, Core, Env, MenuItem, Output, Silent, Tray, TrayEvent, TrayState, app};
use crate::presenter::tray_state::tray_state;
use crate::testing::Ui;
use crate::tray::ksni;

struct RecordingTray(watch::Sender<Vec<MenuItem>>);

impl Tray for RecordingTray {
    fn set_state(&self, _: &TrayState) {}
    fn set_menu(&self, menu: Vec<MenuItem>) {
        self.0.send_replace(menu);
    }
}

pub(super) fn recording_app(
    root: &Path,
    env: &Env,
) -> (
    Arc<App>,
    watch::Receiver<Vec<MenuItem>>,
    mpsc::UnboundedReceiver<Output>,
) {
    let (send, outputs) = mpsc::unbounded_channel();
    let core = Core::start(env.engine(), move |o| {
        let _ = send.send(o);
    });
    let (tx, menu) = watch::channel(Vec::new());
    let tray = Box::new(RecordingTray(tx));
    (app(core, root, Some(tray), Box::new(Silent)), menu, outputs)
}

fn marked(menu: &[MenuItem]) -> (Vec<String>, bool) {
    let names = menu
        .iter()
        .filter_map(|item| match item {
            MenuItem::Profile {
                name,
                running: true,
            } => Some(name.clone()),
            _ => None,
        })
        .collect();
    (names, menu.contains(&MenuItem::Stop { enabled: true }))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_menu_tracks_start_switch_and_stop_even_when_profiles_load_first() {
    let temp = tempfile::tempdir().unwrap();
    let env = Env::new();
    env.devices.foreign("mic", EndpointKind::Source);
    let (app, mut menu, mut outputs) = recording_app(temp.path(), &env);
    app.load_profiles().await;
    let mut shown = Vec::new();
    for target in [Some("video"), Some("call"), None] {
        menu.borrow_and_update();
        app.tray_event(target.map_or(TrayEvent::Stop, |p| TrayEvent::Start(p.into())));
        loop {
            let output = timeout(Duration::from_secs(5), outputs.recv())
                .await
                .unwrap()
                .unwrap();
            let ready = matches!(&output, Output::View(v) if v.running() == target);
            // Allow any quick menu refresh to finish before delivering the batched view.
            if ready {
                let _ = timeout(Duration::from_secs(1), menu.changed()).await;
            }
            app.on_output(output);
            if ready {
                break;
            }
        }
        // An asynchronous refresh triggered by the view may still correct the menu.
        let _ = timeout(
            Duration::from_secs(1),
            menu.wait_for(|items| {
                let (names, stop) = marked(items);
                names.iter().map(String::as_str).eq(target) && stop == target.is_some()
            }),
        )
        .await;
        shown.push(marked(&menu.borrow()));
    }
    assert_eq!(
        shown,
        [
            (vec!["video".to_owned()], true),
            (vec!["call".to_owned()], true),
            (vec![], false),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn window_stop_wins_over_an_earlier_tray_pick_awaiting_delivery() {
    let temp = tempfile::tempdir().unwrap();
    let env = Env::new();
    env.devices.foreign("mic", EndpointKind::Source);
    let ui = Ui::new(env.engine());
    let app = app(ui.core.clone(), temp.path(), None, Box::new(Silent));
    app.load_profiles().await;
    app.start(0);
    let video = ui.until_view(|v| v.running() == Some("video")).await;

    // The user clicks call, then Stop while the tray receiver is still busy.
    let (events, _pending) = mpsc::unbounded_channel();
    let profiles = super::Load::Ready(app.state().profile_names());
    ksni::pick_profile(
        tray_state(&video),
        crate::tray::menu(&profiles, video.running()),
        events,
        app.core.control.clone(),
        "call",
    );
    app.stop();

    ui.until_view(|v| v.last_end.is_some()).await;
    let _ = timeout(
        Duration::from_secs(1),
        ui.until_view(|v| v.running() == Some("call")),
    )
    .await;
    let running = app
        .engine()
        .status()
        .await
        .run
        .map(|r| r.profile.unwrap_or_default());
    assert_eq!(running, None, "the last action was Stop");
}
