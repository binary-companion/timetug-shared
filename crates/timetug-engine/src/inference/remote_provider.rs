//! Remote decision providers (TimeTug #169, ADR 0024 in `timetug`): OpenAI, Anthropic and TypeSafe's Jev through
//! the `inference-connectors` adapters. The adapters translate the protocol; the host's [`RemoteTransport`] does the
//! HTTPS and attaches the credential, so no key ever enters the engine. A remote provider is registered in the
//! runtime registry like any other and is selectable and dispatched only while the host has recorded consent for it.

use std::sync::Arc;

use async_trait::async_trait;
use inference_connectors::BoxFuture;
use inference_connectors::remote::{
    RemoteConfig, RemoteProvider, Transport, TransportError, TransportRequest, TransportResponse,
};

/// The wire protocol of a remote provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteProtocol {
    /// OpenAI Responses API with Structured Outputs.
    OpenAi,
    /// Anthropic Messages API with Structured Outputs.
    Anthropic,
    /// TypeSafe System One (`/v1/systemone`).
    Jev,
}

/// A remote provider instance with its one model. No credential and no display name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRegistration {
    /// Opaque, stable provider identifier.
    pub provider_id: String,
    /// Configuration revision. Raise it when the endpoint or protocol changes: it is part of the verdict cache
    /// identity, the endpoint is not.
    pub revision: u32,
    /// The wire protocol.
    pub protocol: RemoteProtocol,
    /// The full `https://` request URL, without credentials.
    pub endpoint: String,
    /// The model identifier sent on the wire.
    pub model_id: String,
}

/// One HTTPS `POST` for the host to send. It carries protocol headers only.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteRequest {
    /// The registered endpoint.
    pub url: String,
    /// Protocol headers, names lowercase. Never a credential.
    pub headers: Vec<(String, String)>,
    /// The JSON body, which holds event titles: keep it out of logs.
    pub body: Vec<u8>,
}

/// Shows the URL and the body length only.
impl std::fmt::Debug for RemoteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRequest")
            .field("url", &self.url)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// What the host got back.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteResponse {
    /// The HTTP status.
    pub status: u16,
    /// The response body.
    pub body: Vec<u8>,
}

/// Shows the status and the body length only.
impl std::fmt::Debug for RemoteResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Why the host got no response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTransportError {
    /// The destination could not be reached, or the host's own limit refused to send.
    Unavailable,
    /// The exchange failed part-way, or no credential could be attached.
    Failed,
}

/// The host's HTTPS client. It attaches the provider's credential, sends it only to the request's host (no redirect
/// elsewhere) and abandons the exchange when the returned future is dropped.
#[async_trait]
pub trait RemoteTransport: Send + Sync {
    /// Sends one request.
    async fn send(&self, request: RemoteRequest) -> Result<RemoteResponse, RemoteTransportError>;
}

/// What a connection test found. The host's transport saw the status, so it can say more (bad key, rate limit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTestOutcome {
    /// The provider answered with one of the offered choices.
    Succeeded,
    /// The destination could not be reached.
    Unreachable,
    /// A non-success status, a provider error object or a broken exchange.
    ProviderError,
    /// A reply that was a refusal or not one of the offered choices.
    BadReply,
    /// No answer within the time budget, or the test was cancelled.
    TimedOut,
}

struct HostTransport(Arc<dyn RemoteTransport>);

impl Transport for HostTransport {
    fn send(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'_, Result<TransportResponse, TransportError>> {
        Box::pin(async move {
            let request = RemoteRequest {
                url: request.url,
                headers: request.headers,
                body: request.body,
            };
            match self.0.send(request).await {
                Ok(response) => Ok(TransportResponse {
                    status: response.status,
                    headers: Vec::new(),
                    body: response.body,
                }),
                Err(RemoteTransportError::Unavailable) => Err(TransportError::Unavailable),
                Err(RemoteTransportError::Failed) => Err(TransportError::Failed),
            }
        })
    }
}

/// The registry's immutable view of one remote instance.
pub(crate) struct RemoteBackend {
    protocol: RemoteProtocol,
    config: RemoteConfig,
    transport: Arc<dyn RemoteTransport>,
}

impl RemoteBackend {
    /// `None` when the endpoint or an identifier is not acceptable.
    pub(crate) fn new(
        registration: &RemoteRegistration,
        transport: Arc<dyn RemoteTransport>,
    ) -> Option<RemoteBackend> {
        let config = RemoteConfig::new(&registration.endpoint, &registration.model_id)
            .ok()?
            .with_provider_id(&registration.provider_id)
            .ok()?;
        Some(RemoteBackend {
            protocol: registration.protocol,
            config,
            transport,
        })
    }

    /// The connector adapter for one dispatch.
    pub(crate) fn provider(&self) -> RemoteProvider {
        let config = self.config.clone();
        let transport = Arc::new(HostTransport(self.transport.clone()));
        match self.protocol {
            RemoteProtocol::OpenAi => RemoteProvider::openai(config, transport),
            RemoteProtocol::Anthropic => RemoteProvider::anthropic(config, transport),
            RemoteProtocol::Jev => RemoteProvider::jev(config, transport),
        }
    }
}
