//! Background worker bridging a web Tap-to-Start listening window to a
//! `loom.stream.v1` recognition session. Audio (24 kHz mono PCM16) is
//! resampled to the model geometry, forwarded under input credit, typed
//! server events feed the deterministic policy, and policy/user commits are
//! reported back to the surface session. Partial transcripts never leave the
//! worker; the transcript of record is still the existing final ASR path.

use crate::session::Inbound;
use media_hub_models::stream::{
    Pcm16Resampler, PolicyDecision, StreamClientConfig, StreamPolicy, StreamPolicyConfig,
    StreamServerMessage,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub const STREAM_SURFACE_SAMPLE_RATE: u32 = 24_000;
const AUDIO_QUEUE_CAPACITY: usize = 256;
const MAX_POLICY_SLEEP_MS: u64 = 100;
const MAX_AUDIO_FRAME_FRAMES: u64 = 480;

#[derive(Debug, Clone)]
pub struct StreamingAsrConfig {
    pub client: StreamClientConfig,
    pub policy: StreamPolicyConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamNotice {
    Opened {
        stream_id: String,
        sample_rate: u32,
        channels: u16,
        model: String,
    },
    Commit {
        reason: String,
        elapsed_ms: u64,
        stream_id: String,
        transcript_events: u64,
        activity_events: u64,
        observation_events: u64,
    },
    Cancel {
        reason: String,
        stream_id: Option<String>,
    },
    Error {
        message: String,
        stream_id: Option<String>,
        transcript_events: u64,
        activity_events: u64,
        observation_events: u64,
    },
}

pub(crate) struct StreamingHandle {
    pub audio_tx: mpsc::Sender<Vec<u8>>,
    pub task: JoinHandle<()>,
}

impl Drop for StreamingHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn spawn_stream_worker(
    config: Arc<StreamingAsrConfig>,
    turn_id: u64,
    generation: u32,
    inbound: mpsc::Sender<Inbound>,
) -> StreamingHandle {
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(AUDIO_QUEUE_CAPACITY);
    let task = tokio::spawn(async move {
        if let Some(notice) =
            run_stream_worker(&config, turn_id, generation, &inbound, &mut audio_rx).await
        {
            let _ = inbound
                .send(Inbound::Stream {
                    turn_id,
                    generation,
                    notice,
                })
                .await;
        }
    });
    StreamingHandle { audio_tx, task }
}

enum LoopEvent {
    Audio(Option<Vec<u8>>),
    Message(Result<Option<StreamServerMessage>, media_hub_models::StreamError>),
    Tick,
}

async fn run_stream_worker(
    config: &StreamingAsrConfig,
    turn_id: u64,
    generation: u32,
    inbound: &mpsc::Sender<Inbound>,
    audio_rx: &mut mpsc::Receiver<Vec<u8>>,
) -> Option<StreamNotice> {
    let started = Instant::now();
    let mut conn = match config.client.connect().await {
        Ok(conn) => conn,
        Err(err) => {
            return Some(StreamNotice::Error {
                message: format!("stream open failed: {err}"),
                stream_id: None,
                transcript_events: 0,
                activity_events: 0,
                observation_events: 0,
            })
        }
    };
    let geometry = conn.geometry().clone();
    let stream_id = conn.stream_id().to_owned();
    let _ = inbound
        .send(Inbound::Stream {
            turn_id,
            generation,
            notice: StreamNotice::Opened {
                stream_id: stream_id.clone(),
                sample_rate: geometry.sample_rate,
                channels: geometry.channels,
                model: config.client.model.clone(),
            },
        })
        .await;
    let mut resampler = Pcm16Resampler::new(STREAM_SURFACE_SAMPLE_RATE, geometry.sample_rate);
    let mut policy = StreamPolicy::new(config.policy.clone());
    let mut pending_pcm: Vec<u8> = Vec::new();
    let mut start_frame = 0u64;
    let mut last_acked_seq = 0u64;
    let mut transcript_events = 0u64;
    let mut activity_events = 0u64;
    let mut observation_events = 0u64;
    loop {
        let now_ms = started.elapsed().as_millis() as u64;
        match policy.decide(now_ms) {
            PolicyDecision::Continue => {}
            PolicyDecision::Commit { reason } => {
                let _ = conn.cancel(Some(reason)).await;
                return Some(StreamNotice::Commit {
                    reason: reason.to_owned(),
                    elapsed_ms: now_ms,
                    stream_id: stream_id.clone(),
                    transcript_events,
                    activity_events,
                    observation_events,
                });
            }
            PolicyDecision::Cancel { reason } => {
                let _ = conn.cancel(Some(reason)).await;
                return Some(StreamNotice::Cancel {
                    reason: reason.to_owned(),
                    stream_id: Some(stream_id.clone()),
                });
            }
        }

        // Forward buffered audio whenever input credit is available.
        while !pending_pcm.is_empty() && conn.input_credit() > 0 {
            let available_frames = (pending_pcm.len() / 2) as u64;
            let frames = conn
                .input_credit()
                .min(available_frames)
                .min(MAX_AUDIO_FRAME_FRAMES);
            if frames == 0 {
                break;
            }
            let bytes = frames as usize * 2;
            if let Err(err) = conn.send_audio(start_frame, &pending_pcm[..bytes]).await {
                return Some(StreamNotice::Error {
                    message: format!("stream audio send failed: {err}"),
                    stream_id: Some(stream_id.clone()),
                    transcript_events,
                    activity_events,
                    observation_events,
                });
            }
            start_frame += frames;
            pending_pcm.drain(..bytes);
        }

        let wait_ms = match policy.next_deadline_ms() {
            Some(deadline) => deadline
                .saturating_sub(now_ms)
                .clamp(1, MAX_POLICY_SLEEP_MS),
            None => MAX_POLICY_SLEEP_MS,
        };
        let event = tokio::select! {
            biased;
            audio = audio_rx.recv() => LoopEvent::Audio(audio),
            message = conn.next_message() => LoopEvent::Message(message),
            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => LoopEvent::Tick,
        };
        match event {
            LoopEvent::Audio(Some(pcm24)) => {
                let pcm16 = resampler.process(&pcm24);
                pending_pcm.extend_from_slice(&pcm16);
            }
            LoopEvent::Audio(None) => {
                let _ = conn.cancel(Some("session_closed")).await;
                return None;
            }
            LoopEvent::Tick => {}
            LoopEvent::Message(Ok(Some(message))) => match message {
                StreamServerMessage::InputCredit { .. } | StreamServerMessage::Pong => {}
                StreamServerMessage::Transcript(event) => {
                    transcript_events += 1;
                    last_acked_seq = last_acked_seq.max(event.seq);
                    policy.on_transcript(now_ms, &event.text);
                    if let Err(err) = conn.send_ack(last_acked_seq).await {
                        return Some(StreamNotice::Error {
                            message: format!("stream ack failed: {err}"),
                            stream_id: Some(stream_id.clone()),
                            transcript_events,
                            activity_events,
                            observation_events,
                        });
                    }
                }
                StreamServerMessage::Activity(event) => {
                    activity_events += 1;
                    last_acked_seq = last_acked_seq.max(event.seq);
                    policy.on_activity(now_ms, event.speech_probability);
                    if let Err(err) = conn.send_ack(last_acked_seq).await {
                        return Some(StreamNotice::Error {
                            message: format!("stream ack failed: {err}"),
                            stream_id: Some(stream_id.clone()),
                            transcript_events,
                            activity_events,
                            observation_events,
                        });
                    }
                }
                StreamServerMessage::Observation(event) => {
                    observation_events += 1;
                    last_acked_seq = last_acked_seq.max(event.seq);
                    policy.on_observation(now_ms, &event.name, event.value);
                    if let Err(err) = conn.send_ack(last_acked_seq).await {
                        return Some(StreamNotice::Error {
                            message: format!("stream ack failed: {err}"),
                            stream_id: Some(stream_id.clone()),
                            transcript_events,
                            activity_events,
                            observation_events,
                        });
                    }
                }
                StreamServerMessage::Completed(_done) => {
                    return Some(StreamNotice::Commit {
                        reason: "stream_completed".to_owned(),
                        elapsed_ms: now_ms,
                        stream_id: stream_id.clone(),
                        transcript_events,
                        activity_events,
                        observation_events,
                    });
                }
                StreamServerMessage::Error(event) => {
                    return Some(StreamNotice::Error {
                        message: format!("{}: {}", event.code, event.message),
                        stream_id: Some(stream_id.clone()),
                        transcript_events,
                        activity_events,
                        observation_events,
                    });
                }
                StreamServerMessage::Cancelled { .. } => {
                    return Some(StreamNotice::Error {
                        message: "stream was cancelled by server".to_owned(),
                        stream_id: Some(stream_id.clone()),
                        transcript_events,
                        activity_events,
                        observation_events,
                    });
                }
            },
            LoopEvent::Message(Ok(None)) => {
                return Some(StreamNotice::Error {
                    message: "stream closed by server".to_owned(),
                    stream_id: Some(stream_id.clone()),
                    transcript_events,
                    activity_events,
                    observation_events,
                });
            }
            LoopEvent::Message(Err(err)) => {
                return Some(StreamNotice::Error {
                    message: format!("stream connection failed: {err}"),
                    stream_id: Some(stream_id.clone()),
                    transcript_events,
                    activity_events,
                    observation_events,
                });
            }
        }
    }
}
