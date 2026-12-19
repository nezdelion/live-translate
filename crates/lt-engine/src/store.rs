//! Config file and key bindings: read, validate, guarded atomic writes, drafts.
//!
//! Every change runs inside a [`Tx`], which holds the cross-process `state.lock` and knows the
//! run of the process holding the run lease, so "check, then mutate" cannot race with a start
//! or a change elsewhere. All of this is blocking file and lock work.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lt_core::api::{ApiError, Draft, RunId};
use lt_core::config::{Config, Direction, Provider};
use lt_core::ports::{Guard, HostError, HostServices, RunInfo, RunLease, WriteOutcome};
use lt_core::provider::ProviderRegistry;
use lt_core::validate::{ValidationError, check_provider_removal, validate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where the engine keeps its files.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `config.toml`, human-editable, no key values.
    pub config: PathBuf,
    /// `keys.toml`: key bindings owned by the engine (secret ids and approvals).
    pub keys: PathBuf,
}

/// Active run lease owned by this process, guarded under `state_lock` for updates.
pub(crate) struct ActiveLease {
    pub run_id: RunId,
    pub lease: Box<dyn RunLease>,
    pub last_published: RunInfo,
}

pub(crate) struct Store {
    pub host: Arc<dyn HostServices>,
    pub kinds: ProviderRegistry,
    pub paths: Paths,
    pub active_lease: Arc<Mutex<Option<ActiveLease>>>,
}

/// Engine-owned key state, never exported or meant for hand editing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyState {
    /// Secret ids to delete once no binding references them.
    #[serde(default)]
    pub pending_delete: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
}

/// Links key `key` of provider `provider` to its stored value and approved endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub provider: String,
    pub key: String,
    /// Keyring account `secret/<id>`; none for environment-only keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<String>,
    pub approved_endpoints: Vec<String>,
}

impl KeyState {
    pub fn binding(&self, provider: &str, key: &str) -> Option<&Binding> {
        self.bindings
            .iter()
            .find(|b| b.provider == provider && b.key == key)
    }

    /// Removes the binding, putting its secret on the delete list.
    pub fn unbind(&mut self, provider: &str, key: &str) {
        if let Some(index) = self
            .bindings
            .iter()
            .position(|b| b.provider == provider && b.key == key)
        {
            let binding = self.bindings.remove(index);
            self.pending_delete.extend(binding.secret_id);
        }
    }
}

/// Hex SHA-256 of the file bytes, or `missing`.
pub(crate) fn revision(bytes: Option<&[u8]>) -> String {
    bytes.map_or_else(
        || "missing".to_owned(),
        |b| {
            Sha256::digest(b)
                .iter()
                .fold(String::new(), |mut hex, byte| {
                    write!(hex, "{byte:02x}").expect("write to string");
                    hex
                })
        },
    )
}

pub(crate) fn failed(message: impl Into<String>) -> ApiError {
    ApiError::Failed(message.into())
}

pub(crate) fn host_error(error: HostError) -> ApiError {
    match error {
        HostError::RunElsewhere(info) => ApiError::RunElsewhere(info),
        HostError::Failed(message) => ApiError::Failed(message),
    }
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(format!("{}: {e}", path.display()))),
    }
}

/// Parses config bytes; `None` (no file) means the seeded defaults.
pub(crate) fn parse(path: &Path, bytes: Option<&[u8]>) -> Result<Config, ApiError> {
    let Some(bytes) = bytes else {
        return Ok(Config::default());
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|e| failed(format!("{}: not UTF-8: {e}", path.display())))?;
    toml::from_str(text).map_err(|e| failed(format!("{}: {e}", path.display())))
}

