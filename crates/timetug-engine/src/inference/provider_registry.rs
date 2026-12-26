//! The Shared-owned runtime provider lifecycle (TimeTug #263; design and the comparison with the library registry in
//! `docs/runtime-provider-lifecycle.md`).
//!
//! A host adds, replaces and removes provider instances while the engine runs, tracks availability per model, and
//! selects at most one model explicitly. Registration, availability, selection and consent (the engine's inference
//! switch, which is not here) are four separate facts. Nothing in this module calls the host's callback, reads a clock
//! or builds evidence, and nothing is selected by default, by order or as a fallback.
//!
//! The registry keeps the key of the one *eligible* selection (selected, registered, model available, on device or a
//! remote provider with consent, the model supports the decision) and an epoch. Whenever a change alters that key the epoch moves and the previous token
//! is cancelled, so work started under the old key is told to stop and, because the adjudicator compares epochs after
//! every await, its late answer is discarded even if the key later returns to the same value. A change that leaves the
//! key alone (another provider, a model that is not selected, an unchanged availability) never cancels anything.
//!
//! Cache identity and instances: the first registration of a provider id in an engine's lifetime keeps the published
//! identity (revision 0 is exactly the 3.2.0 id, so a host that registers the same configuration after a restart
//! reads its persisted verdicts). A registration of an id that was registered before in this lifetime and removed since
//! is a new instance: it carries an unguessable per-process tag, which no earlier lifetime, and no counter that
//! restarts with the engine, can reproduce, so it can never read a verdict of an instance that is gone. Removing or
//! replacing a first instance also purges its persisted verdicts (the engine does that; this registry only remembers
//! which ids need it before `Start`), because after a restart that instance's identity is the published one again.
//!
//! Lock order: the store's lock, then this registry's mutex, which is a leaf: it is never held across a call out.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use inference_connectors::{DecisionId, ProviderIdentity};

use super::local_decision::{LocalDecisionProvider, valid_identifier};
use super::remote_provider::{RemoteBackend, RemoteRegistration, RemoteTransport};
use super::same_appointment::DECISION;
use crate::accounts::cancellation::CancelToken;

/// Most provider instances a registry holds.
pub const MAX_RUNTIME_PROVIDERS: usize = 32;
/// Most models one provider instance lists.
pub const MAX_RUNTIME_MODELS: usize = 64;

/// One model of a runtime provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeModel {
    /// Opaque, stable model identifier (a slug, never a display name or a secret).
    pub model_id: String,
    /// Whether this model can answer now. Changed cheaply with `update_runtime_model_availability`.
    pub available: bool,
    /// Decision ids this model supports; empty means no restriction. Every entry must parse.
    pub supported: Vec<String>,
}

/// What the host says a provider instance is: opaque identifiers and flags only. Credentials, endpoints and display
/// names stay in the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeProvider {
    /// Opaque, stable provider identifier.
    pub provider_id: String,
    /// Configuration revision. A replacement must be strictly greater; it is part of the cache identity (above zero).
    pub revision: u32,
    /// Whether it runs on this device. A host callback that does not is manageable but never selectable; a remote
    /// provider (`register_remote`) is selectable while it has consent.
    pub on_device: bool,
    /// The models it offers, each with its own availability.
    pub models: Vec<RuntimeModel>,
}

/// The one explicit selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeSelection {
    /// The selected provider instance.
    pub provider_id: String,
    /// The selected model of that provider.
    pub model_id: String,
}

/// A copy of what is registered and selected, for the host and for tests. It has no callback and no evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeProviderSnapshot {
    /// Registered providers, ordered by identifier.
    pub providers: Vec<RuntimeProvider>,
    /// The selection, if any.
    pub selection: Option<RuntimeSelection>,
}

/// Why a runtime provider operation was refused. A refused operation changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeProviderError {
    /// An identifier is empty, too long, padded or has a control character; a supported decision id does not parse;
    /// a model is listed twice; or the registry or the provider is over its bound.
    Invalid,
    /// A provider with this identifier is registered already (use replace).
    Duplicate,
    /// No provider with this identifier is registered.
    UnknownProvider,
    /// The provider has no model with this identifier.
    UnknownModel,
    /// A replacement must carry a revision strictly greater than the registered one.
    StaleRevision,
    /// The provider does not run on this device and has no recorded consent, or is a host callback, which has no
    /// remote path.
    RemoteNotSupported,
    /// The model does not support the typed same-appointment decision.
    Unsupported,
    /// The engine was not built with `new_with_runtime_providers`.
    NotRuntimeEngine,
    /// The engine was stopped. `remove_runtime_provider` and `replace_runtime_provider` are refused (nothing changes):
    /// a stopped engine never writes again, so it could not make their purge durable.
    Stopped,
}

