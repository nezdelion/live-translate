//! Command-line frontend `lt`, built only on the engine API.

mod edit;
mod run;
mod setup;
mod show;
mod terminal;

use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use lt_engine::api::{AddKey, ApiError};
use lt_engine::config::{Device, DeviceKind, Direction, Profile, Tier, mic_play_sink};
use lt_engine::{EngineHandle, MANUAL_SETUP};

pub use terminal::Terminal;

/// Exit codes.
pub const OK: u8 = 0;
pub const FAILED: u8 = 1;
pub const USAGE: u8 = 2;
pub const RUN_ELSEWHERE: u8 = 3;

/// Everything the CLI does with the user, so tests can stand in for a terminal.
pub trait Console: Send {
    /// One or more lines on stdout.
    fn out(&mut self, text: &str);
    /// One or more lines on stderr.
    fn err(&mut self, text: &str);
    /// A secret from a hidden prompt on a terminal, else one line of stdin.
    fn secret(&mut self, prompt: &str) -> io::Result<String>;
    /// One line from stdin after printing `prompt`; returns `UnexpectedEof` at end of input.
    fn line(&mut self, prompt: &str) -> io::Result<String>;
    /// Whether stdin is an interactive terminal.
    fn interactive(&self) -> bool;
    /// A yes/no answer.
    fn ask(&mut self, question: &str) -> io::Result<bool>;
    /// Opens `path` in the user's editor and waits until it closes.
    fn edit(&mut self, path: &Path) -> io::Result<()>;
    /// Resolves on Ctrl+C.
    fn interrupted(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

#[derive(Parser)]
#[command(
    name = "lt",
    version,
    about = "Live speech translation between virtual audio devices"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Guided setup of devices, key and profile `main`.
    Setup,
    /// Virtual sinks and microphones.
    #[command(subcommand)]
    Devices(DevicesCommand),
    /// Translation providers (edit them with `lt config edit`).
    #[command(subcommand)]
    Providers(ProvidersCommand),
    /// Named API keys; values go to the system secret store, never on the command line.
    #[command(subcommand)]
    Keys(KeysCommand),
    /// Saved translation profiles (create one with `add` and `add-direction` or, where virtual
    /// devices are supported, with `lt setup`).
    #[command(subcommand)]
    Profiles(ProfilesCommand),
    /// The config file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Runs a profile (default: the last one) or one ad-hoc direction until Ctrl+C.
    Run(RunArgs),
}

#[derive(Subcommand)]
enum DevicesCommand {
    /// Configured devices, their presence, and the audio endpoints of the system.
    List,
    /// Creates a virtual speaker: a sink applications can play into.
    AddSpeaker(AddDevice),
    /// Creates a virtual microphone applications can record from.
    AddMic(AddDevice),
    /// Keeps a device across audio server restarts, or not.
    Persist { id: String, state: OnOff },
    /// Routes original audio of a virtual device to a sink or from a source by name, or turns it off.
    Passthrough {
        id: String,
        /// Target sink or source name (waits if absent), or `off` to disable passthrough.
        target: String,
        /// Original volume while translating, as a percent of amplitude (0-100).
        #[arg(long)]
        volume: Option<f64>,
    },
    /// Removes a device (or an orphaned endpoint left by an earlier run).
    Remove {
        id: String,
        /// Succeed without changes when no such device exists.
        #[arg(long)]
        if_exists: bool,
    },
    /// Rewrites the persistence file from the config and lists orphaned endpoints.
    Reconcile,
}

#[derive(Args)]
struct AddDevice {
    id: String,
    /// Name shown in applications (default: the id).
    #[arg(long)]
    description: Option<String>,
    /// Recreate it when the audio server restarts.
    #[arg(long)]
    persist: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
enum ProvidersCommand {
    /// Providers with endpoints, model, prices and availability.
    List,
    /// One provider with its capabilities and target languages.
    Show { id: String },
    /// Preset voices of a provider for a target language.
    Voices {
        id: String,
        language: String,
        /// Key to ask with (default: the provider's first usable key).
        #[arg(long)]
        key: Option<String>,
    },
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Keys, where their values come from, and approval.
    List,
    /// Adds a key; the value is read from a hidden prompt or stdin.
    Add {
        name: String,
        #[arg(long, required_unless_present = "replace")]
        tier: Option<TierArg>,
        #[arg(long, default_value = "gemini")]
        provider: String,
        /// Environment variable used when the secret store has no value.
        #[arg(long)]
        env: Option<String>,
        /// Replaces the stored value of an existing key.
        #[arg(long)]
        replace: bool,
    },
    /// Sets the fallback environment variable of a key, or clears it with --none.
    SetEnv {
        name: String,
        #[arg(required_unless_present = "none", conflicts_with = "none")]
        var: Option<String>,
        #[arg(long)]
        none: bool,
    },
    /// Allows a key to be sent to its provider's current endpoints after they changed.
    Approve { name: String },
    Remove {
        name: String,
        /// Succeed without changes when no such key exists.
        #[arg(long)]
        if_exists: bool,
    },
    /// Verifies one key (or every key when omitted) with its provider (nothing is billed).
    Check { name: Option<String> },
}

#[derive(Clone, Copy, ValueEnum)]
enum TierArg {
    Paid,
    Free,
}

#[derive(Subcommand)]
enum ProfilesCommand {
    List,
    Show {
        name: String,
    },
    /// Creates an empty profile.
    Add {
        name: String,
    },
    /// Appends a direction to a profile.
    AddDirection {
        profile: String,
        id: String,
        /// Endpoint to translate from.
        #[arg(long)]
        input: String,
        /// Target language (default: your language from `lt config language`).
        #[arg(long)]
        language: Option<String>,
        /// Key to use.
        #[arg(long)]
        key: String,
        /// Endpoint to play into (default: the default output).
        #[arg(long)]
        output: Option<String>,
    },
    /// Changes fields of one direction in a profile.
    Set(SetDirectionArgs),
    /// Removes one direction from a profile.
    RemoveDirection {
        profile: String,
        id: String,
    },
    Rename {
        old: String,
        new: String,
    },
    Enable {
        profile: String,
        id: String,
    },
    Disable {
        profile: String,
        id: String,
    },
    Delete {
        name: String,
        /// Succeed without changes when no such profile exists.
        #[arg(long)]
        if_exists: bool,
    },
}

#[derive(Args)]
#[command(group(
    ArgGroup::new("fields")
        .required(true)
        .multiple(true)
        .args(["input", "language", "key", "output"])
))]
struct SetDirectionArgs {
    profile: String,
    id: String,
    #[arg(long)]
    input: Option<String>,
    #[arg(long)]
    language: Option<String>,
    #[arg(long)]
    key: Option<String>,
    #[arg(long)]
    output: Option<String>,
}

