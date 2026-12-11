//! A Live Translate session over one WebSocket.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, Stream, StreamExt};
use lt_core::Credential;
use lt_core::audio::OUTPUT_RATE;
use lt_core::provider::{
    Connected, ProviderError, ProviderErrorKind, SessionConfig, SessionEvent, SessionEvents,
    TranslatorSession,
};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;

use crate::connector::{Connector, Ws};
use crate::{errors, wire};

const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest drain of a session after GoAway.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// Connects and waits for `setupComplete`; audio may be sent once this returns.
pub(crate) async fn open(
    connector: &Connector,
    endpoint: &str,
    model: &str,
    config: &SessionConfig,
    key: &Credential,
) -> Result<Connected, ProviderError> {
    let (ws, initial) = timeout(
        SETUP_TIMEOUT,
        handshake(connector, endpoint, model, config, key),
    )
    .await
    .map_err(|_| {
        errors::error(
            ProviderErrorKind::Network,
            "session setup was not acknowledged within 10 s",
            key,
        )
    })??;
    let (sink, stream) = ws.split();
    let mut events = GeminiEvents {
        stream,
        queue: VecDeque::new(),
        cut: None,
        done: false,
        key: key.clone(),
    };
    events.handle_message(initial)?;
    Ok(Connected {
        session: Box::new(GeminiSession {
            sink,
            key: key.clone(),
        }),
        events: Box::new(events),
    })
}

async fn handshake(
    connector: &Connector,
    endpoint: &str,
    model: &str,
    config: &SessionConfig,
    key: &Credential,
) -> Result<(Ws, wire::ServerMessage), ProviderError> {
    let mut ws = connector.websocket(endpoint, key).await?;
    ws.send(Message::text(wire::setup(model, config)))
        .await
        .map_err(|e| errors::from_ws(&e, key))?;
    loop {
        let bytes = match ws.next().await {
            Some(Ok(Message::Text(text))) => text.as_bytes().to_vec(),
            Some(Ok(Message::Binary(bytes))) => bytes.to_vec(),
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = frame.map_or((1005, String::new()), |f| {
                    (f.code.into(), f.reason.to_string())
                });
                return Err(errors::from_close(code, &reason, key).unwrap_or_else(|| {
                    errors::error(
                        ProviderErrorKind::Server,
                        "closed by the service during setup",
                        key,
                    )
                }));
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(errors::from_ws(&e, key)),
            None => {
                return Err(errors::error(
                    ProviderErrorKind::Network,
                    "connection closed during setup",
                    key,
                ));
            }
        };
        let message =
            wire::parse(&bytes).map_err(|e| errors::error(ProviderErrorKind::Server, &e, key))?;
        if let Some(error) = message.error {
            return Err(errors::from_frame(
                error.code,
                error.status.as_deref(),
                &error.message,
                key,
            ));
        }
        if message.setup_complete.is_some() {
            return Ok((ws, message));
        }
    }
}

struct GeminiSession {
    sink: SplitSink<Ws, Message>,
    key: Credential,
}

impl GeminiSession {
    async fn send(&mut self, text: String) -> Result<(), ProviderError> {
        match timeout(SEND_TIMEOUT, self.sink.send(Message::text(text))).await {
            Ok(result) => result.map_err(|e| errors::from_ws(&e, &self.key)),
            Err(_) => Err(errors::error(
                ProviderErrorKind::Network,
                "send blocked for 5 s",
                &self.key,
            )),
        }
    }
}

#[async_trait]
impl TranslatorSession for GeminiSession {
    async fn send_audio(&mut self, pcm: &[i16]) -> Result<(), ProviderError> {
        self.send(wire::audio(pcm)).await
    }

    async fn end_stream(&mut self) -> Result<(), ProviderError> {
        self.send(wire::audio_stream_end()).await
    }

    async fn close(&mut self) {
        // Closing is best effort: the connection is abandoned either way.
        let _ = timeout(CLOSE_TIMEOUT, self.sink.close()).await;
    }
}

struct GeminiEvents {
    stream: SplitStream<Ws>,
    queue: VecDeque<SessionEvent>,
    /// After GoAway: when the drain ends and later output is dropped.
    cut: Option<Instant>,
    done: bool,
    key: Credential,
}

impl GeminiEvents {
    fn handle(&mut self, bytes: &[u8]) -> Result<(), ProviderError> {
        let message = match wire::parse(bytes) {
            Ok(message) => message,
            Err(warning) => {
                self.queue
                    .push_back(SessionEvent::Warning(self.key.redact(&warning)));
                return Ok(());
            }
        };
        self.handle_message(message)
    }

