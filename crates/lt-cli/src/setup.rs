//! Guided `lt setup`: questions, engine setup, instructions and optional start.

use std::io;

use lt_engine::api::{
    AddKey, KeyInfo, KeyProblem, SETUP_LISTEN_DEVICE, SETUP_LISTEN_DIRECTION, SETUP_PROFILE,
    SETUP_SPEAK_DEVICE, SETUP_SPEAK_DIRECTION, Setup, Speech, StartRequest,
};
use lt_engine::config::{Profile, Tier};
use lt_engine::ports::{Endpoint, EndpointKind};
use lt_engine::provider::{ProviderError, ProviderErrorKind, TargetLanguages};
use lt_engine::{Credential, EngineHandle};

use crate::{Console, FAILED, OK, fail};

struct ChosenKey {
    name: String,
    provider: String,
}

fn read_line(console: &mut dyn Console, prompt: &str) -> Result<String, ()> {
    console.line(prompt).map_err(|e| {
        console.err(&format!("error: {e}"));
    })
}

fn ask_yes_no(console: &mut dyn Console, question: &str, default: bool) -> Result<bool, ()> {
    let hint = if default { "Y/n" } else { "y/N" };
    let prompt = format!("{question} [{hint}]: ");
    loop {
        let raw = read_line(console, &prompt)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => console.err("Please enter y or n."),
        }
    }
}

fn ask_tier(console: &mut dyn Console) -> Result<Tier, ()> {
    loop {
        let raw = read_line(console, "Key tier (free/paid) [free]: ")?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "free" | "f" => return Ok(Tier::Free),
            "paid" | "p" => return Ok(Tier::Paid),
            _ => console.err("Please enter free or paid."),
        }
    }
}

fn locale_language() -> Option<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(raw) = std::env::var(var) else {
            continue;
        };
        let code = raw
            .split(['.', '@', '_', '-'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !code.is_empty() && code != "c" && code != "posix" {
            return Some(code);
        }
    }
    None
}

fn ask_language(
    console: &mut dyn Console,
    label: &str,
    default: Option<&str>,
    supported: &TargetLanguages,
) -> Result<String, ()> {
    let prompt = match default {
        Some(code) => format!("{label} [{code}]: "),
        None => format!("{label}: "),
    };
    loop {
        let raw = read_line(console, &prompt)?;
        let trimmed = raw.trim();
        let code = if trimmed.is_empty() {
            if let Some(code) = default {
                code.to_owned()
            } else {
                console.err("Please enter a language code.");
                continue;
            }
        } else {
            trimmed.to_owned()
        };
        if supported.supports(&code) {
            return Ok(code);
        }
        // Longer input is not a code and may be a key pasted at the wrong question.
        let what = if code.len() <= 8 {
            format!("language `{code}`")
        } else {
            "this language".to_owned()
        };
        console.err(&format!(
            "{what} is not supported; enter a code such as `en` or `de`"
        ));
    }
}

fn pick_endpoint<'a>(
    console: &mut dyn Console,
    label: &str,
    candidates: &'a [&'a Endpoint],
    current: Option<&str>,
) -> Result<&'a Endpoint, ()> {
    let default = candidates
        .iter()
        .position(|ep| current == Some(ep.name.as_str()))
        .map_or(1, |i| i + 1);
    for (i, ep) in candidates.iter().enumerate() {
        console.out(&format!("  {}. {}", i + 1, ep.description));
    }
    let prompt = format!("{label} [{default}]: ");
    loop {
        let raw = read_line(console, &prompt)?;
        let trimmed = raw.trim();
        let idx = if trimmed.is_empty() {
            default
        } else if let Ok(n) = trimmed.parse::<usize>()
            && (1..=candidates.len()).contains(&n)
        {
            n
        } else {
            console.err(&format!(
                "Please enter a number from 1 to {}.",
                candidates.len()
            ));
            continue;
        };
        return Ok(candidates[idx - 1]);
    }
}

