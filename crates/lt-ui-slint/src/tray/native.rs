//! The tray icon of Slint, for macOS and Windows. It lives on the Slint thread; [`SlintTray`]
//! hands it the states from any other.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tokio::sync::{mpsc, watch};

use super::{Icon, SIZE, Tray, TrayEvent, TrayState, pixels};
use crate::texts::Texts;
use crate::view::{T, TrayIcon};

fn image(icon: Icon) -> Image {
    let data: Vec<u8> = pixels(icon).flatten().collect();
    let size = u32::from(SIZE);
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &data, size, size,
    ))
}

fn show(icon: &TrayIcon, texts: &Texts, state: &TrayState) {
    icon.set_picture(image(state.icon));
    icon.set_state(state.tooltip(texts).into());
    icon.set_running(state.icon != Icon::Stopped);
}

/// The icon, stopped.
pub fn create(
    events: &mpsc::UnboundedSender<TrayEvent>,
    texts: &'static Texts,
) -> Result<TrayIcon, String> {
    let icon = TrayIcon::new().map_err(|e| e.to_string())?;
    // Globals are not shared with the window.
    icon.global::<T>()
        .on_t(|name| texts.get(&name).unwrap_or_default().into());
    let send = |event| {
        let events = events.clone();
        move || {
            let _ = events.send(event);
        }
    };
    icon.on_open(send(TrayEvent::Open));
    icon.on_start(send(TrayEvent::Start));
    icon.on_stop(send(TrayEvent::Stop));
    icon.on_quit(send(TrayEvent::Quit));
    show(&icon, texts, &TrayState::STOPPED);
    Ok(icon)
}

/// The icon is there until this is dropped.
pub struct SlintTray(watch::Sender<TrayState>);

impl SlintTray {
    pub fn follow(icon: TrayIcon, texts: &'static Texts) -> Result<Self, String> {
        let (states, mut shown) = watch::channel(TrayState::STOPPED);
        slint::spawn_local(async move {
            while shown.changed().await.is_ok() {
                show(&icon, texts, &shown.borrow_and_update());
            }
        })
        .map_err(|e| e.to_string())?;
        Ok(Self(states))
    }
}

impl Tray for SlintTray {
    fn set_state(&self, state: TrayState) {
        self.0.send_replace(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::in_child;

    #[test]
    fn the_icon_follows_the_state_and_sends_what_was_picked() {
        i_slint_backend_testing::init_no_event_loop();
        let (events, mut sent) = mpsc::unbounded_channel();
        let texts = Texts::of(None);
        let icon = create(&events, texts).unwrap();
        assert_eq!(icon.get_state(), "stopped");
        assert!(!icon.get_running());
        assert_eq!(icon.global::<T>().invoke_t("quit".into()), "Quit");

        let working = TrayState {
            icon: Icon::Working,
            profile: Some("main".into()),
        };
        show(&icon, texts, &working);
        assert_eq!(icon.get_state(), "main - working");
        assert!(icon.get_running());
        let size = icon.get_picture().size();
        assert_eq!((size.width, size.height), (32, 32));

        icon.invoke_open();
        icon.invoke_start();
        icon.invoke_stop();
        icon.invoke_quit();
        let sent: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        assert_eq!(
            sent,
            [
                TrayEvent::Open,
                TrayEvent::Start,
                TrayEvent::Stop,
                TrayEvent::Quit
            ]
        );
    }

    #[test]
    fn a_state_from_another_thread_reaches_the_icon() {
        in_child(|_| {
            i_slint_backend_testing::init_integration_test_with_mock_time();
            let (events, _) = mpsc::unbounded_channel();
            let texts = Texts::of(None);
            let icon = create(&events, texts).unwrap();
            let tray = SlintTray::follow(icon.clone_strong(), texts).unwrap();
            let attention = TrayState {
                icon: Icon::Attention,
                profile: None,
            };
            std::thread::spawn(move || {
                tray.set_state(attention);
                // After what the state has woken.
                slint::quit_event_loop().unwrap();
            });
            slint::run_event_loop_until_quit().unwrap();
            assert_eq!(icon.get_state(), "needs attention");
        });
    }
}
