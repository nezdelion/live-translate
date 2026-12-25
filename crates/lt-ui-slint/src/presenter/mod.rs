//! Keeps what the window and the tray show in step with the engine, and carries out the
//! user's commands. Knows nothing of Slint.

mod jobs;
mod keys;
mod known;
mod model;
mod notices;
mod rows;
mod wizard;

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use lt_engine::api::{
    AddKey, ApiError, Delivery, DeviceList, DirectionState, EventKind, KeyInfo, RunId, StartRequest,
};
use lt_engine::{EngineHandle, Subscription};
use tokio::sync::{mpsc, watch};
use tokio::time::{self, MissedTickBehavior};

pub use jobs::Edit;
use jobs::{Done, Job, Originals, Outcome, Tools};
pub use keys::{KeyCommand, PROVIDER as NEW_KEY_PROVIDER};
use known::Known;
pub use model::*;
use notices::Notices;
pub use notices::Notification;
pub use rows::NewRow;
use wizard::{Action, Answers};
pub use wizard::{Answer, Finish, KeyChoice, Step, Wizard};

use crate::desktop::LoginItem;

/// Clients and links of the devices change without events.
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum Command {
    /// Starts the active profile.
    Start,
    Stop,
    /// Shows a profile, and switches the run to it when there is one.
    Pick(String),
    Edit {
        row: String,
        edit: Edit,
    },
    /// Adds a row to the active profile.
    Add {
        new: NewRow,
        language: String,
    },
    /// The user has seen what came of adding a row.
    AdditionSeen,
    /// The user has seen the problem shown.
    ProblemSeen,
    Remove {
        row: String,
    },
    DeleteProfile(String),
    /// Opens the wizard for `main`.
    SetUp,
    /// Opens the wizard for a new profile.
    SetUpAnother,
    CloseWizard,
    Wizard(Answer),
    Key(KeyCommand),
    LaunchAtLogin(bool),
    StartLastProfile(bool),
    /// The window was shown or hidden.
    Visible(bool),
}

/// What the presenter needs to know of the desktop.
#[derive(Debug, Clone)]
pub struct Desktop {
    pub login: LoginItem,
    pub locale_language: Option<String>,
}

/// A presenter with what comes out of it besides the view.
pub struct Started<F> {
    pub presenter: Presenter,
    pub notifications: mpsc::UnboundedReceiver<Notification>,
    /// To be spawned; ends when the presenter is dropped.
    pub work: F,
}

#[derive(Clone)]
pub struct Presenter {
    commands: mpsc::UnboundedSender<Command>,
    view: watch::Receiver<View>,
}

