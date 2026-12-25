//! What the presenter knows about the engine, and the view computed from it.

use std::collections::{BTreeMap, BTreeSet};

use lt_engine::MANUAL_SETUP;
use lt_engine::api::{
    ApiError, DeviceList, DeviceStatus, DirectionState, Event, EventKind, FatalError, KeyInfo,
    Outcome, PassthroughLink, PassthroughReason, PassthroughStatus, RunEnd, RunId, RunStatus,
    SETUP_LISTEN_DEVICE, SETUP_SPEAK_DEVICE, Status, TranscriptKind,
};
use lt_engine::config::{DeviceKind, Direction};
use lt_engine::ports::{Endpoint, EndpointKind};
use lt_engine::provider::{Language, ProviderErrorKind, TargetLanguages};

use super::jobs::{Catalog, lt_device};
use super::keys;
use super::model::{
    Addition, Caption, Cause, Control, KeyResult, KeyUser, LtDevice, NewRowOptions, Original,
    OriginalProblem, Problem, Row, RowDevice, RowState, Settings, View,
};
use super::rows::new_row_key;
use crate::tray::Icon;

/// Characters kept of a phrase: a provider may never end its turn.
const PHRASE: usize = 300;

#[derive(Default)]
struct Phrase {
    text: String,
    ended: bool,
}

impl Phrase {
    fn append(&mut self, fragment: &str) {
        if std::mem::take(&mut self.ended) {
            self.text.clear();
        }
        self.text.push_str(fragment);
        let extra = self.text.chars().count().saturating_sub(PHRASE);
        if extra > 0 {
            self.text = self.text.chars().skip(extra).collect();
        }
    }
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct Known {
    pub loaded: bool,
    pub catalog: Catalog,
    pub config_error: Option<ApiError>,
    pub devices: Option<DeviceList>,
    pub audio_error: Option<ApiError>,
    pub keys: Vec<KeyInfo>,
    pub keys_error: Option<ApiError>,
    pub run: Option<RunStatus>,
    pub last_end: Option<RunEnd>,
    /// The profile picked or started last.
    pub picked: Option<String>,
    /// A start is on its way to the engine or not answered yet.
    pub starting: bool,
    pub start_error: Option<ApiError>,
    pub saving: BTreeSet<String>,
    pub refused: BTreeMap<String, ApiError>,
    pub original_problems: BTreeMap<String, OriginalProblem>,
    pub addition: Addition,
    pub leftover: Option<ApiError>,
    pub restore_error: Option<ApiError>,
    pub key_results: BTreeMap<String, KeyResult>,
    /// Except the values, which are in the catalog.
    pub settings: Settings,
    /// The user asked to look for devices again.
    pub searching: bool,
    pub locale_language: Option<String>,
    /// The system has no virtual devices, so the user sets everything up in the terminal.
    pub manual_setup: bool,
    /// The latest run and its profile; the rest describes this run, also after its end.
    run_id: RunId,
    run_profile: Option<String>,
    /// Rows in error, also after the run.
    errors: BTreeMap<String, Option<FatalError>>,
    /// Reasons of row states, from events.
    reasons: BTreeMap<String, String>,
    phrases: BTreeMap<String, Phrase>,
}

impl Known {
    pub fn new(locale_language: Option<String>, manual_setup: bool) -> Self {
        Self {
            locale_language,
            manual_setup,
            ..Self::default()
        }
    }

    fn on_run(&mut self, id: RunId) {
        if id > self.run_id {
            self.run_id = id;
            self.run_profile = None;
            self.errors.clear();
            self.reasons.clear();
            self.phrases.clear();
        }
    }

    /// Applies `event`; states come from the status, which is read after each change of them.
    /// Returns whether a run unknown before began.
    pub fn event(&mut self, event: Event) -> bool {
        let known = self.run_id;
        if let Some(id) = event.run_id {
            self.on_run(id);
            if id != self.run_id {
                return false;
            }
        }
        match event.kind {
            EventKind::RunStarted { profile } => self.run_profile = profile,
            EventKind::State {
                direction,
                detail: Some(reason),
                ..
            } => {
                self.reasons.insert(direction, reason);
            }
            EventKind::State { direction, .. } => {
                self.reasons.remove(&direction);
            }
            EventKind::Transcript {
                direction,
                kind: TranscriptKind::Said,
                text,
            } => self.phrases.entry(direction).or_default().append(&text),
            EventKind::TurnEnd { direction } => {
                if let Some(phrase) = self.phrases.get_mut(&direction) {
                    phrase.ended = true;
                }
            }
            _ => {}
        }
        self.run_id != known
    }

