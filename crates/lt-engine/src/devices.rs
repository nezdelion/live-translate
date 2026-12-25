//! Managed virtual devices: config entry, persistence file and live endpoints kept consistent.

use lt_core::api::{
    ApiError, DeviceList, DeviceStatus, PassthroughLink, PassthroughReason, PassthroughStatus,
    Presence,
};
use lt_core::config::{Config, Device, DeviceKind, Direction, Profile};
use lt_core::ports::{
    Endpoint, EndpointKind, ObservedDevices, PlatformError, RunInfo, WriteOutcome,
};
use lt_core::validate::{check_profile_feedback, different_mic_warnings};

use crate::passthrough::VOLUME_TOLERANCE;
use crate::store::{Tx, failed, host_error};
use crate::{Ctx, wait};

fn platform(error: &PlatformError) -> ApiError {
    failed(error.to_string())
}

/// Refuses what needs virtual devices on a platform that cannot create them.
pub(crate) fn check_virtual_devices(ctx: &Ctx) -> Result<(), ApiError> {
    if ctx.devices.features().virtual_devices {
        Ok(())
    } else {
        Err(failed("virtual devices are not supported on this system"))
    }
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

fn describe(
    ctx: &Ctx,
    config: &Config,
    observed: ObservedDevices,
    other_run: Option<&RunInfo>,
) -> DeviceList {
    let ObservedDevices {
        endpoints,
        passthroughs,
        clients,
        default_sink,
    } = observed;
    let snap = ctx.applier.snapshot();
    let devices = config
        .devices
        .iter()
        .map(|d| {
            let passthrough = d.passthrough.as_ref().map(|target| {
                let stream = passthroughs
                    .iter()
                    .find(|s| s.device_id == d.id && s.target.as_deref() == Some(target.as_str()))
                    .or_else(|| passthroughs.iter().find(|s| s.device_id == d.id));
                let (volume, link) = match stream {
                    Some(s) => (s.volume, s.link),
                    None => (None, PassthroughLink::Missing),
                };
                let (target_volume, reason, applied, owner) = match other_run {
                    Some(owner) => (None, None, None, Some(owner.clone())),
                    None => match snap.get(&d.id) {
                        Some(t) => (Some(t.target_volume), Some(t.reason), Some(t.applied), None),
                        None => (Some(1.0), Some(PassthroughReason::NoRun), Some(true), None),
                    },
                };
                PassthroughStatus {
                    target: target.clone(),
                    original_volume: d.effective_original_volume(),
                    volume,
                    target_volume,
                    reason,
                    applied,
                    link,
                    owner,
                }
            });
            let device_presence = presence(d, &endpoints);
            let device_clients = if device_presence == Presence::Missing {
                Vec::new()
            } else {
                clients.get(&d.id).cloned().unwrap_or_default()
            };
            DeviceStatus {
                device: d.clone(),
                presence: device_presence,
                passthrough,
                clients: device_clients,
            }
        })
        .collect();
    let mut orphans: Vec<String> = endpoints
        .iter()
        .filter_map(|e| e.managed.clone())
        .chain(passthroughs.iter().map(|p| p.device_id.clone()))
        .filter(|id| config.device(id).is_none())
        .collect();
    orphans.sort();
    orphans.dedup();
    DeviceList {
        endpoints,
        devices,
        orphans,
        default_sink,
        other_run: other_run.cloned(),
    }
}

fn foreign_run(ctx: &Ctx) -> Option<RunInfo> {
    ctx.store
        .host
        .active_run()
        .ok()
        .flatten()
        .filter(|r| r.pid != std::process::id())
}

pub(crate) fn list(ctx: &Ctx) -> Result<DeviceList, ApiError> {
    let config = ctx.store.config()?;
    let observed = wait(ctx.devices.observe()).map_err(|e| platform(&e))?;
    Ok(describe(ctx, &config, observed, foreign_run(ctx).as_ref()))
}

/// Regenerates the persistence file from the config and reports orphans.
pub(crate) fn reconcile(ctx: &Ctx) -> Result<DeviceList, ApiError> {
    check_virtual_devices(ctx)?;
    let tx = ctx.store.begin()?;
    let config = tx.config()?;
    wait(ctx.devices.write_persistence(&config.devices)).map_err(|e| platform(&e))?;
    let observed = wait(ctx.devices.observe()).map_err(|e| platform(&e))?;
    Ok(describe(ctx, &config, observed, tx.other_run()))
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
    check_virtual_devices(ctx)?;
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
    check_virtual_devices(ctx)?;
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
    names.contains(&direction.input)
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
    let ObservedDevices {
        endpoints: live,
        passthroughs,
        ..
    } = wait(ctx.devices.observe()).map_err(|e| platform(&e))?;
    let live_managed: Vec<String> = live
        .iter()
        .filter(|e| e.managed.as_deref() == Some(id))
        .map(|e| e.name.clone())
        .collect();
    let has_orphan_passthrough =
        !in_config && live_managed.is_empty() && passthroughs.iter().any(|p| p.device_id == id);
    if !in_config && live_managed.is_empty() && !has_orphan_passthrough {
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
        names.push(d.input.clone());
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
    let created_any = !missing.is_empty();
    if created_any {
        check_virtual_devices(ctx)?;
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
    // Repair passthrough loopbacks of every configured device whose endpoints exist.
    let after_live = if created_any {
        ctx.devices.list().await.map_err(|e| platform(&e))?
    } else {
        live
    };
    let present: Vec<Device> = config
        .devices
        .iter()
        .filter(|d| presence(d, &after_live) == Presence::Present)
        .cloned()
        .collect();
    if !present.is_empty() {
        ctx.passthrough
            .sync_passthroughs(&present)
            .await
            .map_err(|e| platform(&e))?;
    }
    Ok(())
}

/// Live passthrough edit applied without restarting an active run.
#[derive(Clone, Copy)]
pub(crate) enum PassthroughEdit<'a> {
    Set {
        target: Option<&'a str>,
        original_volume: Option<f64>,
    },
    Remove,
}

fn check_foreign_run_uses(tx: &Tx, device: &Device) -> Result<(), ApiError> {
    if let Some(other) = tx.other_run() {
        let mut names = device.endpoint_names();
        if !names.iter().any(|n| n == &device.id) {
            names.push(device.id.clone());
        }
        if other.endpoints.iter().any(|e| names.iter().any(|n| n == e)) {
            return Err(ApiError::RunElsewhere(other.clone()));
        }
    }
    Ok(())
}

fn rollback_passthrough(ctx: &Ctx, old_dev: &Device) -> Result<(), String> {
    let restored = wait(
        ctx.passthrough
            .sync_passthroughs(std::slice::from_ref(old_dev)),
    )
    .map_err(|e| format!("restoring passthrough: {e}"))?;
    if !restored.is_empty() && old_dev.passthrough.is_some() {
        ctx.applier.invalidate(restored);
    }
    Ok(())
}

/// Applies a live passthrough set or removal without restarting an active run.
#[allow(clippy::too_many_lines)]
pub(crate) fn edit_passthrough(
    ctx: &Ctx,
    id: &str,
    edit: PassthroughEdit<'_>,
) -> Result<Vec<String>, ApiError> {
    check_virtual_devices(ctx)?;
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let old_dev = before
        .device(id)
        .ok_or_else(|| ApiError::NotFound(format!("unknown device `{id}`")))?
        .clone();
    check_foreign_run_uses(&tx, &old_dev)?;

    let mut after = before.clone();
    let dev = after
        .devices
        .iter_mut()
        .find(|d| d.id == id)
        .expect("checked above");
    let new_target = match edit {
        PassthroughEdit::Set {
            target,
            original_volume,
        } => {
            if let Some(t) = target {
                dev.passthrough = Some(t.to_owned());
            }
            if dev.passthrough.is_none() {
                return Err(failed(format!(
                    "device `{id}` has no passthrough configured"
                )));
            }
            if let Some(v) = original_volume {
                dev.original_volume = Some(v);
            }
            target
        }
        PassthroughEdit::Remove => {
            dev.passthrough = None;
            dev.original_volume = None;
            None
        }
    };
    let updated_dev = dev.clone();
    let mut warnings = Vec::new();
    if matches!(edit, PassthroughEdit::Set { .. }) {
        ctx.store.check(&after)?;
        // When the target exists on the server, verify it is of the right kind.
        if let Some(t) = new_target {
            let live = wait(ctx.devices.list()).map_err(|e| platform(&e))?;
            if let Some(ep) = live.iter().find(|e| e.name == t) {
                let expected = match updated_dev.kind {
                    DeviceKind::Speaker => EndpointKind::Sink,
                    DeviceKind::Mic => EndpointKind::Source,
                };
                if ep.kind != expected {
                    let want = match expected {
                        EndpointKind::Sink => "sink",
                        EndpointKind::Source => "source",
                    };
                    return Err(failed(format!("passthrough target `{t}` is not a {want}")));
                }
            }
        }
        // Check feedback loop and different-mic warning against this engine's active run.
        if let Some(active) = ctx.active_routing.lock().expect("active routing").clone() {
            let profile = Profile {
                name: "running".into(),
                directions: active.directions,
            };
            let loops = check_profile_feedback(&after, &profile, active.default_route.as_deref());
            if let Some(msg) = loops.into_iter().next() {
                return Err(failed(msg));
            }
            if new_target.is_some() {
                for (_, msg) in
                    different_mic_warnings(&after, &profile, active.default_route.as_deref())
                {
                    warnings.push(msg);
                }
            }
        }
    }

    let changed_ids = match wait(
        ctx.passthrough
            .sync_passthroughs(std::slice::from_ref(&updated_dev)),
    ) {
        Ok(ids) => ids,
        Err(e) => {
            let msg = match rollback_passthrough(ctx, &old_dev) {
                Ok(()) => e.to_string(),
                Err(rb) => format!("{e}; rollback failed: {rb}"),
            };
            return Err(failed(msg));
        }
    };
    let graph_changed = !changed_ids.is_empty();
    let config_changed = after != before;
    if !config_changed && !graph_changed {
        return Ok(warnings);
    }
    if config_changed && let Err(e) = save(ctx, &tx, &before, &after) {
        if graph_changed {
            let msg = match rollback_passthrough(ctx, &old_dev) {
                Ok(()) => e.to_string(),
                Err(rb) => format!("{e}; rollback failed: {rb}"),
            };
            return Err(failed(msg));
        }
        return Err(e);
    }
    let recreated = if graph_changed && updated_dev.passthrough.is_some() {
        changed_ids
    } else {
        Vec::new()
    };
    ctx.notify_changed(after, None, recreated);
    Ok(warnings)
}

/// Restores every managed passthrough stream to 100% under the state lock when no run is
/// active (an unreadable run lease counts as active and changes nothing). Creates no files.
/// Returns the first failure after trying them all. Without virtual devices nothing is to restore.
pub(crate) fn restore_passthrough(ctx: &Ctx) -> Result<(), ApiError> {
    if !ctx.devices.features().virtual_devices {
        return Ok(());
    }
    let _guard = ctx.store.host.state_lock().map_err(host_error)?;
    match ctx.store.host.active_run() {
        Ok(None) => {}
        // Active run (here or in another process) or unreadable lease: touch nothing.
        Ok(Some(_)) | Err(_) => return Ok(()),
    }
    let volumes = wait(ctx.passthrough.get_volumes()).map_err(|e| platform(&e))?;
    let mut result = Ok(());
    for (id, vol) in volumes {
        if (vol - 1.0).abs() > VOLUME_TOLERANCE {
            let restored = wait(ctx.passthrough.set_volume(&id, 1.0));
            result = result.and(restored.map_err(|e| platform(&e)));
        }
    }
    result
}
