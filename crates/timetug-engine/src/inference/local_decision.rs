//! An engine-owned, UniFFI-free mirror of the host's local decision provider (Shared #150).
//!
//! A host (the Swift app, through the FFI crate) hands the engine one immutable [`LocalDecisionRegistration`] and one
//! [`LocalDecisionProvider`] callback. The engine never trusts the host's own idea of eligibility: it rebuilds a
//! connector descriptor from the registration, requires the exact local shape (available, on device, every supported
//! decision id valid and, when any are listed, including the one this engine asks) and keeps the registration as a
//! capability snapshot for the engine's lifetime. A host whose provider, model, locality or availability changes
//! disables the engine and builds a new one with a fresh registration; there is no hot swap, and nothing here calls
//! the host while a store lock is held (the descriptor is read from the snapshot, never from Swift).
//!
//! Identity is the pair of opaque provider and model identifiers, never a display name.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use inference_connectors::{
    Availability, BoxFuture, ChoiceId, DecisionId, DecisionOutcome, DecisionProvider,
    DecisionRequest, ExecutionLocation, FailureReason, ProviderDescriptor, ProviderIdentity,
};

use crate::clock::DecisionTimer;

/// Longest provider or model identifier, in bytes. Identifiers are opaque labels (a reverse-DNS name, a model slug):
/// they never carry a secret, a path, an account or personal data, and they become part of the cache identity.
pub const MAX_IDENTIFIER_BYTES: usize = 128;

/// What the host says its provider is, as owned values. Immutable once handed to the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDecisionRegistration {
    /// Opaque, stable provider identifier (see `MAX_IDENTIFIER_BYTES`); never a display name.
    pub provider_id: String,
    /// Opaque, stable model identifier (see `MAX_IDENTIFIER_BYTES`); never a display name.
    pub model_id: String,
    /// Whether the provider can answer now.
    pub available: bool,
    /// Whether it runs on this device. Anything else is not eligible; there is no remote path.
    pub on_device: bool,
    /// Decision ids the provider supports; empty means no restriction. Every entry must parse.
    pub supported: Vec<String>,
}

/// One choice offered to the provider, by stable id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDecisionChoice {
    /// The choice's stable id; an answer is exactly one of these.
    pub id: String,
    /// What the choice means, for the model.
    pub description: String,
}

/// An owned request for the host. It carries only the decision vocabulary and the allowlisted evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDecisionRequest {
    /// The decision's name and version.
    pub decision_id: String,
    /// The question, which tells the model to treat evidence as data.
    pub question: String,
    /// The choices, in order.
    pub choices: Vec<LocalDecisionChoice>,
    /// Allowlisted evidence items.
    pub evidence: Vec<String>,
    /// Milliseconds left of the one monotonic budget.
    pub remaining_millis: u64,
}

/// The host callback. `None` means failure or cancellation, never an abstention; `unsure` is a real choice.
#[async_trait]
pub trait LocalDecisionProvider: Send + Sync {
    /// Answers one request with a choice id, or `None` on failure or cancellation.
    async fn decide(&self, request: LocalDecisionRequest) -> Option<String>;
}

pub(crate) fn valid_identifier(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_IDENTIFIER_BYTES
        && text.trim() == text
        && !text.chars().any(char::is_control)
}

impl LocalDecisionRegistration {
    /// The connector descriptor for this registration, or `None` when it is not exactly an available on-device
    /// provider with valid identifiers and valid supported decision ids. An invalid id is never dropped (which would
    /// read as "no restriction"): it makes the whole registration ineligible.
    pub(crate) fn descriptor(&self) -> Option<ProviderDescriptor> {
        if !self.available
            || !self.on_device
            || !valid_identifier(&self.provider_id)
            || !valid_identifier(&self.model_id)
        {
            return None;
        }
        let supported = self
            .supported
            .iter()
            .map(|id| DecisionId::parse(id).ok())
            .collect::<Option<Vec<_>>>()?;
        Some(ProviderDescriptor {
            identity: ProviderIdentity {
                provider_id: self.provider_id.clone(),
                model_id: self.model_id.clone(),
            },
            availability: Availability::Available,
            execution: ExecutionLocation::OnDevice,
            capabilities: Default::default(),
            supported,
        })
    }

    /// Whether the engine may route its typed duplicate decision to this provider.
    pub fn eligible(&self) -> bool {
        self.descriptor()
            .is_some_and(|descriptor| super::same_appointment::eligible(&descriptor))
    }
}

/// The connector-facing provider over one immutable registration. Private: the engine is the only owner. It is the
/// only place a request crosses to the host, and the only thing that crosses is what [`LocalProvider::owned`] copies.
pub(crate) struct LocalProvider {
    descriptor: ProviderDescriptor,
    callback: Arc<dyn LocalDecisionProvider>,
    /// The same monotonic timer the pass's deadline came from; remaining time is never derived from a wall time.
    timer: DecisionTimer,
}

