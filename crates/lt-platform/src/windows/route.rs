//! Which device a stream belongs to and what its owner hears about it, without any call of
//! the system. The events are those of the `PipeWire` adapter.

use std::time::{Duration, Instant};

use lt_core::ports::{
    Endpoint, EndpointKind, ObservedDevices, PlaybackEvent, PlaybackEvents, PlaybackTarget,
};

/// Pause before a failed stream is opened again.
pub const RETRY: Duration = Duration::from_secs(1);

/// What a stream should be connected to.
pub enum Wanted {
    Capture(String),
    Playback(PlaybackTarget),
}

#[derive(Clone)]
pub enum State {
    Opening,
    Running,
    Failed(String),
}

/// An open system stream, bound to one device; dropping it stops the audio at once.
pub trait Stream {
    fn state(&self) -> State;
}

/// A requested stream; survives the loss of its device.
pub struct Route<S> {
    pub wanted: Wanted,
    notify: PlaybackEvents,
    /// The current stream and the name of its device.
    live: Option<(String, S)>,
    /// Last availability reported.
    available: Option<Result<(), String>>,
    /// Last playback device reported.
    routed: Option<String>,
    retry_at: Option<Instant>,
}

impl<S: Stream> Route<S> {
    pub fn new(wanted: Wanted, notify: PlaybackEvents) -> Self {
        Self {
            wanted,
            notify,
            live: None,
            available: None,
            routed: None,
            retry_at: None,
        }
    }

    /// Brings the stream in line with the devices, or the reason why there are none: open,
    /// report, close.
    pub fn reconcile(
        &mut self,
        devices: Result<&ObservedDevices, &String>,
        now: Instant,
        open: impl FnOnce(&Endpoint) -> S,
    ) {
        let endpoint = match devices
            .map_err(Clone::clone)
            .and_then(|devices| target(devices, &self.wanted))
        {
            Ok(endpoint) => endpoint,
            Err(reason) => return self.close(&reason),
        };
        if let Some((name, stream)) = &self.live {
            if *name != endpoint.name {
                return self.close("endpoint changed");
            }
            match stream.state() {
                State::Opening => {}
                State::Running => {
                    self.report_route(&endpoint.name);
                    self.report(Ok(()));
                }
                State::Failed(reason) => {
                    self.close(&reason);
                    self.retry_at = Some(now + RETRY);
                }
            }
        } else if self.retry_at.is_none_or(|at| now >= at) {
            self.retry_at = None;
            self.live = Some((endpoint.name.clone(), open(endpoint)));
        }
    }

    /// Stops the stream first, so that no audio follows the report.
    fn close(&mut self, reason: &str) {
        self.live = None;
        self.report(Err(reason.to_owned()));
    }

    fn report_route(&mut self, name: &str) {
        if matches!(self.wanted, Wanted::Playback(_)) && self.routed.as_deref() != Some(name) {
            self.routed = Some(name.to_owned());
            (self.notify)(PlaybackEvent::Routed(name.to_owned()));
        }
    }

    /// A new reason is news too: a microphone that is back may not be allowed.
    fn report(&mut self, available: Result<(), String>) {
        if self.available.as_ref() != Some(&available) {
            self.available = Some(available.clone());
            (self.notify)(match available {
                Ok(()) => PlaybackEvent::Available,
                Err(reason) => PlaybackEvent::Unavailable(reason),
            });
        }
    }
}

