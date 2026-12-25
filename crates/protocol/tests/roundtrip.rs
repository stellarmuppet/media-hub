use media_hub_protocol::*;
use serde_json::json;

#[test]
fn ids_serialize_transparently() {
    let id = TraceId::new("tr-1");
    assert_eq!(serde_json::to_string(&id).unwrap(), "\"tr-1\"");
    let back: TraceId = serde_json::from_str("\"tr-1\"").unwrap();
    assert_eq!(back, id);
    let stream = StreamId::new(7);
    assert_eq!(serde_json::to_string(&stream).unwrap(), "7");
}

#[test]
fn rpc_request_roundtrip() {
    let req = RpcRequest::new(
        RpcId::Number(1),
        methods::SYSTEM_STATUS,
        Some(json!({"verbose": true})),
    );
    let text = serde_json::to_string(&req).unwrap();
    let back: RpcRequest = serde_json::from_str(&text).unwrap();
    assert_eq!(back, req);
    assert_eq!(back.jsonrpc, "2.0");
}

#[test]
fn rpc_request_without_params_roundtrip() {
    let req = RpcRequest::new(RpcId::String("abc".into()), methods::TRACE_LAST, None);
    let text = serde_json::to_string(&req).unwrap();
    assert!(!text.contains("params"));
    let back: RpcRequest = serde_json::from_str(&text).unwrap();
    assert_eq!(back, req);
}

#[test]
fn rpc_success_and_failure_roundtrip() {
    let success = RpcResponse::Success(RpcSuccess {
        jsonrpc: "2.0".into(),
        id: RpcId::Number(4),
        result: json!({"ok": true}),
    });
    let text = serde_json::to_string(&success).unwrap();
    assert_eq!(serde_json::from_str::<RpcResponse>(&text).unwrap(), success);

    let error = RpcError::new(ErrorCode::NotFound, "no such role").with_hint("check models.roles");
    let failure = RpcResponse::Failure(RpcFailure {
        jsonrpc: "2.0".into(),
        id: RpcId::Number(4),
        error: error.clone(),
    });
    let text = serde_json::to_string(&failure).unwrap();
    let back: RpcResponse = serde_json::from_str(&text).unwrap();
    assert_eq!(back, failure);
    match back {
        RpcResponse::Failure(f) => {
            assert_eq!(f.error, error);
            assert_eq!(f.error.error_code(), Some(ErrorCode::NotFound));
            assert_eq!(f.error.code, -32001);
            assert_eq!(f.error.data.as_ref().unwrap().code, "not_found");
            assert_eq!(f.error.hint(), Some("check models.roles"));
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn error_codes_roundtrip_strings() {
    let codes = [
        ErrorCode::ParseError,
        ErrorCode::InvalidRequest,
        ErrorCode::MethodNotFound,
        ErrorCode::InvalidParams,
        ErrorCode::Internal,
        ErrorCode::Usage,
        ErrorCode::NotFound,
        ErrorCode::Conflict,
        ErrorCode::BackendUnavailable,
    ];
    for code in codes {
        assert_eq!(ErrorCode::from_code(code.as_str()), Some(code));
        let err = RpcError::new(code, "msg");
        assert_eq!(err.code, code.numeric());
        assert_eq!(err.error_code(), Some(code));
    }
    assert_eq!(ErrorCode::from_code("nope"), None);
}

#[test]
fn notification_roundtrip() {
    let note = RpcNotification {
        jsonrpc: "2.0".into(),
        method: "event".into(),
        params: Some(json!({"kind": "system.started"})),
    };
    let text = serde_json::to_string(&note).unwrap();
    let back: RpcNotification = serde_json::from_str(&text).unwrap();
    assert_eq!(back, note);
}

#[test]
fn event_roundtrip_with_optional_fields_omitted() {
    let event = Event {
        ts_mono_ms: 12,
        ts_wall: 1_766_000_000_000,
        session_id: None,
        turn_id: None,
        generation: 0,
        trace_id: Some(TraceId::new("tr-1")),
        kind: KIND_SYSTEM_RELOAD.to_owned(),
        payload: json!({"path": "/tmp/config.toml"}),
    };
    let text = serde_json::to_string(&event).unwrap();
    assert!(!text.contains("session_id"));
    assert!(!text.contains("turn_id"));
    let back: Event = serde_json::from_str(&text).unwrap();
    assert_eq!(back, event);
}

#[test]
fn event_log_header_roundtrip() {
    let header = EventLogHeader::new("media-hub 0.1.0", 1_766_000_000_000, EVENT_SCHEMA_VERSION);
    let value = serde_json::to_value(&header).unwrap();
    assert_eq!(value["type"], "log_header");
    assert_eq!(value["schema_version"], 1);
    let back: EventLogHeader = serde_json::from_value(value).unwrap();
    assert_eq!(back, header);
}

#[test]
fn decision_outcome_roundtrip() {
    let outcome = DecisionOutcome {
        name: templates::BARGE_IN.to_owned(),
        kind: DecisionType::Choice,
        choice: Some("interrupt".into()),
        probabilities: [
            ("interrupt".to_owned(), 0.91),
            ("backchannel".to_owned(), 0.06),
            ("noise".to_owned(), 0.03),
        ]
        .into_iter()
        .collect(),
        score: None,
        model: Some("systemone:laya".into()),
        threshold: Some(0.8),
        branch: "interrupt".into(),
        fallback: false,
    };
    let text = serde_json::to_string(&outcome).unwrap();
    let back: DecisionOutcome = serde_json::from_str(&text).unwrap();
    assert_eq!(back, outcome);
    assert_eq!(back.kind, DecisionType::Choice);
}

#[test]
fn surface_frame_header_encode_decode() {
    let header = SurfaceFrameHeader::new(
        SurfaceFrameKind::Output,
        1,
        24_000,
        StreamId::new(9),
        3,
        48_000 * 5,
    );
    let bytes = header.encode();
    assert_eq!(bytes.len(), SURFACE_HEADER_BYTES);
    assert_eq!(bytes[0], SURFACE_FRAME_VERSION);
    assert_eq!(bytes[1], 2);
    assert_eq!(bytes[2], 1);
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 24_000);
    assert_eq!(
        u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        240_000
    );
    assert_eq!(SurfaceFrameHeader::decode(&bytes).unwrap(), header);
}

#[test]
fn surface_frame_header_rejects_bad_input() {
    assert_eq!(
        SurfaceFrameHeader::decode(&[0u8; 10]).unwrap_err(),
        SurfaceFrameError::Truncated(10)
    );
    let mut bytes =
        SurfaceFrameHeader::new(SurfaceFrameKind::Input, 1, 16_000, StreamId::new(1), 0, 0)
            .encode();
    bytes[0] = 9;
    assert_eq!(
        SurfaceFrameHeader::decode(&bytes).unwrap_err(),
        SurfaceFrameError::Version(9)
    );
    bytes[0] = SURFACE_FRAME_VERSION;
    bytes[1] = 7;
    assert_eq!(
        SurfaceFrameHeader::decode(&bytes).unwrap_err(),
        SurfaceFrameError::Kind(7)
    );
    bytes[1] = 1;
    bytes[2] = 4;
    assert_eq!(
        SurfaceFrameHeader::decode(&bytes).unwrap_err(),
        SurfaceFrameError::Format(4)
    );
}
