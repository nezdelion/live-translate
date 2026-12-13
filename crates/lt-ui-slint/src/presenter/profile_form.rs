//! Profile form: pickers, capability-driven visibility, key-change normalization, voices
//! and validation errors.

use lt_engine::api::{ApiError, DeviceList, KeyInfo, ProviderInfo};
use lt_engine::config::{DeviceKind, Direction, Profile, Tier, direction_label, mic_play_sink};
use lt_engine::ports::EndpointKind;
use lt_engine::provider::{Capabilities, Language, TargetLanguages, Voice};

use super::errors::ErrorMap;
use super::reducer::SaveOutcome;
use super::{SaveError, optional};

pub const DIRECTION_FIELDS: [&str; 10] = [
    "source",
    "output",
    "target",
    "source_language",
    "key",
    "voice",
    "speed",
    "echo",
    "gate_db",
    "idle_close",
];

/// Keys and providers the form picks from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    pub keys: Vec<KeyInfo>,
    pub providers: Vec<ProviderInfo>,
}

impl Catalog {
    pub fn provider_of(&self, key: &str) -> Option<&ProviderInfo> {
        let key = self.keys.iter().find(|k| k.name == key)?;
        self.providers.iter().find(|p| p.id == key.provider)
    }

    /// Capabilities of the provider behind `key`; `None` when unknown or unavailable.
    pub fn capabilities(&self, key: &str) -> Option<&Capabilities> {
        Some(&self.provider_of(key)?.details.as_ref().ok()?.capabilities)
    }
}

/// Which direction options the form shows.
#[allow(clippy::struct_excessive_bools)] // independent flags bound to `visible`
#[derive(Debug, Clone, PartialEq)]
pub struct Visibility {
    pub voice: bool,
    pub echo: bool,
    pub source_language: bool,
    pub source_language_required: bool,
    pub output: bool,
    pub speed: bool,
    /// The fixed target list; `None`: free text.
    pub languages: Option<Vec<Language>>,
}

/// Unknown capabilities show everything.
pub fn visibility(caps: Option<&Capabilities>) -> Visibility {
    match caps {
        None => Visibility {
            voice: true,
            echo: true,
            source_language: true,
            source_language_required: false,
            output: true,
            speed: true,
            languages: None,
        },
        Some(caps) => Visibility {
            voice: caps.voice_selection,
            echo: caps.echo,
            source_language: caps.source_selection || caps.requires_source_language(),
            source_language_required: caps.requires_source_language(),
            output: caps.speech_output,
            speed: caps.speech_output,
            languages: match &caps.target_languages {
                TargetLanguages::Fixed(list) => Some(list.clone()),
                TargetLanguages::Any => None,
            },
        },
    }
}

/// Resets options the provider does not support; returns a note per cleared value.
pub fn normalize(d: &mut Direction, caps: &Capabilities) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(voice) = d.voice.take_if(|_| !caps.voice_selection) {
        notes.push(format!(
            "voice `{voice}` cleared: the provider has no voice selection"
        ));
    }
    if d.echo && !caps.echo {
        d.echo = false;
        notes.push("echo turned off: the provider does not support it".into());
    }
    if let Some(language) = d.source_language.take_if(|_| !caps.source_selection) {
        notes.push(format!(
            "source language `{language}` cleared: the provider detects it"
        ));
    }
    if !caps.speech_output {
        if let Some(output) = d.output.take() {
            notes.push(format!(
                "output `{output}` cleared: the provider returns text only"
            ));
        }
        if (d.speed - 1.0).abs() > f64::EPSILON {
            d.speed = 1.0;
            notes.push("speed reset to 1.0: the provider returns text only".into());
        }
    }
    if !d.target.is_empty() && !caps.target_languages.supports(&d.target) {
        notes.push(format!(
            "target language `{}` is not offered by the provider; choose one",
            d.target
        ));
        d.target.clear();
    }
    notes
}

/// An entry of a source or output picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub missing: bool,
}

fn choice(value: &str, label: String) -> Choice {
    Choice {
        value: value.to_owned(),
        label,
        missing: false,
    }
}

/// Keeps `current` selectable when it is not in the list, marked missing.
fn keep(choices: &mut Vec<Choice>, current: &str) {
    if !current.is_empty() && !choices.iter().any(|c| c.value == current) {
        choices.push(Choice {
            value: current.to_owned(),
            label: format!("{current} (missing)"),
            missing: true,
        });
    }
}