    pub fn lagged(&mut self) {
        self.reasons.clear();
        for phrase in self.phrases.values_mut() {
            phrase.ended = true;
        }
    }

    pub fn set_status(&mut self, status: Status) {
        if let Some(run) = &status.run {
            self.on_run(run.run_id);
            self.run_profile.clone_from(&run.profile);
            let rows = run.directions.iter();
            self.errors = rows
                .filter(|d| d.state == DirectionState::Error)
                .map(|d| (d.direction.clone(), d.error.clone()))
                .collect();
        } else if let Some(end) = &status.last_outcome
            && end.run_id == self.run_id
            && let Outcome::Fatal(fatal) = &end.outcome
        {
            // Every enabled row failed, the last ones perhaps since the last status.
            for row in end.usage.iter().filter(|u| u.fatal) {
                self.errors.entry(row.direction.clone()).or_default();
            }
            if let Some(row) = &fatal.direction {
                self.errors.insert(row.clone(), Some(fatal.clone()));
            }
        }
        self.run = status.run;
        self.last_end = status.last_outcome;
    }

    pub fn set_devices(&mut self, devices: Result<DeviceList, ApiError>) {
        self.searching = false;
        match devices {
            Ok(list) => {
                if list.other_run.is_none()
                    && matches!(self.start_error, Some(ApiError::RunElsewhere(_)))
                {
                    self.start_error = None;
                }
                self.devices = Some(list);
                self.audio_error = None;
            }
            // The last list still names the devices.
            Err(e) => self.audio_error = Some(e),
        }
    }

    pub fn set_keys(&mut self, keys: Result<Vec<KeyInfo>, ApiError>) {
        match keys {
            Ok(keys) => {
                self.keys = keys;
                self.keys_error = None;
            }
            Err(e) => self.keys_error = Some(e),
        }
    }

    /// Drops the problem shown, if it is one that does not go away by itself.
    pub fn problem_seen(&mut self) {
        match self.problem() {
            Some(Problem::Start(_)) => self.start_error = None,
            Some(Problem::Leftover(_)) => self.leftover = None,
            Some(Problem::Restore(_)) => self.restore_error = None,
            Some(Problem::Config(_) | Problem::Audio(_) | Problem::Keys(_)) | None => {}
        }
    }

    /// Drops what is known of a removed row: a new one may get its id.
    pub fn forget(&mut self, row: &str) {
        self.saving.remove(row);
        self.refused.remove(row);
        self.original_problems.remove(row);
        self.errors.remove(row);
        self.reasons.remove(row);
        self.phrases.remove(row);
    }

    pub fn active(&self) -> Option<&str> {
        self.catalog
            .active(self.picked.as_deref())
            .map(|p| p.name.as_str())
    }

    /// Whether Stop has something to stop.
    pub fn runs(&self) -> bool {
        self.starting || self.run.is_some()
    }

    /// The run, if it is of the shown profile.
    fn shown_run(&self) -> Option<&RunStatus> {
        let run = self.run.as_ref()?;
        (run.profile.as_deref() == self.active()).then_some(run)
    }

    fn state_of(&self, d: &Direction) -> Option<DirectionState> {
        let mut directions = self.shown_run()?.directions.iter();
        directions.find(|s| s.direction == d.id).map(|s| s.state)
    }

    pub fn key(&self, name: &str) -> Option<&KeyInfo> {
        self.keys.iter().find(|k| k.name == name)
    }

    /// What the provider of key `name` translates into.
    pub fn languages_of(&self, name: &str) -> Option<&TargetLanguages> {
        let provider = &self.key(name)?.provider;
        let info = self.catalog.providers.iter().find(|p| p.id == *provider)?;
        let details = info.details.as_ref().ok()?;
        Some(&details.capabilities.target_languages)
    }

