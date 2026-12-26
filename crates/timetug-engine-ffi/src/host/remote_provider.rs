//! Owned values for remote providers (TimeTug #169): the registration and the host's HTTPS callback. The host
//! attaches the credential inside its callback; no key crosses this boundary.
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use timetug_engine::inference::remote_provider as engine;

/// The wire protocol of a remote provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteProtocol {
    /// OpenAI Responses API with Structured Outputs.
    OpenAi,
    /// Anthropic Messages API with Structured Outputs.
    Anthropic,
    /// TypeSafe System One.
    Jev,
}

/// A remote provider instance with its one model.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RemoteProviderRegistration {
    /// Opaque, stable provider identifier.
    pub provider_id: String,
    /// Configuration revision; raise it when the endpoint or protocol changes.
    pub revision: u32,
    /// The wire protocol.
    pub protocol: RemoteProtocol,
    /// The full `https://` request URL, without credentials.
    pub endpoint: String,
    /// The model identifier sent on the wire.
    pub model_id: String,
}

/// One HTTPS `POST` for the host to send. The body holds event titles: keep it out of logs.
#[derive(Clone, uniffi::Record)]
pub struct RemoteRequest {
    /// The registered endpoint.
    pub url: String,
    /// Protocol headers. The host adds the credential header.
    pub headers: HashMap<String, String>,
    /// The JSON body.
    pub body: Vec<u8>,
}

/// What the host got.
#[derive(Clone, uniffi::Enum)]
pub enum RemoteReply {
    /// An HTTP response, whatever its status.
    Response {
        /// The status.
        status: u16,
        /// The body.
        body: Vec<u8>,
    },
    /// The destination could not be reached, or the host's own limit refused to send.
    Unavailable,
    /// The exchange failed part-way, or there is no credential.
    Failed,
}

/// What a connection test found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteTestOutcome {
    /// The provider answered with one of the offered choices.
    Succeeded,
    /// The destination could not be reached.
    Unreachable,
    /// A non-success status, a provider error or a broken exchange.
    ProviderError,
    /// A refusal or a reply that was not one of the offered choices.
    BadReply,
    /// No answer in time.
    TimedOut,
}

/// The host's HTTPS client for remote providers. Send the credential only to the request's host, follow no redirect
/// elsewhere, and abandon the request when the task is cancelled.
#[uniffi::export(foreign)]
#[async_trait]
pub trait RemoteTransport: Send + Sync {
    /// Sends one request. Catch errors locally.
    async fn send(&self, request: RemoteRequest) -> RemoteReply;
}

impl From<RemoteProviderRegistration> for engine::RemoteRegistration {
    fn from(value: RemoteProviderRegistration) -> engine::RemoteRegistration {
        engine::RemoteRegistration {
            provider_id: value.provider_id,
            revision: value.revision,
            protocol: match value.protocol {
                RemoteProtocol::OpenAi => engine::RemoteProtocol::OpenAi,
                RemoteProtocol::Anthropic => engine::RemoteProtocol::Anthropic,
                RemoteProtocol::Jev => engine::RemoteProtocol::Jev,
            },
            endpoint: value.endpoint,
            model_id: value.model_id,
        }
    }
}

impl From<engine::RemoteTestOutcome> for RemoteTestOutcome {
    fn from(value: engine::RemoteTestOutcome) -> RemoteTestOutcome {
        use engine::RemoteTestOutcome as E;
        match value {
            E::Succeeded => RemoteTestOutcome::Succeeded,
            E::Unreachable => RemoteTestOutcome::Unreachable,
            E::ProviderError => RemoteTestOutcome::ProviderError,
            E::BadReply => RemoteTestOutcome::BadReply,
            E::TimedOut => RemoteTestOutcome::TimedOut,
        }
    }
}

/// Presents the host's callback to the engine as its own trait.
pub struct RemoteTransportAdapter {
    host: Arc<dyn RemoteTransport>,
}

impl RemoteTransportAdapter {
    /// Wraps the host's callback.
    pub fn new(host: Arc<dyn RemoteTransport>) -> RemoteTransportAdapter {
        RemoteTransportAdapter { host }
    }
}

#[async_trait]
impl engine::RemoteTransport for RemoteTransportAdapter {
    async fn send(
        &self,
        request: engine::RemoteRequest,
    ) -> Result<engine::RemoteResponse, engine::RemoteTransportError> {
        let request = RemoteRequest {
            url: request.url,
            headers: request.headers.into_iter().collect(),
            body: request.body,
        };
        match self.host.send(request).await {
            RemoteReply::Response { status, body } => Ok(engine::RemoteResponse { status, body }),
            RemoteReply::Unavailable => Err(engine::RemoteTransportError::Unavailable),
            RemoteReply::Failed => Err(engine::RemoteTransportError::Failed),
        }
    }
}