/// Playback sinks behind managed microphones: shown as the microphone, never on their own.
fn mic_sinks(devices: &DeviceList) -> Vec<String> {
    devices
        .devices
        .iter()
        .filter(|d| d.device.kind == DeviceKind::Mic)
        .map(|d| mic_play_sink(&d.device.id))
        .collect()
}

/// Sources and sinks (captured through their monitor).
pub fn sources(devices: &DeviceList, current: &str) -> Vec<Choice> {
    let hidden = mic_sinks(devices);
    let mut choices: Vec<Choice> = devices
        .endpoints
        .iter()
        .filter(|e| !hidden.contains(&e.name))
        .map(|e| match e.kind {
            EndpointKind::Source => choice(&e.name, format!("{} ({})", e.description, e.name)),
            EndpointKind::Sink => choice(
                &e.name,
                format!("Monitor of {} ({})", e.description, e.name),
            ),
        })
        .collect();
    keep(&mut choices, current);
    choices
}

/// "System default" (empty value), sinks and virtual microphones.
pub fn outputs(devices: &DeviceList, current: Option<&str>) -> Vec<Choice> {
    let hidden = mic_sinks(devices);
    let mut choices = vec![choice("", "System default".into())];
    choices.extend(
        devices
            .endpoints
            .iter()
            .filter(|e| e.kind == EndpointKind::Sink && !hidden.contains(&e.name))
            .map(|e| choice(&e.name, format!("{} ({})", e.description, e.name))),
    );
    choices.extend(
        devices
            .devices
            .iter()
            .filter(|d| d.device.kind == DeviceKind::Mic)
            .map(|d| {
                choice(
                    &d.device.id,
                    format!("{} ({}, microphone)", d.device.description, d.device.id),
                )
            }),
    );
    keep(&mut choices, current.unwrap_or(""));
    choices
}

/// Pickers of one direction and the options its provider supports.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectionChoices {
    pub sources: Vec<Choice>,
    pub outputs: Vec<Choice>,
    pub keys: Vec<Choice>,
    pub voices: Vec<String>,
    pub shown: Visibility,
}

/// A voice catalog lookup: provider, model, key and language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRequest {
    pub provider: String,
    pub model: String,
    pub key: String,
    pub language: String,
}

/// Voice picker of one direction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Voices {
    pub request: Option<VoiceRequest>,
    pub names: Vec<String>,
    /// Why the catalog could not be loaded.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirectionForm {
    pub direction: Direction,
    /// What a key change cleared.
    pub notes: Vec<String>,
    pub voices: Voices,
}

/// What the profile form is saving against.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileForm {
    /// The profile as loaded; `None` for a new one.
    pub loaded: Option<Profile>,
    pub name: String,
    pub directions: Vec<DirectionForm>,
    pub errors: ErrorMap,
    raw_numbers: std::collections::BTreeMap<String, String>,
}

impl ProfileForm {
    pub fn new_profile(key: &str) -> Self {
        Self {
            loaded: None,
            name: String::new(),
            directions: vec![form(Direction::new("", "", key))],
            errors: ErrorMap::default(),
            raw_numbers: std::collections::BTreeMap::new(),
        }
    }

    pub fn edit(profile: Profile) -> Self {
        Self {
            name: profile.name.clone(),
            directions: profile.directions.iter().cloned().map(form).collect(),
            loaded: Some(profile),
            errors: ErrorMap::default(),
            raw_numbers: std::collections::BTreeMap::new(),
        }
    }

    /// Adds direction B (with `key`) or removes it.
    pub fn set_two_directions(&mut self, two: bool, key: &str) {
        if two && self.directions.len() == 1 {
            self.directions.push(form(Direction::new("", "", key)));
        } else if !two && self.directions.len() == 2 {
            self.directions.pop();
            self.raw_numbers.retain(|k, _| !k.starts_with("B."));
        }
    }