impl Presenter {
    pub fn start(
        engine: EngineHandle,
        desktop: Desktop,
    ) -> Started<impl Future<Output = ()> + Send + use<>> {
        let (commands, received) = mpsc::unbounded_channel();
        let (notify, notifications) = mpsc::unbounded_channel();
        let (sender, view) = watch::channel(View::default());
        let manual_setup = !engine.features().virtual_devices;
        let worker = Worker {
            events: engine.subscribe(),
            tools: Tools {
                engine: engine.clone(),
                login: desktop.login,
            },
            engine,
            commands: received,
            view: sender,
            notify,
            notices: Notices::default(),
            known: Known::new(desktop.locale_language, manual_setup),
            visible: false,
            wizard: None,
            wizard_key: None,
            key_work: FuturesUnordered::new(),
            queue: VecDeque::from([Job::Open]),
            job: None,
            preparing: false,
            started: None,
            devices: Reader::new(|engine| async move { engine.devices().await }.boxed()),
            keys: Reader::new(|engine| async move { engine.keys().await }.boxed()),
        };
        Started {
            presenter: Self { commands, view },
            notifications,
            work: worker.run(),
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn view(&self) -> watch::Receiver<View> {
        self.view.clone()
    }
}

/// Waits for the future in `slot`, if any, and empties it. Loses nothing when cancelled.
async fn finish<T>(slot: &mut Option<BoxFuture<'static, T>>) -> T {
    let Some(future) = slot else {
        return std::future::pending().await;
    };
    let value = future.await;
    *slot = None;
    value
}

/// Repeats one read of the engine, one request at a time.
struct Reader<T> {
    read: fn(EngineHandle) -> BoxFuture<'static, T>,
    running: Option<BoxFuture<'static, T>>,
    /// Asked for during a read, which may have missed the reason.
    again: bool,
}

impl<T> Reader<T> {
    fn new(read: fn(EngineHandle) -> BoxFuture<'static, T>) -> Self {
        Self {
            read,
            running: None,
            again: false,
        }
    }

    fn request(&mut self, engine: &EngineHandle) {
        if self.running.is_some() {
            self.again = true;
        } else {
            self.running = Some((self.read)(engine.clone()));
        }
    }

    async fn next(&mut self, engine: &EngineHandle) -> T {
        let value = finish(&mut self.running).await;
        if std::mem::take(&mut self.again) {
            self.request(engine);
        }
        value
    }
}

/// What came of a command for a key.
enum KeyDone {
    Result(KeyResult),
    /// With the warnings of the engine, for example that the secret stays.
    Removed(Vec<String>),
}

struct Worker {
    engine: EngineHandle,
    tools: Tools,
    events: Subscription,
    commands: mpsc::UnboundedReceiver<Command>,
    view: watch::Sender<View>,
    notify: mpsc::UnboundedSender<Notification>,
    notices: Notices,
    known: Known,
    visible: bool,
    wizard: Option<Answers>,
    /// The key the wizard looks for or checks; closing the wizard drops it.
    wizard_key: Option<BoxFuture<'static, Option<(String, KeyCheck)>>>,
    /// Commands for keys, by key name.
    key_work: FuturesUnordered<BoxFuture<'static, (String, KeyDone)>>,
    queue: VecDeque<Job>,
    job: Option<BoxFuture<'static, Done>>,
    /// `job` gets a profile ready to start, and the start was not cancelled.
    preparing: bool,
    /// The answer to the last start; dropping it before the engine got the start cancels it.
    started: Option<BoxFuture<'static, Result<RunId, ApiError>>>,
    devices: Reader<Result<DeviceList, ApiError>>,
    keys: Reader<Result<Vec<KeyInfo>, ApiError>>,
}

impl Worker {
    async fn run(mut self) {
        let mut poll = time::interval(POLL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.keys.request(&self.engine);
        self.devices.request(&self.engine);
        self.read_status().await;
        loop {
            self.next_job();
            self.publish();
            let polls = self.visible || self.known.run.is_some();
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(command) => self.command(command).await,
                    None => return,
                },
                delivery = self.events.recv() => match delivery {
                    Some(delivery) => {
                        if self.deliver(delivery) {
                            self.read_status().await;
                        }
                    }
                    None => return,
                },
                done = finish(&mut self.job) => self.done(done),
                result = finish(&mut self.started) => {
                    self.known.start_error = result.err();
                    // A refusal by another process's run: see it end.
                    self.devices.request(&self.engine);
                    self.read_status().await;
                }
                devices = self.devices.next(&self.engine) => self.known.set_devices(devices),
                keys = self.keys.next(&self.engine) => self.known.set_keys(keys),
                found = finish(&mut self.wizard_key) => {
                    self.keys.request(&self.engine);
                    if let Some(wizard) = &mut self.wizard {
                        wizard.key = match found {
                            Some((name, check)) => KeyChoice::Key { name, check },
                            None => KeyChoice::None,
                        };
                    }
                }
                Some((name, result)) = self.key_work.next(), if !self.key_work.is_empty() => {
                    self.keys.request(&self.engine);
                    match result {
                        KeyDone::Result(result) => {
                            self.known.key_results.insert(name, result);
                        }
                        KeyDone::Removed(warnings) => {
                            self.known.key_results.remove(&name);
                            if !warnings.is_empty() {
                                let left = ApiError::Failed(warnings.join("; "));
                                self.known.leftover = Some(left);
                            }
                        }
                    }
                }
                _ = poll.tick(), if polls => {
                    if self.devices.running.is_none() {
                        self.devices.request(&self.engine);
                    }
                    // The user is doing it in the terminal.
                    if self.known.waits_for_setup() && self.job.is_none() {
                        self.queue.push_back(Job::Reload);
                    }
                }
            }
        }
    }

    /// Reads the status until no event delivered meanwhile asks for it again, so that states
    /// and their reasons agree.
    async fn read_status(&mut self) {
        let mut stale = true;
        while std::mem::take(&mut stale) {
            self.known.set_status(self.engine.status().await);
            while let Some(Some(delivery)) = self.events.recv().now_or_never() {
                stale |= self.deliver(delivery);
            }
        }
    }

    /// Returns whether the status has to be read again.
    fn deliver(&mut self, delivery: Delivery) -> bool {
        let Delivery::Event(event) = delivery else {
            self.known.lagged();
            self.devices.request(&self.engine);
            return true;
        };
        let (mut devices, mut status) = (false, true);
        match &event.kind {
            EventKind::State {
                state: DirectionState::Error,
                ..
            } => self.keys.request(&self.engine),
            EventKind::RunEnded(_) => devices = true,
            EventKind::Passthrough { .. }
            | EventKind::Transcript { .. }
            | EventKind::TurnEnd { .. }
            | EventKind::Warning { .. } => status = false,
            _ => {}
        }
        if self.known.event(event) || devices {
            self.devices.request(&self.engine);
        }
        status
    }

    fn publish(&mut self) {
        self.known.starting = self.preparing
            || self.started.is_some()
            || self.queue.iter().any(|j| matches!(j, Job::Start { .. }));
        let mut view = self.known.view();
        let audio_lost = self.known.audio_error.is_some() && self.known.devices.is_some();
        let start_error = self.known.start_error.as_ref();
        let hidden = !self.visible;
        for notification in self.notices.after(&view, audio_lost, start_error, hidden) {
            let _ = self.notify.send(notification);
        }
        view.wizard = self.wizard.as_ref().map(|w| w.view(&self.known));
        self.view.send_if_modified(|shown| {
            let changed = *shown != view;
            if changed {
                *shown = view;
            }
            changed
        });
    }

    // ------------------------------------------------------------ commands

    async fn command(&mut self, command: Command) {
        match command {
            Command::Start => {
                let active = self.known.active().map(str::to_owned);
                self.start(active);
            }
            Command::Stop => self.stop().await,
            Command::Pick(profile) => self.pick(profile),
            Command::Edit { row, edit } => {
                if let Some(profile) = self.known.active().map(str::to_owned) {
                    self.known.saving.insert(row.clone());
                    self.queue.push_back(Job::Edit { profile, row, edit });
                }
            }
            Command::Add { new, language } => {
                if let Some(profile) = self.known.active().map(str::to_owned) {
                    self.known.addition = Addition::Saving;
                    self.queue.push_back(Job::Add {
                        profile,
                        new,
                        language,
                    });
                }
            }
            Command::AdditionSeen => {
                if self.known.addition != Addition::Saving {
                    self.known.addition = Addition::None;
                }
            }
            Command::ProblemSeen => self.known.problem_seen(),
            Command::Remove { row } => {
                if let Some(profile) = self.known.active().map(str::to_owned) {
                    self.known.saving.insert(row.clone());
                    self.queue.push_back(Job::Remove { profile, row });
                }
            }
            Command::DeleteProfile(profile) => {
                if self.known.runs() && self.known.active() == Some(&profile) {
                    self.stop().await;
                }
                self.known.settings.deleting = Some(profile.clone());
                self.known.settings.not_deleted = None;
                self.queue.push_back(Job::DeleteProfile(profile));
            }
            Command::SetUp => self.open_wizard(false),
            Command::SetUpAnother => self.open_wizard(true),
            Command::CloseWizard => {
                if self.wizard.as_ref().is_some_and(|w| !w.saving()) {
                    self.close_wizard();
                }
            }
            Command::Wizard(answer) => {
                let wizard = self.wizard.as_mut();
                if let Some(action) = wizard.and_then(|w| w.answer(answer, &self.known)) {
                    self.act(action).await;
                }
            }
            Command::Key(command) => self.key_command(command),
            Command::LaunchAtLogin(on) => self.queue.push_back(Job::LaunchAtLogin(on)),
            Command::StartLastProfile(on) => self.queue.push_back(Job::StartLastProfile(on)),
            Command::Visible(visible) => {
                self.visible = visible;
                if visible {
                    self.queue.push_back(Job::Reload);
                    self.keys.request(&self.engine);
                    self.devices.request(&self.engine);
                }
            }
        }
    }

    async fn stop(&mut self) {
        self.cancel_start();
        self.engine.stop().await;
        // A start stopped early ends without an event.
        self.read_status().await;
    }

    fn pick(&mut self, profile: String) {
        if self.known.active() == Some(&profile) {
            return;
        }
        self.show_profile(profile.clone());
        if self.known.runs() {
            self.start(Some(profile));
        }
    }

    fn show_profile(&mut self, profile: String) {
        self.known.picked = Some(profile);
        // Rows of both profiles may share ids.
        self.known.saving.clear();
        self.known.refused.clear();
        self.known.original_problems.clear();
        self.known.start_error = None;
    }

    /// The latest start wins.
    fn start(&mut self, profile: Option<String>) {
        self.cancel_start();
        self.known.start_error = None;
        self.known.starting = true;
        self.queue.push_back(Job::Start { profile });
    }

    /// A change of the original that has begun is finished all the same: the next start waits
    /// for it.
    fn cancel_start(&mut self) {
        self.queue.retain(|job| !matches!(job, Job::Start { .. }));
        self.preparing = false;
        self.started = None;
        self.known.starting = false;
    }

    // ------------------------------------------------------------ wizard and keys

    fn open_wizard(&mut self, names_profile: bool) {
        if self.known.manual_setup {
            return;
        }
        if self.wizard.as_ref().is_none_or(|w| !w.saving()) {
            self.wizard = Some(Answers::new(names_profile));
            let engine = self.engine.clone();
            self.wizard_key = Some(async move { keys::find(&engine).await }.boxed());
        }
    }

    fn close_wizard(&mut self) {
        self.wizard = None;
        self.wizard_key = None;
    }

    async fn act(&mut self, action: Action) {
        let engine = self.engine.clone();
        match action {
            Action::CheckKey(name) => {
                let check = async move { Some((name.clone(), keys::check(&engine, &name).await)) };
                self.wizard_key = Some(check.boxed());
            }
            Action::PasteKey {
                tier,
                value,
                rejected,
            } => {
                let paste = async move {
                    Some(keys::paste(&engine, tier, value, rejected.as_deref()).await)
                };
                self.wizard_key = Some(paste.boxed());
            }
            Action::ApproveKey(name) => {
                let approve =
                    async move { Some((name.clone(), keys::approve(&engine, &name).await)) };
                self.wizard_key = Some(approve.boxed());
            }
            Action::SearchDevices => {
                self.known.searching = true;
                self.devices.request(&self.engine);
            }
            Action::SetUp(setup) => {
                // All profiles share the LT devices, which the setup changes.
                self.stop().await;
                self.queue.push_back(Job::SetUp(setup));
            }
            Action::Start(profile) => {
                self.close_wizard();
                self.show_profile(profile.clone());
                self.start(Some(profile));
            }
        }
    }

    fn key_command(&mut self, command: KeyCommand) {
        if self.known.key_results.get(command.key()) == Some(&KeyResult::Working) {
            return;
        }
        let engine = self.engine.clone();
        let (name, work) = match command {
            KeyCommand::Add { name, tier, value } => {
                let request = keys::new_key(name.clone(), tier, value);
                (name, store(engine, request))
            }
            KeyCommand::Replace { name, value } => {
                let Some(key) = self.known.key(&name) else {
                    return;
                };
                let request = keys::replacement(key, value);
                (name, store(engine, request))
            }
            KeyCommand::Check(name) => {
                let key = name.clone();
                let check = async move { checked(keys::check(&engine, &key).await) };
                (name, check.boxed())
            }
            KeyCommand::Approve(name) => {
                let key = name.clone();
                let approve = async move { checked(keys::approve(&engine, &key).await) };
                (name, approve.boxed())
            }
            KeyCommand::Remove(name) => {
                let users = self.known.key_users(&name);
                if !users.is_empty() {
                    self.known.key_results.insert(name, KeyResult::InUse(users));
                    return;
                }
                let key = name.clone();
                let remove = async move {
                    match engine.remove_key(&key).await {
                        Ok(warnings) => KeyDone::Removed(warnings),
                        Err(e) => KeyDone::Result(KeyResult::Refused(e)),
                    }
                };
                (name, remove.boxed())
            }
        };
        self.known
            .key_results
            .insert(name.clone(), KeyResult::Working);
        self.key_work
            .push(work.map(|result| (name, result)).boxed());
    }

    // ------------------------------------------------------------ jobs

    fn next_job(&mut self) {
        if self.job.is_none()
            && let Some(job) = self.queue.pop_front()
        {
            self.preparing = matches!(job, Job::Start { .. });
            self.job = Some(job.run(self.tools.clone()).boxed());
        }
    }

    fn done(&mut self, done: Done) {
        let starts = std::mem::take(&mut self.preparing);
        let waited = self.known.waits_for_setup();
        self.known.loaded = true;
        match done.catalog {
            Ok(catalog) => {
                self.known.catalog = catalog;
                self.known.config_error = None;
            }
            Err(e) => self.known.config_error = Some(e),
        }
        self.outcome(done.outcome, starts);
        // Clients, links and volumes follow the change.
        self.devices.request(&self.engine);
        if waited && !self.known.waits_for_setup() {
            self.keys.request(&self.engine);
        }
    }

    fn outcome(&mut self, outcome: Outcome, starts: bool) {
        match outcome {
            Outcome::Opened {
                restored,
                needs_setup,
            } => {
                self.known.restore_error = restored.err();
                if needs_setup {
                    self.open_wizard(false);
                } else if self.known.catalog.auto_start && !self.known.waits_for_setup() {
                    self.start(self.known.active().map(str::to_owned));
                }
            }
            Outcome::Reloaded => {}
            Outcome::Edited {
                profile,
                row,
                refused,
                originals,
            } => {
                if self.shows(&profile) {
                    self.saved(row, refused);
                    self.originals(originals);
                }
            }
            Outcome::Added { profile, result } => {
                self.known.addition = match result {
                    Ok((device, originals)) => {
                        if self.shows(&profile) {
                            self.originals(originals);
                        }
                        Addition::Added(device)
                    }
                    Err(e) => Addition::Refused(e),
                };
            }
            Outcome::Removed {
                profile,
                row,
                result,
            } => match result {
                Ok(device) => {
                    self.known.leftover = device.err();
                    if self.shows(&profile) {
                        self.known.forget(&row);
                    }
                }
                Err(e) if self.shows(&profile) => self.saved(row, Some(e)),
                Err(_) => {}
            },
            Outcome::Deleted { profile, result } => {
                self.known.settings.deleting = None;
                match result {
                    Ok(devices) => {
                        self.known.leftover = devices.err();
                        if self.known.catalog.profiles.is_empty() {
                            self.open_wizard(false);
                        }
                    }
                    Err(e) => self.known.settings.not_deleted = Some((profile, e)),
                }
            }
            Outcome::Ready { profile, originals } => {
                if let Some(profile) = &profile
                    && self.shows(profile)
                {
                    self.originals(originals);
                }
                if starts {
                    self.known.picked.clone_from(&profile);
                    let request = profile.map_or(StartRequest::Last, StartRequest::Profile);
                    let engine = self.engine.clone();
                    self.started = Some(async move { engine.start(request).await }.boxed());
                }
            }
            Outcome::SetUp { profile, result } => {
                if result.is_ok() {
                    self.show_profile(profile);
                }
                if let Some(wizard) = &mut self.wizard {
                    wizard.set_up(result);
                }
            }
            Outcome::Configured(result) => self.known.settings.refused = result.err(),
        }
    }

    fn shows(&self, profile: &str) -> bool {
        self.known.active() == Some(profile)
    }

    /// Row `row` was saved, or `refused`.
    fn saved(&mut self, row: String, refused: Option<ApiError>) {
        let more = |job: &Job| matches!(job, Job::Edit { row: next, .. } if *next == row);
        if !self.queue.iter().any(more) {
            self.known.saving.remove(&row);
        }
        match refused {
            Some(e) => self.known.refused.insert(row, e),
            None => self.known.refused.remove(&row),
        };
    }

    fn originals(&mut self, originals: Originals) {
        for (row, problem) in originals {
            match problem {
                Some(problem) => self.known.original_problems.insert(row, problem),
                None => self.known.original_problems.remove(&row),
            };
        }
    }
}

fn checked(check: KeyCheck) -> KeyDone {
    KeyDone::Result(KeyResult::Checked(check))
}

fn store(engine: EngineHandle, request: AddKey) -> BoxFuture<'static, KeyDone> {
    async move { checked(keys::store(&engine, request).await) }.boxed()
}

#[cfg(test)]
mod tests;
