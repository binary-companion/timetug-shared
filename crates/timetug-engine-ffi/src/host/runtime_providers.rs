//! Owned values and errors for the runtime provider interface of `Engine` (TimeTug #263). Records carry opaque
//! identifiers and flags only: credentials, endpoints and display names stay in the host. The host's decision callback
//! is the existing `LocalDecisionProvider`.
use timetug_engine::inference::provider_registry as engine;

/// One model of a provider instance and whether it can answer now.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RuntimeModelRegistration {
    /// Opaque, stable model identifier.
    pub model_id: String,
    /// Whether the model can answer now; change it with `updateRuntimeModelAvailability`.
    pub available: bool,
    /// Decision ids the model supports; empty means no restriction.
    pub supported: Vec<String>,
}

/// A provider instance the host adds to a running engine.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RuntimeProviderRegistration {
    /// Opaque, stable provider identifier.
    pub provider_id: String,
    /// Configuration revision; a replacement must carry a greater one.
    pub revision: u32,
    /// Whether it runs on this device. Anything else can be managed but never selected.
    pub on_device: bool,
    /// The provider's models.
    pub models: Vec<RuntimeModelRegistration>,
}

/// The explicit selection.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RuntimeSelection {
    /// The selected provider instance.
    pub provider_id: String,
    /// The selected model.
    pub model_id: String,
}

/// What is registered and selected now.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RuntimeProviderSnapshot {
    /// Registered provider instances, ordered by identifier.
    pub providers: Vec<RuntimeProviderRegistration>,
    /// The selection, if any.
    pub selection: Option<RuntimeSelection>,
}

/// Why a runtime provider operation was refused. A refused operation changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum RuntimeProviderError {
    /// An identifier or a supported decision id is not acceptable, a model is listed twice, or a bound is exceeded.
    #[error("invalid runtime provider registration")]
    Invalid,
    /// A provider with this identifier is registered already.
    #[error("a provider with this identifier is registered already")]
    Duplicate,
    /// No provider with this identifier is registered.
    #[error("no such provider")]
    UnknownProvider,
    /// The provider has no such model.
    #[error("no such model")]
    UnknownModel,
    /// A replacement must carry a greater revision.
    #[error("the revision is not greater than the registered one")]
    StaleRevision,
    /// A provider that does not run on this device cannot be selected.
    #[error("only an on-device provider can be selected")]
    RemoteNotSupported,
    /// The model does not support the typed same-appointment decision.
    #[error("the model does not support this decision")]
    Unsupported,
    /// The engine was not built with `newWithRuntimeProviders`.
    #[error("the engine was not built with runtime providers")]
    NotRuntimeEngine,
}

impl From<engine::RuntimeProviderError> for RuntimeProviderError {
    fn from(error: engine::RuntimeProviderError) -> RuntimeProviderError {
        use engine::RuntimeProviderError as E;
        match error {
            E::Invalid => RuntimeProviderError::Invalid,
            E::Duplicate => RuntimeProviderError::Duplicate,
            E::UnknownProvider => RuntimeProviderError::UnknownProvider,
            E::UnknownModel => RuntimeProviderError::UnknownModel,
            E::StaleRevision => RuntimeProviderError::StaleRevision,
            E::RemoteNotSupported => RuntimeProviderError::RemoteNotSupported,
            E::Unsupported => RuntimeProviderError::Unsupported,
            E::NotRuntimeEngine => RuntimeProviderError::NotRuntimeEngine,
        }
    }
}

impl From<RuntimeProviderRegistration> for engine::RuntimeProvider {
    fn from(value: RuntimeProviderRegistration) -> engine::RuntimeProvider {
        engine::RuntimeProvider {
            provider_id: value.provider_id,
            revision: value.revision,
            on_device: value.on_device,
            models: value
                .models
                .into_iter()
                .map(|model| engine::RuntimeModel {
                    model_id: model.model_id,
                    available: model.available,
                    supported: model.supported,
                })
                .collect(),
        }
    }
}

impl From<engine::RuntimeProviderSnapshot> for RuntimeProviderSnapshot {
    fn from(value: engine::RuntimeProviderSnapshot) -> RuntimeProviderSnapshot {
        RuntimeProviderSnapshot {
            providers: value
                .providers
                .into_iter()
                .map(|provider| RuntimeProviderRegistration {
                    provider_id: provider.provider_id,
                    revision: provider.revision,
                    on_device: provider.on_device,
                    models: provider
                        .models
                        .into_iter()
                        .map(|model| RuntimeModelRegistration {
                            model_id: model.model_id,
                            available: model.available,
                            supported: model.supported,
                        })
                        .collect(),
                })
                .collect(),
            selection: value.selection.map(|selection| RuntimeSelection {
                provider_id: selection.provider_id,
                model_id: selection.model_id,
            }),
        }
    }
}