    /// A typed field: the name (`dir` is `None`) or a field of direction `dir`. A number
    /// that does not parse keeps the previous value and marks the field.
    pub fn set_text(&mut self, dir: Option<usize>, field: &str, value: &str) {
        let Some(i) = dir else {
            value.clone_into(&mut self.name);
            return;
        };
        let path = format!("{}.{field}", direction_label(i));
        let slot = match field {
            "target" => {
                let next = value.trim();
                if self.directions[i].direction.target != next {
                    next.clone_into(&mut self.directions[i].direction.target);
                    self.directions[i].voices = Voices::default();
                }
                return;
            }
            "source_language" => {
                self.directions[i].direction.source_language = optional(value);
                return;
            }
            "speed" => &mut self.directions[i].direction.speed,
            "gate_db" => &mut self.directions[i].direction.gate_db,
            "idle_close" => &mut self.directions[i].direction.idle_close,
            _ => return,
        };
        if let Some(v) = self.errors.number(&path, value) {
            *slot = v;
            self.raw_numbers.remove(&path);
        } else {
            self.raw_numbers.insert(path, value.to_owned());
        }
    }

    /// The pickers of direction `dir`.
    pub fn choices(&self, dir: usize, catalog: &Catalog, devices: &DeviceList) -> DirectionChoices {
        let d = &self.directions[dir].direction;
        let mut keys: Vec<Choice> = catalog
            .keys
            .iter()
            .map(|k| {
                let tier = if k.tier == Tier::Free { ", free" } else { "" };
                choice(&k.name, format!("{} ({}{tier})", k.name, k.provider))
            })
            .collect();
        keep(&mut keys, &d.key);
        DirectionChoices {
            sources: sources(devices, &d.source),
            outputs: outputs(devices, d.output.as_deref()),
            keys,
            voices: self.voice_choices(dir),
            shown: visibility(catalog.capabilities(&d.key)),
        }
    }

    /// Entry `index` of picker `field` of direction `dir`. Returns whether voices must be
    /// looked up again (a key change may also hide and reset options).
    pub fn pick(
        &mut self,
        dir: usize,
        field: &str,
        index: usize,
        catalog: &Catalog,
        devices: &DeviceList,
    ) -> bool {
        let choices = self.choices(dir, catalog, devices);
        let d = &mut self.directions[dir].direction;
        match field {
            "source" => {
                if let Some(c) = choices.sources.get(index) {
                    d.source.clone_from(&c.value);
                }
            }
            "output" => {
                if let Some(c) = choices.outputs.get(index) {
                    d.output = optional(&c.value);
                }
            }
            "target" => {
                if let Some(l) = choices.shown.languages.as_ref().and_then(|l| l.get(index))
                    && d.target != l.code
                {
                    d.target.clone_from(&l.code);
                    self.directions[dir].voices = Voices::default();
                }
            }
            "target_voices" => {
                return true;
            }
            "voice" => {
                d.voice = (index > 0)
                    .then(|| choices.voices.get(index).cloned())
                    .flatten();
            }
            "key" => {
                if let Some(c) = choices.keys.get(index) {
                    self.set_key(dir, &c.value, catalog);
                }
            }
            _ => {}
        }
        matches!(field, "key" | "target")
    }

    /// The text to display for a numeric field of direction `dir` (the unparsed input when
    /// invalid, otherwise the current value).
    pub fn number_text(&self, dir: usize, field: &str) -> String {
        let path = format!("{}.{field}", direction_label(dir));
        if let Some(raw) = self.raw_numbers.get(&path) {
            return raw.clone();
        }
        let d = &self.directions[dir].direction;
        match field {
            "speed" => d.speed.to_string(),
            "gate_db" => d.gate_db.to_string(),
            "idle_close" => d.idle_close.to_string(),
            _ => String::new(),
        }
    }

    /// Changes the key of direction `index` and fits the direction to its provider.
    pub fn set_key(&mut self, index: usize, key: &str, catalog: &Catalog) {
        let d = &mut self.directions[index];
        key.clone_into(&mut d.direction.key);
        let caps = catalog.capabilities(key);
        d.notes = caps.map_or_else(Vec::new, |caps| normalize(&mut d.direction, caps));
        d.voices = Voices::default();
        if caps.is_some_and(|c| !c.speech_output) {
            let path = format!("{}.speed", direction_label(index));
            self.raw_numbers.remove(&path);
            self.errors.fields.remove(&path);
        }
    }

