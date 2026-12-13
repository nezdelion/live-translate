//! Managed virtual devices: config entry, persistence file and live endpoints kept consistent.

use lt_core::api::{ApiError, DeviceList, DeviceStatus, Presence};
use lt_core::config::{Config, Device, Direction};
use lt_core::ports::{Endpoint, PlatformError, WriteOutcome};

use crate::store::{Tx, failed};
use crate::{Ctx, wait};

fn platform(error: &PlatformError) -> ApiError {
    failed(error.to_string())
}

fn presence(device: &Device, live: &[Endpoint]) -> Presence {
    let names = device.endpoint_names();
    let found = names
        .iter()
        .filter(|n| live.iter().any(|e| &e.name == *n))
        .count();
    match found {
        0 => Presence::Missing,
        n if n == names.len() => Presence::Present,
        _ => Presence::Partial,
    }
}

fn describe(config: &Config, endpoints: Vec<Endpoint>) -> DeviceList {
    let devices = config
        .devices
        .iter()
        .map(|d| DeviceStatus {
            device: d.clone(),
            presence: presence(d, &endpoints),
        })
        .collect();
    let mut orphans: Vec<String> = endpoints
        .iter()
        .filter_map(|e| e.managed.clone())
        .filter(|id| config.device(id).is_none())
        .collect();
    orphans.sort();
    orphans.dedup();
    DeviceList {
        endpoints,
        devices,
        orphans,
    }
}

pub(crate) fn list(ctx: &Ctx) -> Result<DeviceList, ApiError> {
    let config = ctx.store.config()?;
    let endpoints = wait(ctx.devices.list()).map_err(|e| platform(&e))?;
    Ok(describe(&config, endpoints))
}

/// Regenerates the persistence file from the config and reports orphans.
pub(crate) fn reconcile(ctx: &Ctx) -> Result<DeviceList, ApiError> {
    let tx = ctx.store.begin()?;
    let config = tx.config()?;
    wait(ctx.devices.write_persistence(&config.devices)).map_err(|e| platform(&e))?;
    let endpoints = wait(ctx.devices.list()).map_err(|e| platform(&e))?;
    Ok(describe(&config, endpoints))
}

/// Puts the config file back to its exact pre-operation bytes or absence.
fn restore_config(ctx: &Ctx, before: Option<&[u8]>) -> Result<(), String> {
    match before {
        Some(bytes) => match ctx.store.host.atomic_write(&ctx.store.paths.config, bytes) {
            WriteOutcome::Committed => Ok(()),
            WriteOutcome::NotCommitted(e) | WriteOutcome::Uncertain(e) => {
                tracing::warn!("restoring the config: {e}");
                Err(format!("restoring config: {e}"))
            }
        },
        None => match std::fs::remove_file(&ctx.store.paths.config) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("removing newly created config: {e}");
                Err(format!("removing config: {e}"))
            }
            _ => Ok(()),
        },
    }
}

/// Puts the persistence file back to its exact pre-operation bytes or absence.
fn restore_persistence(ctx: &Ctx, before: Option<&[u8]>) -> Result<(), String> {
    wait(ctx.devices.restore_persistence(before)).map_err(|e| {
        tracing::warn!("restoring the persistence file: {e}");
        format!("restoring persistence: {e}")
    })
}

/// Saves `after` and its persistence file, both or neither.
fn save(ctx: &Ctx, tx: &Tx, before: &Config, after: &Config) -> Result<(), ApiError> {
    let config_before = std::fs::read(&ctx.store.paths.config).ok();
    tx.save(before, after)?;
    // A failed write leaves the persistence file as it was (or refuses a foreign one),
    // so only the config goes back.
    if let Err(e) = wait(ctx.devices.write_persistence(&after.devices)) {
        let msg = match restore_config(ctx, config_before.as_deref()) {
            Ok(()) => e.to_string(),
            Err(rb) => format!("{e}; rollback failed: {rb}"),
        };
        return Err(failed(msg));
    }
    Ok(())
}

pub(crate) fn add(ctx: &Ctx, device: &Device) -> Result<(), ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    if before.device(&device.id).is_some() {
        return Err(failed(format!("device `{}` already exists", device.id)));
    }
    let mut after = before.clone();
    after.devices.push(device.clone());
    ctx.store.check(&after)?;
    let live = wait(ctx.devices.list()).map_err(|e| platform(&e))?;
    for name in device.endpoint_names() {
        if live.iter().any(|e| e.name == name) {
            return Err(failed(format!("endpoint `{name}` already exists")));
        }
    }
    let config_before = std::fs::read(&ctx.store.paths.config).ok();
    let persistence_before = wait(ctx.devices.snapshot_persistence()).map_err(|e| platform(&e))?;
    save(ctx, &tx, &before, &after)?;
    wait(ctx.devices.create(device)).map_err(|e| {
        let rollback: Vec<String> = [
            restore_config(ctx, config_before.as_deref()),
            restore_persistence(ctx, persistence_before.as_deref()),
        ]
        .into_iter()
        .filter_map(Result::err)
        .collect();
        let msg = if rollback.is_empty() {
            e.to_string()
        } else {
            format!("{e}; rollback failed: {}", rollback.join("; "))
        };
        failed(msg)
    })
}

