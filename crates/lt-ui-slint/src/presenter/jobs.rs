//! Work that changes the config, the devices or the run. The presenter does one job at a time,
//! in the user's order; each reads the config again when it is done.

use lt_engine::EngineHandle;
use lt_engine::api::{
    ApiError, DeviceList, DeviceStatus, ProviderInfo, SETUP_LISTEN_DEVICE, SETUP_SPEAK_DEVICE,
    Setup,
};
use lt_engine::config::{DeviceKind, Direction, Profile};

use super::model::{LtDevice, OriginalProblem};
use super::rows::{self, NewRow};
use super::wizard::Finish;
use crate::desktop::LoginItem;

/// A change of one row.
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Enabled(bool),
    Language(String),
    Key(String),
    /// `None`: the system output.
    Output(Option<String>),
    Microphone(String),
    OriginalVolume(f64),
    PlayOriginal(bool),
}

/// The parts of the config the window shows.
#[derive(Debug, Clone, Default)]
pub(super) struct Catalog {
    pub profiles: Vec<Profile>,
    pub last_profile: Option<String>,
    pub providers: Vec<ProviderInfo>,
    pub auto_start: bool,
    pub language: Option<String>,
    pub launch_at_login: bool,
}

impl Catalog {
    async fn read(tools: &Tools) -> Result<Self, ApiError> {
        let (profiles, last_profile) = tools.engine.profiles_and_last().await?;
        let settings = tools.engine.settings().await?;
        Ok(Self {
            profiles,
            last_profile,
            providers: tools.engine.providers().await?,
            auto_start: settings.auto_start,
            language: settings.language,
            launch_at_login: tools.login_item(LoginItem::enabled).await?,
        })
    }

    pub fn has(&self, name: &str) -> bool {
        self.profile(name).is_some()
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// The profile to show: `picked`, else the last one, else the first.
    pub fn active(&self, picked: Option<&str>) -> Option<&Profile> {
        picked
            .and_then(|name| self.profile(name))
            .or_else(|| self.profile(self.last_profile.as_deref()?))
            .or_else(|| self.profiles.first())
    }
}

/// What the jobs work with.
#[derive(Clone)]
pub(super) struct Tools {
    pub engine: EngineHandle,
    pub login: LoginItem,
}

impl Tools {
    /// Works with the login item off the runtime.
    async fn login_item<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LoginItem) -> T + Send + 'static,
    ) -> Result<T, ApiError> {
        let login = self.login.clone();
        tokio::task::spawn_blocking(move || work(&login))
            .await
            .map_err(|e| ApiError::Failed(e.to_string()))
    }
}

pub(super) enum Job {
    /// Gets everything ready at start, before any profile runs.
    Open,
    Reload,
    Edit {
        profile: String,
        row: String,
        edit: Edit,
    },
    Add {
        profile: String,
        new: NewRow,
        language: String,
    },
    Remove {
        profile: String,
        row: String,
    },
    DeleteProfile(String),
    /// Gets `profile` (`None`: the active one) ready to start.
    Start {
        profile: Option<String>,
    },
    SetUp(Setup),
    LaunchAtLogin(bool),
    StartLastProfile(bool),
}

pub(super) struct Done {
    pub catalog: Result<Catalog, ApiError>,
    pub outcome: Outcome,
}

/// Rows whose original was moved, or why it was not.
pub(super) type Originals = Vec<(String, Option<OriginalProblem>)>;

pub(super) enum Outcome {
    Opened {
        restored: Result<(), ApiError>,
        needs_setup: bool,
    },
    Reloaded,
    Edited {
        profile: String,
        row: String,
        refused: Option<ApiError>,
        originals: Originals,
    },
    Added {
        profile: String,
        result: Result<(LtDevice, Originals), ApiError>,
    },
    /// Unless the removal was refused, tells whether the LT device went too.
    Removed {
        profile: String,
        row: String,
        result: Result<Result<(), ApiError>, ApiError>,
    },
    Deleted {
        profile: String,
        result: Result<Result<(), ApiError>, ApiError>,
    },
    /// `profile` can start.
    Ready {
        profile: Option<String>,
        originals: Originals,
    },
    SetUp {
        profile: String,
        result: Result<Finish, ApiError>,
    },
    Configured(Result<(), ApiError>),
}

