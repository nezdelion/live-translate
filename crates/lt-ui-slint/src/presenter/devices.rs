//! Devices page rows: managed devices, orphans and foreign endpoints merged by device id.

use lt_engine::api::{DeviceList, Presence};
use lt_engine::config::DeviceKind;
use lt_engine::ports::EndpointKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Present,
    /// Configured but not live, for example non-persistent after an audio server restart.
    Missing,
    /// Only some endpoints exist; removing again completes the removal.
    Partial,
    /// Managed by this app but not in the config.
    Orphan,
    /// An endpoint of the system or another app.
    Foreign,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub id: String,
    pub description: String,
    /// `sink`, `microphone` or `source`.
    pub kind: &'static str,
    /// Persistence of a configured device.
    pub persist: Option<bool>,
    pub state: DeviceState,
}

impl DeviceRow {
    /// Managed devices and orphans can be removed; foreign endpoints cannot.
    pub fn removable(&self) -> bool {
        self.state != DeviceState::Foreign
    }
}

pub fn rows(list: &DeviceList) -> Vec<DeviceRow> {
    let mut rows: Vec<DeviceRow> = list
        .devices
        .iter()
        .map(|d| DeviceRow {
            id: d.device.id.clone(),
            description: d.device.description.clone(),
            kind: match d.device.kind {
                DeviceKind::Sink => "sink",
                DeviceKind::Mic => "microphone",
            },
            persist: Some(d.device.persist),
            state: match d.presence {
                Presence::Present => DeviceState::Present,
                Presence::Missing => DeviceState::Missing,
                Presence::Partial => DeviceState::Partial,
            },
        })
        .collect();
    rows.extend(list.orphans.iter().map(|id| {
        let endpoint = list
            .endpoints
            .iter()
            .find(|e| e.managed.as_ref() == Some(id));
        DeviceRow {
            id: id.clone(),
            description: endpoint.map_or_else(String::new, |e| e.description.clone()),
            kind: "managed",
            persist: None,
            state: DeviceState::Orphan,
        }
    }));
    rows.extend(
        list.endpoints
            .iter()
            .filter(|e| e.managed.is_none())
            .map(|e| DeviceRow {
                id: e.name.clone(),
                description: e.description.clone(),
                kind: match e.kind {
                    EndpointKind::Sink => "sink",
                    EndpointKind::Source => "source",
                },
                persist: None,
                state: DeviceState::Foreign,
            }),
    );
    rows
}

#[cfg(test)]
mod tests {
    use lt_engine::api::DeviceStatus;
    use lt_engine::config::Device;
    use lt_engine::ports::Endpoint;

    use super::*;

    fn device(id: &str, kind: DeviceKind, presence: Presence) -> DeviceStatus {
        DeviceStatus {
            device: Device {
                id: id.into(),
                kind,
                description: id.to_uppercase(),
                persist: true,
            },
            presence,
        }
    }

    fn endpoint(name: &str, managed: Option<&str>) -> Endpoint {
        Endpoint {
            name: name.into(),
            description: name.into(),
            kind: EndpointKind::Sink,
            managed: managed.map(Into::into),
        }
    }

    #[test]
    fn rows_merge_managed_devices_orphans_and_foreign_endpoints() {
        let list = DeviceList {
            endpoints: vec![
                endpoint("video_in", Some("video_in")),
                endpoint("call_mic_play", Some("call_mic")),
                endpoint("old", Some("old")),
                endpoint("speakers", None),
            ],
            devices: vec![
                device("video_in", DeviceKind::Sink, Presence::Present),
                device("call_mic", DeviceKind::Mic, Presence::Partial),
                device("gone", DeviceKind::Sink, Presence::Missing),
            ],
            orphans: vec!["old".into()],
        };
        let rows: Vec<_> = rows(&list)
            .into_iter()
            .map(|r| (r.id.clone(), r.kind, r.state, r.removable()))
            .collect();
        assert_eq!(
            rows,
            [
                ("video_in".into(), "sink", DeviceState::Present, true),
                ("call_mic".into(), "microphone", DeviceState::Partial, true),
                ("gone".into(), "sink", DeviceState::Missing, true),
                ("old".into(), "managed", DeviceState::Orphan, true),
                ("speakers".into(), "sink", DeviceState::Foreign, false),
            ]
        );
    }
}
