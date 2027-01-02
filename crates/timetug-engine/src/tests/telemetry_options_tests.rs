//! The app's telemetry options, and how a report travels through the host's transport.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use calendar_core::failure::{Failure, Outcome};
use calendar_core::http::{HttpRequest, HttpResponse, HttpTransport};
use telemetry_core::{InvalidAppInfo, PostResponse, TransportUnavailable};

use crate::telemetry::{
    Channel, Consent, InvalidTelemetry, TelemetryHost, TelemetryOptions, install_crash_hook,
};

struct FakeHttp {
    answer: Outcome<HttpResponse>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl FakeHttp {
    fn answering(answer: Outcome<HttpResponse>) -> Arc<FakeHttp> {
        Arc::new(FakeHttp {
            answer,
            requests: Mutex::default(),
        })
    }
}

#[async_trait]
impl HttpTransport for FakeHttp {
    async fn send(&self, request: HttpRequest) -> Outcome<HttpResponse> {
        self.requests.lock().unwrap().push(request);
        self.answer.clone()
    }
}

fn options() -> TelemetryOptions {
    TelemetryOptions {
        directory: "telemetry".to_string(),
        app_version: "2.3.0".to_string(),
        os_version: "27.3".to_string(),
        channel: Channel::Direct,
        summaries: Consent::Granted,
        crash_reports: Consent::Denied,
        endpoint_override: Some("https://test.example.com".to_string()),
    }
}

fn checked(options: TelemetryOptions) -> Result<TelemetryHost, InvalidTelemetry> {
    options.into_host(FakeHttp::answering(Err(Failure::Cancelled)))
}

#[test]
fn without_another_server_reports_go_to_timetugs_own() {
    let host = checked(TelemetryOptions {
        endpoint_override: None,
        ..options()
    })
    .unwrap();
    let endpoints = host.endpoints.unwrap();
    assert_eq!(
        endpoints.summaries.as_str(),
        "https://telemetry.binarycompanion.com/v1/summary"
    );
    assert_eq!(
        endpoints.crash_reports.as_str(),
        "https://telemetry.binarycompanion.com/v1/crash"
    );
}

#[test]
fn the_paths_are_added_to_the_server() {
    for server in ["https://test.example.com", "https://test.example.com/"] {
        let host = checked(TelemetryOptions {
            endpoint_override: Some(server.to_string()),
            ..options()
        })
        .unwrap();
        let endpoints = host.endpoints.unwrap();
        assert_eq!(
            endpoints.summaries.as_str(),
            "https://test.example.com/v1/summary"
        );
        assert_eq!(
            endpoints.crash_reports.as_str(),
            "https://test.example.com/v1/crash"
        );
        assert_eq!(host.summaries, Consent::Granted);
        assert_eq!(host.crash_reports, Consent::Denied);
    }
}

#[test]
fn bad_options_are_refused() {
    let with = |change: fn(&mut TelemetryOptions)| {
        let mut options = options();
        change(&mut options);
        checked(options).err()
    };
    assert_eq!(
        with(|o| o.directory = " ".to_string()),
        Some(InvalidTelemetry::Directory)
    );
    assert_eq!(
        with(|o| o.app_version = "Lunch with Dana".to_string()),
        Some(InvalidTelemetry::App(InvalidAppInfo::Version))
    );
    assert_eq!(
        with(|o| o.os_version = "27 beta".to_string()),
        Some(InvalidTelemetry::App(InvalidAppInfo::OsVersion))
    );
    for server in [
        "http://test.example.com",
        "https://",
        "https://me@test.example.com",
        "https://test.example.com/path",
        "https://test.example.com?a=b",
    ] {
        let refused = checked(TelemetryOptions {
            endpoint_override: Some(server.to_string()),
            ..options()
        });
        assert_eq!(refused.err(), Some(InvalidTelemetry::Endpoint), "{server}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_report_is_posted_as_json_and_the_answer_is_read() {
    let headers = BTreeMap::from([("Retry-After".to_string(), " 120 ".to_string())]);
    let http = FakeHttp::answering(Ok(HttpResponse::new(429, headers, b"ignored".to_vec())));
    let host = options().into_host(http.clone()).unwrap();
    let url = host.endpoints.unwrap().summaries;
    let answer = host.transport.post(&url, b"{}".to_vec()).await;
    assert_eq!(
        answer,
        Ok(PostResponse {
            status: 429,
            retry_after_seconds: Some(120),
        })
    );
    let requests = http.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(
        requests[0].url.as_str(),
        "https://test.example.com/v1/summary"
    );
    assert_eq!(
        requests[0].headers,
        BTreeMap::from([("Content-Type".to_string(), "application/json".to_string())])
    );
    assert_eq!(requests[0].body.as_deref(), Some(b"{}".as_slice()));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_request_reached_no_server() {
    let http = FakeHttp::answering(Err(Failure::Host("offline".to_string())));
    let host = options().into_host(http).unwrap();
    let url = host.endpoints.unwrap().summaries;
    assert_eq!(
        host.transport.post(&url, Vec::new()).await,
        Err(TransportUnavailable)
    );
}

#[test]
fn the_crash_hook_refuses_bad_versions() {
    assert!(!install_crash_hook("", "2.3.0", "27.3", Channel::Direct));
    assert!(!install_crash_hook(
        "telemetry",
        "not a version",
        "27.3",
        Channel::Direct
    ));
}

/// The file that `CrashFile.Write` of the .NET wrapper leaves.
#[test]
fn a_dot_net_crash_file_is_understood() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../Conformance/Fixtures/crash-file/dot-net-1.json"
    );
    let directory = std::env::temp_dir().join(format!("tt-crash-file-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::copy(
        fixture,
        directory.join("crash-000102030405060708090a0b0c0d0e0f.json"),
    )
    .unwrap();
    let crashes = telemetry_crash::collect_crash_files(&directory);
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(crashes.len(), 1);
    assert_eq!(crashes[0].source(), telemetry_core::CrashSource::DotNet);
    let crash = crashes[0].crash();
    assert_eq!(crash.kind(), "System.InvalidOperationException");
    assert_eq!(crash.code(), Some(-2_146_233_079));
    assert_eq!(crash.frames().len(), 2);
}
