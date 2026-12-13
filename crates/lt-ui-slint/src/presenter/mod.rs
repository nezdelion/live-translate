//! Toolkit-neutral presenter: engine events and status to view state, form input to engine
//! commands. No Slint types here.

pub mod devices;
pub mod errors;
pub mod events;
pub mod keys;
pub mod notify;
pub mod profile_form;
pub mod provider_draft;
pub mod providers;
pub mod reducer;
pub mod run_control;
pub mod transcripts;
pub mod tray_state;
pub mod window;
pub mod writes;

#[cfg(test)]
mod tests;

/// A list a page loaded from the engine: its failure shows instead of an empty list.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Load<T> {
    #[default]
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn from_result<E: std::fmt::Display>(result: Result<T, E>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(e) => Self::Failed(e.to_string()),
        }
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }
}

/// Trimmed text; `None` when empty.
pub fn optional(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Pages of the settings window, in navigation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Run,
    Profiles,
    Devices,
    Providers,
    Keys,
    General,
    About,
}

impl Page {
    pub const ALL: [Page; 7] = [
        Page::Run,
        Page::Profiles,
        Page::Devices,
        Page::Providers,
        Page::Keys,
        Page::General,
        Page::About,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&p| p == self).expect("listed")
    }

    pub fn name(self) -> &'static str {
        match self {
            Page::Run => "run",
            Page::Profiles => "profiles",
            Page::Devices => "devices",
            Page::Providers => "providers",
            Page::Keys => "keys",
            Page::General => "general",
            Page::About => "about",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }
}

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lt_engine::EngineHandle;
use lt_engine::api::{ApiError, Draft, RunEnd, RunId};
use lt_engine::config::{Profile, Provider};
use tokio::sync::{mpsc, watch};

use events::{Output, Snapshots};
use reducer::Input;
use run_control::RunControl;
use writes::WriteQueue;

/// The running presenter: reducer and dispatcher tasks, write queue and snapshot requests.
#[derive(Clone)]
pub struct Core {
    pub engine: EngineHandle,
    pub control: RunControl,
    pub writes: WriteQueue,
    snapshots: Snapshots,
    inbox: mpsc::UnboundedSender<Input>,
    run_names: Arc<Mutex<BTreeMap<RunId, Option<String>>>>,
    ended_up_to: Arc<AtomicU64>,
    stopped_ends: Arc<Mutex<Vec<RunEnd>>>,
    next_save_id: Arc<AtomicU64>,
    resolved_saves: Arc<Mutex<VecDeque<u64>>>,
    pending_restart: Arc<Mutex<Option<(String, u64)>>>,
}

impl Core {
    /// Subscribes to engine events, then starts the tasks on the current runtime; `out`
    /// receives what the reducer publishes.
    pub fn start(engine: EngineHandle, out: impl FnMut(Output) + Send + 'static) -> Self {
        let events = engine.subscribe();
        let (inbox, rx) = mpsc::unbounded_channel();
        let (running, watched) = watch::channel(None);
        let snapshots = Snapshots::new(engine.clone(), inbox.clone());
        let run_names = Arc::new(Mutex::new(BTreeMap::new()));
        let ended_up_to = Arc::new(AtomicU64::new(0));
        let stopped_ends = Arc::new(Mutex::new(Vec::new()));
        let resolved_saves = Arc::new(Mutex::new(VecDeque::new()));
        let pending_restart = Arc::new(Mutex::new(None));
        tokio::spawn(events::run(
            events,
            rx,
            snapshots.clone(),
            running,
            events::Shared {
                run_names: run_names.clone(),
                ended_up_to: ended_up_to.clone(),
                stopped_ends: stopped_ends.clone(),
                resolved_saves: resolved_saves.clone(),
                pending_restart: pending_restart.clone(),
            },
            out,
        ));
        Self {
            control: RunControl::spawn_with(
                engine.clone(),
                watched,
                inbox.clone(),
                stopped_ends.clone(),
                run_names.clone(),
                ended_up_to.clone(),
                pending_restart.clone(),
            ),
            writes: WriteQueue::spawn(),
            snapshots,
            inbox,
            engine,
            run_names,
            ended_up_to,
            stopped_ends,
            next_save_id: Arc::new(AtomicU64::new(1)),
            resolved_saves,
            pending_restart,
        }
    }