impl Store {
    /// The current config, valid or an error naming the file (read-only use).
    pub fn config(&self) -> Result<Config, ApiError> {
        let bytes = read(&self.paths.config)?;
        let config = parse(&self.paths.config, bytes.as_deref())?;
        let text = bytes.as_deref().and_then(|b| std::str::from_utf8(b).ok());
        if let Err(errors) = validate(&config, &self.kinds) {
            let file = self.paths.config.display();
            let lines = text.map_or_default(index_lines);
            let details: Vec<String> = errors
                .iter()
                .map(|e| match lookup_line(&lines, &e.path) {
                    Some(line) => format!("{file}:{line}: {}: {}", e.path, e.message),
                    None => format!("{}: {}", e.path, e.message),
                })
                .collect();
            return Err(failed(format!(
                "{file}: invalid config:\n{}",
                details.join("\n")
            )));
        }
        Ok(config)
    }

    pub fn check(&self, config: &Config) -> Result<(), ApiError> {
        validate(config, &self.kinds).map_err(ApiError::Invalid)
    }

    pub fn keys(&self) -> Result<KeyState, ApiError> {
        let Some(bytes) = read(&self.paths.keys)? else {
            return Ok(KeyState::default());
        };
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(|t| toml::from_str(t).ok())
            .ok_or_else(|| failed(format!("{}: damaged key state", self.paths.keys.display())))
    }

    /// Takes `state.lock` and reads the run lease.
    pub fn begin(&self) -> Result<Tx<'_>, ApiError> {
        let guard = self.host.state_lock().map_err(host_error)?;
        let run = self.host.active_run().map_err(host_error)?;
        Ok(Tx {
            store: self,
            guard,
            run,
        })
    }

    pub fn export(&self) -> Result<Draft, ApiError> {
        let bytes = read(&self.paths.config)?;
        let text = match &bytes {
            Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            None => toml::to_string(&Config::default()).expect("config serializes"),
        };
        Ok(Draft {
            revision: revision(bytes.as_deref()),
            text,
        })
    }

    /// Writes `bytes` durably. Returns `Ok(true)` when durably committed, `Ok(false)` when
    /// the write is visible on disk but directory sync was uncertain.
    fn write_durable(&self, path: &Path, bytes: &[u8]) -> Result<bool, ApiError> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| failed(format!("{}: {e}", dir.display())))?;
        }
        match self.host.atomic_write(path, bytes) {
            WriteOutcome::Committed => Ok(true),
            WriteOutcome::NotCommitted(e) => Err(failed(format!("not saved: {e}"))),
            WriteOutcome::Uncertain(e) => {
                if read(path)?.as_deref() == Some(bytes) {
                    tracing::warn!("{} saved, but not synced: {e}", path.display());
                    Ok(false)
                } else {
                    Err(failed(format!("not saved: {e}")))
                }
            }
        }
    }

    /// Writes `bytes` durably. An uncertain outcome is resolved by reading back what is
    /// visible: only if it is the new content does the write count.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
        self.write_durable(path, bytes).map(drop)
    }
}

/// An exclusive change: `state.lock` is held until this is dropped.
pub(crate) struct Tx<'a> {
    pub store: &'a Store,
    guard: Box<dyn Guard>,
    /// The run holding the lease, of this or another process.
    pub run: Option<RunInfo>,
}