impl Job {
    pub async fn run(self, tools: Tools) -> Done {
        let engine = &tools.engine;
        let outcome = match self {
            Self::Open => Outcome::Opened {
                restored: engine.restore_passthrough().await,
                // A config that cannot be read is told by the catalog.
                needs_setup: engine.needs_setup().await.unwrap_or(false),
            },
            Self::Reload => Outcome::Reloaded,
            Self::Edit { profile, row, edit } => {
                let result = apply(engine, &profile, &row, edit).await;
                let (refused, originals) = match result {
                    Ok(Some(original)) => (None, vec![(row.clone(), original.err())]),
                    Ok(None) => (None, Vec::new()),
                    Err(e) => (Some(e), Vec::new()),
                };
                Outcome::Edited {
                    profile,
                    row,
                    refused,
                    originals,
                }
            }
            Self::Add {
                profile,
                new,
                language,
            } => Outcome::Added {
                result: rows::add(engine, &profile, new, language).await,
                profile,
            },
            Self::Remove { profile, row } => Outcome::Removed {
                result: rows::remove(engine, &profile, &row).await,
                profile,
                row,
            },
            Self::DeleteProfile(profile) => Outcome::Deleted {
                result: rows::delete_profile(engine, &profile).await,
                profile,
            },
            Self::Start { profile } => return prepare(&tools, profile.as_deref()).await,
            Self::SetUp(setup) => Outcome::SetUp {
                profile: setup.profile.clone(),
                result: set_up(engine, setup).await,
            },
            Self::LaunchAtLogin(on) => Outcome::Configured(launch_at_login(&tools, on).await),
            Self::StartLastProfile(on) => Outcome::Configured(auto_start(engine, on).await),
        };
        Done {
            catalog: Catalog::read(&tools).await,
            outcome,
        }
    }
}

/// Stops the run and moves the originals of `profile` (`None`: the active one).
async fn prepare(tools: &Tools, profile: Option<&str>) -> Done {
    let engine = &tools.engine;
    // First, so that the original does not move away under a run of another profile.
    engine.stop().await;
    let catalog = Catalog::read(tools).await;
    let active = catalog.as_ref().ok().and_then(|c| c.active(profile));
    let mut originals = Vec::new();
    // Without a row to run the start will be refused.
    if let Some(active) = active
        && active.directions.iter().any(|d| d.enabled)
    {
        let devices = engine.devices().await;
        for d in &active.directions {
            let moved = match &devices {
                // Refused too.
                Ok(list) if list.other_run.is_some() => Ok(()),
                Ok(list) => move_original(engine, list, d).await,
                Err(e) => Err(OriginalProblem::Failed(e.clone())),
            };
            originals.push((d.id.clone(), moved.err()));
        }
    }
    let profile = active.map(|p| p.name.clone());
    Done {
        catalog,
        outcome: Outcome::Ready { profile, originals },
    }
}

async fn set_up(engine: &EngineHandle, setup: Setup) -> Result<Finish, ApiError> {
    let speech = setup.speech.is_some();
    let warnings = engine.set_up(setup).await?;
    let list = engine.devices().await;
    let description = |id: &str| {
        let devices = list.as_ref().map(|l| l.devices.as_slice());
        let mut devices = devices.unwrap_or_default().iter();
        let found = devices.find(|s| s.device.id == id);
        found.map_or(id, |s| &s.device.description).to_owned()
    };
    Ok(Finish {
        speaker: description(SETUP_LISTEN_DEVICE),
        microphone: speech.then(|| description(SETUP_SPEAK_DEVICE)),
        warnings,
    })
}

async fn launch_at_login(tools: &Tools, on: bool) -> Result<(), ApiError> {
    let set = move |login: &LoginItem| login.set(&std::env::current_exe()?, on);
    let written = tools.login_item(set).await?;
    written.map_err(|e| ApiError::Failed(e.to_string()))
}

async fn auto_start(engine: &EngineHandle, on: bool) -> Result<(), ApiError> {
    let mut settings = engine.settings().await?;
    settings.auto_start = on;
    engine.set_settings(settings).await
}

