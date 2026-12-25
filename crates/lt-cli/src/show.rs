//! Text rendering of engine data.

use std::fmt::Write as _;

use lt_engine::api::{
    DeviceList, DirectionUsage, KeyCheck, KeyInfo, KeyProblem, Presence, ProviderInfo,
};
use lt_engine::config::{DeviceKind, Profile, Tier};
use lt_engine::ports::{EndpointKind, Origin};
use lt_engine::provider::{Capabilities, TargetLanguages, Voice};

fn yes(flag: bool) -> &'static str {
    if flag { "yes" } else { "no" }
}

fn tier(tier: Tier) -> &'static str {
    match tier {
        Tier::Paid => "paid",
        Tier::Free => "free",
    }
}

/// `virtual_devices`: whether the system can have devices of its own.
pub fn devices(list: &DeviceList, virtual_devices: bool) -> String {
    let mut text = String::new();
    if list.devices.is_empty() && virtual_devices {
        text.push_str(
            "no devices; add one with `lt devices add-speaker` or `lt devices add-mic`\n",
        );
    }
    for status in &list.devices {
        let d = &status.device;
        let kind = match d.kind {
            DeviceKind::Speaker => "speaker",
            DeviceKind::Mic => "mic",
        };
        let presence = match status.presence {
            Presence::Present => "present",
            Presence::Missing => "missing",
            Presence::Partial => "partially removed",
        };
        let persist = if d.persist { ", persistent" } else { "" };
        let clients = if status.clients.is_empty() {
            "-".to_owned()
        } else {
            status.clients.join(", ")
        };
        let _ = writeln!(
            text,
            "{}  {kind}  \"{}\"  {presence}{persist}  clients: {clients}",
            d.id, d.description
        );
        if let Some(pt) = &status.passthrough {
            let orig = (pt.original_volume * 100.0).round() as u32;
            let now = match pt.volume {
                Some(v) => format!("{}%", (v * 100.0).round() as u32),
                None => "unknown".to_owned(),
            };
            let owner = pt
                .owner
                .as_ref()
                .map_or_else(String::new, |o| format!("; {o}"));
            let _ = writeln!(
                text,
                "  passthrough {}  original {orig}%  volume {now}  {}{owner}",
                pt.target, pt.link
            );
        }
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str("audio endpoints:\n");
    for e in &list.endpoints {
        let kind = match e.kind {
            EndpointKind::Sink => "sink",
            EndpointKind::Source => "source",
        };
        let managed = e
            .managed
            .as_deref()
            .map_or_else(String::new, |id| format!("  (managed: {id})"));
        let default = if e.kind == EndpointKind::Sink
            && list.default_sink.as_deref() == Some(e.name.as_str())
        {
            "  (default)"
        } else {
            ""
        };
        let _ = writeln!(
            text,
            "  {}  {kind}  \"{}\"{managed}{default}",
            e.name, e.description
        );
    }
    if !list.orphans.is_empty() {
        text.push('\n');
        text.push_str(&orphans(&list.orphans));
    }
    text.trim_end().to_owned()
}

pub fn orphans(names: &[String]) -> String {
    format!(
        "orphaned endpoints (created by live-translate, not in the config): {}\n\
         remove them with `lt devices remove <name>`",
        names.join(", ")
    )
}

pub fn provider(info: &ProviderInfo) -> String {
    let p = &info.provider;
    let prices = format!(
        "${}/min in, ${}/min out",
        p.price_input_per_min, p.price_output_per_min
    );
    match &info.details {
        Ok(d) => {
            let rest = d
                .endpoints
                .rest
                .as_deref()
                .map_or_else(String::new, |r| format!(", REST {r}"));
            format!(
                "{}  kind {}  {}{rest}  model {}  {prices}  available",
                info.id, p.kind, d.endpoints.session, d.model
            )
        }
        Err(why) => format!("{}  kind {}  {prices}  unavailable: {why}", info.id, p.kind),
    }
}

pub fn capabilities(c: &Capabilities) -> String {
    let languages = match &c.target_languages {
        TargetLanguages::Any => "any".to_owned(),
        TargetLanguages::Fixed(list) => list
            .iter()
            .map(|l| format!("{} ({})", l.code, l.name))
            .collect::<Vec<_>>()
            .join(", "),
    };
    format!(
        "speech output: {}\nvoice selection: {}\nvoice replication: {}\necho: {}\n\
         source language auto-detect: {}\nsource language selection: {}\ntarget languages: {languages}",
        yes(c.speech_output),
        yes(c.voice_selection),
        yes(c.voice_replication),
        yes(c.echo),
        yes(c.source_auto_detect),
        yes(c.source_selection),
    )
}

pub fn voices(list: &[Voice]) -> String {
    if list.is_empty() {
        return "no preset voices for this language".to_owned();
    }
    list.iter()
        .map(|v| {
            let extra: Vec<&str> = [v.gender.as_deref(), v.description.as_deref()]
                .into_iter()
                .flatten()
                .collect();
            if extra.is_empty() {
                v.name.clone()
            } else {
                format!("{}  {}", v.name, extra.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn keys(list: &[KeyInfo]) -> String {
    if list.is_empty() {
        return "no keys; add one with `lt keys add <name> --tier paid|free`".to_owned();
    }
    let mut text = String::new();
    for key in list {
        let value = match &key.value {
            Ok(Some((Origin::SecretStore, len))) => format!("stored ({len} chars)"),
            Ok(Some((Origin::Env(var), len))) => format!("from ${var} ({len} chars)"),
            Ok(None) => "no value".to_owned(),
            Err(why) => why.clone(),
        };
        let env = key
            .env_var
            .as_deref()
            .map_or_else(String::new, |v| format!("  env_var {v}"));
        let approval = if key.approved {
            ""
        } else {
            "  NOT APPROVED (run `lt keys approve`)"
        };
        let _ = writeln!(
            text,
            "{}  provider {}  {}  {value}{env}{approval}",
            key.name,
            key.provider,
            tier(key.tier)
        );
        if let Some(note) = key.note() {
            let _ = writeln!(text, "  {note}");
        }
    }
    text.trim_end().to_owned()
}

pub fn checks(list: &[KeyCheck]) -> String {
    list.iter()
        .map(|c| {
            let line = match &c.result {
                Ok(()) => format!("{}: valid", c.name),
                Err(KeyProblem::Provider(e)) => format!("{}: {e}", c.name),
                Err(KeyProblem::Unusable(why)) => format!("{}: {why}", c.name),
            };
            match c.note() {
                Some(note) => format!("{line}\n  {note}"),
                None => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn profile_line(profile: &Profile) -> String {
    let directions: Vec<String> = profile
        .directions
        .iter()
        .map(|d| format!("{} -> {}", d.input, d.target_language))
        .collect();
    format!("{}  {}", profile.name, directions.join(", "))
}

pub fn profile(profile: &Profile) -> String {
    let mut text = format!("profile {}\n", profile.name);
    for d in &profile.directions {
        let off = if d.enabled { "" } else { " [off]" };
        let _ = writeln!(
            text,
            "{}: {} -> {} (key {}){off}",
            d.id, d.input, d.target_language, d.key
        );
        let option = |name: &str, value: Option<&str>| {
            value.map_or_else(String::new, |v| format!("   {name}: {v}\n"))
        };
        text.push_str(&option("source_language", d.source_language.as_deref()));
        text.push_str(&option("output", d.output.as_deref()));
        text.push_str(&option("voice", d.voice.as_deref()));
        let _ = writeln!(
            text,
            "   playback_speed {}, echo_target_language {}, silence_threshold_db {}, close_after_silence_s {}",
            d.playback_speed,
            yes(d.echo_target_language),
            d.silence_threshold_db,
            d.close_after_silence_s
        );
    }
    text.trim_end().to_owned()
}

pub fn usage(list: &[DirectionUsage]) -> String {
    let mut text = String::from("usage:");
    for u in list {
        if u.keys.is_empty() {
            let _ = write!(
                text,
                "\n  {} (key {}): sent {:.1} s, received {:.1} s, estimated ${:.4}",
                u.direction, u.key, u.usage.sent, u.usage.received, u.cost.estimate_usd
            );
        } else {
            let _ = write!(
                text,
                "\n  {} (current key {}; usage from {}): sent {:.1} s, received {:.1} s, estimated ${:.4}",
                u.direction,
                u.key,
                u.keys.join(", "),
                u.usage.sent,
                u.usage.received,
                u.cost.estimate_usd
            );
        }
        if let Some(note) = u.cost.note() {
            let _ = write!(text, " ({note})");
        }
    }
    text
}
