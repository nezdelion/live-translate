mod direction;
mod directions;
mod engine;
mod harness;
mod lease;
mod passthrough;
mod resolve;
mod store;

use lt_core::Credential;
use lt_core::api::{AddKey, Delivery, Event, EventKind};
use lt_core::config::{Direction, Profile, Tier};

use crate::Subscription;

fn add(name: &str, value: &str) -> AddKey {
    AddKey {
        name: name.into(),
        provider: "p".into(),
        tier: Tier::Paid,
        env_var: None,
        value: Some(Credential::new(value)),
        replace: false,
    }
}

fn replace(name: &str, value: &str) -> AddKey {
    AddKey {
        replace: true,
        ..add(name, value)
    }
}

fn profile(name: &str, source: &str, key: &str) -> Profile {
    Profile {
        name: name.into(),
        directions: vec![Direction::new("main", source, "ru", key)],
    }
}

/// Events received so far, without waiting.
fn drain(events: &mut Subscription) -> Vec<Event> {
    let mut out = Vec::new();
    while let Some(Some(Delivery::Event(event))) = events.recv().now_or_never() {
        out.push(event);
    }
    out
}

/// Waits for the first event matching `pred`.
async fn wait_for(events: &mut Subscription, pred: impl Fn(&EventKind) -> bool) -> Event {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(Delivery::Event(event)) = events.recv().await
                && pred(&event.kind)
            {
                return event;
            }
        }
    })
    .await
    .expect("event arrives")
}

trait NowOrNever: std::future::Future + Sized {
    fn now_or_never(self) -> Option<Self::Output> {
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut fut = std::pin::pin!(self);
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        }
    }
}

impl<F: std::future::Future> NowOrNever for F {}

/// Lets every ready task run without advancing the (paused) clock.
async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

/// Translated audio of `secs` seconds whose first sample is `id`.
fn audio(id: i16, secs: f64) -> lt_core::provider::SessionEvent {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut pcm = vec![0; (secs * f64::from(lt_core::audio::OUTPUT_RATE)) as usize];
    pcm[0] = id;
    lt_core::provider::SessionEvent::Audio(pcm)
}

/// Waits (real time, bounded) until `condition` holds; for multi-threaded tests.
async fn until(condition: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition holds in time");
}