impl SetDirectionArgs {
    fn apply(self, dir: &mut Direction) {
        if let Some(input) = self.input {
            dir.input = input;
        }
        if let Some(language) = self.language {
            dir.target_language = language;
        }
        if let Some(key) = self.key {
            dir.key = key;
        }
        if let Some(output) = self.output {
            dir.output = Some(output);
        }
    }
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Edits a copy of the config in $EDITOR and applies it when the editor closes.
    Edit,
    /// Shows or sets your own language (default target for new listening directions).
    Language {
        /// Language code to set (omit to show the current value).
        code: Option<String>,
    },
}

#[derive(Args)]
struct RunArgs {
    /// Profile to run (default: the last one run).
    #[arg(conflicts_with = "input")]
    profile: Option<String>,
    /// Ad-hoc: endpoint to translate from.
    #[arg(long, requires = "key")]
    input: Option<String>,
    /// Ad-hoc: target language (default: your language from `lt config language`).
    #[arg(long, requires = "input")]
    language: Option<String>,
    /// Ad-hoc: key to use.
    #[arg(long, requires = "input")]
    key: Option<String>,
    /// Ad-hoc: endpoint to play into (default: the default output).
    #[arg(long, requires = "input")]
    output: Option<String>,
    #[arg(long, requires = "input")]
    voice: Option<String>,
    #[arg(long, requires = "input")]
    speed: Option<f64>,
    /// Ad-hoc: also speak speech that is already in the target language.
    #[arg(long, requires = "input")]
    echo: bool,
}

/// Prints `error` and returns its exit code.
fn fail(console: &mut dyn Console, error: &ApiError) -> u8 {
    console.err(&format!("error: {error}"));
    match error {
        ApiError::RunElsewhere(_) => RUN_ELSEWHERE,
        _ => FAILED,
    }
}

/// What to do without a profile.
fn no_profiles(engine: &EngineHandle) -> String {
    if engine.features().virtual_devices {
        "no profiles yet; create one with `lt setup`".into()
    } else {
        format!("no profiles yet; create one with\n{}", manual_setup())
    }
}