    pub fn device(&self, id: &str) -> Option<&DeviceStatus> {
        self.devices
            .as_ref()?
            .devices
            .iter()
            .find(|s| s.device.id == id)
    }

    /// The real devices of `kind`.
    pub fn endpoints(&self, kind: EndpointKind) -> Vec<Endpoint> {
        let all = self.devices.iter().flat_map(|list| &list.endpoints);
        all.filter(|e| e.kind == kind && e.managed.is_none())
            .cloned()
            .collect()
    }

    fn changed_addresses(&self) -> BTreeMap<String, Vec<String>> {
        let providers = self.catalog.providers.iter().filter(|p| {
            p.provider.session_endpoint.is_some() || p.provider.rest_endpoint.is_some()
        });
        providers
            .filter_map(|p| {
                let details = p.details.as_ref().ok()?;
                Some((p.id.clone(), keys::listed(&details.endpoints)))
            })
            .collect()
    }

    /// The rows of all profiles that use key `name`.
    pub fn key_users(&self, name: &str) -> Vec<KeyUser> {
        let profiles = self.catalog.profiles.iter();
        profiles
            .flat_map(|p| p.directions.iter().map(move |d| (p, d)))
            .filter(|(_, d)| d.key == name)
            .map(|(p, d)| KeyUser {
                profile: p.name.clone(),
                row: self.caption(d),
            })
            .collect()
    }

    fn caption(&self, d: &Direction) -> Caption {
        caption(d, self.devices.as_ref().and_then(|list| lt_device(list, d)))
    }

    fn cause(&self, d: &Direction, error: Option<&FatalError>) -> Cause {
        let key = self.key(&d.key);
        if key.is_some_and(KeyInfo::is_empty) {
            return Cause::KeyEmpty;
        }
        if key.is_some_and(|k| !k.approved) {
            return Cause::KeyNotApproved;
        }
        if matches!(
            error.and_then(|e| e.kind),
            Some(ProviderErrorKind::InvalidKey | ProviderErrorKind::PermissionDenied)
        ) {
            return Cause::KeyRejected;
        }
        error
            .map(|e| &e.message)
            .or_else(|| self.reasons.get(&d.id))
            .map_or(Cause::Unknown, |message| Cause::Other(message.clone()))
    }

    /// The state table of design.md, by priority.
    fn row_state(&self, d: &Direction, lt: Option<&DeviceStatus>) -> RowState {
        if !d.enabled {
            return RowState::Off;
        }
        let error = self
            .errors
            .get(&d.id)
            .filter(|_| self.run_profile.as_deref() == self.active());
        let Some(state) = self.state_of(d) else {
            return match error {
                _ if self.starting => RowState::Starting,
                Some(error) => RowState::Failed(self.cause(d, error.as_ref())),
                None => RowState::Stopped,
            };
        };
        let reason = || self.reasons.get(&d.id).cloned();
        match state {
            DirectionState::Off | DirectionState::Stopped => return RowState::Stopped,
            DirectionState::Error => {
                return RowState::Failed(self.cause(d, error.and_then(Option::as_ref)));
            }
            DirectionState::SourceUnavailable => return RowState::NoSource(reason()),
            DirectionState::OutputUnavailable => return RowState::NoOutput(reason()),
            _ => {}
        }
        if let Some(original) = lt.and_then(|s| s.passthrough.as_ref())
            && original.reason == Some(PassthroughReason::TranslationLost)
        {
            return RowState::NoAnswer {
                original_plays: plays(original),
            };
        }
        match state {
            DirectionState::Reconnecting => RowState::Reconnecting,
            DirectionState::Starting => RowState::Starting,
            _ if lt.is_some_and(|s| s.clients.is_empty()) => RowState::NothingConnected,
            DirectionState::Translating => RowState::Translating {
                phrase: self.phrases.get(&d.id).map(|p| p.text.clone()),
            },
            _ => RowState::WaitingForSpeech,
        }
    }

    /// Nothing to translate, and only the terminal can change that.
    pub fn waits_for_setup(&self) -> bool {
        let profile = self.catalog.active(self.picked.as_deref());
        self.manual_setup && profile.is_none_or(|p| p.directions.is_empty())
    }