impl LocalProvider {
    /// `None` when the registration is not eligible.
    pub(crate) fn new(
        registration: &LocalDecisionRegistration,
        callback: Arc<dyn LocalDecisionProvider>,
        timer: DecisionTimer,
    ) -> Option<LocalProvider> {
        let descriptor = registration.descriptor()?;
        super::same_appointment::eligible(&descriptor).then_some(LocalProvider {
            descriptor,
            callback,
            timer,
        })
    }

    /// The owned request for the host, copied field by field: the decision id, the question, the ordered choice ids
    /// and descriptions, exactly one allowlisted evidence item, and the whole milliseconds left of the one budget
    /// (at least 1, at most the budget). Nothing else is reachable from here: no events, URLs, accounts, notes, free
    /// prompt, tokens, absolute dates, provider identity or cache key. `None` when the request is not that shape, or
    /// its budget is already spent.
    fn owned(&self, request: &DecisionRequest) -> Option<LocalDecisionRequest> {
        let [evidence] = request.evidence.as_slice() else {
            return None;
        };
        let budget =
            Duration::from_secs(super::same_appointment::worker::TypedAdjudicator::DEADLINE);
        let left = request
            .policy
            .deadline
            .saturating_duration_since(self.timer.now())
            .min(budget);
        let remaining_millis = u64::try_from(left.as_millis())
            .ok()
            .filter(|&millis| millis > 0)?;
        Some(LocalDecisionRequest {
            decision_id: request.decision.as_str().to_owned(),
            question: request.question.clone(),
            choices: request
                .choices
                .items()
                .iter()
                .map(|choice| LocalDecisionChoice {
                    id: choice.id.0.clone(),
                    description: choice.description.clone(),
                })
                .collect(),
            evidence: vec![evidence.0.clone()],
            remaining_millis,
        })
    }
}

impl DecisionProvider for LocalProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    /// Crosses to the host once, inline in the registry's own future (no task of its own: the registry drops this
    /// future on cancellation or the deadline, which is what tells a Swift host to cancel). The answer is a vote only
    /// when it is exactly one of the offered choice ids: no trimming, no case folding, no parsing. Anything else
    /// (nil, an unknown or malformed id) is a failure with a fixed reason and no text from the host.
    fn decide<'a>(&'a self, request: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
        let identity = self.descriptor.identity.clone();
        Box::pin(async move {
            let failed = |reason| DecisionOutcome::Failed {
                reason,
                provider: Some(identity.clone()),
            };
            let Some(owned) = self.owned(request) else {
                return failed(FailureReason::Refused);
            };
            match self.callback.decide(owned).await {
                None => failed(FailureReason::ProviderError),
                Some(answer)
                    if request
                        .choices
                        .items()
                        .iter()
                        .any(|choice| choice.id.0 == answer) =>
                {
                    DecisionOutcome::Chosen {
                        choice: ChoiceId(answer),
                        provider: identity,
                    }
                }
                Some(_) => failed(FailureReason::InvalidOutput),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn base() -> LocalDecisionRegistration {
        LocalDecisionRegistration {
            provider_id: "fixture".into(),
            model_id: "synthetic".into(),
            available: true,
            on_device: true,
            supported: vec![],
        }
    }

    #[test]
    fn identifiers_are_bounded_opaque_labels() {
        let mut r = base();
        r.provider_id = "p".repeat(MAX_IDENTIFIER_BYTES);
        assert!(r.eligible());
        r.provider_id.push('p');
        assert!(!r.eligible());
        for bad in ["", " lead", "trail ", "has\nnewline", "nul\0"] {
            let mut r = base();
            r.model_id = bad.into();
            assert!(!r.eligible(), "{bad:?}");
            let mut r = base();
            r.provider_id = bad.into();
            assert!(!r.eligible(), "{bad:?}");
        }
    }

    #[test]
    fn one_invalid_supported_id_is_not_dropped_into_an_unrestricted_list() {
        let mut r = base();
        r.supported = vec!["timetug.same_appointment.v1".into(), "bad id".into()];
        assert!(r.descriptor().is_none());
        assert!(!r.eligible());
        r.supported = vec!["timetug.same_appointment.v1".into()];
        assert!(r.eligible());
    }

    #[test]
    fn exact_local_registration_only() {
        let mut r = LocalDecisionRegistration {
            provider_id: "fixture".into(),
            model_id: "synthetic".into(),
            available: true,
            on_device: true,
            supported: vec![],
        };
        assert!(r.eligible());
        r.on_device = false;
        assert!(!r.eligible());
        r.on_device = true;
        r.available = false;
        assert!(!r.eligible());
        r.available = true;
        r.supported = vec!["timetug.unrelated.v1".into()];
        assert!(!r.eligible());
        r.supported = vec!["bad id".into()];
        assert!(!r.eligible());
        r.supported.clear();
        r.model_id.clear();
        assert!(!r.eligible());
    }
}
