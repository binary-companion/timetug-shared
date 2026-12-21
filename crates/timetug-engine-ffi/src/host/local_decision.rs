//! Owned values for the host's local decision callback.
use async_trait::async_trait;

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