    /// What is left of [`MANUAL_SETUP`] to do.
    fn commands(&self) -> Vec<String> {
        if !self.loaded || !self.waits_for_setup() {
            return Vec::new();
        }
        let [key, devices, profile, direction] = MANUAL_SETUP.map(str::to_owned);
        let has_key = self.keys.iter().any(|k| matches!(k.value, Ok(Some(_))));
        let mut commands = Vec::new();
        if !has_key {
            commands.push(key);
        }
        commands.push(devices);
        match self.active() {
            Some(name) => commands.push(direction.replace("<profile>", name)),
            None => commands.extend([profile, direction]),
        }
        commands
    }

    /// What users call endpoint `name`; `None` when there is none.
    fn endpoint(&self, name: &str) -> Option<String> {
        let list = self.devices.as_ref();
        list.and_then(|list| {
            let lt = list.devices.iter().find(|s| s.device.id == name);
            let endpoint = || list.endpoints.iter().find(|e| e.name == name);
            lt.map(|s| s.device.description.clone())
                .or_else(|| endpoint().map(|e| e.description.clone()))
        })
    }

    fn description(&self, name: &str) -> String {
        self.endpoint(name).unwrap_or_else(|| name.to_owned())
    }

    fn row(&self, d: &Direction) -> Row {
        let lt = self.devices.as_ref().and_then(|list| lt_device(list, d));
        let key = self.key(&d.key);
        Row {
            id: d.id.clone(),
            caption: self.caption(d),
            from: self.endpoint(&d.input),
            to: d.output.as_deref().map(|name| self.description(name)),
            language: d.target_language.clone(),
            languages: self.languages_of(&d.key).map_or_default(listed),
            key: d.key.clone(),
            key_empty: key.is_some_and(KeyInfo::is_empty),
            enabled: d.enabled,
            state: self.row_state(d, lt),
            device: match lt {
                _ if self.devices.is_none() => RowDevice::Unknown,
                Some(s) if s.device.kind == DeviceKind::Mic => {
                    RowDevice::Microphone(d.input.clone())
                }
                _ => RowDevice::Output(d.output.clone()),
            },
            lt_device: lt.map(|s| LtDevice {
                description: s.device.description.clone(),
                kind: s.device.kind,
            }),
            original: match lt {
                None => Original::Unavailable,
                Some(s) => match &s.passthrough {
                    None => Original::Off,
                    Some(original) => Original::On {
                        volume: original.original_volume,
                    },
                },
            },
            saving: self.saving.contains(&d.id),
            refused: self.refused.get(&d.id).cloned(),
            original_problem: self.original_problems.get(&d.id).cloned(),
        }
    }

    fn untranslated_voice(&self) -> Vec<String> {
        let mut applications: Vec<String> = self
            .devices
            .iter()
            .flat_map(|list| &list.devices)
            .filter(|s| s.device.kind == DeviceKind::Mic)
            .filter(|s| s.passthrough.as_ref().is_some_and(plays))
            .flat_map(|s| s.clients.clone())
            .collect();
        applications.sort();
        applications.dedup();
        applications
    }

    fn microphone_in_use(&self, directions: &[Direction]) -> bool {
        let is_microphone = |name: &str| {
            self.devices.as_ref().is_some_and(|list| {
                list.endpoints.iter().any(|e| {
                    e.name == name && e.kind == EndpointKind::Source && e.managed.is_none()
                })
            })
        };
        directions.iter().any(|d| {
            // A restarting direction keeps its capture until the new one opens.
            matches!(
                self.state_of(d),
                Some(
                    DirectionState::Starting
                        | DirectionState::Idle
                        | DirectionState::Translating
                        | DirectionState::Reconnecting
                        | DirectionState::OutputUnavailable
                )
            ) && is_microphone(&d.input)
        })
    }

    fn cost_usd(&self) -> Option<f64> {
        let sum: f64 = match (&self.run, &self.last_end) {
            (Some(run), _) => run
                .directions
                .iter()
                .map(|d| &d.usage)
                .chain(&run.removed_usage)
                .map(|u| u.cost.estimate_usd)
                .sum(),
            (None, Some(end)) => end.usage.iter().map(|u| u.cost.estimate_usd).sum(),
            (None, None) => 0.0,
        };
        (sum > 0.0).then_some(sum)
    }