/// The commands to use instead of `lt setup`, one per line.
fn manual_setup() -> String {
    MANUAL_SETUP.map(|c| format!("  {c}")).join("\n")
}

/// Prints the outcome of a command that returns nothing.
fn done(console: &mut dyn Console, result: Result<(), ApiError>) -> u8 {
    match result {
        Ok(()) => OK,
        Err(e) => fail(console, &e),
    }
}

fn removed(
    console: &mut dyn Console,
    result: Result<Vec<String>, ApiError>,
    if_exists: bool,
) -> u8 {
    match result {
        Err(ApiError::NotFound(msg)) if if_exists => {
            console.out(&format!("{msg}; nothing to remove"));
            OK
        }
        other => warnings(console, other),
    }
}

fn warnings(console: &mut dyn Console, result: Result<Vec<String>, ApiError>) -> u8 {
    match result {
        Ok(list) => {
            for warning in list {
                console.err(&format!("warning: {warning}"));
            }
            OK
        }
        Err(e) => fail(console, &e),
    }
}

/// Runs `lt` with `args` (including the program name). The engine is built only for
/// commands that need it, so `--help` works anywhere.
pub async fn run(
    args: Vec<String>,
    engine: impl FnOnce() -> Result<EngineHandle, String>,
    console: &mut dyn Console,
) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let text = e.render().to_string();
            return if e.use_stderr() {
                console.err(text.trim_end());
                USAGE
            } else {
                console.out(text.trim_end());
                OK
            };
        }
    };
    let engine = match engine() {
        Ok(engine) => engine,
        Err(e) => {
            console.err(&format!("error: {e}"));
            return FAILED;
        }
    };
    match cli.command {
        Command::Setup => setup::run(&engine, console, false).await,
        Command::Devices(command) => devices(&engine, console, command).await,
        Command::Providers(command) => providers(&engine, console, command).await,
        Command::Keys(command) => keys(&engine, console, command).await,
        Command::Profiles(command) => profiles(&engine, console, command).await,
        Command::Config(command) => config(&engine, console, command).await,
        Command::Run(args) => run::run(&engine, console, args).await,
    }
}

async fn devices(engine: &EngineHandle, console: &mut dyn Console, command: DevicesCommand) -> u8 {
    let add = |args: AddDevice, kind| Device {
        description: args.description.unwrap_or_else(|| args.id.clone()),
        id: args.id,
        kind,
        persist: args.persist,
        passthrough: None,
        original_volume: None,
    };
    match command {
        DevicesCommand::List => match engine.devices().await {
            Ok(list) => {
                console.out(&show::devices(&list, engine.features().virtual_devices));
                OK
            }
            Err(e) => fail(console, &e),
        },
        DevicesCommand::AddSpeaker(args) => done(
            console,
            engine.add_device(add(args, DeviceKind::Speaker)).await,
        ),
        DevicesCommand::AddMic(args) => {
            done(console, engine.add_device(add(args, DeviceKind::Mic)).await)
        }
        DevicesCommand::Persist { id, state } => done(
            console,
            engine.persist_device(&id, matches!(state, OnOff::On)).await,
        ),
        DevicesCommand::Passthrough { id, target, volume } => {
            if target == "off" {
                if volume.is_some() {
                    console.err("error: `--volume` cannot be used with `off`");
                    return USAGE;
                }
                done(console, engine.remove_passthrough(&id).await)
            } else {
                let linear = match volume {
                    Some(pct) if !pct.is_finite() || !(0.0..=100.0).contains(&pct) => {
                        console.err("error: `--volume` must be between 0 and 100");
                        return USAGE;
                    }
                    Some(pct) => Some(pct / 100.0),
                    None => None,
                };
                warnings(
                    console,
                    engine.set_passthrough(&id, Some(target), linear).await,
                )
            }
        }
        DevicesCommand::Remove { id, if_exists } => removed(
            console,
            engine.remove_device(&id).await.map(|()| Vec::new()),
            if_exists,
        ),
        DevicesCommand::Reconcile => match engine.reconcile_devices().await {
            Ok(list) => {
                console.out("persistence file updated");
                if !list.orphans.is_empty() {
                    console.out(&show::orphans(&list.orphans));
                }
                OK
            }
            Err(e) => fail(console, &e),
        },
    }
}

