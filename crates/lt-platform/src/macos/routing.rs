//! Names and kinds of devices, and which device every stream uses. Plain Rust without Core
//! Audio: a stream exists only on the very device it is meant for, and is reopened once that
//! device is back.

use std::any::Any;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::iter;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lt_core::ports::{
    Endpoint, EndpointKind, PlatformError, PlaybackEvent, PlaybackEvents, PlaybackTarget,
};

/// Retry and stall check interval.
pub const RETRY: Duration = Duration::from_secs(1);
/// An open stream without callbacks for this many checks is reopened. The first check may come
/// right after the start, and wireless headphones need a moment.
const STALL_CHECKS: u32 = 3;

#[derive(Debug, Clone, Default)]
pub struct Device {
    pub id: u32,
    pub uid: String,
    pub description: String,
    pub is_virtual: bool,
    pub has_input: bool,
    pub has_output: bool,
    pub rate: u32,
    /// UIDs of the devices an aggregate or multi-output device consists of.
    pub parts: Vec<String>,
}

impl Device {
    /// What is played into a loopback driver can be captured from it, as from the monitor of
    /// a sink on Linux.
    fn is_loopback(&self) -> bool {
        self.is_virtual && self.has_input && self.has_output
    }

    pub fn sink(&self) -> Option<String> {
        self.has_output.then(|| endpoint_name("out", &self.uid))
    }

    fn source(&self) -> Option<String> {
        (self.has_input && !self.is_loopback()).then(|| endpoint_name("in", &self.uid))
    }

    /// UIDs of the devices that really play or record.
    fn members(&self) -> impl Iterator<Item = &str> {
        iter::once(&self.uid).chain(&self.parts).map(String::as_str)
    }

    pub fn endpoints(&self) -> Vec<Endpoint> {
        [
            (self.sink(), EndpointKind::Sink),
            (self.source(), EndpointKind::Source),
        ]
        .into_iter()
        .filter_map(|(name, kind)| {
            Some(Endpoint {
                name: name?,
                description: self.description.clone(),
                kind,
                managed: None,
            })
        })
        .collect()
    }
}

/// `<prefix>:<UID>` with the characters not allowed in names percent-encoded.
fn endpoint_name(prefix: &str, uid: &str) -> String {
    let mut name = format!("{prefix}:");
    for c in uid.chars() {
        if c.is_whitespace() || c.is_control() || "\"'\\%".contains(c) {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                let _ = write!(name, "%{byte:02X}");
            }
        } else {
            name.push(c);
        }
    }
    name
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub devices: Vec<Device>,
    /// Id of the default output.
    pub default_output: Option<u32>,
}

impl Snapshot {
    pub fn default_device(&self) -> Option<&Device> {
        self.devices
            .iter()
            .find(|d| Some(d.id) == self.default_output)
    }
}

/// What a stream is attached to.
pub enum Want {
    Capture(String),
    Playback(PlaybackTarget),
}

/// The device a stream has to use now; the stream is reopened when any of this changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub device: u32,
    pub name: String,
    pub rate: u32,
}

pub fn resolve(snapshot: &Snapshot, want: &Want) -> Result<Route, PlatformError> {
    let failed = |reason| Err(PlatformError::Failed(reason));
    let (name, capture) = match want {
        Want::Capture(name) => (name.clone(), true),
        Want::Playback(PlaybackTarget::Endpoint(name)) => (name.clone(), false),
        Want::Playback(PlaybackTarget::Default { avoid }) => {
            let Some((device, name)) = snapshot.default_device().and_then(|d| Some((d, d.sink()?)))
            else {
                return failed("no default output".into());
            };
            if avoid.contains(&name) {
                return failed(format!(
                    "default output `{name}` is a source of this run; playing there would \
                     translate the translation"
                ));
            }
            // A multi-output device with headphones and a loopback driver in it is the usual
            // way to hear what the driver takes.
            let mut parts = device.parts.iter().map(|uid| endpoint_name("out", uid));
            if let Some(part) = parts.find(|part| avoid.contains(part)) {
                return failed(format!(
                    "default output `{name}` also plays into `{part}`, a source of this run; \
                     playing there would translate the translation"
                ));
            }
            (name, false)
        }
    };
    let Some((device, sink)) = snapshot.devices.iter().find_map(|d| {
        let sink = d.sink().as_ref() == Some(&name);
        (sink || d.source().as_ref() == Some(&name)).then_some((d, sink))
    }) else {
        return Err(PlatformError::NotFound(name));
    };
    if capture && sink && !device.is_loopback() {
        return failed(format!(
            "the sound of `{name}` can only be taken through a loopback driver such as BlackHole"
        ));
    }
    if !capture && !sink {
        return failed(format!("`{name}` is not an output"));
    }
    Ok(Route {
        device: device.id,
        name,
        rate: device.rate,
    })
}