    /// The first of the problems that belong to no row.
    fn problem(&self) -> Option<Problem> {
        let unreadable = || {
            let failed = self.keys.iter().find_map(|k| k.value.clone().err());
            self.keys_error.as_ref().map(ToString::to_string).or(failed)
        };
        let problems = [
            self.config_error.clone().map(Problem::Config),
            self.audio_error.clone().map(Problem::Audio),
            self.start_error.clone().map(Problem::Start),
            self.leftover.clone().map(Problem::Leftover),
            self.restore_error.clone().map(Problem::Restore),
            unreadable().map(Problem::Keys),
        ];
        problems.into_iter().flatten().next()
    }

    pub fn view(&self) -> View {
        let profile = self.catalog.active(self.picked.as_deref());
        let directions = profile.map_or(&[][..], |p| &p.directions);
        let rows: Vec<Row> = directions.iter().map(|d| self.row(d)).collect();
        let untranslated_voice = self.untranslated_voice();
        let other_run = self
            .devices
            .as_ref()
            .and_then(|list| list.other_run.clone());
        let new_key = profile.and_then(|p| new_row_key(p, &self.keys));
        View {
            loaded: self.loaded,
            manual_setup: self.manual_setup,
            commands: self.commands(),
            profiles: self
                .catalog
                .profiles
                .iter()
                .map(|p| p.name.clone())
                .collect(),
            profile: profile.map(|p| p.name.clone()),
            control: match other_run {
                _ if self.runs() => Control::Stop,
                Some(run) => Control::RunsElsewhere(run),
                None if profile.is_none() => Control::NoProfile,
                None if directions.iter().all(|d| !d.enabled) => Control::AllRowsOff,
                None => Control::Start,
            },
            problem: self.problem(),
            microphone_in_use: self.microphone_in_use(directions),
            cost_usd: self.cost_usd(),
            icon: if !self.runs() {
                Icon::Stopped
            } else if !untranslated_voice.is_empty()
                || rows.iter().any(|row| row.state.needs_attention())
            {
                Icon::Attention
            } else {
                Icon::Working
            },
            untranslated_voice,
            rows,
            keys: self.keys.clone(),
            outputs: self.endpoints(EndpointKind::Sink),
            microphones: self.endpoints(EndpointKind::Source),
            wizard: None,
            new_row: NewRowOptions {
                my_voice: profile.is_some()
                    && !directions
                        .iter()
                        .any(|d| d.output.as_deref() == Some(SETUP_SPEAK_DEVICE)),
                tier: new_key.and_then(|name| self.key(name)).map(|k| k.tier),
                languages: new_key
                    .and_then(|name| self.languages_of(name))
                    .map_or_default(listed),
            },
            addition: self.addition.clone(),
            key_results: self.key_results.clone(),
            changed_addresses: self.changed_addresses(),
            settings: Settings {
                launch_at_login: self.catalog.launch_at_login,
                start_last_profile: self.catalog.auto_start,
                ..self.settings.clone()
            },
        }
    }
}

/// The languages to choose from; none when any code is accepted.
pub(super) fn listed(languages: &TargetLanguages) -> Vec<Language> {
    match languages {
        TargetLanguages::Fixed(list) => list.clone(),
        TargetLanguages::Any => Vec::new(),
    }
}

/// The original is heard on the other side of the passthrough.
fn plays(original: &PassthroughStatus) -> bool {
    original.link == PassthroughLink::Linked && original.volume.is_some_and(|v| v > 0.0)
}

fn caption(d: &Direction, lt: Option<&DeviceStatus>) -> Caption {
    if d.input == SETUP_LISTEN_DEVICE {
        return Caption::IHear;
    }
    match lt.map(|s| &s.device) {
        Some(device) if device.kind == DeviceKind::Speaker => {
            let name = device.description.as_str();
            Caption::Named(name.strip_prefix("LT · ").unwrap_or(name).to_owned())
        }
        Some(_) => Caption::TheyHearMe,
        // The devices may not be known yet.
        None if d.output.as_deref() == Some(SETUP_SPEAK_DEVICE) => Caption::TheyHearMe,
        None => Caption::Translation,
    }
}

#[cfg(test)]
mod tests;