/// The LT device `d` works through: the speaker it captures, else the microphone it plays into.
pub(super) fn lt_device<'l>(list: &'l DeviceList, d: &Direction) -> Option<&'l DeviceStatus> {
    let find = |id: &str, kind| {
        list.devices
            .iter()
            .find(|s| s.device.id == id && s.device.kind == kind)
    };
    find(&d.input, DeviceKind::Speaker).or_else(|| find(d.output.as_deref()?, DeviceKind::Mic))
}

pub(super) fn is_lt(list: &DeviceList, name: &str) -> bool {
    list.devices
        .iter()
        .any(|s| s.device.endpoint_names().iter().any(|n| n == name))
}

/// The real device behind `d`, which works through the LT device `lt`.
fn real_device<'a>(list: &'a DeviceList, lt: &DeviceStatus, d: &'a Direction) -> Option<&'a str> {
    match lt.device.kind {
        DeviceKind::Mic => Some(d.input.as_str()),
        DeviceKind::Speaker => d.output.as_deref().or(list.default_sink.as_deref()),
    }
    .filter(|name| !is_lt(list, name))
}

/// Points the passthrough of the row's LT device, if it is on, to the row's real device.
pub(super) async fn move_original(
    engine: &EngineHandle,
    list: &DeviceList,
    d: &Direction,
) -> Result<(), OriginalProblem> {
    let Some(lt) = lt_device(list, d) else {
        return Ok(());
    };
    let Some(passthrough) = &lt.passthrough else {
        return Ok(());
    };
    match real_device(list, lt, d) {
        Some(real) if passthrough.target == real => Ok(()),
        // The warnings compare with the route the run is just leaving.
        Some(real) => engine
            .set_passthrough(&lt.device.id, Some(real.to_owned()), None)
            .await
            .map(drop)
            .map_err(OriginalProblem::Failed),
        // Translated into another LT device: there is nothing real to follow.
        None if d.output.is_some() => Ok(()),
        None => Err(OriginalProblem::NoDevice),
    }
}

/// Saves `edit`; for one that concerns the place of the original also tells how moving it went.
async fn apply(
    engine: &EngineHandle,
    profile: &str,
    row: &str,
    edit: Edit,
) -> Result<Option<Result<(), OriginalProblem>>, ApiError> {
    if let Edit::Enabled(enabled) = edit {
        engine.set_direction_enabled(profile, row, enabled).await?;
        return Ok(None);
    }
    let missing = || ApiError::NotFound(format!("no direction `{row}` in profile `{profile}`"));
    let mut saved = rows::profile(engine, profile).await?;
    let d = saved
        .directions
        .iter_mut()
        .find(|d| d.id == row)
        .ok_or_else(missing)?;
    let moves = matches!(edit, Edit::Output(_) | Edit::Microphone(_));
    match edit {
        Edit::Enabled(_) => unreachable!("handled above"),
        Edit::Language(language) => d.target_language = language,
        Edit::Key(key) => d.key = key,
        Edit::Output(output) => d.output = output,
        Edit::Microphone(microphone) => d.input = microphone,
        Edit::OriginalVolume(_) | Edit::PlayOriginal(_) => {
            let list = engine.devices().await?;
            let lt = lt_device(&list, d).ok_or_else(missing)?;
            if edit == Edit::PlayOriginal(false) {
                engine.remove_passthrough(&lt.device.id).await?;
                return Ok(Some(Ok(())));
            }
            let (target, volume) = match edit {
                Edit::OriginalVolume(volume) => (None, Some(volume)),
                _ => match real_device(&list, lt, d) {
                    Some(real) => (Some(real.to_owned()), None),
                    None => return Ok(Some(Err(OriginalProblem::NoDevice))),
                },
            };
            let turned_on = target.is_some();
            engine
                .set_passthrough(&lt.device.id, target, volume)
                .await?;
            return Ok(turned_on.then_some(Ok(())));
        }
    }
    let d = d.clone();
    engine.update_profile(saved).await?;
    if !moves {
        return Ok(None);
    }
    Ok(Some(match engine.devices().await {
        Ok(list) => move_original(engine, &list, &d).await,
        Err(e) => Err(OriginalProblem::Failed(e)),
    }))
}