    /// The voice lookup direction `index` needs now, if its provider offers voices.
    pub fn voice_request(&mut self, index: usize, catalog: &Catalog) -> Option<VoiceRequest> {
        let d = &mut self.directions[index];
        let provider = catalog.provider_of(&d.direction.key)?;
        let details = provider.details.as_ref().ok()?;
        if !details.capabilities.voice_selection || d.direction.target.is_empty() {
            return None;
        }
        let request = VoiceRequest {
            provider: provider.id.clone(),
            model: details.model.clone(),
            key: d.direction.key.clone(),
            language: d.direction.target.clone(),
        };
        if d.voices.request.as_ref() == Some(&request) {
            return None;
        }
        d.voices = Voices {
            request: Some(request.clone()),
            ..Voices::default()
        };
        Some(request)
    }

    /// A voice catalog reply; replies for an older selection are dropped.
    pub fn voices_loaded(&mut self, request: &VoiceRequest, result: &Result<Vec<Voice>, ApiError>) {
        for d in &mut self.directions {
            if d.voices.request.as_ref() != Some(request)
                || d.direction.key != request.key
                || d.direction.target != request.language
            {
                continue;
            }
            match result {
                Ok(voices) => d.voices.names = voices.iter().map(|v| v.name.clone()).collect(),
                Err(e) => d.voices.error = Some(e.to_string()),
            }
        }
    }

    /// "Default" first; a saved voice stays selectable when the catalog lacks it.
    pub fn voice_choices(&self, index: usize) -> Vec<String> {
        let d = &self.directions[index];
        let mut names = vec!["Default".to_owned()];
        names.extend(d.voices.names.iter().cloned());
        if let Some(voice) = &d.direction.voice
            && !names.contains(voice)
        {
            names.push(voice.clone());
        }
        names
    }

    pub fn profile(&self) -> Profile {
        Profile {
            name: self.name.clone(),
            directions: self
                .directions
                .iter()
                .map(|d| d.direction.clone())
                .collect(),
        }
    }

    /// Checks done before saving: a source must be chosen and every number must parse.
    pub fn check(&mut self) -> bool {
        self.errors = ErrorMap::default();
        for (path, raw) in &self.raw_numbers {
            self.errors.number(path, raw);
        }
        for (i, d) in self.directions.iter().enumerate() {
            if d.direction.source.is_empty() {
                self.errors.fields.insert(
                    format!("{}.source", direction_label(i)),
                    vec!["choose a source".into()],
                );
            }
        }
        self.errors.is_empty()
    }

    /// Shows a refused save on the fields it concerns.
    pub fn refused(&mut self, error: &ApiError) {
        self.errors = match error {
            ApiError::Failed(message) if message.contains("already exists") => ErrorMap {
                fields: [("name".to_owned(), vec![message.clone()])].into(),
                ..ErrorMap::default()
            },
            _ => {
                let fields: Vec<String> = ["A", "B"]
                    .iter()
                    .flat_map(|g| DIRECTION_FIELDS.iter().map(move |f| format!("{g}.{f}")))
                    .collect();
                let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
                let map = ErrorMap::new(
                    error,
                    &format!("profiles.{}", self.name),
                    &fields,
                    &["A", "B"],
                );
                if map.fields.is_empty()
                    && let Some(loaded) = &self.loaded
                    && loaded.name != self.name
                {
                    ErrorMap::new(
                        error,
                        &format!("profiles.{}", loaded.name),
                        &fields,
                        &["A", "B"],
                    )
                } else {
                    map
                }
            }
        };
    }
}

fn form(direction: Direction) -> DirectionForm {
    DirectionForm {
        direction,
        notes: Vec::new(),
        voices: Voices::default(),
    }
}

/// Outcome of applying a profile Reload result to [`ProfilePage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// Generation changed, target moved on, or the read failed; the form is untouched.
    Ignored,
    /// The form or its message changed (closed on normal Reload, or kept with an error).
    Updated,
    /// The target profile was loaded and reopened in the form.
    Reopened,
}

/// The Profiles page: the form, the message under it, and whether Reload / Overwrite
/// are offered after a save was refused as changed elsewhere.
#[derive(Debug, Default)]
pub struct ProfilePage {
    pub form: Option<ProfileForm>,
    generation: u64,
    pending_restart: Option<u64>,
    pending_save_id: Option<u64>,
    partial: bool,
    reload_target: Option<String>,
    pub message: String,
    pub conflict: bool,
}

