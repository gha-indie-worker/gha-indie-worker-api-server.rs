use super::*;
use serde_json::json;

fn envelope(operation: Operation) -> RequestEnvelope {
    RequestEnvelope {
        contract: CONTRACT.into(),
        request_id: "request-01".into(),
        tenant_id: "tenant-01".into(),
        subject: "11111111-1111-4111-8111-111111111111".into(),
        audience: AUDIENCE.into(),
        operation,
        resource: "/builds".into(),
        payload: json!({"limit": 25}),
        dedupe_key: Some("tenant-01:request-01".into()),
    }
}

#[test]
fn nats_mode_fails_closed_without_a_url() {
    assert_eq!(
        require_nats_url(InteractionMode::Nats, None),
        Err(NatsError::MissingUrl)
    );
    assert_eq!(
        require_nats_url(InteractionMode::Nats, Some("   ")),
        Err(NatsError::MissingUrl)
    );
    assert_eq!(
        require_nats_url(InteractionMode::StatelessHttp, None),
        Ok(None)
    );
    assert_eq!(
        accept_request(
            None,
            InteractionMode::Nats,
            REQUEST_SUBJECT,
            &serde_json::to_vec(&envelope(Operation::Write)).unwrap()
        ),
        Err(NatsError::MissingUrl)
    );
}

#[test]
fn publish_and_accept_are_a_pure_envelope_round_trip() {
    let planned = publish_request(
        Some("nats://127.0.0.1:4222"),
        InteractionMode::Nats,
        &envelope(Operation::Write),
    )
    .expect("valid NATS envelope");

    assert_eq!(planned.subject, REQUEST_SUBJECT);
    assert_eq!(
        planned.subject,
        "dd.remote.web_api.gha-indie-worker.request"
    );

    let accepted = accept_request(
        Some("nats://127.0.0.1:4222"),
        InteractionMode::Nats,
        planned.subject,
        &planned.payload,
    )
    .expect("matching intake");
    assert_eq!(accepted, envelope(Operation::Write));
    assert!(!String::from_utf8_lossy(&planned.payload).contains("nats://"));
}

#[test]
fn nats_envelope_requires_a_dedupe_key() {
    let mut missing = envelope(Operation::Write);
    missing.dedupe_key = None;
    assert_eq!(
        publish_request(
            Some("nats://127.0.0.1:4222"),
            InteractionMode::Nats,
            &missing
        ),
        Err(NatsError::MissingDedupeKey)
    );
}

#[test]
fn credentials_never_appear_as_typed_nats_fields() {
    let planned = publish_request(
        Some("nats://worker:credential@nats.internal:4222"),
        InteractionMode::Nats,
        &envelope(Operation::Read),
    )
    .expect("URL userinfo is transport config, not envelope data");
    let decoded: RequestEnvelope = serde_json::from_slice(&planned.payload).expect("round-trip");
    let encoded = serde_json::to_value(&decoded).expect("json");
    assert!(encoded.get("password").is_none());
    assert!(encoded.get("token").is_none());
    assert!(encoded.get("nats_url").is_none());
    assert!(!format!("{decoded:?}").contains("credential"));
}
