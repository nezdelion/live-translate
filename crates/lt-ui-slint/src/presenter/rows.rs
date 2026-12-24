//! Adding and removing rows and profiles together with the LT devices they own.

use std::time::Duration;

use lt_engine::api::{
    ApiError, DeviceList, KeyInfo, SETUP_LISTEN_DEVICE, SETUP_LISTEN_DIRECTION, SETUP_SPEAK_DEVICE,
    SETUP_SPEAK_DIRECTION,
};
use lt_engine::config::{Device, DeviceKind, Direction, Profile};
use lt_engine::{EngineHandle, SETUP_SPEAK_DESCRIPTION};
use tokio::time::{self, Instant};

use super::jobs::{Originals, is_lt, move_original};
use super::model::LtDevice;

/// A stopped row keeps its device until the engine has updated the lease of the run; a stopped
/// run until its teardown ends, within 2 s.
const RELEASE_WAIT: Duration = Duration::from_secs(3);
const RELEASE_POLL: Duration = Duration::from_millis(100);

/// What to translate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewRow {
    /// The sound of an application the user calls `name`; output `None`: the system one.
    Application {
        name: String,
        output: Option<String>,
    },
    MyVoice {
        microphone: String,
    },
}

/// The key for a new row of `profile`: that of the first row, else the first usable one.
pub(super) fn new_row_key<'a>(profile: &'a Profile, keys: &'a [KeyInfo]) -> Option<&'a str> {
    let first = profile.directions.first().map(|d| d.key.as_str());
    first.or_else(|| {
        let usable = |k: &&KeyInfo| k.approved && !k.is_empty();
        keys.iter().find(usable).map(|k| k.name.as_str())
    })
}

pub(super) async fn profile(engine: &EngineHandle, name: &str) -> Result<Profile, ApiError> {
    let profiles = engine.profiles().await?;
    let found = profiles.into_iter().find(|p| p.name == name);
    found.ok_or_else(|| ApiError::NotFound(format!("no profile `{name}`")))
}

fn has_direction(profile: &Profile, id: &str) -> bool {
    profile.directions.iter().any(|d| d.id == id)
}

/// The speaker and the direction id for the sound of one more application.
fn new_speaker(
    list: &DeviceList,
    profile: &Profile,
    name: &str,
    output: Option<&str>,
) -> (Device, String) {
    let taken = |device: &str| {
        list.devices.iter().any(|s| s.device.id == device)
            || list.endpoints.iter().any(|e| e.name == device)
            || list.orphans.iter().any(|id| id == device)
    };
    let (device, direction) = (2..u32::MAX)
        .map(|n| {
            (
                format!("{SETUP_LISTEN_DEVICE}_{n}"),
                format!("{SETUP_LISTEN_DIRECTION}_{n}"),
            )
        })
        .find(|(device, direction)| !taken(device) && !has_direction(profile, direction))
        .expect("some number is free");
    let target = output.or(list.default_sink.as_deref());
    let speaker = Device {
        id: device,
        kind: DeviceKind::Speaker,
        description: format!("LT · {}", name.trim()),
        persist: true,
        passthrough: target.filter(|t| !is_lt(list, t)).map(str::to_owned),
        original_volume: None,
    };
    (speaker, direction)
}