/// Only these say that the key itself is wrong; other failures leave it undecided.
fn rejected(e: &ProviderError) -> bool {
    matches!(
        e.kind,
        ProviderErrorKind::InvalidKey | ProviderErrorKind::PermissionDenied
    )
}

/// The first stored key, `preferred` before the others, that the provider does not reject.
async fn find_working_key(
    engine: &EngineHandle,
    console: &mut dyn Console,
    keys: &[KeyInfo],
    preferred: Option<&str>,
) -> Option<ChosenKey> {
    let mut stored: Vec<&KeyInfo> = keys
        .iter()
        .filter(|k| matches!(k.value, Ok(Some(_))) && k.approved)
        .collect();
    stored.sort_by_key(|k| preferred != Some(k.name.as_str()));
    for key in stored {
        let Ok(report) = engine.check_key(&key.name).await else {
            continue;
        };
        match report.checks.first().map(|c| &c.result) {
            Some(Ok(())) => console.out(&format!("Using key `{}` (works).", key.name)),
            Some(Err(KeyProblem::Provider(e))) if !rejected(e) => console.err(&format!(
                "warning: key `{}` was not checked ({e}); using it",
                key.name
            )),
            _ => continue,
        }
        for warning in report.warnings {
            console.err(&format!("warning: {warning}"));
        }
        return Some(ChosenKey {
            name: key.name.clone(),
            provider: key.provider.clone(),
        });
    }
    None
}

async fn choose_key(
    engine: &EngineHandle,
    console: &mut dyn Console,
    keys: &[KeyInfo],
    preferred: Option<&str>,
) -> Result<ChosenKey, u8> {
    if let Some(found) = find_working_key(engine, console, keys, preferred).await {
        return Ok(found);
    }
    if let Some((key, e)) = keys
        .iter()
        .find_map(|k| k.value.as_ref().err().map(|e| (k, e)))
    {
        console.err(&format!("error: reading key `{}`: {e}", key.name));
        return Err(FAILED);
    }
    console.out("Get an API key at https://aistudio.google.com/apikey");
    console
        .out("With a free key, the provider may use the audio and text to improve its products.");
    let Ok(tier) = ask_tier(console) else {
        return Err(FAILED);
    };
    let existing = keys.iter().find(|k| k.tier == tier);
    if let Some(key) = existing
        && !key.approved
    {
        console.err(&format!(
            "error: the endpoint of provider `{provider}` changed; allow key `{name}` for it \
             with `lt keys approve {name}`",
            provider = key.provider,
            name = key.name
        ));
        return Err(FAILED);
    }
    let (name, provider, env_var, mut replace) = if let Some(k) = existing {
        (k.name.clone(), k.provider.clone(), k.env_var.clone(), true)
    } else {
        let name = match tier {
            Tier::Free => "free",
            Tier::Paid => "paid",
        };
        (name.to_owned(), "gemini".to_owned(), None, false)
    };
    loop {
        let value = match console.secret("Paste the API key (input is hidden): ") {
            Ok(v) => v.trim().to_owned(),
            Err(e) => {
                let kind = if e.kind() == io::ErrorKind::UnexpectedEof {
                    "end of input".to_owned()
                } else {
                    e.to_string()
                };
                console.err(&format!("error: {kind}"));
                return Err(FAILED);
            }
        };
        if value.is_empty() {
            console.err("API key cannot be empty.");
            continue;
        }
        let warnings = match engine
            .add_key(AddKey {
                name: name.clone(),
                provider: provider.clone(),
                tier,
                env_var: env_var.clone(),
                value: Some(Credential::new(value)),
                replace,
            })
            .await
        {
            Ok(w) => w,
            Err(e) => return Err(fail(console, &e)),
        };
        replace = true;
        for warning in warnings {
            console.err(&format!("warning: {warning}"));
        }
        let report = match engine.check_key(&name).await {
            Ok(r) => r,
            Err(e) => return Err(fail(console, &e)),
        };
        for warning in report.warnings {
            console.err(&format!("warning: {warning}"));
        }
        match report.checks.first().map(|c| &c.result) {
            Some(Ok(())) => return Ok(ChosenKey { name, provider }),
            Some(Err(KeyProblem::Provider(e))) if !rejected(e) => {
                console.err(&format!("warning: the key was not checked ({e})"));
                return Ok(ChosenKey { name, provider });
            }
            Some(Err(KeyProblem::Provider(e))) => {
                console.err(&format!("key rejected: {e}"));
            }
            Some(Err(KeyProblem::Unusable(why))) => {
                console.err(&format!("error: {why}"));
                return Err(FAILED);
            }
            None => return Err(FAILED),
        }
    }
}