/// UIDs of the loopback drivers that the capture `name` takes sound from, also as a part of an
/// aggregate device.
fn captured_loopbacks<'a>(snapshot: &'a Snapshot, name: &str) -> impl Iterator<Item = &'a str> {
    snapshot
        .devices
        .iter()
        .filter(move |d| d.sink().as_deref() == Some(name) || d.source().as_deref() == Some(name))
        .flat_map(Device::members)
        .filter(|uid| {
            let mut devices = snapshot.devices.iter();
            devices.any(|d| d.uid == *uid && d.is_loopback())
        })
}

fn plays_into(snapshot: &Snapshot, route: &Route, loopbacks: &[&str]) -> bool {
    let mut devices = snapshot.devices.iter();
    devices.any(|d| d.id == route.device && d.members().any(|uid| loopbacks.contains(&uid)))
}

/// Opens a stream on a route. The stream counts its callbacks and stops when dropped.
pub type Open = Box<dyn FnMut(&Route, Arc<AtomicU64>) -> Result<Box<dyn Any>, String> + Send>;

/// What a stream should be; survives reopening.
pub struct Spec {
    pub want: Want,
    pub notify: PlaybackEvents,
    pub open: Open,
}

struct Live {
    route: Route,
    _stream: Box<dyn Any>,
    callbacks: Arc<AtomicU64>,
    /// Callbacks seen at the last stall check, and checks since it changed.
    seen: u64,
    still: u32,
}

struct Entry {
    spec: Spec,
    live: Option<Live>,
    /// Last availability reported.
    available: Option<bool>,
    /// Last playback route reported.
    route: Option<String>,
    retry_at: Option<Instant>,
}

impl Entry {
    fn report_route(&mut self, name: &str) {
        if matches!(self.spec.want, Want::Playback(_)) && self.route.as_deref() != Some(name) {
            self.route = Some(name.to_owned());
            (self.spec.notify)(PlaybackEvent::Routed(name.to_owned()));
        }
    }

    fn report(&mut self, available: bool, reason: impl FnOnce() -> String) {
        if self.available != Some(available) {
            self.available = Some(available);
            (self.spec.notify)(if available {
                PlaybackEvent::Available
            } else {
                PlaybackEvent::Unavailable(reason())
            });
        }
    }

    /// Closes the stream (audio stops at once) and reports why.
    fn close(&mut self, reason: &str) {
        self.live = None;
        self.report(false, || reason.to_owned());
    }

    fn reconcile(&mut self, snapshot: &Snapshot, captured: &[&str], now: Instant) {
        let route = match resolve(snapshot, &self.spec.want) {
            Ok(route) => route,
            Err(reason) => return self.close(&reason.to_string()),
        };
        if matches!(self.spec.want, Want::Playback(_)) && plays_into(snapshot, &route, captured) {
            return self.close(&format!(
                "`{}` also plays into a source of this run; playing there would translate the \
                 translation",
                route.name
            ));
        }
        if let Some(live) = &self.live {
            if live.route == route {
                return;
            }
            self.close("endpoint changed");
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        self.retry_at = None;
        let callbacks = Arc::new(AtomicU64::new(0));
        match (self.spec.open)(&route, callbacks.clone()) {
            Ok(stream) => {
                self.report_route(&route.name);
                self.report(true, String::new);
                self.live = Some(Live {
                    route,
                    _stream: stream,
                    callbacks,
                    seen: 0,
                    still: 0,
                });
            }
            Err(e) => {
                self.report(false, || format!("cannot open stream: {e}"));
                self.retry_at = Some(now + RETRY);
            }
        }
    }

    fn check_stall(&mut self, now: Instant) {
        let Some(live) = &mut self.live else { return };
        let callbacks = live.callbacks.load(Ordering::Relaxed);
        if callbacks != live.seen {
            live.seen = callbacks;
            live.still = 0;
            return;
        }
        live.still += 1;
        if live.still >= STALL_CHECKS {
            self.close("the device stopped");
            self.retry_at = Some(now + RETRY);
        }
    }
}

/// All streams of the backend, by id.
#[derive(Default)]
pub struct Streams(HashMap<u64, Entry>);

impl Streams {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn open(&mut self, id: u64, spec: Spec) {
        self.0.insert(
            id,
            Entry {
                spec,
                live: None,
                available: None,
                route: None,
                retry_at: None,
            },
        );
    }