impl Tx<'_> {
    /// Keeps the lock beyond this transaction, for steps that are not file changes.
    pub fn into_guard(self) -> Box<dyn Guard> {
        self.guard
    }

    /// The run of another process, which this process must not touch.
    pub fn other_run(&self) -> Option<&RunInfo> {
        self.run.as_ref().filter(|r| r.pid != std::process::id())
    }

    /// The current config; a file that does not parse or validate refuses changes.
    pub fn config(&self) -> Result<Config, ApiError> {
        self.store.config().map_err(|e| {
            failed(format!(
                "{e}\nfix the file or apply a corrected draft; nothing was changed"
            ))
        })
    }

    pub fn keys(&self) -> Result<KeyState, ApiError> {
        self.store.keys()
    }

    pub fn save_keys(&self, keys: &KeyState) -> Result<(), ApiError> {
        self.save_keys_durable(keys).map(drop)
    }

    pub fn save_keys_durable(&self, keys: &KeyState) -> Result<bool, ApiError> {
        let text = toml::to_string(keys).expect("key state serializes");
        self.store
            .write_durable(&self.store.paths.keys, text.as_bytes())
    }

    /// Validates `after` as a whole and saves it, unless it changes what another process runs.
    pub fn save(&self, before: &Config, after: &Config) -> Result<(), ApiError> {
        self.store.check(after)?;
        self.commit(before, after)
    }

    /// Saves `last_profile` without touching the active run's lease reservation.
    pub fn save_last_profile(&self, before: &Config, after: &Config) -> Result<(), ApiError> {
        self.store.check(after)?;
        if let Some(run) = self.other_run() {
            guard_run(run, before, after)?;
        }
        if before == after {
            return Ok(());
        }
        let text = toml::to_string(after).expect("config serializes");
        self.store.write(&self.store.paths.config, text.as_bytes())
    }

    /// Reserves resources for any added or changed enabled directions in `after` in `run.json`
    /// before writing `config.toml` under the already-held `state_lock`, rolling back `run.json`
    /// if the write fails.
    fn write_config(
        &self,
        before: Option<&Config>,
        after: &Config,
        bytes: &[u8],
    ) -> Result<(), ApiError> {
        let reserved = {
            let mut guard = self.store.active_lease.lock().expect("active lease");
            if let Some(active) = guard.as_mut() {
                let merged = merge_run_info(&active.last_published, before, after);
                if merged == active.last_published {
                    None
                } else {
                    active.lease.update(&merged).map_err(host_error)?;
                    let previous = std::mem::replace(&mut active.last_published, merged);
                    Some((active.run_id, previous))
                }
            } else {
                None
            }
        };
        let result = self.store.write(&self.store.paths.config, bytes);
        if result.is_err()
            && let Some((run_id, previous)) = reserved
        {
            let mut guard = self.store.active_lease.lock().expect("active lease");
            if let Some(active) = guard.as_mut()
                && active.run_id == run_id
            {
                match active.lease.update(&previous) {
                    Ok(()) => active.last_published = previous,
                    Err(e) => {
                        tracing::warn!("restoring run lease after failed config save: {e}");
                    }
                }
            }
        }
        result
    }

    /// Saves an already validated `after`, unless it changes what another process runs.
    pub fn commit(&self, before: &Config, after: &Config) -> Result<(), ApiError> {
        if let Some(run) = self.other_run() {
            guard_run(run, before, after)?;
        }
        if before == after
            && before.keys.keys().eq(after.keys.keys())
            && before.providers.keys().eq(after.providers.keys())
        {
            return Ok(());
        }
        let text = toml::to_string(after).expect("config serializes");
        self.write_config(Some(before), after, text.as_bytes())
    }

    /// Replaces the config with a draft exported from the current revision.
    pub fn apply(&self, draft: &Draft) -> Result<Config, ApiError> {
        let path = &self.store.paths.config;
        let bytes = read(path)?;
        if revision(bytes.as_deref()) != draft.revision {
            return Err(ApiError::StaleDraft);
        }
        let after: Config = toml::from_str(&draft.text).map_err(|e| {
            ApiError::Invalid(vec![ValidationError {
                path: "draft".into(),
                message: e.to_string(),
            }])
        })?;
        let before = parse(path, bytes.as_deref());
        let mut errors = Vec::new();
        if let Ok(before) = &before {
            // Clearer than the "unknown provider" of each key left behind.
            let orphaned = before
                .providers
                .keys()
                .filter(|id| !after.providers.contains_key(*id))
                .filter_map(|id| check_provider_removal(&after, id).err());
            errors.extend(orphaned);
        }
        if let Err(ApiError::Invalid(general)) = self.store.check(&after) {
            errors.extend(general);
        }
        if !errors.is_empty() {
            return Err(ApiError::Invalid(errors));
        }
        let Ok(before) = before else {
            // Repair: nothing to diff against, so no run elsewhere may be affected.
            if let Some(run) = self.other_run() {
                return Err(ApiError::RunElsewhere(run.clone()));
            }
            let text = toml::to_string(&after).expect("config serializes");
            self.write_config(None, &after, text.as_bytes())?;
            return Ok(after);
        };
        if before.devices != after.devices {
            return Err(failed(
                "devices cannot change through a draft; use the device commands",
            ));
        }
        let keys = self.keys()?;
        for (name, key) in &before.keys {
            let stored = keys
                .binding(&key.provider, name)
                .is_some_and(|b| b.secret_id.is_some());
            if stored && !after.keys.contains_key(name) {
                return Err(failed(format!(
                    "key `{name}` has a stored value; remove it with the key command"
                )));
            }
        }
        self.commit(&before, &after)?;
        Ok(after)
    }
}