impl ProfilePage {
    pub fn open(&mut self, form: Option<ProfileForm>) {
        self.generation += 1;
        self.pending_restart = None;
        self.pending_save_id = None;
        self.partial = false;
        self.reload_target = None;
        self.form = form;
        self.message.clear();
        self.conflict = false;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether a Reload action should be offered for the current form.
    pub fn can_reload(&self) -> bool {
        self.conflict || self.reload_target.is_some()
    }

    /// Name of the profile to reopen when Reload is triggered.
    pub fn reload_name(&self) -> Option<String> {
        self.reload_target.clone().or_else(|| {
            self.form
                .as_ref()
                .and_then(|f| f.loaded.as_ref())
                .map(|p| p.name.clone())
        })
    }

    /// Applies the result of a Reload read when `generation` still matches the open form.
    pub fn reloaded_for(
        &mut self,
        generation: u64,
        name: &str,
        result: Result<&[Profile], &ApiError>,
    ) -> ReloadOutcome {
        if self.generation != generation
            || self
                .reload_target
                .as_deref()
                .is_some_and(|target| target != name)
        {
            return ReloadOutcome::Ignored;
        }
        let Ok(list) = result else {
            return ReloadOutcome::Ignored;
        };
        if let Some(current) = list.iter().find(|p| p.name == name).cloned() {
            self.open(Some(ProfileForm::edit(current)));
            return ReloadOutcome::Reopened;
        }
        if self.reload_target.is_some() {
            self.message = format!(
                "Profile `{name}` was not found. Restore or fix the config and reload again."
            );
            return ReloadOutcome::Updated;
        }
        self.open(None);
        ReloadOutcome::Updated
    }

    /// Before a save: `loaded` and the profile to save, when the form passes its checks.
    pub fn begin_save(&mut self) -> Option<(Option<Profile>, Profile)> {
        if let Some(name) = &self.reload_target {
            if self.message.is_empty() {
                self.message = format!(
                    "Profile was renamed to `{name}`. Reload the profile before saving again."
                );
            }
            return None;
        }
        self.message.clear();
        self.conflict = false;
        self.partial = false;
        let form = self.form.as_mut()?;
        if !form.check() {
            return None;
        }
        self.pending_restart = Some(self.generation);
        self.pending_save_id = None;
        Some((form.loaded.clone(), form.profile()))
    }

    /// Associates the pending save with the core's save operation id.
    pub fn set_pending_save_id(&mut self, id: u64) {
        self.pending_save_id = Some(id);
    }

    /// Applies a save result only if `generation` still matches the open form.
    pub fn saved_for(
        &mut self,
        generation: u64,
        saved: Profile,
        result: Result<(), SaveError>,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        self.saved(saved, result);
        true
    }

    /// The result of saving `saved`. A refused save keeps the input.
    pub fn saved(&mut self, saved: Profile, result: Result<(), SaveError>) {
        match result {
            Ok(()) => {
                if let Some(form) = self.form.as_mut() {
                    form.loaded = Some(saved);
                    form.errors = ErrorMap::default();
                }
                // The restart result of a running profile may have come first.
                if self.message.is_empty() {
                    "Saved.".clone_into(&mut self.message);
                }
            }
            Err(SaveError::ChangedElsewhere) => {
                self.pending_restart = None;
                self.pending_save_id = None;
                self.conflict = true;
                "The profile was changed elsewhere since it was loaded. Reload it, or overwrite it with your version."
                    .clone_into(&mut self.message);
            }
            Err(SaveError::Partial { saved, error }) => {
                let name = saved.name.clone();
                if let Some(form) = self.form.as_mut() {
                    form.loaded = Some(*saved);
                    form.refused(&error);
                }
                self.partial = true;
                self.message = format!(
                    "Settings saved under `{name}`, but rename failed: {error}. Fix the name and save again."
                );
            }
            Err(SaveError::RenamedNotUpdated(partial)) => {
                let crate::presenter::RenamedNotUpdated {
                    name,
                    saved,
                    error,
                    rollback_error,
                } = *partial;
                self.pending_restart = None;
                self.pending_save_id = None;
                let has_base = saved.is_some();
                self.reload_target = (!has_base).then(|| name.clone());
                if let Some(form) = self.form.as_mut() {
                    if let Some(actual) = saved {
                        form.loaded = Some(actual);
                    }
                    form.refused(&error);
                }
                self.message = if has_base {
                    format!(
                        "Profile renamed to `{name}`, but saving settings failed: {error} (reverting the rename also failed: {rollback_error}). Fix the errors and save again."
                    )
                } else {
                    format!(
                        "Profile renamed to `{name}`, but saving settings failed: {error} (reverting the rename also failed: {rollback_error}). Reload the profile before saving again."
                    )
                };
            }
            Err(SaveError::Api(e)) => {
                self.pending_restart = None;
                self.pending_save_id = None;
                if let Some(form) = self.form.as_mut() {
                    form.refused(&e);
                }
            }
        }
    }

    /// The restart result of a saved running profile, matched to `save_id` when tracked.
    pub fn restarted_for(&mut self, save_id: Option<u64>, outcome: &SaveOutcome) -> bool {
        if let Some(expected) = self.pending_save_id
            && save_id != Some(expected)
        {
            return false;
        }
        self.restarted(outcome)
    }

    /// The restart result of a saved running profile.
    pub fn restarted(&mut self, outcome: &SaveOutcome) -> bool {
        if self.pending_restart != Some(self.generation) {
            return false;
        }
        self.pending_restart = None;
        self.pending_save_id = None;
        if self.partial {
            self.partial = false;
            match outcome {
                SaveOutcome::Saved | SaveOutcome::SavedWithoutRestart => {}
                SaveOutcome::Restarted => {
                    self.message
                        .push_str(" The profile restarted with the new settings.");
                }
                SaveOutcome::SavedButStopped(error) => {
                    use std::fmt::Write as _;
                    let _ = write!(self.message, " The profile stopped: {error}");
                }
                SaveOutcome::Unknown => {
                    self.message
                        .push_str(" The restart result is unknown (see the Run page).");
                }
            }
        } else {
            self.message = outcome.message();
        }
        true
    }
}

/// The Run page picker's preselection: the last profile, while it still exists.
pub fn preselect(last: Option<String>, profiles: &[String]) -> Option<String> {
    last.filter(|name| profiles.contains(name))
}

#[cfg(test)]
mod tests {
    use lt_engine::api::{DeviceStatus, Presence, ProviderDetails};
    use lt_engine::config::{Device, Provider, Tier};
    use lt_engine::ports::{Endpoint, Origin};
    use lt_engine::provider::Endpoints;