async fn offer_switch_empty_directions(
    engine: &EngineHandle,
    console: &mut dyn Console,
    chosen_key: &str,
) -> Result<(), u8> {
    let profiles = engine.profiles().await.map_err(|e| fail(console, &e))?;
    let Some(mut main) = profiles.into_iter().find(|p| p.name == SETUP_PROFILE) else {
        return Ok(());
    };
    let keys = engine.keys().await.map_err(|e| fail(console, &e))?;
    let is_empty = |name: &str| keys.iter().any(|k| k.name == name && k.is_empty());
    let empty_ids: Vec<String> = main
        .directions
        .iter()
        .filter(|d| {
            d.enabled
                && d.id != SETUP_LISTEN_DIRECTION
                && d.id != SETUP_SPEAK_DIRECTION
                && is_empty(&d.key)
        })
        .map(|d| d.id.clone())
        .collect();
    if empty_ids.is_empty() {
        return Ok(());
    }
    console.out(&format!(
        "Other enabled directions without a key value: {}",
        empty_ids.join(", ")
    ));
    let Ok(switch) = ask_yes_no(
        console,
        &format!("Switch them to key `{chosen_key}`?"),
        true,
    ) else {
        return Err(FAILED);
    };
    if switch {
        for dir in &mut main.directions {
            if empty_ids.contains(&dir.id) {
                chosen_key.clone_into(&mut dir.key);
            }
        }
        engine
            .update_profile(main)
            .await
            .map_err(|e| fail(console, &e))?;
    }
    Ok(())
}