/// Adds a row to `profile`, with its LT device unless that exists; a device made for a row that
/// cannot be saved is removed again.
pub(super) async fn add(
    engine: &EngineHandle,
    profile: &str,
    new: NewRow,
    language: String,
) -> Result<(LtDevice, Originals), ApiError> {
    let mut profile = self::profile(engine, profile).await?;
    let keys = engine.keys().await?;
    let key = new_row_key(&profile, &keys)
        .ok_or_else(|| ApiError::NotFound("no key with a value".into()))?;
    let list = engine.devices().await?;
    let (device, direction) = match new {
        NewRow::Application { name, output } => {
            let (speaker, id) = new_speaker(&list, &profile, &name, output.as_deref());
            let mut direction = Direction::new(&id, &speaker.id, &language, key);
            direction.output = output;
            (speaker, direction)
        }
        NewRow::MyVoice { microphone } => {
            let mic = Device {
                id: SETUP_SPEAK_DEVICE.into(),
                kind: DeviceKind::Mic,
                description: SETUP_SPEAK_DESCRIPTION.into(),
                persist: true,
                passthrough: Some(microphone.clone()),
                original_volume: None,
            };
            let mut ids = std::iter::once(SETUP_SPEAK_DIRECTION.to_owned())
                .chain((2..).map(|n| format!("{SETUP_SPEAK_DIRECTION}_{n}")));
            let id = ids.find(|id| !has_direction(&profile, id));
            let id = id.expect("some number is free");
            let mut direction = Direction::new(&id, &microphone, &language, key);
            direction.output = Some(SETUP_SPEAK_DEVICE.into());
            (mic, direction)
        }
    };
    let existing = list.devices.iter().find(|s| s.device.id == device.id);
    if existing.is_none() {
        engine.add_device(device.clone()).await?;
    }
    profile.directions.push(direction.clone());
    if let Err(e) = engine.update_profile(profile).await {
        if existing.is_none()
            && let Err(left) = engine.remove_device(&device.id).await
        {
            let id = &device.id;
            return Err(ApiError::Failed(format!("{e}; removing `{id}`: {left}")));
        }
        return Err(e);
    }
    let moved = move_original(engine, &list, &direction).await;
    let device = LtDevice {
        description: existing.map_or(device.description, |s| s.device.description.clone()),
        kind: device.kind,
    };
    Ok((device, vec![(direction.id, moved.err())]))
}

/// Removes a row, and then its LT speaker, the result of which is the inner one.
pub(super) async fn remove(
    engine: &EngineHandle,
    profile: &str,
    row: &str,
) -> Result<Result<(), ApiError>, ApiError> {
    let mut profile = self::profile(engine, profile).await?;
    let (removed, kept) = profile.directions.into_iter().partition(|d| d.id == row);
    profile.directions = kept;
    engine.update_profile(profile).await?;
    Ok(remove_unused_speakers(engine, removed).await)
}

/// Deletes a profile, stopping it if it runs, and then its LT speakers, the result of which is
/// the inner one.
pub(super) async fn delete_profile(
    engine: &EngineHandle,
    name: &str,
) -> Result<Result<(), ApiError>, ApiError> {
    let removed = profile(engine, name).await?.directions;
    engine.delete_profile(name).await?;
    Ok(remove_unused_speakers(engine, removed).await)
}

/// Removes the LT speakers of `removed` directions that no direction uses any more, except the
/// one messengers remember. One that stays does not keep the others.
async fn remove_unused_speakers(
    engine: &EngineHandle,
    removed: Vec<Direction>,
) -> Result<(), ApiError> {
    let profiles = engine.profiles().await?;
    let list = engine.devices().await?;
    let used = |id: &str| {
        let mut directions = profiles.iter().flat_map(|p| &p.directions);
        directions.any(|d| d.input == id || d.output.as_deref() == Some(id))
    };
    let deadline = Instant::now() + RELEASE_WAIT;
    let mut left = Vec::new();
    for Direction { input, .. } in removed {
        let mut speakers = list.devices.iter().map(|s| &s.device);
        if speakers.any(|d| d.id == input && d.kind == DeviceKind::Speaker)
            && input != SETUP_LISTEN_DEVICE
            && !used(&input)
        {
            let result = remove_released(engine, &input, deadline).await;
            left.extend(result.err().map(|e| format!("`{input}`: {e}")));
        }
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Failed(left.join("; ")))
    }
}

async fn remove_released(
    engine: &EngineHandle,
    id: &str,
    deadline: Instant,
) -> Result<(), ApiError> {
    loop {
        match engine.remove_device(id).await {
            Err(ApiError::Failed(_)) if Instant::now() < deadline => {
                time::sleep(RELEASE_POLL).await;
            }
            // Two rows may have shared it.
            Err(ApiError::NotFound(_)) => return Ok(()),
            result => return result,
        }
    }
}
