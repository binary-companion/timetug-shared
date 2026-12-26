//! Remote inference over the C interface (TimeTug #169, ADR 0024 in `timetug`): the `inference.provider.*` commands,
//! `service.inference.send` and `.cancel`, and `event.providerTest`. The host here is the test; nothing is sent.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::engine_support::{MessageCollector, create_test_engine, poll_sync, send, test_config};
use crate::c_interface::rust_host::{self, Handle};

fn engine(collector: &Arc<MessageCollector>, remote: bool) -> Handle {
    let handle = create_test_engine(
        collector,
        &test_config(None, json!({ "remoteInference": remote })),
    )
    .expect("an engine");
    send(handle, r#"{"v":1,"type":"start"}"#);
    poll_sync("ready", || collector.types().iter().any(|t| t == "ready"));
    handle
}

fn command(handle: Handle, id: &str, kind: &str, payload: Value) {
    let envelope = json!({ "v": 1, "type": kind, "id": id, "payload": payload });
    send(handle, &envelope.to_string());
}

fn register(handle: Handle) {
    command(
        handle,
        "register",
        "inference.provider.register",
        json!({ "providerID": "openai", "protocol": "openai", "revision": 1,
                "endpoint": "https://api.openai.com/v1/responses", "modelID": "a-model" }),
    );
}

fn consent(handle: Handle, granted: bool) {
    command(
        handle,
        "consent",
        "inference.provider.consent",
        json!({ "providerID": "openai", "granted": granted }),
    );
}

fn test_provider(handle: Handle) {
    command(
        handle,
        "test",
        "inference.provider.test",
        json!({ "providerID": "openai" }),
    );
}

fn of_type(collector: &MessageCollector, kind: &str) -> Vec<Value> {
    collector
        .envelopes()
        .into_iter()
        .filter(|e| e["type"] == kind)
        .collect()
}

fn first(collector: &MessageCollector, kind: &str) -> Value {
    poll_sync(kind, || !of_type(collector, kind).is_empty());
    of_type(collector, kind)[0].clone()
}

fn diagnostic_for(collector: &MessageCollector, id: &str) -> Value {
    let found = || {
        of_type(collector, "event.diagnostic")
            .into_iter()
            .find(|e| e["id"] == id)
    };
    poll_sync("a diagnostic", || found().is_some());
    found().unwrap()
}

fn answer(handle: Handle, request: &Value, reply: Value) {
    rust_host::reply(
        handle,
        request["id"].as_u64().unwrap(),
        Some(&reply.to_string()),
    );
}

#[test]
fn ready_advertises_remote_inference_only_when_the_flag_is_set() {
    for (flag, expected) in [(true, json!(true)), (false, Value::Null)] {
        let collector = MessageCollector::new();
        let handle = engine(&collector, flag);
        let ready = first(&collector, "ready");
        assert_eq!(
            ready["payload"]["capabilities"]["remoteInference"],
            expected
        );
        rust_host::destroy(handle);
    }
}

#[test]
fn provider_commands_are_refused_without_the_flag() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, false);
    register(handle);
    let diagnostic = diagnostic_for(&collector, "register");
    assert_eq!(
        diagnostic["payload"]["message"],
        "remote inference is not enabled"
    );
    rust_host::destroy(handle);
}

#[test]
fn a_consented_test_asks_the_host_to_send_and_reports_the_outcome() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, true);
    register(handle);
    consent(handle, true);
    test_provider(handle);

    let request = first(&collector, "service.inference.send");
    let payload = &request["payload"];
    assert_eq!(payload["providerID"], "openai");
    assert_eq!(payload["url"], "https://api.openai.com/v1/responses");
    assert!(
        payload["exchangeID"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(
        payload["headers"].get("authorization").is_none(),
        "{payload}"
    );
    let body = STANDARD.decode(payload["body"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8(body).unwrap().contains("a-model"));

    let text = json!({ "status": "completed", "output": [{ "type": "message",
        "content": [{ "type": "output_text", "text": r#"{"choice":"same"}"# }] }] });
    answer(
        handle,
        &request,
        json!({ "v": 1, "result": { "status": 200, "body": STANDARD.encode(text.to_string()) } }),
    );
    let outcome = first(&collector, "event.providerTest");
    assert_eq!(outcome["id"], "test");
    assert_eq!(
        outcome["payload"],
        json!({ "providerID": "openai", "outcome": "succeeded" })
    );
    assert!(of_type(&collector, "service.inference.cancel").is_empty());
    rust_host::destroy(handle);
}

#[test]
fn a_network_error_reply_is_unreachable() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, true);
    register(handle);
    consent(handle, true);
    test_provider(handle);
    let request = first(&collector, "service.inference.send");
    answer(
        handle,
        &request,
        json!({ "v": 1, "error": { "kind": "network", "message": "offline" } }),
    );
    assert_eq!(
        first(&collector, "event.providerTest")["payload"]["outcome"],
        "unreachable"
    );
    rust_host::destroy(handle);
}

#[test]
fn without_consent_nothing_is_sent() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, true);
    register(handle);
    test_provider(handle);
    assert_eq!(
        first(&collector, "event.providerTest")["payload"]["outcome"],
        "notAllowed"
    );
    command(
        handle,
        "select",
        "inference.provider.select",
        json!({ "providerID": "openai", "modelID": "a-model" }),
    );
    diagnostic_for(&collector, "select");
    assert!(of_type(&collector, "service.inference.send").is_empty());
    rust_host::destroy(handle);
}

#[test]
fn withdrawing_consent_tells_the_host_to_abandon_the_exchange() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, true);
    register(handle);
    consent(handle, true);
    test_provider(handle);
    let request = first(&collector, "service.inference.send");
    consent(handle, false);
    let cancel = first(&collector, "service.inference.cancel");
    assert_eq!(
        cancel["payload"]["exchangeID"],
        request["payload"]["exchangeID"]
    );
    assert_eq!(
        first(&collector, "event.providerTest")["payload"]["outcome"],
        "notAllowed"
    );
    rust_host::destroy(handle);
}

#[test]
fn a_bad_registration_is_reported() {
    let collector = MessageCollector::new();
    let handle = engine(&collector, true);
    command(
        handle,
        "bad",
        "inference.provider.register",
        json!({ "providerID": "openai", "protocol": "openai", "revision": 1,
                "endpoint": "http://plain.example.invalid", "modelID": "a-model" }),
    );
    let diagnostic = diagnostic_for(&collector, "bad");
    assert_eq!(
        diagnostic["payload"]["message"],
        "the provider registration is not valid"
    );
    rust_host::destroy(handle);
}
