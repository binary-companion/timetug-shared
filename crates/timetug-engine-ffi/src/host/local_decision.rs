//! Owned values for the host's local decision callback.
use std::sync::Arc;

use async_trait::async_trait;
use timetug_engine::inference::local_decision as engine;

use crate::values::ToEngine;

#[derive(uniffi::Record)]
pub struct LocalDecisionRegistration {
    pub provider_id: String,
    pub model_id: String,
    pub available: bool,
    pub on_device: bool,
    pub supported: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct LocalDecisionChoice {
    pub id: String,
    pub description: String,
}

#[derive(uniffi::Record)]
pub struct LocalDecisionRequest {
    pub decision_id: String,
    pub question: String,
    pub choices: Vec<LocalDecisionChoice>,
    pub evidence: Vec<String>,
    pub remaining_millis: u64,
}

#[uniffi::export(foreign)]
#[async_trait]
pub trait LocalDecisionProvider: Send + Sync {
    /// Return a choice ID. Catch errors locally and return None on failure or cancellation.
    async fn decide(&self, request: LocalDecisionRequest) -> Option<String>;
}

impl ToEngine for LocalDecisionRegistration {
    type Engine = engine::LocalDecisionRegistration;

    fn to_engine(self) -> engine::LocalDecisionRegistration {
        engine::LocalDecisionRegistration {
            provider_id: self.provider_id,
            model_id: self.model_id,
            available: self.available,
            on_device: self.on_device,
            supported: self.supported,
        }
    }
}

/// Presents the host's callback to the engine as its own trait, converting the owned request and the optional answer.
/// Holds the host's object only; the engine owns this adapter.
pub struct LocalDecisionAdapter {
    host: Arc<dyn LocalDecisionProvider>,
}

impl LocalDecisionAdapter {
    /// Wraps the host's callback.
    pub fn new(host: Arc<dyn LocalDecisionProvider>) -> LocalDecisionAdapter {
        LocalDecisionAdapter { host }
    }
}

#[async_trait]
impl engine::LocalDecisionProvider for LocalDecisionAdapter {
    async fn decide(&self, request: engine::LocalDecisionRequest) -> Option<String> {
        self.host
            .decide(LocalDecisionRequest {
                decision_id: request.decision_id,
                question: request.question,
                choices: request
                    .choices
                    .into_iter()
                    .map(|choice| LocalDecisionChoice {
                        id: choice.id,
                        description: choice.description,
                    })
                    .collect(),
                evidence: request.evidence,
                remaining_millis: request.remaining_millis,
            })
            .await
    }
}
