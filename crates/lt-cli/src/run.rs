//! `lt run`: start, print states and transcripts, stop on Ctrl+C.

use lt_engine::EngineHandle;
use lt_engine::api::{
    ApiError, Delivery, DirectionState, EventKind, Outcome, RunEnd, RunId, StartRequest,
    TranscriptKind,
};
use lt_engine::config::{ADHOC_DIRECTION_ID, Direction};

use crate::{Console, FAILED, OK, RunArgs, USAGE, fail, show};

fn now() -> String {
    jiff::Zoned::now().strftime("%H:%M:%S").to_string()
}

fn state(state: DirectionState) -> &'static str {
    match state {
        DirectionState::Off => "off",
        DirectionState::Stopped => "stopped",
        DirectionState::Starting => "starting",
        DirectionState::Idle => "waiting for sound",
        DirectionState::Translating => "translating",
        DirectionState::Reconnecting => "reconnecting",
        DirectionState::SourceUnavailable => "source unavailable",
        DirectionState::OutputUnavailable => "output unavailable",
        DirectionState::Error => "error",
    }
}

async fn request(engine: &EngineHandle, args: RunArgs) -> Result<StartRequest, ApiError> {
    match (args.input, args.key) {
        (Some(input), Some(key)) => {
            let language =
                crate::resolve_language(engine, args.language, args.output.as_deref()).await?;
            let mut direction = Direction::new(ADHOC_DIRECTION_ID, &input, &language, &key);
            direction.output = args.output;
            direction.voice = args.voice;
            direction.echo_target_language = args.echo;
            if let Some(speed) = args.speed {
                direction.playback_speed = speed;
            }
            Ok(StartRequest::AdHoc(direction))
        }
        // Clap requires `--key` with `--input`.
        _ => Ok(args
            .profile
            .map_or(StartRequest::Last, StartRequest::Profile)),
    }
}

/// Prints the end of the run and returns the exit code.
async fn finish(
    engine: &EngineHandle,
    console: &mut dyn Console,
    end: Option<RunEnd>,
    error_printed: bool,
) -> u8 {
    let code = match &end {
        Some(end) => {
            if let Outcome::Fatal(error) = &end.outcome
                && !error_printed
            {
                console.err(&format!("[{}] error: {}", now(), error.message));
            }
            console.out(&show::usage(&end.usage));
            if matches!(end.outcome, Outcome::Fatal(_)) || end.usage.iter().any(|u| u.fatal) {
                FAILED
            } else {
                OK
            }
        }
        None => FAILED,
    };
    let report = engine.shutdown().await;
    for work in report.abandoned {
        console.err(&format!("warning: shutdown abandoned {work}"));
    }
    code
}

pub async fn run(engine: &EngineHandle, console: &mut dyn Console, args: RunArgs) -> u8 {
    if args.profile.is_none()
        && args.input.is_none()
        && console.interactive()
        && engine.needs_setup().await.unwrap_or(false)
    {
        return crate::setup::run(engine, console, true).await;
    }
    let req = match request(engine, args).await {
        Ok(req) => req,
        Err(e) => return fail(console, &e),
    };
    run_request(engine, console, req).await
}

fn start_failed(engine: &EngineHandle, console: &mut dyn Console, error: &ApiError) -> u8 {
    let code = fail(console, error);
    let ApiError::NoDefaultProfile { profiles } = error else {
        return code;
    };
    console.err(&if profiles.is_empty() {
        crate::no_profiles(engine)
    } else {
        format!("profiles: {}", profiles.join(", "))
    });
    USAGE
}

pub async fn run_request(
    engine: &EngineHandle,
    console: &mut dyn Console,
    req: StartRequest,
) -> u8 {
    let _ = engine.restore_passthrough().await;
    let mut events = engine.subscribe();
    let mut interrupted = console.interrupted();
    let prior_outcome = engine.status().await.last_outcome.map(|end| end.run_id);
    let id = tokio::select! {
        result = engine.start(req) => match result {
            Ok(id) => id,
            Err(e) => return start_failed(engine, console, &e),
        },
        () = &mut interrupted => {
            let end = match engine.stop().await {
                Some(end) => Some(end),
                None => engine
                    .status()
                    .await
                    .last_outcome
                    .filter(|end| Some(end.run_id) != prior_outcome),
            };
            if end.is_some() {
                return finish(engine, console, end, false).await;
            }
            let report = engine.shutdown().await;
            for work in report.abandoned {
                console.err(&format!("warning: shutdown abandoned {work}"));
            }
            return OK;
        }
    };
    let mut error_printed = false;
    loop {
        tokio::select! {
            () = &mut interrupted => {
                let end = match engine.stop().await {
                    Some(end) => Some(end),
                    None => ended(engine, id).await,
                };
                return finish(engine, console, end, error_printed).await;
            }
            delivery = events.recv() => match delivery {
                Some(Delivery::Event(event)) if event.run_id == Some(id) => {
                    if let EventKind::RunEnded(end) = event.kind {
                        return finish(engine, console, Some(end), error_printed).await;
                    }
                    if matches!(event.kind, EventKind::Error { .. }) {
                        error_printed = true;
                    }
                    print(console, event.kind);
                }
                Some(Delivery::Event(event)) if event.run_id.is_none() => {
                    if matches!(event.kind, EventKind::Warning { .. }) {
                        print(console, event.kind);
                    }
                }
                Some(Delivery::Event(_)) => {}
                Some(Delivery::Lagged(n)) => {
                    console.err(&format!("[{}] {n} events were skipped", now()));
                    if let Some(end) = ended(engine, id).await {
                        return finish(engine, console, Some(end), error_printed).await;
                    }
                }
                None => return finish(engine, console, ended(engine, id).await, error_printed).await,
            },
        }
    }
}

/// After lost events: the run's end, if it ended meanwhile.
async fn ended(engine: &EngineHandle, id: RunId) -> Option<RunEnd> {
    let status = engine.status().await;
    if status.run.is_some_and(|r| r.run_id == id) {
        return None;
    }
    status.last_outcome.filter(|end| end.run_id == id)
}

fn print(console: &mut dyn Console, kind: EventKind) {
    let at = now();
    match kind {
        EventKind::RunStarted { profile } => console.out(&format!(
            "[{at}] running {} (Ctrl+C to stop)",
            profile.map_or_else(|| "ad-hoc".to_owned(), |p| format!("profile `{p}`"))
        )),
        EventKind::State {
            direction,
            state: s,
            detail,
        } => console.out(&match detail {
            Some(detail) => format!("[{at}] {direction} {}: {detail}", state(s)),
            None => format!("[{at}] {direction} {}", state(s)),
        }),
        EventKind::Transcript {
            direction,
            kind,
            text,
        } => {
            let verb = match kind {
                TranscriptKind::Heard => "heard",
                TranscriptKind::Said => "said",
            };
            console.out(&format!("[{at}] {direction} {verb}: {text}"));
        }
        EventKind::Warning { direction, message } => console.err(&match direction {
            Some(d) => format!("[{at}] {d} warning: {message}"),
            None => format!("[{at}] warning: {message}"),
        }),
        EventKind::Error { message, .. } => console.err(&format!("[{at}] error: {message}")),
        EventKind::TurnEnd { .. } | EventKind::Usage { .. } | EventKind::Passthrough { .. } => {}
        EventKind::RunEnded(_) => unreachable!("handled by the caller"),
    }
}