    fn handle_message(&mut self, message: wire::ServerMessage) -> Result<(), ProviderError> {
        if let Some(error) = message.error {
            return Err(errors::from_frame(
                error.code,
                error.status.as_deref(),
                &error.message,
                &self.key,
            ));
        }
        if let Some(usage) = message.usage_metadata {
            tracing::debug!(
                prompt = ?usage.prompt,
                response = ?usage.response,
                candidates = ?usage.candidates,
                total = ?usage.total,
                "usage metadata"
            );
        }
        if let Some(content) = message.server_content {
            let text =
                |t: Option<wire::Transcription>| t.and_then(|t| t.text).filter(|t| !t.is_empty());
            if let Some(heard) = text(content.input_transcription) {
                self.queue
                    .push_back(SessionEvent::Heard(self.key.redact(&heard)));
            }
            if let Some(said) = text(content.output_transcription) {
                self.queue
                    .push_back(SessionEvent::Said(self.key.redact(&said)));
            }
            let parts = content.model_turn.map_or_default(|t| t.parts);
            for blob in parts.into_iter().filter_map(|p| p.inline_data) {
                self.queue.push_back(match wire::decode_audio(&blob) {
                    Ok(pcm) => SessionEvent::Audio(pcm),
                    Err(warning) => SessionEvent::Warning(self.key.redact(&warning)),
                });
            }
            if content.interrupted {
                self.queue.push_back(SessionEvent::Interrupted);
            }
            if content.turn_complete {
                self.queue.push_back(SessionEvent::TurnComplete);
            }
        }
        if let Some(go_away) = message.go_away {
            let secs = go_away
                .time_left
                .as_deref()
                .and_then(wire::duration_secs)
                .map_or(DRAIN_LIMIT.as_secs_f64(), |s| {
                    s.min(DRAIN_LIMIT.as_secs_f64())
                });
            let deadline = Instant::now() + Duration::from_secs_f64(secs);
            if let Some(existing) = self.cut {
                self.cut = Some(existing.min(deadline));
            } else {
                self.cut = Some(deadline);
                self.queue.push_back(SessionEvent::GoAway);
            }
        }
        Ok(())
    }

    fn cut_elapsed(&self) -> bool {
        self.cut.is_some_and(|at| Instant::now() >= at)
    }

    /// Counts PCM samples in a frame received after the GoAway cutoff without
    /// delivering its audio or unredacted text.
    fn late_audio_samples(
        frame: Option<&Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) -> usize {
        let bytes = match frame {
            Some(Ok(Message::Text(text))) => text.as_bytes(),
            Some(Ok(Message::Binary(bytes))) => bytes,
            _ => return 0,
        };
        let Ok(message) = wire::parse(bytes) else {
            return 0;
        };
        let Some(content) = message.server_content else {
            return 0;
        };
        content
            .model_turn
            .map_or_default(|t| t.parts)
            .into_iter()
            .filter_map(|p| p.inline_data)
            .filter_map(|blob| wire::decode_audio(&blob).ok())
            .map(|pcm| pcm.len())
            .sum()
    }

    /// Inspects any frames already buffered in the stream after the GoAway cutoff
    /// and queues a sanitized warning if late audio was discarded.
    async fn finish_cutoff(
        &mut self,
        first_late: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) {
        self.done = true;
        let mut dropped = Self::late_audio_samples(first_late.as_ref());
        // Yield once so the I/O reactor can surface bytes already buffered on the socket.
        tokio::task::yield_now().await;
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        while let Poll::Ready(frame) = Pin::new(&mut self.stream).poll_next(&mut cx) {
            let ended = matches!(frame, None | Some(Ok(Message::Close(_)) | Err(_)));
            dropped += Self::late_audio_samples(frame.as_ref());
            if ended {
                break;
            }
        }
        if dropped > 0 {
            let ms = (dropped * 1000).div_ceil(OUTPUT_RATE as usize);
            self.queue.push_back(SessionEvent::Warning(format!(
                "discarded {ms} ms of late audio after GoAway cutoff"
            )));
        }
    }
}

#[async_trait]
impl SessionEvents for GeminiEvents {
    async fn next(&mut self) -> Option<Result<SessionEvent, ProviderError>> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Some(Ok(event));
            }
            if self.done {
                return None;
            }
            if self.cut_elapsed() {
                self.finish_cutoff(None).await;
                continue;
            }
            let received = match self.cut {
                Some(at) => match timeout_at(at, self.stream.next()).await {
                    Ok(received) if Instant::now() < at => received,
                    Ok(received) => {
                        self.finish_cutoff(received).await;
                        continue;
                    }
                    Err(_) => {
                        self.finish_cutoff(None).await;
                        continue;
                    }
                },
                None => self.stream.next().await,
            };
            let result = match received {
                Some(Ok(Message::Text(text))) => self.handle(text.as_bytes()),
                Some(Ok(Message::Binary(bytes))) => self.handle(&bytes),
                Some(Ok(Message::Close(frame))) => {
                    self.done = true;
                    match frame
                        .and_then(|f| errors::from_close(f.code.into(), &f.reason, &self.key))
                    {
                        Some(error) => Err(error),
                        None => continue,
                    }
                }
                Some(Ok(_)) => Ok(()),
                Some(Err(e)) => Err(errors::from_ws(&e, &self.key)),
                None => {
                    self.done = true;
                    continue;
                }
            };
            if let Err(error) = result {
                self.done = true;
                return Some(Err(error));
            }
        }
    }
}
