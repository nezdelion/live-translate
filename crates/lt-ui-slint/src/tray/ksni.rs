//! Linux tray: a `StatusNotifierItem` over D-Bus (`ksni`), on its own thread.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use ksni::{Icon as Pixmap, OfflineReason, ToolTip};
use tokio::sync::mpsc;

use super::{Icon, Tray, TrayEvent, TrayState};
use crate::desktop::APP_ID;
use crate::texts::Texts;

struct Item {
    texts: &'static Texts,
    state: TrayState,
    events: mpsc::UnboundedSender<TrayEvent>,
}

const SIZE: i32 = 32;

/// A dot in the state's colour: a hollow ring when stopped.
fn pixmap(icon: Icon) -> Pixmap {
    let (r, g, b) = match icon {
        Icon::Stopped => (0x9a, 0x9a, 0x9a),
        Icon::Working => (0x2e, 0xb8, 0x4e),
        Icon::Attention => (0xf0, 0x9a, 0x1a),
    };
    let center = f64::from(SIZE - 1) / 2.0;
    let mut data = Vec::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let distance = (f64::from(x) - center).hypot(f64::from(y) - center);
            let inside = if icon == Icon::Stopped {
                (9.0..=13.0).contains(&distance)
            } else {
                distance <= 13.0
            };
            data.extend(if inside {
                [0xff, r, g, b]
            } else {
                [0, 0, 0, 0]
            });
        }
    }
    Pixmap {
        width: SIZE,
        height: SIZE,
        data,
    }
}

impl Item {
    fn send(&self, event: TrayEvent) {
        let _ = self.events.send(event);
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn title(&self) -> String {
        "Live Translate".into()
    }

    fn icon_pixmap(&self) -> Vec<Pixmap> {
        vec![pixmap(self.state.icon)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.state.tooltip(self.texts),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayEvent::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let action = |label: &str, event: TrayEvent| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |item: &mut Self| item.send(event)),
                ..StandardItem::default()
            }
            .into()
        };
        vec![
            action(self.texts.open, TrayEvent::Open),
            if self.state.icon == Icon::Stopped {
                action(self.texts.start, TrayEvent::Start)
            } else {
                action(self.texts.stop, TrayEvent::Stop)
            },
            action(self.texts.quit, TrayEvent::Quit),
        ]
    }

    fn watcher_offline(&self, _reason: OfflineReason) -> bool {
        self.send(TrayEvent::HostLost);
        false
    }
}

/// The registered tray item.
pub struct KsniTray(Handle<Item>);

impl KsniTray {
    /// Registers the item, stopped; fails when no `StatusNotifier` host is registered or
    /// registration fails, which means window-only mode.
    pub(crate) fn spawn(
        events: mpsc::UnboundedSender<TrayEvent>,
        texts: &'static Texts,
    ) -> Result<Self, String> {
        Item {
            texts,
            state: TrayState::STOPPED,
            events,
        }
        .spawn()
        .map(Self)
        .map_err(|e| e.to_string())
    }
}

impl Tray for KsniTray {
    fn set_state(&self, state: TrayState) {
        self.0.update(move |item| item.state = state);
    }
}

#[cfg(test)]
mod tests {
    use ksni::Tray as _;

    use super::*;

    /// Labels of the menu, and the events its items send when picked in order.
    fn menu(icon: Icon) -> (Vec<String>, Vec<TrayEvent>) {
        let (events, mut sent) = mpsc::unbounded_channel();
        let state = TrayState {
            icon,
            profile: None,
        };
        let texts = Texts::of(None);
        let mut item = Item {
            texts,
            state,
            events,
        };
        let mut labels = Vec::new();
        for entry in item.menu() {
            let ksni::MenuItem::Standard(entry) = entry else {
                panic!("a plain item");
            };
            labels.push(entry.label);
            (entry.activate)(&mut item);
        }
        let events = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        (labels, events)
    }

    #[test]
    fn the_menu_offers_start_when_stopped_and_stop_during_a_run() {
        assert_eq!(
            menu(Icon::Stopped),
            (
                vec!["Open".into(), "Start".into(), "Quit".into()],
                vec![TrayEvent::Open, TrayEvent::Start, TrayEvent::Quit]
            )
        );
        for icon in [Icon::Working, Icon::Attention] {
            assert_eq!(
                menu(icon),
                (
                    vec!["Open".into(), "Stop".into(), "Quit".into()],
                    vec![TrayEvent::Open, TrayEvent::Stop, TrayEvent::Quit]
                )
            );
        }
    }

    #[test]
    fn losing_the_host_is_reported_and_ends_the_item() {
        let (events, mut sent) = mpsc::unbounded_channel();
        let item = Item {
            texts: Texts::of(None),
            state: TrayState::STOPPED,
            events,
        };
        assert!(!item.watcher_offline(OfflineReason::No));
        assert_eq!(sent.try_recv(), Ok(TrayEvent::HostLost));
    }
}