/// Unions the currently reserved run resources with the keys, providers, and endpoints of
/// enabled directions in the running profile of `after` that were added or changed relative to
/// `before`.
fn merge_run_info(current: &RunInfo, before: Option<&Config>, after: &Config) -> RunInfo {
    let mut merged = current.clone();
    if let Some(profile_name) = &current.profile
        && let Some(profile) = after.profiles.iter().find(|p| p.name == *profile_name)
    {
        let before_profile =
            before.and_then(|c| c.profiles.iter().find(|p| p.name == *profile_name));
        let enabled: Vec<Direction> = profile
            .directions
            .iter()
            .filter(|d| {
                d.enabled
                    && match (before, before_profile) {
                        (Some(b), Some(bp)) => {
                            let prev = bp.directions.iter().find(|p| p.id == d.id);
                            crate::actor::direction_changed(prev, d, b, after, &[])
                        }
                        _ => true,
                    }
            })
            .cloned()
            .collect();
        for d in &enabled {
            if !merged.keys.contains(&d.key) {
                merged.keys.push(d.key.clone());
            }
            if let Some(key) = after.keys.get(&d.key)
                && !merged.providers.contains(&key.provider)
            {
                merged.providers.push(key.provider.clone());
            }
        }
        for ep in crate::devices::endpoints(after, &enabled) {
            if !merged.endpoints.contains(&ep) {
                merged.endpoints.push(ep);
            }
        }
    }
    for key_name in &current.keys {
        if let Some(key) = after.keys.get(key_name)
            && !merged.providers.contains(&key.provider)
        {
            merged.providers.push(key.provider.clone());
        }
    }
    merged
}

/// Refuses a change to anything `run` uses: its profile, endpoints, keys or providers.
pub(crate) fn guard_run(run: &RunInfo, before: &Config, after: &Config) -> Result<(), ApiError> {
    let profile = |c: &Config| {
        run.profile
            .as_ref()
            .and_then(|p| c.profiles.iter().find(|x| &x.name == p).cloned())
    };
    let changed = profile(before) != profile(after)
        || run
            .keys
            .iter()
            .any(|k| before.keys.get(k) != after.keys.get(k))
        || run
            .providers
            .iter()
            .any(|p| before.providers.get(p) != after.providers.get(p))
        || before.devices.iter().chain(&after.devices).any(|d| {
            d.endpoint_names().iter().any(|n| run.endpoints.contains(n))
                && before.device(&d.id) != after.device(&d.id)
        });
    if changed {
        Err(ApiError::RunElsewhere(run.clone()))
    } else {
        Ok(())
    }
}

/// Endpoints a key may be sent to: the provider's current session and REST endpoints.
pub(crate) fn endpoints(store: &Store, provider: &Provider) -> Option<Vec<String>> {
    let kind = store.kinds.get(&provider.kind)?;
    let endpoints = kind.endpoints(provider);
    Some(
        std::iter::once(endpoints.session)
            .chain(endpoints.rest)
            .collect(),
    )
}

/// Endpoints a key without a binding is approved for: the kind's defaults.
pub(crate) fn default_endpoints(store: &Store, provider: &Provider) -> Option<Vec<String>> {
    let defaults = Provider {
        session_endpoint: None,
        rest_endpoint: None,
        ..provider.clone()
    };
    endpoints(store, &defaults)
}