/// What a successful `remove_runtime_provider`, `replace_runtime_provider` or `flush_runtime_provider_purge` can say
/// about the persisted verdicts of the provider. The registry change itself is always complete; only the disk is in
/// question. An `Err` means nothing changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeProviderChange {
    /// The persisted dedup state was written (or already matched) after the purge: a restart cannot replay the removed
    /// instance's verdicts.
    Durable,
    /// The in-memory purge is done (or, before `Start`, remembered) but the disk may still hold the old verdicts: the
    /// write failed, or the engine has not started. A restart could replay them until a later
    /// `flush_runtime_provider_purge` returns `Durable`.
    PurgePending,
}

/// The eligible selection at one instant, with what a pass needs to send and to recognise itself later.
#[derive(Clone)]
pub(crate) struct Current {
    pub(crate) identity: ProviderIdentity,
    pub(crate) revision: u32,
    /// Set for an instance registered after an earlier one of the same provider id was removed.
    pub(crate) instance: Option<String>,
    pub(crate) supported: Vec<String>,
    pub(crate) backend: Backend,
    pub(crate) epoch: u64,
    pub(crate) cancel: CancelToken,
}

/// Where a provider's decisions are made: by the host's on-device callback, or remotely through an adapter.
#[derive(Clone)]
pub(crate) enum Backend {
    Host(Arc<dyn LocalDecisionProvider>),
    Remote(Arc<RemoteBackend>),
}

struct Entry {
    revision: u32,
    instance: Option<String>,
    on_device: bool,
    models: Vec<RuntimeModel>,
    backend: Backend,
    /// The user's consent to send to this remote instance. It is not persisted here and never survives removal or
    /// replacement, which can change the destination.
    consented: bool,
    /// Cancelled when that consent ends, for work that does not depend on the selection (a connection test).
    consent: CancelToken,
}

impl Drop for Entry {
    /// Removal and replacement drop the entry, and its consent with it.
    fn drop(&mut self) {
        self.consent.cancel();
    }
}

impl Entry {
    fn may_receive(&self) -> bool {
        match self.backend {
            Backend::Host(_) => self.on_device,
            Backend::Remote(_) => self.consented,
        }
    }
}

type Key = (String, String, u32);

struct State {
    providers: BTreeMap<String, Entry>,
    selection: Option<RuntimeSelection>,
    epoch: u64,
    cancel: CancelToken,
    /// The key of the eligible selection as of the last change.
    key: Option<Key>,
    /// Provider ids registered at least once in this lifetime (bounded; past the bound every new registration of an
    /// unseen id is treated as a re-registration, which only costs cache reuse).
    seen: BTreeSet<String>,
    /// Provider ids whose first-instance (published identity) registration was removed or replaced in this lifetime.
    /// The engine purges their persisted verdicts when it loads them (a removal before `Start` cannot purge what is
    /// not loaded yet). A subset of `seen`, so bounded by `MAX_SEEN_PROVIDERS`.
    forgotten: BTreeSet<String>,
    /// Per-process random tag and a counter: unique across instances of this and of every other lifetime.
    salt: u64,
    instances: u64,
}

const MAX_SEEN_PROVIDERS: usize = 1024;

/// The registry. Interior mutability behind one leaf mutex so every operation is synchronous and cheap.
pub(crate) struct ProviderRegistry {
    state: Mutex<State>,
}

fn supports(model: &RuntimeModel) -> bool {
    model.supported.is_empty() || model.supported.iter().any(|id| id == DECISION)
}

fn validate(provider: &RuntimeProvider) -> Result<(), RuntimeProviderError> {
    if !valid_identifier(&provider.provider_id) || provider.models.len() > MAX_RUNTIME_MODELS {
        return Err(RuntimeProviderError::Invalid);
    }
    let mut seen = BTreeSet::new();
    for model in &provider.models {
        let supported_parse = model
            .supported
            .iter()
            .all(|id| DecisionId::parse(id).is_ok());
        if !valid_identifier(&model.model_id) || !supported_parse || !seen.insert(&model.model_id) {
            return Err(RuntimeProviderError::Invalid);
        }
    }
    Ok(())
}