/// The device a stream must use now.
fn target<'a>(devices: &'a ObservedDevices, wanted: &Wanted) -> Result<&'a Endpoint, String> {
    let name = match wanted {
        Wanted::Capture(name) | Wanted::Playback(PlaybackTarget::Endpoint(name)) => name,
        Wanted::Playback(PlaybackTarget::Default { avoid }) => {
            let name = devices.default_sink.as_ref().ok_or("no default output")?;
            if avoid.contains(name) {
                return Err(format!(
                    "default output `{name}` is a source of this run; playing there would \
                     translate the translation"
                ));
            }
            name
        }
    };
    let endpoint = devices
        .endpoints
        .iter()
        .find(|e| e.name == *name)
        .ok_or_else(|| format!("endpoint `{name}` not found"))?;
    if matches!(wanted, Wanted::Playback(_)) && endpoint.kind != EndpointKind::Sink {
        return Err(format!("`{name}` is not an output"));
    }
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;

    struct Fake {
        state: Rc<RefCell<State>>,
        log: Log,
    }

    impl Stream for Fake {
        fn state(&self) -> State {
            self.state.borrow().clone()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.log.lock().unwrap().push("close".into());
        }
    }

    /// A route with fake streams; the log has its events and what happens to the streams.
    struct Bench {
        route: Route<Fake>,
        devices: Result<ObservedDevices, String>,
        state: Rc<RefCell<State>>,
        log: Log,
        now: Instant,
    }

    impl Bench {
        fn new(wanted: Wanted) -> Self {
            let log = Log::default();
            let events = log.clone();
            let notify = Arc::new(move |event| {
                events.lock().unwrap().push(match event {
                    PlaybackEvent::Available => "available".into(),
                    PlaybackEvent::Unavailable(reason) => format!("unavailable: {reason}"),
                    PlaybackEvent::Routed(name) => format!("routed {name}"),
                });
            });
            Self {
                route: Route::new(wanted, notify),
                devices: Ok(ObservedDevices {
                    endpoints: vec![
                        endpoint("speakers", EndpointKind::Sink),
                        endpoint("headset", EndpointKind::Sink),
                        endpoint("mic", EndpointKind::Source),
                    ],
                    default_sink: Some("speakers".into()),
                    ..ObservedDevices::default()
                }),
                state: Rc::new(RefCell::new(State::Opening)),
                log,
                now: Instant::now(),
            }
        }

        /// One pass of the thread; what it logged.
        fn step(&mut self) -> Vec<String> {
            self.route
                .reconcile(self.devices.as_ref(), self.now, |endpoint| {
                    let open = format!("open {}", endpoint.name);
                    self.log.lock().unwrap().push(open);
                    *self.state.borrow_mut() = State::Opening;
                    Fake {
                        state: self.state.clone(),
                        log: self.log.clone(),
                    }
                });
            std::mem::take(&mut self.log.lock().unwrap())
        }

        fn set(&self, state: State) {
            *self.state.borrow_mut() = state;
        }

        fn devices(&mut self) -> &mut ObservedDevices {
            self.devices.as_mut().unwrap()
        }

        fn default_is(&mut self, name: &str) {
            self.devices().default_sink = Some(name.into());
        }

        fn start(&mut self) {
            self.step();
            self.set(State::Running);
            self.step();
        }
    }

    fn endpoint(name: &str, kind: EndpointKind) -> Endpoint {
        Endpoint {
            name: name.into(),
            description: name.into(),
            kind,
            managed: None,
        }
    }

    fn output(name: &str) -> Wanted {
        Wanted::Playback(PlaybackTarget::Endpoint(name.into()))
    }

    fn default_output(avoid: &[&str]) -> Wanted {
        Wanted::Playback(PlaybackTarget::Default {
            avoid: avoid.iter().map(|&a| a.to_owned()).collect(),
        })
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn availability_is_reported_once_the_stream_runs() {
        let mut playback = Bench::new(output("headset"));
        assert_eq!(playback.step(), ["open headset"]);
        assert_eq!(playback.step(), NOTHING);
        playback.set(State::Running);
        assert_eq!(playback.step(), ["routed headset", "available"]);
        assert_eq!(playback.step(), NOTHING);

        let mut capture = Bench::new(Wanted::Capture("speakers".into()));
        assert_eq!(capture.step(), ["open speakers"]);
        capture.set(State::Running);
        assert_eq!(capture.step(), ["available"]);
    }

    #[test]
    fn a_lost_device_is_not_replaced_and_resumes_when_back() {
        let mut bench = Bench::new(output("headset"));
        bench.start();
        bench.devices().endpoints.retain(|e| e.name != "headset");
        assert_eq!(
            bench.step(),
            ["close", "unavailable: endpoint `headset` not found"]
        );
        bench.now += RETRY * 5;
        assert_eq!(bench.step(), NOTHING);

        bench
            .devices()
            .endpoints
            .push(endpoint("headset", EndpointKind::Sink));
        assert_eq!(bench.step(), ["open headset"]);
        bench.set(State::Running);
        assert_eq!(bench.step(), ["available"]);
    }

    #[test]
    fn a_lost_audio_service_closes_the_stream() {
        let mut bench = Bench::new(output("headset"));
        bench.start();
        let devices = std::mem::replace(&mut bench.devices, Err("no service".into()));
        assert_eq!(bench.step(), ["close", "unavailable: no service"]);
        bench.devices = devices;
        assert_eq!(bench.step(), ["open headset"]);
    }

    #[test]
    fn a_failed_stream_is_opened_again_after_a_pause() {
        let mut bench = Bench::new(Wanted::Capture("mic".into()));
        bench.step();
        bench.set(State::Failed("access denied".into()));
        assert_eq!(bench.step(), ["close", "unavailable: access denied"]);
        bench.now += RETRY / 2;
        assert_eq!(bench.step(), NOTHING);
        bench.now += RETRY / 2;
        assert_eq!(bench.step(), ["open mic"]);
        // The second failure for the same reason is not news.
        bench.set(State::Failed("access denied".into()));
        assert_eq!(bench.step(), ["close"]);
    }

    #[test]
    fn default_playback_follows_the_default_output() {
        let mut bench = Bench::new(default_output(&[]));
        bench.start();
        bench.default_is("headset");
        assert_eq!(bench.step(), ["close", "unavailable: endpoint changed"]);
        assert_eq!(bench.step(), ["open headset"]);
        bench.set(State::Running);
        assert_eq!(bench.step(), ["routed headset", "available"]);

        bench.devices().default_sink = None;
        assert_eq!(bench.step(), ["close", "unavailable: no default output"]);
    }

    #[test]
    fn default_output_feeding_a_source_is_refused() {
        let mut bench = Bench::new(default_output(&["headset"]));
        bench.start();
        bench.default_is("headset");
        let log = bench.step();
        assert_eq!(log[0], "close");
        assert!(log[1].contains("source of this run"), "{log:?}");
        assert_eq!(bench.step(), NOTHING);

        // A new direction starts to capture the current output.
        bench.route.wanted = default_output(&["speakers"]);
        assert_eq!(bench.step(), ["open headset"]);
    }

    #[test]
    fn an_input_is_not_an_output() {
        let mut bench = Bench::new(output("mic"));
        assert_eq!(bench.step(), ["unavailable: `mic` is not an output"]);
    }

    #[test]
    fn a_new_reason_is_reported_and_a_repeated_one_is_not() {
        let mut b = Bench::new(Wanted::Capture("mic".into()));
        let mic = b.devices.as_mut().unwrap().endpoints.pop().unwrap();
        assert_eq!(b.step(), ["unavailable: endpoint `mic` not found"]);
        assert_eq!(b.step(), [""; 0]);
        b.devices.as_mut().unwrap().endpoints.push(mic);
        assert_eq!(b.step(), ["open mic"]);
        for expected in [&["close", "unavailable: not allowed"][..], &["close"]] {
            *b.state.borrow_mut() = State::Failed("not allowed".into());
            assert_eq!(b.step(), expected);
            b.now += RETRY;
            assert_eq!(b.step(), ["open mic"]);
        }
    }
}
