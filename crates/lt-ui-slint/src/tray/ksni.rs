//! Linux tray: a `StatusNotifierItem` over D-Bus (`ksni`), on its own thread.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon as Pixmap, OfflineReason, ToolTip};
use tokio::sync::mpsc;

use super::{MenuItem, Tray, TrayEvent};
use crate::desktop::APP_ID;
use crate::presenter::run_control::{RunControl, Source};
use crate::presenter::tray_state::{Icon, TrayState};
use lt_engine::api::StartRequest;

struct Item {
    state: TrayState,
    menu: Vec<MenuItem>,
    events: mpsc::UnboundedSender<TrayEvent>,
    control: RunControl,
}

const SIZE: i32 = 32;

/// A dot in the state's colour: a hollow ring when stopped.
fn pixmap(icon: Icon) -> Pixmap {
    let (r, g, b) = match icon {
        Icon::Stopped | Icon::Idle => (0x9a, 0x9a, 0x9a),
        Icon::Translating => (0x2e, 0xb8, 0x4e),
        Icon::Degraded => (0xf0, 0x9a, 0x1a),
        Icon::Error => (0xe0, 0x2f, 0x2f),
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
            title: self.state.tooltip(),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayEvent::Settings);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let action = |label: &str, enabled: bool, event: TrayEvent| {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |item: &mut Self| item.send(event.clone())),
                ..StandardItem::default()
            }
            .into()
        };
        self.menu
            .iter()
            .map(|entry| match entry {
                MenuItem::Profile { name, running } => {
                    let profile = name.clone();
                    CheckmarkItem {
                        label: name.replace('_', "__"),
                        checked: *running,
                        activate: Box::new(move |item: &mut Self| {
                            item.control
                                .start(StartRequest::Profile(profile.clone()), Source::Tray);
                        }),
                        ..CheckmarkItem::default()
                    }
                    .into()
                }
                MenuItem::Note(text) => action(text, false, TrayEvent::Settings),
                MenuItem::Stop { enabled } => StandardItem {
                    label: "Stop".into(),
                    enabled: *enabled,
                    activate: Box::new(|item: &mut Self| {
                        item.control.stop();
                    }),
                    ..StandardItem::default()
                }
                .into(),
                MenuItem::Settings => action("Settings...", true, TrayEvent::Settings),
                MenuItem::About => action("About", true, TrayEvent::About),
                MenuItem::Quit => StandardItem {
                    label: "Quit".into(),
                    enabled: true,
                    activate: Box::new(|item: &mut Self| {
                        item.control.close();
                        item.send(TrayEvent::Quit);
                    }),
                    ..StandardItem::default()
                }
                .into(),
                MenuItem::Separator => ksni::MenuItem::Separator,
            })
            .collect()
    }

    fn watcher_offline(&self, _reason: OfflineReason) -> bool {
        self.send(TrayEvent::HostLost);
        false
    }
}

/// The registered tray item.
pub struct KsniTray(Handle<Item>);

impl KsniTray {
    /// Registers the item; fails when no `StatusNotifier` host is registered or registration
    /// fails, which means window-only mode.
    pub fn spawn(
        state: TrayState,
        menu: Vec<MenuItem>,
        events: mpsc::UnboundedSender<TrayEvent>,
        control: RunControl,
    ) -> Result<Self, String> {
        Item {
            state,
            menu,
            events,
            control,
        }
        .spawn()
        .map(Self)
        .map_err(|e| e.to_string())
    }
}

impl Tray for KsniTray {
    fn set_state(&self, state: &TrayState) {
        let state = state.clone();
        self.0.update(move |item| item.state = state);
    }

    fn set_menu(&self, menu: Vec<MenuItem>) {
        self.0.update(move |item| item.menu = menu);
    }
}

/// Exercise a real menu callback without registering an icon on D-Bus.
#[cfg(test)]
pub(crate) fn pick_profile(
    state: TrayState,
    menu: Vec<MenuItem>,
    events: mpsc::UnboundedSender<TrayEvent>,
    control: RunControl,
    name: &str,
) {
    use ksni::Tray as _;

    let mut item = Item {
        state,
        menu,
        events,
        control,
    };
    for entry in item.menu() {
        if let ksni::MenuItem::Checkmark(profile) = entry
            && profile.label == name
            && profile.enabled
        {
            (profile.activate)(&mut item);
            return;
        }
    }
    panic!("no enabled menu item for {name}");
}