    use super::*;

    pub fn caps(edit: impl FnOnce(&mut Capabilities)) -> Capabilities {
        let mut caps = Capabilities {
            speech_output: true,
            voice_selection: true,
            voice_replication: false,
            echo: true,
            source_auto_detect: true,
            source_selection: false,
            target_languages: TargetLanguages::Any,
        };
        edit(&mut caps);
        caps
    }

    fn catalog(providers: Vec<(&str, Capabilities)>) -> Catalog {
        Catalog {
            keys: providers
                .iter()
                .map(|(id, _)| KeyInfo {
                    name: format!("{id}-key"),
                    provider: (*id).into(),
                    tier: Tier::Paid,
                    env: None,
                    value: Ok((Origin::SecretStore, 8)),
                    approved: true,
                    warning: None,
                })
                .collect(),
            providers: providers
                .into_iter()
                .map(|(id, capabilities)| ProviderInfo {
                    id: id.into(),
                    provider: Provider {
                        kind: "k".into(),
                        endpoint: None,
                        rest_endpoint: None,
                        model: None,
                        price_in: 0.0,
                        price_out: 0.0,
                    },
                    details: Ok(ProviderDetails {
                        endpoints: Endpoints {
                            session: "wss://x".into(),
                            rest: None,
                        },
                        model: "m".into(),
                        capabilities,
                    }),
                })
                .collect(),
        }
    }

    #[test]
    fn a_key_without_voices_hides_and_clears_the_voice() {
        let catalog = catalog(vec![
            ("full", caps(|_| {})),
            ("plain", caps(|c| c.voice_selection = false)),
        ]);
        let mut d = Direction::new("in", "ru", "full-key");
        d.voice = Some("Kore".into());
        let mut form = ProfileForm::edit(Profile {
            name: "p".into(),
            directions: vec![d],
        });
        assert!(visibility(catalog.capabilities("full-key")).voice);
        form.set_key(0, "plain-key", &catalog);
        assert!(!visibility(catalog.capabilities("plain-key")).voice);
        assert_eq!(form.directions[0].direction.voice, None);
        assert_eq!(
            form.directions[0].notes,
            ["voice `Kore` cleared: the provider has no voice selection"]
        );
    }