    /// Pops the save id associated with the next `Effect::Saved` delivered to the app.
    pub fn pop_resolved_save(&self) -> Option<u64> {
        self.resolved_saves
            .lock()
            .expect("resolved saves")
            .pop_front()
    }

    /// Records a fallback profile name for `run_id` if none has been recorded yet.
    pub fn remember_run_name(&self, run_id: RunId, profile: Option<String>) {
        let mut names = self.run_names.lock().expect("run names");
        if run_id <= self.ended_up_to.load(Ordering::SeqCst) {
            return;
        }
        names.entry(run_id).or_insert(profile);
    }

    /// Profile name recorded at `RunStarted` for `run_id`, falling back to `fallback` if unknown.
    pub fn run_name_or(&self, run_id: RunId, fallback: Option<String>) -> Option<String> {
        self.run_names
            .lock()
            .expect("run names")
            .get(&run_id)
            .cloned()
            .unwrap_or(fallback)
    }

    /// Drops buffered Stop results and run names for a run whose final usage is already logged.
    pub fn prune_logged(&self, run_id: RunId) {
        self.stopped_ends
            .lock()
            .expect("stopped ends")
            .retain(|e| e.run_id != run_id);
        let mut names = self.run_names.lock().expect("run names");
        self.ended_up_to.fetch_max(run_id, Ordering::SeqCst);
        names.remove(&run_id);
    }

    /// Drains any `RunEnd` returned directly by `engine.stop()`.
    pub fn take_stopped_ends(&self) -> Vec<RunEnd> {
        std::mem::take(&mut *self.stopped_ends.lock().expect("stopped ends"))
    }

    /// The settings window opened: a retained run error is cleared.
    pub fn settings_opened(&self) {
        let _ = self.inbox.send(Input::SettingsOpened);
    }

    /// Queues a config write; after it succeeded the run state is read again (renames and
    /// prices change it without events). `done` receives the result.
    pub fn write<T: Send + 'static, E: Send + 'static>(
        &self,
        op: impl Future<Output = Result<T, E>> + Send + 'static,
        done: impl FnOnce(Result<T, E>) + Send + 'static,
    ) {
        let snapshots = self.snapshots.clone();
        self.writes.push(async move {
            let result = op.await;
            if result.is_ok() {
                snapshots.request();
            }
            done(result);
        });
    }
}

/// Why a profile save was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum SaveError {
    Api(ApiError),
    /// Part of a multi-step save (e.g. updating fields before renaming) was written;
    /// `saved` is now on disk and `error` is why the remaining step was refused.
    Partial {
        saved: Box<Profile>,
        error: ApiError,
    },
    /// Rename succeeded, updating fields failed, and reverting the rename also failed.
    /// `saved` is the actual profile currently on disk under `name` if it could be re-read.
    RenamedNotUpdated(Box<RenamedNotUpdated>),
    /// Another process changed the profile after the form loaded it.
    ChangedElsewhere,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenamedNotUpdated {
    pub name: String,
    pub saved: Option<Profile>,
    pub error: ApiError,
    pub rollback_error: ApiError,
}