    pub fn set_avoid(&mut self, id: u64, new_avoid: Vec<String>) {
        if let Some(entry) = self.0.get_mut(&id)
            && let Want::Playback(PlaybackTarget::Default { avoid }) = &mut entry.spec.want
        {
            *avoid = new_avoid;
        }
    }

    pub fn close(&mut self, id: u64) {
        self.0.remove(&id);
    }

    /// Brings every stream in line with the devices.
    pub fn reconcile(&mut self, snapshot: &Snapshot, now: Instant) {
        let captured: Vec<&str> = self
            .0
            .values()
            .filter_map(|entry| match &entry.spec.want {
                Want::Capture(name) => Some(captured_loopbacks(snapshot, name)),
                Want::Playback(_) => None,
            })
            .flatten()
            .collect();
        for entry in self.0.values_mut() {
            entry.reconcile(snapshot, &captured, now);
        }
    }

    /// Closes streams whose callbacks stopped; call every `RETRY`.
    pub fn check_stalls(&mut self, now: Instant) {
        for entry in self.0.values_mut() {
            entry.check_stall(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn device(id: u32, uid: &str, has_input: bool, has_output: bool) -> Device {
        Device {
            id,
            uid: uid.into(),
            description: format!("The {uid}"),
            has_input,
            has_output,
            rate: 48_000,
            ..Device::default()
        }
    }

    fn blackhole() -> Device {
        Device {
            is_virtual: true,
            ..device(1, "BlackHole2ch_UID", true, true)
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            devices: vec![
                blackhole(),
                device(2, "headset", true, true),
                device(3, "speakers", false, true),
            ],
            default_output: Some(3),
        }
    }

    fn capture(name: &str) -> Want {
        Want::Capture(name.into())
    }

    fn endpoint(name: &str) -> Want {
        Want::Playback(PlaybackTarget::Endpoint(name.into()))
    }

    fn default_avoiding(avoid: &str) -> Want {
        Want::Playback(PlaybackTarget::Default {
            avoid: vec![avoid.into()],
        })
    }

    fn reason(snapshot: &Snapshot, want: &Want) -> String {
        resolve(snapshot, want).unwrap_err().to_string()
    }

    #[test]
    fn names_encode_what_validation_refuses() {
        assert_eq!(endpoint_name("in", "AppleHDA:1,0"), "in:AppleHDA:1,0");
        assert_eq!(
            endpoint_name("out", "My \"USB\"\\it's 5%\u{a0}é"),
            "out:My%20%22USB%22%5Cit%27s%205%25%C2%A0é"
        );
    }

    #[test]
    fn kinds_of_devices() {
        let names = |d: Device| -> Vec<_> {
            d.endpoints()
                .into_iter()
                .map(|e| (e.name, e.kind))
                .collect()
        };
        assert_eq!(
            names(device(2, "headset", true, true)),
            [
                ("out:headset".into(), EndpointKind::Sink),
                ("in:headset".into(), EndpointKind::Source),
            ]
        );
        assert_eq!(
            names(blackhole()),
            [("out:BlackHole2ch_UID".into(), EndpointKind::Sink)]
        );
        let virtual_mic = Device {
            is_virtual: true,
            ..device(4, "mic", true, false)
        };
        assert_eq!(
            names(virtual_mic),
            [("in:mic".into(), EndpointKind::Source)]
        );
        assert_eq!(names(device(5, "none", false, false)), []);
    }

    #[test]
    fn only_a_loopback_driver_gives_the_sound_of_an_output() {
        let s = snapshot();
        assert_eq!(
            resolve(&s, &capture("out:BlackHole2ch_UID"))
                .unwrap()
                .device,
            1
        );
        assert_eq!(resolve(&s, &capture("in:headset")).unwrap().device, 2);
        assert!(reason(&s, &capture("out:headset")).contains("loopback driver"));
        // Its input has one name only, or a loop through it would go unnoticed.
        assert_eq!(
            resolve(&s, &capture("in:BlackHole2ch_UID")),
            Err(PlatformError::NotFound("in:BlackHole2ch_UID".into()))
        );
    }

    #[test]
    fn playback_needs_an_output() {
        let s = snapshot();
        assert_eq!(resolve(&s, &endpoint("out:headset")).unwrap().device, 2);
        assert!(reason(&s, &endpoint("in:headset")).contains("not an output"));
        assert_eq!(
            reason(&s, &endpoint("out:gone")),
            "endpoint `out:gone` not found"
        );
    }

    #[test]
    fn default_output_feeding_a_source_is_refused() {
        let mut s = snapshot();
        let want = default_avoiding("out:BlackHole2ch_UID");
        assert_eq!(resolve(&s, &want).unwrap().name, "out:speakers");
        s.default_output = Some(1);
        assert!(reason(&s, &want).contains("source of this run"));
        s.devices.push(Device {
            parts: vec!["speakers".into(), "BlackHole2ch_UID".into()],
            ..device(6, "multi", false, true)
        });
        s.default_output = Some(6);
        assert!(reason(&s, &want).contains("also plays into `out:BlackHole2ch_UID`"));
        s.default_output = None;
        assert_eq!(reason(&s, &want), "no default output");
    }

    type Opened = Vec<(Route, Arc<AtomicU64>)>;

    /// One stream on a fake system.
    struct Fake {
        streams: Streams,
        now: Instant,
        events: Arc<Mutex<Vec<PlaybackEvent>>>,
        /// Opened routes with their callback counters.
        opened: Arc<Mutex<Opened>>,
        refuse: Arc<Mutex<bool>>,
    }

    impl Fake {
        fn new(want: Want) -> Self {
            let events = Arc::new(Mutex::new(Vec::new()));
            let opened = Arc::new(Mutex::new(Vec::new()));
            let refuse = Arc::new(Mutex::new(false));
            let (seen, routes, refused) = (events.clone(), opened.clone(), refuse.clone());
            let mut streams = Streams::default();
            streams.open(
                0,
                Spec {
                    want,
                    notify: Arc::new(move |e| seen.lock().unwrap().push(e)),
                    open: Box::new(move |route, callbacks| {
                        if *refused.lock().unwrap() {
                            return Err("busy".into());
                        }
                        routes.lock().unwrap().push((route.clone(), callbacks));
                        Ok(Box::new(()))
                    }),
                },
            );
            Self {
                streams,
                now: Instant::now(),
                events,
                opened,
                refuse,
            }
        }

        fn step(&mut self, snapshot: &Snapshot) -> Vec<PlaybackEvent> {
            self.streams.reconcile(snapshot, self.now);
            std::mem::take(&mut self.events.lock().unwrap())
        }

        /// Names of the routes opened since the last call.
        fn opened(&self) -> Vec<String> {
            let mut opened = self.opened.lock().unwrap();
            opened.drain(..).map(|(route, _)| route.name).collect()
        }
    }

    fn routed(name: &str) -> PlaybackEvent {
        PlaybackEvent::Routed(name.into())
    }

    fn unavailable(reason: &str) -> PlaybackEvent {
        PlaybackEvent::Unavailable(reason.into())
    }

    #[test]
    fn unplugged_headphones_are_not_replaced_and_resume_when_back() {
        let mut fake = Fake::new(endpoint("out:headset"));
        let mut s = snapshot();
        assert_eq!(
            fake.step(&s),
            [routed("out:headset"), PlaybackEvent::Available]
        );
        assert_eq!(fake.step(&s), []);
        assert_eq!(fake.opened(), ["out:headset"]);

        let headset = s.devices.remove(1);
        assert_eq!(
            fake.step(&s),
            [unavailable("endpoint `out:headset` not found")]
        );
        assert_eq!(fake.step(&s), []);
        assert_eq!(fake.opened(), [""; 0]);

        // Core Audio gives a returned device a new id.
        s.devices.push(Device { id: 9, ..headset });
        assert_eq!(fake.step(&s), [PlaybackEvent::Available]);
        assert_eq!(fake.opened(), ["out:headset"]);
    }

    #[test]
    fn closed_stream_is_dropped() {
        let mut fake = Fake::new(endpoint("out:headset"));
        fake.step(&snapshot());
        let callbacks = fake.opened.lock().unwrap()[0].1.clone();
        fake.streams.close(0);
        assert!(fake.streams.is_empty());
        // This one and the one in `opened`.
        assert_eq!(Arc::strong_count(&callbacks), 2);
    }

    #[test]
    fn capture_reports_no_route() {
        let mut fake = Fake::new(capture("in:headset"));
        assert_eq!(fake.step(&snapshot()), [PlaybackEvent::Available]);
    }

    #[test]
    fn default_output_is_followed_except_into_a_source() {
        let mut fake = Fake::new(default_avoiding("out:BlackHole2ch_UID"));
        let mut s = snapshot();
        fake.step(&s);
        s.default_output = Some(2);
        assert_eq!(
            fake.step(&s),
            [
                unavailable("endpoint changed"),
                routed("out:headset"),
                PlaybackEvent::Available
            ]
        );
        assert_eq!(fake.opened(), ["out:speakers", "out:headset"]);

        s.default_output = Some(1);
        assert!(matches!(
            fake.step(&s).as_slice(),
            [PlaybackEvent::Unavailable(why)] if why.contains("source of this run")
        ));
        assert_eq!(fake.opened(), [""; 0]);
        s.default_output = Some(2);
        assert_eq!(fake.step(&s), [PlaybackEvent::Available]);

        fake.streams.set_avoid(0, vec!["out:headset".into()]);
        assert!(matches!(
            fake.step(&s).as_slice(),
            [PlaybackEvent::Unavailable(_)]
        ));
    }

    #[test]
    fn nothing_plays_into_a_captured_driver_through_a_combined_device() {
        let combined = |id, uid: &str, has_input, has_output| Device {
            parts: vec!["speakers".into(), "BlackHole2ch_UID".into()],
            ..device(id, uid, has_input, has_output)
        };
        let mut s = snapshot();
        s.devices.push(combined(6, "multi", false, true));
        s.devices.push(combined(7, "inputs", true, false));
        for (source, output, refused) in [
            ("out:BlackHole2ch_UID", "out:multi", true),
            ("in:inputs", "out:BlackHole2ch_UID", true),
            ("in:inputs", "out:speakers", false),
            ("in:headset", "out:multi", false),
            ("in:headset", "out:headset", false),
        ] {
            let mut fake = Fake::new(endpoint(output));
            fake.streams.open(
                1,
                Spec {
                    want: capture(source),
                    notify: Arc::new(|_| {}),
                    open: Box::new(|_, _| Ok(Box::new(()))),
                },
            );
            let events = fake.step(&s);
            if refused {
                assert!(
                    matches!(
                        events.as_slice(),
                        [PlaybackEvent::Unavailable(why)] if why.contains("source of this run")
                    ),
                    "{source} into {output}: {events:?}"
                );
            } else {
                assert_eq!(events, [routed(output), PlaybackEvent::Available]);
            }
        }
    }

    #[test]
    fn another_rate_reopens_the_stream() {
        let mut fake = Fake::new(endpoint("out:headset"));
        let mut s = snapshot();
        fake.step(&s);
        s.devices[1].rate = 16_000;
        fake.step(&s);
        let rates: Vec<u32> = fake
            .opened
            .lock()
            .unwrap()
            .iter()
            .map(|o| o.0.rate)
            .collect();
        assert_eq!(rates, [48_000, 16_000]);
    }

    #[test]
    fn failed_open_is_retried_after_a_pause() {
        let mut fake = Fake::new(endpoint("out:headset"));
        let s = snapshot();
        *fake.refuse.lock().unwrap() = true;
        assert_eq!(fake.step(&s), [unavailable("cannot open stream: busy")]);
        *fake.refuse.lock().unwrap() = false;
        assert_eq!(fake.step(&s), []);
        fake.now += RETRY;
        assert_eq!(
            fake.step(&s),
            [routed("out:headset"), PlaybackEvent::Available]
        );
    }

    #[test]
    fn stream_without_callbacks_is_reopened() {
        let mut fake = Fake::new(endpoint("out:headset"));
        let s = snapshot();
        fake.step(&s);
        for _ in 0..3 {
            fake.opened.lock().unwrap()[0]
                .1
                .fetch_add(1, Ordering::Relaxed);
            fake.streams.check_stalls(fake.now);
        }
        for _ in 0..STALL_CHECKS {
            assert_eq!(fake.step(&s), []);
            fake.streams.check_stalls(fake.now);
        }
        assert_eq!(fake.step(&s), [unavailable("the device stopped")]);
        fake.now += RETRY;
        assert_eq!(fake.step(&s), [PlaybackEvent::Available]);
    }
}