    #[test]
    fn a_provider_needing_the_source_language_marks_it_required() {
        let shown = visibility(Some(&caps(|c| c.source_auto_detect = false)));
        assert!(shown.source_language && shown.source_language_required);
        let shown = visibility(Some(&caps(|_| {})));
        assert!(!shown.source_language && !shown.source_language_required);
    }

    #[test]
    fn voice_replies_for_an_older_selection_are_dropped_and_failures_keep_the_saved_voice() {
        let catalog = catalog(vec![("full", caps(|_| {}))]);
        let mut d = Direction::new("in", "ru", "full-key");
        d.voice = Some("Puck".into());
        let mut form = ProfileForm::edit(Profile {
            name: "p".into(),
            directions: vec![d],
        });
        let ru = form.voice_request(0, &catalog).unwrap();
        assert_eq!(
            (ru.provider.as_str(), ru.key.as_str(), ru.language.as_str()),
            ("full", "full-key", "ru")
        );
        assert_eq!(
            form.voice_request(0, &catalog),
            None,
            "same selection, no new lookup"
        );
        form.directions[0].direction.target = "de".into();
        let de = form.voice_request(0, &catalog).unwrap();

        let voice = |name: &str| Voice {
            name: name.into(),
            language: "ru".into(),
            gender: None,
            description: None,
        };
        form.voices_loaded(&ru, &Ok(vec![voice("Kore")]));
        assert_eq!(form.voice_choices(0), ["Default", "Puck"]);
        form.voices_loaded(&de, &Err(ApiError::Failed("offline".into())));
        assert_eq!(form.voice_choices(0), ["Default", "Puck"]);
        assert_eq!(form.directions[0].voices.error.as_deref(), Some("offline"));
    }

    #[test]
    fn pickers_list_monitors_and_microphones_and_keep_missing_selections() {
        let endpoint = |name: &str, kind, managed: Option<&str>| Endpoint {
            name: name.into(),
            description: name.to_uppercase(),
            kind,
            managed: managed.map(Into::into),
        };
        let list = DeviceList {
            endpoints: vec![
                endpoint("alsa_in", EndpointKind::Source, None),
                endpoint("speakers", EndpointKind::Sink, None),
                endpoint("call_mic_play", EndpointKind::Sink, Some("call_mic")),
                endpoint("call_mic", EndpointKind::Source, Some("call_mic")),
            ],
            devices: vec![DeviceStatus {
                device: Device {
                    id: "call_mic".into(),
                    kind: DeviceKind::Mic,
                    description: "Call".into(),
                    persist: false,
                },
                presence: Presence::Present,
            }],
            orphans: Vec::new(),
        };
        let values = |c: Vec<Choice>| {
            c.into_iter()
                .map(|c| (c.value, c.missing))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values(sources(&list, "video_in")),
            [
                ("alsa_in".into(), false),
                ("speakers".into(), false),
                ("call_mic".into(), false),
                ("video_in".into(), true)
            ]
        );
        assert_eq!(
            values(outputs(&list, None)),
            [
                (String::new(), false),
                ("speakers".into(), false),
                ("call_mic".into(), false)
            ]
        );
        assert_eq!(
            sources(&list, "")[1].label,
            "Monitor of SPEAKERS (speakers)"
        );
    }

    #[test]
    fn typed_numbers_that_do_not_parse_keep_the_value_and_mark_the_field() {
        let mut form = ProfileForm::new_profile("k");
        let speed = form.directions[0].direction.speed;
        form.set_text(Some(0), "speed", "1,5");
        assert_eq!(form.directions[0].direction.speed, speed);
        assert_eq!(
            form.errors.field("A.speed").as_deref(),
            Some("enter a number")
        );
        form.set_text(Some(0), "speed", " 1.5 ");
        assert_eq!(form.directions[0].direction.speed, 1.5);
        assert!(form.errors.is_empty());
        form.set_text(Some(0), "source_language", "  ");
        form.set_text(None, "name", "notes");
        assert_eq!(
            (
                form.name.as_str(),
                &form.directions[0].direction.source_language
            ),
            ("notes", &None)
        );
    }

    #[test]
    fn direction_b_is_added_with_the_key_and_removed() {
        let mut form = ProfileForm::new_profile("k");
        form.set_two_directions(true, "k2");
        form.set_two_directions(true, "k3");
        assert_eq!(form.directions.len(), 2);
        assert_eq!(form.directions[1].direction, Direction::new("", "", "k2"));
        form.set_two_directions(false, "k2");
        assert_eq!(form.directions.len(), 1);
    }