async fn providers(
    engine: &EngineHandle,
    console: &mut dyn Console,
    command: ProvidersCommand,
) -> u8 {
    match command {
        ProvidersCommand::List => match engine.providers().await {
            Ok(list) => {
                for info in &list {
                    console.out(&show::provider(info));
                }
                OK
            }
            Err(e) => fail(console, &e),
        },
        ProvidersCommand::Show { id } => {
            let list = match engine.providers().await {
                Ok(list) => list,
                Err(e) => return fail(console, &e),
            };
            let Some(info) = list.iter().find(|p| p.id == id) else {
                return fail(
                    console,
                    &ApiError::Failed(format!("unknown provider `{id}`")),
                );
            };
            console.out(&show::provider(info));
            if let Ok(details) = &info.details {
                console.out(&show::capabilities(&details.capabilities));
            }
            OK
        }
        ProvidersCommand::Voices { id, language, key } => {
            match engine.voices(&id, &language, key.as_deref()).await {
                Ok(voices) => {
                    console.out(&show::voices(&voices));
                    OK
                }
                Err(e) => fail(console, &e),
            }
        }
    }
}

async fn keys(engine: &EngineHandle, console: &mut dyn Console, command: KeysCommand) -> u8 {
    match command {
        KeysCommand::List => match engine.keys().await {
            Ok(list) => {
                console.out(&show::keys(&list));
                for key in &list {
                    if let Some(warning) = &key.warning {
                        console.err(&format!("warning: key `{}`: {warning}", key.name));
                    }
                }
                OK
            }
            Err(e) => fail(console, &e),
        },
        KeysCommand::Add {
            name,
            tier,
            provider,
            env,
            replace,
        } => {
            // Fail before asking for a secret that would be refused anyway.
            if !replace
                && let Ok(list) = engine.keys().await
                && list.iter().any(|key| key.name == name)
            {
                console.err(&format!(
                    "error: key `{name}` already exists; \
                     use --replace to change its value or `lt keys remove {name}` first"
                ));
                return FAILED;
            }
            let prompt = match &env {
                Some(var) if !replace => format!(
                    "Paste the API key for `{name}` (input is hidden), \
                     or press Enter to read it from ${var}: "
                ),
                _ => format!("Paste the API key for `{name}` (input is hidden): "),
            };
            let value = match console.secret(&prompt) {
                Ok(value) => value.trim().to_owned(),
                Err(e) => {
                    console.err(&format!("error: reading the key value: {e}"));
                    return FAILED;
                }
            };
            if value.is_empty() && (replace || env.is_none()) {
                console.err("error: no API key pasted");
                return FAILED;
            }
            let request = AddKey {
                name,
                provider,
                tier: match tier {
                    Some(TierArg::Free) => Tier::Free,
                    // A replace keeps the key's tier.
                    Some(TierArg::Paid) | None => Tier::Paid,
                },
                env_var: env,
                value: (!value.is_empty()).then(|| lt_engine::Credential::new(value)),
                replace,
            };
            warnings(console, engine.add_key(request).await)
        }
        KeysCommand::SetEnv { name, var, .. } => {
            warnings(console, engine.set_key_env(&name, var).await)
        }
        KeysCommand::Approve { name } => warnings(console, engine.approve_key(&name).await),
        KeysCommand::Remove { name, if_exists } => {
            removed(console, engine.remove_key(&name).await, if_exists)
        }
        KeysCommand::Check { name } => {
            let report = match name {
                Some(name) => engine.check_key(&name).await,
                None => engine.check_keys().await,
            };
            match report {
                Ok(report) => {
                    console.out(&show::checks(&report.checks));
                    for warning in &report.warnings {
                        console.err(&format!("warning: {warning}"));
                    }
                    if report.checks.iter().all(|c| c.result.is_ok()) {
                        OK
                    } else {
                        FAILED
                    }
                }
                Err(e) => fail(console, &e),
            }
        }
    }
}

async fn config(engine: &EngineHandle, console: &mut dyn Console, command: ConfigCommand) -> u8 {
    match command {
        ConfigCommand::Edit => edit::edit(engine, console).await,
        ConfigCommand::Language { code: None } => match engine.settings().await {
            Ok(settings) => {
                match settings.language {
                    Some(language) => console.out(&language),
                    None => {
                        console.out("no language set; set one with `lt config language <code>`");
                    }
                }
                OK
            }
            Err(e) => fail(console, &e),
        },
        ConfigCommand::Language { code: Some(code) } => {
            let mut settings = match engine.settings().await {
                Ok(settings) => settings,
                Err(e) => return fail(console, &e),
            };
            settings.language = Some(code);
            done(console, engine.set_settings(settings).await)
        }
    }
}