/// Runs the guided setup. When `auto_start` is true (`lt run`), starts `main` without asking.
#[allow(clippy::too_many_lines)]
pub async fn run(engine: &EngineHandle, console: &mut dyn Console, auto_start: bool) -> u8 {
    let profiles = match engine.profiles().await {
        Ok(p) => p,
        Err(e) => return fail(console, &e),
    };
    let existing_main: Option<&Profile> = profiles.iter().find(|p| p.name == SETUP_PROFILE);
    let preferred_key = existing_main
        .and_then(|p| p.directions.iter().find(|d| d.id == SETUP_LISTEN_DIRECTION))
        .map(|d| d.key.as_str());
    let existing_speak =
        existing_main.and_then(|p| p.directions.iter().find(|d| d.id == SETUP_SPEAK_DIRECTION));
    let current_mic = existing_speak.map(|d| d.input.as_str());

    let keys = match engine.keys().await {
        Ok(k) => k,
        Err(e) => return fail(console, &e),
    };
    let chosen_key = match choose_key(engine, console, &keys, preferred_key).await {
        Ok(k) => k,
        Err(code) => return code,
    };

    let supported = match engine.languages(&chosen_key.provider).await {
        Ok(langs) => langs,
        Err(e) => return fail(console, &e),
    };
    let settings = match engine.settings().await {
        Ok(s) => s,
        Err(e) => return fail(console, &e),
    };
    let my_default = settings
        .language
        .or_else(|| locale_language().filter(|code| supported.supports(code)));
    let Ok(my_language) = ask_language(console, "Your language", my_default.as_deref(), &supported)
    else {
        return FAILED;
    };

    let Ok(translate_speech) = ask_yes_no(
        console,
        "Translate your speech for others?",
        existing_speak.is_some_and(|d| d.enabled),
    ) else {
        return FAILED;
    };

    let device_list = match engine.devices().await {
        Ok(d) => d,
        Err(e) => return fail(console, &e),
    };

    let speech = if translate_speech {
        let their_default = existing_speak.map_or("en", |d| d.target_language.as_str());
        let Ok(their_language) = ask_language(
            console,
            "Other side's language",
            Some(their_default),
            &supported,
        ) else {
            return FAILED;
        };
        let mics: Vec<&Endpoint> = device_list
            .endpoints
            .iter()
            .filter(|e| e.kind == EndpointKind::Source && e.managed.is_none())
            .collect();
        let mic = match mics.as_slice() {
            [] => {
                console.err("error: no microphone available");
                return FAILED;
            }
            [only] => *only,
            _ => {
                console.out("Microphones:");
                let Ok(ep) = pick_endpoint(console, "Microphone", &mics, current_mic) else {
                    return FAILED;
                };
                ep
            }
        };
        Some(Speech {
            language: their_language,
            microphone: mic.name.clone(),
        })
    } else {
        None
    };

    let sinks: Vec<&Endpoint> = device_list
        .endpoints
        .iter()
        .filter(|e| e.kind == EndpointKind::Sink && e.managed.is_none())
        .collect();
    let default_output = device_list
        .default_sink
        .as_deref()
        .and_then(|name| sinks.iter().copied().find(|e| e.name == name));
    let output = if let Some(ep) = default_output {
        ep
    } else {
        if sinks.is_empty() {
            console.err("error: no audio output available");
            return FAILED;
        }
        console.out("Audio outputs:");
        let Ok(ep) = pick_endpoint(console, "Output", &sinks, None) else {
            return FAILED;
        };
        ep
    };
    let output_name = output.name.clone();
    let output_desc = output.description.clone();
    let has_speech = speech.is_some();

    let warnings = match engine
        .set_up(Setup {
            key: chosen_key.name.clone(),
            language: my_language,
            output: output_name,
            speech,
        })
        .await
    {
        Ok(w) => w,
        Err(e) => return fail(console, &e),
    };
    for warning in warnings {
        console.err(&format!("warning: {warning}"));
    }

    if let Err(code) = offer_switch_empty_directions(engine, console, &chosen_key.name).await {
        return code;
    }

    let after_devices = match engine.devices().await {
        Ok(d) => d,
        Err(e) => return fail(console, &e),
    };
    let listen_desc = after_devices
        .devices
        .iter()
        .find(|d| d.device.id == SETUP_LISTEN_DEVICE)
        .map_or("LT · App sound", |d| d.device.description.as_str());
    console.out(&format!("Translation output: {output_desc}"));
    console.out(&format!(
        "In your messenger or player, pick speaker: {listen_desc}"
    ));
    if has_speech {
        let speak_dev = after_devices
            .devices
            .iter()
            .find(|d| d.device.id == SETUP_SPEAK_DEVICE);
        let speak_desc =
            speak_dev.map_or("LT · Translated mic", |d| d.device.description.as_str());
        console.out(&format!("In your messenger, pick microphone: {speak_desc}"));
        if speak_dev.is_some_and(|d| d.device.passthrough.is_some()) {
            console.out("If translation fails, the other side will hear your untranslated voice.");
        }
    }
    console.out("Use headphones so translated audio does not feed back into your microphone.");

    let start = if auto_start {
        true
    } else {
        match ask_yes_no(console, "Start translating now?", true) {
            Ok(yes) => yes,
            Err(()) => return FAILED,
        }
    };
    if start {
        crate::run::run_request(engine, console, StartRequest::Profile(SETUP_PROFILE.into())).await
    } else {
        OK
    }
}