impl State {
    fn eligible_key(&self) -> Option<Key> {
        let selection = self.selection.as_ref()?;
        let entry = self.providers.get(&selection.provider_id)?;
        let model = entry
            .models
            .iter()
            .find(|model| model.model_id == selection.model_id)?;
        (entry.may_receive() && model.available && supports(model)).then(|| {
            (
                selection.provider_id.clone(),
                selection.model_id.clone(),
                entry.revision,
            )
        })
    }

    /// Recomputes the eligible key. A different key moves the epoch and cancels what ran under the old one. Returns
    /// whether it changed, which is what the engine must react to.
    fn settle(&mut self) -> bool {
        let key = self.eligible_key();
        if key == self.key {
            return false;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.key = key;
        true
    }
}

impl ProviderRegistry {
    pub(crate) fn new() -> Arc<ProviderRegistry> {
        Arc::new(ProviderRegistry {
            state: Mutex::new(State {
                providers: BTreeMap::new(),
                selection: None,
                epoch: 0,
                cancel: CancelToken::new(),
                key: None,
                seen: BTreeSet::new(),
                forgotten: BTreeSet::new(),
                salt: RandomState::new().build_hasher().finish(),
                instances: 0,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Each mutation returns whether the eligible selection changed.
    pub(crate) fn register(
        &self,
        provider: RuntimeProvider,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<bool, RuntimeProviderError> {
        self.insert(provider, Backend::Host(callback))
    }

    /// Adds a remote provider with its one model, without consent.
    pub(crate) fn register_remote(
        &self,
        registration: RemoteRegistration,
        transport: Arc<dyn RemoteTransport>,
    ) -> Result<bool, RuntimeProviderError> {
        let backend =
            RemoteBackend::new(&registration, transport).ok_or(RuntimeProviderError::Invalid)?;
        let provider = RuntimeProvider {
            provider_id: registration.provider_id,
            revision: registration.revision,
            on_device: false,
            models: vec![RuntimeModel {
                model_id: registration.model_id,
                available: true,
                supported: Vec::new(),
            }],
        };
        self.insert(provider, Backend::Remote(Arc::new(backend)))
    }

    /// Records or withdraws consent for one remote instance.
    pub(crate) fn set_remote_consent(
        &self,
        provider_id: &str,
        granted: bool,
    ) -> Result<bool, RuntimeProviderError> {
        let mut state = self.lock();
        let entry = state
            .providers
            .get_mut(provider_id)
            .ok_or(RuntimeProviderError::UnknownProvider)?;
        if !matches!(entry.backend, Backend::Remote(_)) {
            return Err(RuntimeProviderError::RemoteNotSupported);
        }
        entry.consented = granted;
        if !granted {
            entry.consent.cancel();
            entry.consent = CancelToken::new();
        }
        Ok(state.settle())
    }

    /// A consented remote instance, its identity and the token cancelled when the consent ends, whether or not it is
    /// selected (for a connection test).
    pub(crate) fn consented_remote(
        &self,
        provider_id: &str,
    ) -> Result<(Arc<RemoteBackend>, ProviderIdentity, CancelToken), RuntimeProviderError> {
        let state = self.lock();
        let entry = state
            .providers
            .get(provider_id)
            .ok_or(RuntimeProviderError::UnknownProvider)?;
        match (&entry.backend, entry.consented, entry.models.first()) {
            (Backend::Remote(backend), true, Some(model)) => Ok((
                backend.clone(),
                ProviderIdentity {
                    provider_id: provider_id.to_owned(),
                    model_id: model.model_id.clone(),
                },
                entry.consent.clone(),
            )),
            _ => Err(RuntimeProviderError::RemoteNotSupported),
        }
    }

    fn insert(
        &self,
        provider: RuntimeProvider,
        backend: Backend,
    ) -> Result<bool, RuntimeProviderError> {
        validate(&provider)?;
        let mut state = self.lock();
        if state.providers.contains_key(&provider.provider_id) {
            return Err(RuntimeProviderError::Duplicate);
        }
        if state.providers.len() >= MAX_RUNTIME_PROVIDERS {
            return Err(RuntimeProviderError::Invalid);
        }
        let first = state.seen.len() < MAX_SEEN_PROVIDERS
            && state.seen.insert(provider.provider_id.clone());
        let instance = (!first).then(|| {
            state.instances += 1;
            format!("{:016x}.{}", state.salt, state.instances)
        });
        state.providers.insert(
            provider.provider_id,
            Entry {
                revision: provider.revision,
                instance,
                on_device: provider.on_device,
                models: provider.models,
                backend,
                consented: false,
                consent: CancelToken::new(),
            },
        );
        Ok(state.settle())
    }

    pub(crate) fn replace(
        &self,
        provider: RuntimeProvider,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<bool, RuntimeProviderError> {
        validate(&provider)?;
        let mut state = self.lock();
        let Some(existing) = state.providers.get(&provider.provider_id) else {
            return Err(RuntimeProviderError::UnknownProvider);
        };
        let instance = existing.instance.clone();
        if provider.revision <= existing.revision {
            return Err(RuntimeProviderError::StaleRevision);
        }
        if instance.is_none() {
            state.forgotten.insert(provider.provider_id.clone());
        }
        let selection_survives = state.selection.as_ref().is_none_or(|selection| {
            selection.provider_id != provider.provider_id
                || (provider.on_device
                    && provider
                        .models
                        .iter()
                        .any(|model| model.model_id == selection.model_id && supports(model)))
        });
        if !selection_survives {
            state.selection = None;
        }
        state.providers.insert(
            provider.provider_id,
            Entry {
                revision: provider.revision,
                instance,
                on_device: provider.on_device,
                models: provider.models,
                backend: Backend::Host(callback),
                consented: false,
                consent: CancelToken::new(),
            },
        );
        Ok(state.settle())
    }

    pub(crate) fn remove(&self, provider_id: &str) -> Result<bool, RuntimeProviderError> {
        let mut state = self.lock();
        let Some(removed) = state.providers.remove(provider_id) else {
            return Err(RuntimeProviderError::UnknownProvider);
        };
        if removed.instance.is_none() {
            state.forgotten.insert(provider_id.to_string());
        }
        if state
            .selection
            .as_ref()
            .is_some_and(|selection| selection.provider_id == provider_id)
        {
            state.selection = None;
        }
        Ok(state.settle())
    }

    pub(crate) fn update_availability(
        &self,
        provider_id: &str,
        model_id: &str,
        available: bool,
    ) -> Result<bool, RuntimeProviderError> {
        let mut state = self.lock();
        let entry = state
            .providers
            .get_mut(provider_id)
            .ok_or(RuntimeProviderError::UnknownProvider)?;
        let model = entry
            .models
            .iter_mut()
            .find(|model| model.model_id == model_id)
            .ok_or(RuntimeProviderError::UnknownModel)?;
        model.available = available;
        Ok(state.settle())
    }

    pub(crate) fn select(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<bool, RuntimeProviderError> {
        let mut state = self.lock();
        let entry = state
            .providers
            .get(provider_id)
            .ok_or(RuntimeProviderError::UnknownProvider)?;
        let model = entry
            .models
            .iter()
            .find(|model| model.model_id == model_id)
            .ok_or(RuntimeProviderError::UnknownModel)?;
        if !entry.may_receive() {
            return Err(RuntimeProviderError::RemoteNotSupported);
        }
        if !supports(model) {
            return Err(RuntimeProviderError::Unsupported);
        }
        state.selection = Some(RuntimeSelection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        });
        Ok(state.settle())
    }

    pub(crate) fn clear_selection(&self) -> bool {
        let mut state = self.lock();
        state.selection = None;
        state.settle()
    }

    pub(crate) fn snapshot(&self) -> RuntimeProviderSnapshot {
        let state = self.lock();
        RuntimeProviderSnapshot {
            providers: state
                .providers
                .iter()
                .map(|(id, entry)| RuntimeProvider {
                    provider_id: id.clone(),
                    revision: entry.revision,
                    on_device: entry.on_device,
                    models: entry.models.clone(),
                })
                .collect(),
            selection: state.selection.clone(),
        }
    }

    /// Provider ids whose first-instance registration was removed or replaced in this lifetime, for the engine's
    /// purge of persisted verdicts.
    pub(crate) fn forgotten(&self) -> Vec<String> {
        self.lock().forgotten.iter().cloned().collect()
    }

    /// The epoch now, for a caller that already holds the store's lock (the registry mutex is a leaf).
    pub(crate) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// The eligible selection now, or `None`.
    pub(crate) fn current(&self) -> Option<Current> {
        let state = self.lock();
        let (provider_id, model_id, revision) = state.key.clone()?;
        let entry = state.providers.get(&provider_id)?;
        let model = entry
            .models
            .iter()
            .find(|model| model.model_id == model_id)?;
        Some(Current {
            identity: ProviderIdentity {
                provider_id,
                model_id,
            },
            revision,
            instance: entry.instance.clone(),
            supported: model.supported.clone(),
            backend: entry.backend.clone(),
            epoch: state.epoch,
            cancel: state.cancel.clone(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::inference::local_decision::LocalDecisionRequest;
    use async_trait::async_trait;

    struct Silent;

    #[async_trait]
    impl LocalDecisionProvider for Silent {
        async fn decide(&self, _: LocalDecisionRequest) -> Option<String> {
            None
        }
    }

    fn provider(id: &str, revision: u32, available: bool) -> RuntimeProvider {
        RuntimeProvider {
            provider_id: id.into(),
            revision,
            on_device: true,
            models: vec![RuntimeModel {
                model_id: "m".into(),
                available,
                supported: Vec::new(),
            }],
        }
    }

    #[test]
    fn the_epoch_moves_only_when_the_eligible_selection_changes() {
        let registry = ProviderRegistry::new();
        assert_eq!(
            registry.register(provider("a", 0, true), Arc::new(Silent)),
            Ok(false)
        );
        assert_eq!(
            registry.register(provider("b", 0, false), Arc::new(Silent)),
            Ok(false)
        );
        assert!(registry.current().is_none());
        assert_eq!(registry.select("a", "m"), Ok(true));
        let first = registry.current().unwrap();
        // Everything about other providers, and no-op updates, leaves the epoch and the token alone.
        assert_eq!(registry.update_availability("b", "m", true), Ok(false));
        assert_eq!(registry.update_availability("a", "m", true), Ok(false));
        assert_eq!(registry.select("a", "m"), Ok(false));
        assert_eq!(registry.remove("b"), Ok(false));
        let same = registry.current().unwrap();
        assert_eq!(first.epoch, same.epoch);
        assert!(!same.cancel.is_cancelled());
        // Losing and regaining availability moves it twice and cancels the first token.
        assert_eq!(registry.update_availability("a", "m", false), Ok(true));
        assert!(first.cancel.is_cancelled());
        assert!(registry.current().is_none());
        assert_eq!(registry.update_availability("a", "m", true), Ok(true));
        assert_eq!(registry.current().unwrap().epoch, first.epoch + 2);
    }

    #[test]
    fn a_revision_bump_changes_the_key_even_when_everything_else_is_equal() {
        let registry = ProviderRegistry::new();
        registry
            .register(provider("a", 0, true), Arc::new(Silent))
            .unwrap();
        registry.select("a", "m").unwrap();
        let before = registry.current().unwrap();
        assert_eq!(
            registry.replace(provider("a", 1, true), Arc::new(Silent)),
            Ok(true)
        );
        let after = registry.current().unwrap();
        assert!(before.cancel.is_cancelled());
        assert_eq!((before.revision, after.revision), (0, 1));
        assert_eq!(
            registry.replace(provider("a", 1, true), Arc::new(Silent)),
            Err(RuntimeProviderError::StaleRevision)
        );
    }

    #[test]
    fn bounds_hold() {
        let registry = ProviderRegistry::new();
        for n in 0..MAX_RUNTIME_PROVIDERS {
            registry
                .register(provider(&format!("p{n}"), 0, true), Arc::new(Silent))
                .unwrap();
        }
        assert_eq!(
            registry.register(provider("one-too-many", 0, true), Arc::new(Silent)),
            Err(RuntimeProviderError::Invalid)
        );
        let mut wide = provider("wide", 0, true);
        wide.models = (0..=MAX_RUNTIME_MODELS)
            .map(|n| RuntimeModel {
                model_id: format!("m{n}"),
                available: true,
                supported: vec![],
            })
            .collect();
        assert_eq!(
            ProviderRegistry::new().register(wide, Arc::new(Silent)),
            Err(RuntimeProviderError::Invalid)
        );
    }
}