pub(crate) async fn resolve_language(
    engine: &EngineHandle,
    language: Option<String>,
    output: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(language) = language {
        return Ok(language);
    }
    if let Some(output) = output {
        let list = engine.devices().await?;
        let is_mic = list.devices.iter().any(|d| {
            d.device.kind == DeviceKind::Mic
                && (d.device.id == output || mic_play_sink(&d.device.id) == output)
        });
        if is_mic {
            return Err(ApiError::Failed(format!(
                "`{output}` is a virtual microphone; pass `--language` with the other side's language"
            )));
        }
    }
    engine.settings().await?.language.ok_or_else(|| {
        ApiError::Failed(
            "no language set; pass `--language` or run `lt config language <code>`".into(),
        )
    })
}

async fn load_profile(engine: &EngineHandle, name: &str) -> Result<Profile, ApiError> {
    engine
        .profiles()
        .await?
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| ApiError::NotFound(format!("no profile `{name}`")))
}

async fn edit_profile(
    engine: &EngineHandle,
    console: &mut dyn Console,
    name: &str,
    change: impl FnOnce(&mut Profile) -> Result<(), ApiError>,
) -> u8 {
    let mut profile = match load_profile(engine, name).await {
        Ok(p) => p,
        Err(e) => return fail(console, &e),
    };
    if let Err(e) = change(&mut profile) {
        return fail(console, &e);
    }
    done(console, engine.update_profile(profile).await)
}

fn direction_not_found(profile: &str, id: &str) -> ApiError {
    ApiError::NotFound(format!("no direction `{id}` in profile `{profile}`"))
}

async fn profiles(
    engine: &EngineHandle,
    console: &mut dyn Console,
    command: ProfilesCommand,
) -> u8 {
    match command {
        ProfilesCommand::List => match engine.profiles().await {
            Ok(list) if list.is_empty() => {
                console.out(&no_profiles(engine));
                OK
            }
            Ok(list) => {
                for profile in &list {
                    console.out(&show::profile_line(profile));
                }
                OK
            }
            Err(e) => fail(console, &e),
        },
        ProfilesCommand::Show { name } => match load_profile(engine, &name).await {
            Ok(profile) => {
                console.out(&show::profile(&profile));
                OK
            }
            Err(e) => fail(console, &e),
        },
        ProfilesCommand::Add { name } => done(
            console,
            engine
                .create_profile(Profile {
                    name,
                    directions: Vec::new(),
                })
                .await,
        ),
        ProfilesCommand::AddDirection {
            profile,
            id,
            input,
            language,
            key,
            output,
        } => {
            let language = match resolve_language(engine, language, output.as_deref()).await {
                Ok(language) => language,
                Err(e) => return fail(console, &e),
            };
            edit_profile(engine, console, &profile, |p| {
                let mut dir = Direction::new(&id, &input, &language, &key);
                dir.output = output;
                p.directions.push(dir);
                Ok(())
            })
            .await
        }
        ProfilesCommand::Set(args) => {
            let profile = args.profile.clone();
            edit_profile(engine, console, &profile, |p| {
                let dir = p
                    .directions
                    .iter_mut()
                    .find(|d| d.id == args.id)
                    .ok_or_else(|| direction_not_found(&profile, &args.id))?;
                args.apply(dir);
                Ok(())
            })
            .await
        }
        ProfilesCommand::RemoveDirection { profile, id } => {
            edit_profile(engine, console, &profile, |p| {
                let pos = p
                    .directions
                    .iter()
                    .position(|d| d.id == id)
                    .ok_or_else(|| direction_not_found(&profile, &id))?;
                p.directions.remove(pos);
                Ok(())
            })
            .await
        }
        ProfilesCommand::Rename { old, new } => {
            done(console, engine.rename_profile(&old, &new).await)
        }
        ProfilesCommand::Enable { profile, id } => done(
            console,
            engine.set_direction_enabled(&profile, &id, true).await,
        ),
        ProfilesCommand::Disable { profile, id } => done(
            console,
            engine.set_direction_enabled(&profile, &id, false).await,
        ),
        ProfilesCommand::Delete { name, if_exists } => removed(
            console,
            engine.delete_profile(&name).await.map(|()| Vec::new()),
            if_exists,
        ),
    }
}

#[cfg(test)]
mod tests;
