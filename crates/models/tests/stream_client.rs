//! Scripted fake `loom.stream.v1` WebSocket server tests for the streaming
//! recognition client: open/geometry/credits, resampled binary PCM frames,
//! typed events + acks, EOF/completed stats, and protocol errors.

use futures_util::{SinkExt, StreamExt};
use media_hub_models::stream::{
    Pcm16Resampler, StreamClientConfig, StreamServerMessage, STREAM_AUDIO_HEADER_BYTES,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

async fn send_json<S>(ws: &mut S, value: Value)
where
    S: SinkExt<Message> + Unpin,
    <S as futures_util::Sink<Message>>::Error: std::fmt::Debug,
{
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn stream_client_open_audio_events_ack_eof_completed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        // stream.open
        let open = match ws.next().await.unwrap().unwrap() {
            Message::Text(text) => serde_json::from_str::<Value>(text.as_str()).unwrap(),
            other => panic!("expected stream.open, got {other:?}"),
        };
        assert_eq!(open["type"], "stream.open");
        assert_eq!(open["model"], "moonshine");
        assert_eq!(open["language"], "en");
        assert_eq!(open["outputs"], json!(["transcript"]));
        assert_eq!(open["input"]["sample_rate"], 16000);
        assert_eq!(open["input"]["channels"], 1);
        assert_eq!(open["input"]["format"], "pcm16le");

        send_json(
            &mut ws,
            json!({
                "type": "opened",
                "protocol": "loom.stream.v1",
                "stream_id": "s-test",
                "request_id": open["request_id"],
                "model": "moonshine",
                "outputs": ["transcript"],
                "stream_geometry": {"sample_rate": 16000, "channels": 1, "format": "pcm16le"},
                "limits": {"max_input_frames": 655360, "input_credit_frames": 1000, "max_unacked_events": 64}
            }),
        )
        .await;
        send_json(&mut ws, json!({"type": "input.credit", "frames": 1000})).await;

        let mut expected_start = 0u64;
        let mut total_frames = 0u64;
        let mut acks = 0u64;
        let mut sent_events = false;
        loop {
            let message = ws.next().await.unwrap().unwrap();
            match message {
                Message::Binary(bytes) => {
                    assert!(bytes.len() > STREAM_AUDIO_HEADER_BYTES);
                    assert_eq!(bytes[0], 1);
                    assert_eq!(bytes[1], 1);
                    assert_eq!(bytes[2], 1);
                    assert_eq!(bytes[3], 1);
                    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 16000);
                    let start = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
                    assert_eq!(start, expected_start);
                    let frames = (bytes.len() - STREAM_AUDIO_HEADER_BYTES) as u64 / 2;
                    assert!(frames > 0);
                    expected_start += frames;
                    total_frames += frames;
                    send_json(&mut ws, json!({"type": "input.credit", "frames": frames})).await;
                    if !sent_events {
                        sent_events = true;
                        send_json(
                            &mut ws,
                            json!({"type": "transcript", "seq": 1, "segment_id": 0, "revision": 1, "final": false, "text": "hello", "begin_frame": 0, "end_frame": total_frames}),
                        )
                        .await;
                        send_json(
                            &mut ws,
                            json!({"type": "activity", "seq": 2, "begin_frame": 0, "end_frame": total_frames, "speech_probability": 0.9}),
                        )
                        .await;
                        send_json(
                            &mut ws,
                            json!({"type": "observation", "seq": 3, "name": "turn_complete", "value": 0.9, "frame": total_frames, "window": {"begin_frame": 0, "end_frame": total_frames}}),
                        )
                        .await;
                    }
                }
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str()).unwrap();
                    match value["type"].as_str() {
                        Some("events.ack") => {
                            acks = acks.max(value["up_to_seq"].as_u64().unwrap());
                        }
                        Some("input.eof") => {
                            assert!(acks >= 3, "expected acks before EOF, got {acks}");
                            send_json(
                                &mut ws,
                                json!({"type": "transcript", "seq": 4, "segment_id": 0, "revision": 2, "final": true, "text": "hello world", "begin_frame": 0, "end_frame": total_frames}),
                            )
                            .await;
                            send_json(
                                &mut ws,
                                json!({"type": "completed", "stream_id": "s-test", "input_frames": total_frames, "transcript": "hello world", "statistics": {"event_count": 4, "input_frames": total_frames}}),
                            )
                            .await;
                            break;
                        }
                        other => panic!("unexpected client message {other:?}: {value}"),
                    }
                }
                other => panic!("unexpected WS message {other:?}"),
            }
        }
    });

    let config = StreamClientConfig {
        endpoint: format!("ws://{addr}"),
        model: "moonshine".to_owned(),
        language: Some("en".to_owned()),
        prompt: None,
        outputs: Some(vec!["transcript".to_owned()]),
        ..StreamClientConfig::default()
    };
    let mut conn = config.connect().await.unwrap();
    assert_eq!(conn.stream_id(), "s-test");
    assert_eq!(conn.geometry().sample_rate, 16000);
    assert_eq!(conn.limits().max_input_frames, 655_360);

    let first = conn.next_message().await.unwrap().unwrap();
    match first {
        StreamServerMessage::InputCredit { frames } => {
            assert_eq!(frames, 1000);
            assert_eq!(conn.input_credit(), 1000);
        }
        other => panic!("expected input.credit, got {other:?}"),
    }

    // 24 kHz mono surface PCM16 -> 16 kHz model PCM16 via the shared resampler.
    let mut pcm24 = Vec::new();
    for index in 0..2400i32 {
        let sample = ((index as f64 * 0.1).sin() * 12000.0) as i16;
        pcm24.extend_from_slice(&sample.to_le_bytes());
    }
    let mut resampler = Pcm16Resampler::new(24_000, 16_000);
    let mut pcm16 = resampler.process(&pcm24);
    pcm16.extend_from_slice(&resampler.finish());
    assert!(!pcm16.is_empty());

    // Send within credit, then drain credits/events and ack them.
    let first_bytes = (conn.input_credit() as usize * 2).min(pcm16.len());
    conn.send_audio(0, &pcm16[..first_bytes]).await.unwrap();
    let mut start_frame = (first_bytes / 2) as u64;
    let mut last_seq = 0u64;
    while last_seq < 3 {
        let message = conn.next_message().await.unwrap().unwrap();
        match message {
            StreamServerMessage::InputCredit { .. } => {}
            StreamServerMessage::Transcript(event) => {
                assert!(!event.final_segment);
                assert_eq!(event.text, "hello");
                last_seq = last_seq.max(event.seq);
                conn.send_ack(last_seq).await.unwrap();
            }
            StreamServerMessage::Activity(event) => {
                assert_eq!(event.speech_probability, 0.9);
                last_seq = last_seq.max(event.seq);
                conn.send_ack(last_seq).await.unwrap();
            }
            StreamServerMessage::Observation(event) => {
                assert_eq!(event.name, "turn_complete");
                assert_eq!(event.value, 0.9);
                last_seq = last_seq.max(event.seq);
                conn.send_ack(last_seq).await.unwrap();
            }
            other => panic!("unexpected message {other:?}"),
        }
    }

    let mut offset = first_bytes;
    while offset < pcm16.len() {
        let remaining_frames = (pcm16.len() - offset) as u64 / 2;
        let frames = remaining_frames.min(conn.input_credit()).min(300);
        assert!(frames > 0);
        let end = offset + frames as usize * 2;
        conn.send_audio(start_frame, &pcm16[offset..end])
            .await
            .unwrap();
        start_frame += frames;
        offset = end;
    }
    conn.send_eof().await.unwrap();
    let mut completed = None;
    while let Some(message) = conn.next_message().await.unwrap() {
        match message {
            StreamServerMessage::Transcript(event) => {
                assert!(event.final_segment);
                assert_eq!(event.text, "hello world");
                conn.send_ack(event.seq).await.unwrap();
            }
            StreamServerMessage::InputCredit { .. } => {}
            StreamServerMessage::Completed(done) => {
                completed = Some(done);
                break;
            }
            other => panic!("unexpected trailing message {other:?}"),
        }
    }
    let completed = completed.expect("completed message");
    assert_eq!(completed.transcript, "hello world");
    assert_eq!(completed.statistics["event_count"], 4);
    assert!(completed.input_frames.unwrap() > 0);
    conn.close().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn stream_client_surfaces_open_error_and_flow_control() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _open = ws.next().await.unwrap().unwrap();
        send_json(
            &mut ws,
            json!({"type": "error", "code": "model_not_found", "message": "unknown model", "retryable": false}),
        )
        .await;
    });
    let config = StreamClientConfig {
        endpoint: format!("ws://{addr}"),
        model: "missing".to_owned(),
        ..StreamClientConfig::default()
    };
    let err = config.connect().await.err().expect("open error");
    assert!(matches!(
        err,
        media_hub_models::StreamError::Server { code, .. } if code == "model_not_found"
    ));
    server.await.unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _open = ws.next().await.unwrap().unwrap();
        send_json(
            &mut ws,
            json!({
                "type": "opened",
                "protocol": "loom.stream.v1",
                "stream_id": "s-flow",
                "request_id": "r",
                "model": "fixture",
                "outputs": ["transcript"],
                "stream_geometry": {"sample_rate": 16000, "channels": 1, "format": "pcm16le"},
                "limits": {"max_input_frames": 100, "input_credit_frames": 4, "max_unacked_events": 8}
            }),
        )
        .await;
        send_json(&mut ws, json!({"type": "input.credit", "frames": 2})).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    });
    let config = StreamClientConfig {
        endpoint: format!("ws://{addr}"),
        model: "fixture".to_owned(),
        ..StreamClientConfig::default()
    };
    let mut conn = config.connect().await.unwrap();
    let _ = conn.next_message().await.unwrap();
    assert_eq!(conn.input_credit(), 2);
    let err = conn.send_audio(0, &[0u8; 6]).await.unwrap_err();
    assert!(matches!(err, media_hub_models::StreamError::FlowControl(_)));
    drop(conn);
    server.await.unwrap();
}