/// Parsed TOML tree retaining exact byte spans for every value via [`toml::Spanned`].
enum TomlNode {
    Table(Vec<(String, toml::Spanned<TomlNode>)>),
    Array(Vec<toml::Spanned<TomlNode>>),
    Str(String),
    Other,
}

impl<'de> Deserialize<'de> for TomlNode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = TomlNode;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any TOML value")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(TomlNode::Other)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(TomlNode::Other)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(TomlNode::Other)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(TomlNode::Other)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(TomlNode::Str(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(TomlNode::Str(v))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(TomlNode::Other)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<toml::Spanned<TomlNode>>()? {
                    items.push(item);
                }
                Ok(TomlNode::Array(items))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((key, value)) =
                    map.next_entry::<String, toml::Spanned<TomlNode>>()?
                {
                    entries.push((key, value));
                }
                Ok(TomlNode::Table(entries))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

fn str_field<'a>(fields: &'a [(String, toml::Spanned<TomlNode>)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v.get_ref()) {
            (key, TomlNode::Str(s)) if key == name => Some(s.as_str()),
            _ => None,
        })
}

/// Maps logical validation paths (such as `profiles.video.A.playback_speed`) to 1-based TOML line numbers.
fn index_lines(text: &str) -> HashMap<String, usize> {
    let Ok(TomlNode::Table(root)) = toml::from_str::<TomlNode>(text) else {
        return HashMap::new();
    };
    let line_of = |offset: usize| {
        text[..offset.min(text.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1
    };
    let mut lines = HashMap::new();
    for (key, value) in &root {
        lines.insert(key.clone(), line_of(value.span().start));
        match (key.as_str(), value.get_ref()) {
            ("providers" | "keys", TomlNode::Table(entries)) => {
                for (name, entry) in entries {
                    let path = format!("{key}.{name}");
                    lines.insert(path.clone(), line_of(entry.span().start));
                    if let TomlNode::Table(fields) = entry.get_ref() {
                        for (field, val) in fields {
                            lines.insert(format!("{path}.{field}"), line_of(val.span().start));
                        }
                    }
                }
            }
            ("devices", TomlNode::Array(items)) => {
                for item in items {
                    if let TomlNode::Table(fields) = item.get_ref()
                        && let Some(id) = str_field(fields, "id")
                    {
                        let path = format!("devices.{id}");
                        lines.insert(path.clone(), line_of(item.span().start));
                        for (field, val) in fields {
                            lines.insert(format!("{path}.{field}"), line_of(val.span().start));
                        }
                    }
                }
            }
            ("profiles", TomlNode::Array(items)) => {
                for item in items {
                    if let TomlNode::Table(fields) = item.get_ref() {
                        let name = str_field(fields, "name").unwrap_or("");
                        let path = format!("profiles.{name}");
                        lines.insert(path.clone(), line_of(item.span().start));
                        for (field, val) in fields {
                            lines.insert(format!("{path}.{field}"), line_of(val.span().start));
                            if field == "directions"
                                && let TomlNode::Array(dirs) = val.get_ref()
                            {
                                for dir in dirs {
                                    if let TomlNode::Table(dir_fields) = dir.get_ref() {
                                        let id = str_field(dir_fields, "id").unwrap_or("");
                                        let dir_path = format!("{path}.{id}");
                                        lines.insert(dir_path.clone(), line_of(dir.span().start));
                                        for (dfield, dval) in dir_fields {
                                            lines.insert(
                                                format!("{dir_path}.{dfield}"),
                                                line_of(dval.span().start),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    lines
}

/// Looks up `field_path` in `lines`, falling back to the nearest enclosing table or value.
fn lookup_line(lines: &HashMap<String, usize>, mut path: &str) -> Option<usize> {
    loop {
        if let Some(&line) = lines.get(path) {
            return Some(line);
        }
        path = path.rsplit_once('.')?.0;
    }
}