pub(crate) fn persist(ctx: &Ctx, id: &str, persist: bool) -> Result<(), ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let mut after = before.clone();
    after
        .devices
        .iter_mut()
        .find(|d| d.id == id)
        .ok_or_else(|| failed(format!("unknown device `{id}`")))?
        .persist = persist;
    save(ctx, &tx, &before, &after)
}

/// Whether `direction` captures or plays through any endpoint of a device.
fn uses(direction: &Direction, names: &[String]) -> bool {
    names.contains(&direction.source)
        || direction
            .output
            .as_deref()
            .is_some_and(|out| names.iter().any(|name| name == out))
}

fn check_active_run(tx: &Tx, id: &str, names: &[String]) -> Result<(), ApiError> {
    if let Some(run) = &tx.run
        && run.endpoints.iter().any(|e| names.iter().any(|n| n == e))
    {
        return Err(match tx.other_run() {
            Some(other) => ApiError::RunElsewhere(other.clone()),
            None => failed(format!("device `{id}` is used by the running translation")),
        });
    }
    Ok(())
}

/// Removes a managed device (or an orphan): checks active run, profiles and persistence
/// ownership first, then unloads live endpoints and updates config and persistence.
pub(crate) fn remove(ctx: &Ctx, id: &str) -> Result<(), ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let in_config = before.device(id).is_some();
    let mut names = before.device(id).map_or_default(Device::endpoint_names);
    if in_config {
        if !names.iter().any(|n| n == id) {
            names.push(id.to_owned());
        }
        check_active_run(&tx, id, &names)?;
    }
    let live = wait(ctx.devices.list()).map_err(|e| platform(&e))?;
    let live_managed: Vec<String> = live
        .iter()
        .filter(|e| e.managed.as_deref() == Some(id))
        .map(|e| e.name.clone())
        .collect();
    if !in_config && live_managed.is_empty() {
        if live.iter().any(|e| e.name == id && e.managed.is_none()) {
            return Err(platform(&PlatformError::NotManaged(id.to_owned())));
        }
        return Err(ApiError::NotFound(format!("unknown device `{id}`")));
    }
    for name in live_managed {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if !names.iter().any(|n| n == id) {
        names.push(id.to_owned());
    }
    check_active_run(&tx, id, &names)?;
    let users: Vec<_> = before
        .profiles
        .iter()
        .filter(|p| p.directions.iter().any(|d| uses(d, &names)))
        .map(|p| format!("`{}`", p.name))
        .collect();
    if !users.is_empty() {
        return Err(failed(format!(
            "device `{id}` is used by profile {}",
            users.join(", ")
        )));
    }
    if in_config {
        wait(ctx.devices.check_persistence()).map_err(|e| platform(&e))?;
    }
    let removed_live = wait(ctx.devices.remove(id)).map_err(|e| platform(&e))?;
    if !in_config && !removed_live {
        return Err(ApiError::NotFound(format!("unknown device `{id}`")));
    }
    let mut after = before.clone();
    after.devices.retain(|d| d.id != id);
    if after != before {
        save(ctx, &tx, &before, &after)?;
    }
    Ok(())
}

/// Endpoint names `directions` capture from or play into.
pub(crate) fn endpoints(config: &Config, directions: &[Direction]) -> Vec<String> {
    let mut names = Vec::new();
    for d in directions {
        names.push(d.source.clone());
        if let Some(output) = &d.output {
            names.push(config.played_sink(output));
        }
    }
    names
}

/// Creates (or rebuilds partly present) managed devices the directions need, after checking
/// that every other endpoint exists and no managed name is taken by a foreign endpoint.
pub(crate) async fn ensure(
    ctx: &Ctx,
    config: &Config,
    directions: &[Direction],
) -> Result<(), ApiError> {
    let live = ctx.devices.list().await.map_err(|e| platform(&e))?;
    let mut devices: Vec<&Device> = Vec::new();
    for name in endpoints(config, directions) {
        match config
            .devices
            .iter()
            .find(|d| d.endpoint_names().contains(&name))
        {
            Some(device) if !devices.iter().any(|d| d.id == device.id) => devices.push(device),
            Some(_) => {}
            None => match live.iter().find(|e| e.name == name) {
                Some(e) if let Some(id) = &e.managed => {
                    return Err(failed(format!(
                        "`{name}` is left over from removed device `{id}`; remove it: lt devices remove {id}"
                    )));
                }
                Some(_) => {}
                None => return Err(failed(format!("endpoint `{name}` not found"))),
            },
        }
    }
    // Check everything before changing anything.
    let mut missing = Vec::new();
    for device in devices {
        let mut present = 0;
        for name in device.endpoint_names() {
            match live.iter().find(|e| e.name == name) {
                Some(e) if e.managed.as_deref() == Some(device.id.as_str()) => present += 1,
                Some(_) => {
                    return Err(failed(format!(
                        "`{name}` of device `{}` is taken by another device",
                        device.id
                    )));
                }
                None => {}
            }
        }
        if present < device.endpoint_names().len() {
            missing.push((device, present > 0));
        }
    }
    for (device, partial) in missing {
        if partial {
            // Partly there: rebuild it.
            ctx.devices
                .remove(&device.id)
                .await
                .map_err(|e| platform(&e))?;
        }
        ctx.devices.create(device).await.map_err(|e| platform(&e))?;
    }
    Ok(())
}