    #[test]
    fn the_last_profile_is_preselected_only_while_it_exists() {
        let profiles = ["video".to_owned()];
        assert_eq!(
            preselect(Some("video".into()), &profiles).as_deref(),
            Some("video")
        );
        assert_eq!(preselect(Some("deleted".into()), &profiles), None);
    }

    #[test]
    fn renamed_not_updated_reports_both_errors_and_uses_actual_base_only() {
        let original = Profile {
            name: "video".into(),
            directions: vec![Direction::new("in", "ru", "k")],
        };
        let mut actual_on_disk = original.clone();
        actual_on_disk.name = "movies".into();
        actual_on_disk.directions[0].speed = 1.5;

        let mut page = ProfilePage::default();
        page.open(Some(ProfileForm::edit(original.clone())));
        let mut edited = original.clone();
        edited.name = "movies".into();
        edited.directions[0].speed = 4.0;
        page.saved(
            edited.clone(),
            Err(SaveError::RenamedNotUpdated(Box::new(
                crate::presenter::RenamedNotUpdated {
                    name: "movies".into(),
                    saved: Some(actual_on_disk.clone()),
                    error: ApiError::Failed("invalid speed".into()),
                    rollback_error: ApiError::Failed("video already exists".into()),
                },
            ))),
        );
        assert!(page.message.contains("invalid speed"));
        assert!(page.message.contains("video already exists"));
        assert!(!page.message.contains("rename failed"));
        assert_eq!(
            page.form.as_ref().unwrap().loaded.as_ref(),
            Some(&actual_on_disk)
        );

        let mut page = ProfilePage::default();
        page.open(Some(ProfileForm::edit(original.clone())));
        page.saved(
            edited,
            Err(SaveError::RenamedNotUpdated(Box::new(
                crate::presenter::RenamedNotUpdated {
                    name: "movies".into(),
                    saved: None,
                    error: ApiError::Failed("invalid speed".into()),
                    rollback_error: ApiError::Failed("video already exists".into()),
                },
            ))),
        );
        assert!(page.message.contains("Reload"));
        assert_eq!(page.form.as_ref().unwrap().loaded.as_ref(), Some(&original));
    }

    #[test]
    fn partial_save_reload_keeps_form_when_missing_or_failed_and_reopens_when_found() {
        let original = Profile {
            name: "video".into(),
            directions: vec![Direction::new("in", "ru", "k")],
        };
        let mut renamed = original.clone();
        renamed.name = "movies".into();

        let mut page = ProfilePage::default();
        page.open(Some(ProfileForm::edit(original.clone())));
        page.form.as_mut().unwrap().set_text(None, "name", "movies");
        page.form
            .as_mut()
            .unwrap()
            .set_text(Some(0), "speed", "4.0");
        page.saved(
            page.form.as_ref().unwrap().profile(),
            Err(SaveError::RenamedNotUpdated(Box::new(
                crate::presenter::RenamedNotUpdated {
                    name: "movies".into(),
                    saved: None,
                    error: ApiError::Failed("invalid speed".into()),
                    rollback_error: ApiError::Failed("broken config".into()),
                },
            ))),
        );
        let gen_id = page.generation();
        let entered = page.form.clone().unwrap();

        let err = ApiError::Failed("read failed".into());
        assert_eq!(
            page.reloaded_for(gen_id, "movies", Err(&err)),
            ReloadOutcome::Ignored
        );
        assert_eq!(page.form.as_ref(), Some(&entered));
        assert!(page.can_reload());
        assert_eq!(page.reload_name().as_deref(), Some("movies"));

        assert_eq!(
            page.reloaded_for(gen_id, "movies", Ok(std::slice::from_ref(&original))),
            ReloadOutcome::Updated
        );
        assert_eq!(page.form.as_ref(), Some(&entered));
        assert!(page.can_reload());
        assert_eq!(page.reload_name().as_deref(), Some("movies"));
        assert!(page.message.contains("movies"));
        assert!(page.begin_save().is_none());

        assert_eq!(
            page.reloaded_for(gen_id, "movies", Ok(std::slice::from_ref(&renamed))),
            ReloadOutcome::Reopened
        );
        assert_eq!(page.form.as_ref().unwrap().loaded.as_ref(), Some(&renamed));
        assert!(!page.can_reload());
        assert_eq!(page.message, "");
    }
}