impl Core {
    /// Creates `profile` (`loaded` is `None`) or saves it over `loaded`, updating fields
    /// before renaming so a rejected edit never renames the profile. Refused when the
    /// profile changed elsewhere since it was loaded, unless `overwrite`. A running
    /// profile's restart result arrives as `Effect::Saved`.
    pub fn save_profile(
        &self,
        loaded: Option<Profile>,
        profile: Profile,
        overwrite: bool,
        done: impl FnOnce(Result<(), SaveError>) + Send + 'static,
    ) -> u64 {
        let save_id = self.next_save_id.fetch_add(1, Ordering::SeqCst);
        let (engine, control, inbox, snapshots, pending_restart) = (
            self.engine.clone(),
            self.control.clone(),
            self.inbox.clone(),
            self.snapshots.clone(),
            self.pending_restart.clone(),
        );
        self.write(
            async move {
                let Some(loaded) = loaded else {
                    return engine.create_profile(profile).await.map_err(SaveError::Api);
                };
                save_existing_profile(
                    engine,
                    control,
                    inbox,
                    snapshots,
                    pending_restart,
                    save_id,
                    loaded,
                    profile,
                    overwrite,
                )
                .await
            },
            done,
        );
        save_id
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn save_existing_profile(
    engine: EngineHandle,
    control: RunControl,
    inbox: mpsc::UnboundedSender<Input>,
    snapshots: Snapshots,
    pending_restart: Arc<Mutex<Option<(String, u64)>>>,
    save_id: u64,
    loaded: Profile,
    profile: Profile,
    overwrite: bool,
) -> Result<(), SaveError> {
    let current = engine.profiles().await.map_err(SaveError::Api)?;
    if !overwrite && !current.contains(&loaded) {
        return Err(SaveError::ChangedElsewhere);
    }
    let on_disk = current.iter().find(|p| p.name == loaded.name);
    let restart = match on_disk {
        Some(disk) => disk.directions != profile.directions,
        None => true,
    };
    let rename = loaded.name != profile.name;
    let initial_gen = control.generation().await;
    let running_this = engine
        .status()
        .await
        .run
        .is_some_and(|r| r.profile.as_deref() == Some(loaded.name.as_str()));
    let had_pending_restart = if running_this {
        None
    } else {
        pending_restart
            .lock()
            .expect("pending restart")
            .as_ref()
            .filter(|(name, _)| name == &loaded.name)
            .map(|(_, generation)| *generation)
    };
    let _ = inbox.send(Input::SaveBegin {
        id: save_id,
        profile: loaded.name.clone(),
        renamed: rename.then(|| profile.name.clone()),
        restart: restart || had_pending_restart.is_some(),
    });
    let mut partial_saved: Option<Profile> = None;
    let mut rollback_failure: Option<(Option<Profile>, ApiError)> = None;
    let mut result = Ok(());
    if running_this && rename && restart {
        // Rename first so update_profile's queued restart targets the new name.
        result = engine.rename_profile(&loaded.name, &profile.name).await;
        if result.is_ok() {
            let marked = match initial_gen {
                Some(g) => control.mark_pending_restart(g, profile.name.clone()).await,
                None => false,
            };
            result = engine.update_profile(profile.clone()).await;
            if result.is_err() {
                if marked && let Some(g) = initial_gen {
                    clear_pending_restart(&pending_restart, &profile.name, g);
                }
                if let Err(rollback_error) =
                    engine.rename_profile(&profile.name, &loaded.name).await
                {
                    let actual = engine
                        .profiles()
                        .await
                        .ok()
                        .and_then(|list| list.into_iter().find(|p| p.name == profile.name));
                    rollback_failure = Some((actual, rollback_error));
                }
            }
        }
    } else {
        let mut updated = false;
        if restart {
            let marked = if running_this && let Some(g) = initial_gen {
                control.mark_pending_restart(g, loaded.name.clone()).await
            } else {
                false
            };
            let mut edited = profile.clone();
            edited.name.clone_from(&loaded.name);
            result = engine.update_profile(edited).await;
            updated = result.is_ok();
            if !updated
                && marked
                && let Some(g) = initial_gen
            {
                clear_pending_restart(&pending_restart, &loaded.name, g);
            }
        }
        if result.is_ok() && rename {
            let cancelled_gen = if let Some(expected_gen) = had_pending_restart {
                // Cancel the queued restart under the old name before renaming,
                // only if run control has not moved to a newer Stop/Start/Close.
                control.cancel_restart(expected_gen).await
            } else {
                None
            };
            result = engine.rename_profile(&loaded.name, &profile.name).await;
            if let Some(expected_gen) = cancelled_gen {
                let target = if result.is_ok() {
                    profile.name.clone()
                } else {
                    loaded.name.clone()
                };
                if !control.restart_if(expected_gen, target).await {
                    clear_pending_restart(&pending_restart, &loaded.name, expected_gen);
                }
            }
            if result.is_err() && updated {
                let mut saved = profile.clone();
                saved.name.clone_from(&loaded.name);
                partial_saved = Some(saved);
            }
        }
    }
    let _ = inbox.send(Input::SaveReturned(
        result.is_ok() || partial_saved.is_some(),
    ));
    if let Err(error) = result {
        if let Some((actual, rollback_error)) = rollback_failure {
            snapshots.request();
            return Err(SaveError::RenamedNotUpdated(Box::new(RenamedNotUpdated {
                name: profile.name,
                saved: actual,
                error,
                rollback_error,
            })));
        }
        if let Some(saved) = partial_saved {
            snapshots.request();
            return Err(SaveError::Partial {
                saved: Box::new(saved),
                error,
            });
        }
        return Err(SaveError::Api(error));
    }
    Ok(())
}

fn clear_pending_restart(
    pending_restart: &Mutex<Option<(String, u64)>>,
    expected_name: &str,
    expected_gen: u64,
) {
    let mut guard = pending_restart.lock().expect("pending restart");
    if guard
        .as_ref()
        .is_some_and(|(name, generation)| name == expected_name && *generation == expected_gen)
    {
        *guard = None;
    }
}

impl Core {
    /// Saves provider `id` (renamed from `old`) through `draft`, the config draft the page
    /// loaded. When its endpoints change and the running profile uses it, the run is stopped
    /// first; the user starts it again. Returns whether the endpoints changed.
    pub fn save_provider(
        &self,
        draft: Draft,
        old: Option<String>,
        id: String,
        provider: Provider,
        done: impl FnOnce(Result<bool, ApiError>) + Send + 'static,
    ) {
        let (engine, control) = (self.engine.clone(), self.control.clone());
        self.write(
            async move {
                let text = provider_draft::put(&draft.text, old.as_deref(), &id, &provider)
                    .map_err(ApiError::Failed)?;
                let valid = providers::validate_provider(&id, &provider).is_empty();
                let current_rev = engine.export_draft().await.ok().map(|d| d.revision);
                let before = engine.providers().await?;
                let previous = before
                    .iter()
                    .find(|p| Some(&p.id) == old.as_ref())
                    .map(|p| &p.provider);
                let moved = previous.is_none_or(|p| providers::endpoints_change(p, &provider));
                if valid
                    && moved
                    && let Some(old) = &old
                    && uses_provider(&engine, old).await?
                {
                    if control.is_closed() {
                        return Err(ApiError::Failed("the app is shutting down".into()));
                    }
                    if current_rev.as_deref() == Some(draft.revision.as_str())
                        && !control.stop_and_wait().await
                    {
                        return Err(ApiError::Failed("the app is shutting down".into()));
                    }
                }
                engine
                    .apply_draft(Draft {
                        revision: draft.revision,
                        text,
                    })
                    .await?;
                Ok(moved)
            },
            done,
        );
    }

    /// Deletes provider `id` through `draft`; refused while keys use it.
    pub fn delete_provider(
        &self,
        draft: Draft,
        id: String,
        done: impl FnOnce(Result<(), ApiError>) + Send + 'static,
    ) {
        let engine = self.engine.clone();
        self.write(
            async move {
                let text = provider_draft::remove(&draft.text, &id).map_err(ApiError::Failed)?;
                engine
                    .apply_draft(Draft {
                        revision: draft.revision,
                        text,
                    })
                    .await
            },
            done,
        );
    }

    /// Approves the key of `shown` if key, provider and endpoints are still as shown;
    /// otherwise returns what to show instead (or why there is nothing to approve).
    pub fn approve(
        &self,
        shown: keys::Approval,
        done: impl FnOnce(Result<Vec<String>, ApproveError>) + Send + 'static,
    ) {
        let engine = self.engine.clone();
        self.write(
            async move {
                let (keys, providers) = (engine.keys().await, engine.providers().await);
                let (keys, providers) = (
                    keys.map_err(ApproveError::Api)?,
                    providers.map_err(ApproveError::Api)?,
                );
                keys::recheck(&shown, &keys, &providers)?;
                engine
                    .approve_key(&shown.key)
                    .await
                    .map_err(ApproveError::Api)
            },
            done,
        );
    }
}

/// Why a key was not approved.
#[derive(Debug, Clone, PartialEq)]
pub enum ApproveError {
    Api(ApiError),
    /// The key, its provider or the endpoints changed: the approval to show instead.
    Changed(keys::Approval),
    /// The key is gone or its provider is unavailable.
    Unavailable(String),
}

/// Whether the profile running in this engine uses provider `id`.
async fn uses_provider(engine: &EngineHandle, id: &str) -> Result<bool, ApiError> {
    let Some(run) = engine.status().await.run else {
        return Ok(false);
    };
    let keys = engine.keys().await?;
    Ok(run.directions.iter().any(|d| {
        keys.iter()
            .any(|k| k.name == d.usage.key && k.provider == id)
    }))
}

impl Core {
    /// Auto-start: once at app start, after subscribing, starts the last profile when the
    /// setting is on. Without a last profile it stays stopped silently.
    pub async fn auto_start(&self) {
        if self.engine.settings().await.is_ok_and(|s| s.auto_start) {
            self.control.start(
                lt_engine::api::StartRequest::Last,
                run_control::Source::AutoStart,
            );
        }
    }
}
