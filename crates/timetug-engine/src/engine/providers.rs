//! The additive runtime provider interface of `Engine` (see `docs/runtime-provider-lifecycle.md`). Every method is
//! synchronous, never calls the host's callback and never builds evidence. Each change that alters which model is
//! eligible makes the engine re-snapshot and, when inference is on, resolve again.

use std::sync::Arc;

use super::{Engine, EngineInner};
use crate::inference::local_decision::LocalDecisionProvider;
use crate::inference::provider_registry::{
    ProviderRegistry, RuntimeProvider, RuntimeProviderChange, RuntimeProviderError,
    RuntimeProviderSnapshot,
};
use crate::inference::remote_provider::{RemoteRegistration, RemoteTestOutcome, RemoteTransport};
use crate::inference::same_appointment::runtime_worker::test_connection;

impl Engine {
    fn registry(&self) -> Result<&Arc<ProviderRegistry>, RuntimeProviderError> {
        self.runtime_providers
            .as_ref()
            .ok_or(RuntimeProviderError::NotRuntimeEngine)
    }

    fn after(
        &self,
        result: Result<bool, RuntimeProviderError>,
    ) -> Result<(), RuntimeProviderError> {
        if result? {
            self.runtime_selection_changed();
        }
        Ok(())
    }

    /// Adds a provider instance. A duplicate id is an error (use `replace_runtime_provider`).
    pub fn register_runtime_provider(
        &self,
        provider: RuntimeProvider,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<(), RuntimeProviderError> {
        let result = self.registry()?.register(provider, callback);
        self.after(result)
    }

    /// Adds a remote provider and its one model. It has no consent, so it cannot be selected and nothing is sent
    /// until `set_remote_provider_consent`. `Invalid` for an endpoint that is not plain `https`.
    pub fn register_remote_provider(
        &self,
        registration: RemoteRegistration,
        transport: Arc<dyn RemoteTransport>,
    ) -> Result<(), RuntimeProviderError> {
        let result = self.registry()?.register_remote(registration, transport);
        self.after(result)
    }

    /// Records or withdraws the user's consent for one remote provider. Withdrawing cancels its work in flight. The
    /// engine does not persist it: the host restores it after registering.
    pub fn set_remote_provider_consent(
        &self,
        provider_id: &str,
        granted: bool,
    ) -> Result<(), RuntimeProviderError> {
        let result = self.registry()?.set_remote_consent(provider_id, granted);
        self.after(result)
    }

    /// Sends one synthetic question (no calendar data) to a consented remote provider and reports how it went.
    /// `RemoteNotSupported` without consent: nothing is sent.
    pub async fn test_remote_provider(
        &self,
        provider_id: &str,
    ) -> Result<RemoteTestOutcome, RuntimeProviderError> {
        let (backend, identity, consent) = self.registry()?.consented_remote(provider_id)?;
        test_connection(&backend, &identity, consent).await
    }

    /// Replaces a provider instance; its `revision` must be strictly greater than the current one. The returned
    /// `RuntimeProviderChange` says whether the old instance's persisted verdicts are gone from disk; `Err` means
    /// nothing changed (including `Stopped`).
    pub fn replace_runtime_provider(
        &self,
        provider: RuntimeProvider,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let registry = self.registry()?;
        let id = provider.provider_id.clone();
        let mut inner = self.lock();
        if inner.stopped {
            return Err(RuntimeProviderError::Stopped);
        }
        let changed = registry.replace(provider, callback)?;
        Ok(self.finish_purge(&mut inner, registry, &id, changed))
    }

    /// Removes a provider instance; a selection of it is cleared. The returned `RuntimeProviderChange` says whether the
    /// instance's persisted verdicts are gone from disk (`PurgePending` after a failed write or before `Start`; see
    /// `flush_runtime_provider_purge`). `Err` means nothing changed (including `Stopped`).
    pub fn remove_runtime_provider(
        &self,
        provider_id: &str,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let registry = self.registry()?;
        let mut inner = self.lock();
        if inner.stopped {
            return Err(RuntimeProviderError::Stopped);
        }
        let changed = registry.remove(provider_id)?;
        Ok(self.finish_purge(&mut inner, registry, provider_id, changed))
    }

    /// Retries the write of the purged state and reports what the disk holds now: `Durable` only when the persisted
    /// dedup state equals the purged in-memory state (nothing is owed before `Start` when nothing was removed).
    /// After `Stop` it never writes (a stopped engine must not overwrite what a newer engine saved): it reports
    /// whether `Stop`'s final write, or an earlier one, already caught the disk up.
    pub fn flush_runtime_provider_purge(
        &self,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let registry = self.registry()?;
        let mut inner = self.lock();
        let caught_up = if inner.started {
            self.persist_dedup(&mut inner)
        } else {
            registry.forgotten().is_empty()
        };
        Ok(Self::change(caught_up))
    }

    /// Records whether one model can answer now. Cheap: no evidence, no revision change, no host call.
    pub fn update_runtime_model_availability(
        &self,
        provider_id: &str,
        model_id: &str,
        available: bool,
    ) -> Result<(), RuntimeProviderError> {
        let result = self
            .registry()?
            .update_availability(provider_id, model_id, available);
        self.after(result)
    }

    /// The explicit selection. Independent of consent: it never switches inference on.
    pub fn select_runtime_model(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<(), RuntimeProviderError> {
        let result = self.registry()?.select(provider_id, model_id);
        self.after(result)
    }

    /// Deselects: the engine is rules-only again.
    pub fn clear_runtime_selection(&self) -> Result<(), RuntimeProviderError> {
        let changed = self.registry()?.clear_selection();
        self.after(Ok(changed))
    }

    /// A copy of what is registered and selected (no callbacks, no evidence).
    pub fn runtime_provider_snapshot(
        &self,
    ) -> Result<RuntimeProviderSnapshot, RuntimeProviderError> {
        Ok(self.registry()?.snapshot())
    }

    fn change(durable: bool) -> RuntimeProviderChange {
        if durable {
            RuntimeProviderChange::Durable
        } else {
            RuntimeProviderChange::PurgePending
        }
    }

    /// The rest of a removal or replacement, under the engine lock the caller took before changing the registry (so
    /// `Stop` cannot slip in between): purge, then re-resolve. Returns what the disk holds.
    fn finish_purge(
        &self,
        inner: &mut EngineInner,
        registry: &ProviderRegistry,
        provider_id: &str,
        changed: bool,
    ) -> RuntimeProviderChange {
        let durable = self.forget_provider_verdicts(inner, registry, provider_id);
        if changed {
            self.selection_changed(inner);
        }
        Self::change(durable)
    }

    /// Drops the cached verdicts of a provider instance that was removed or replaced, so no later registration of the
    /// same provider id can read them, now or after a restart. Runs after the registry changed and before the engine
    /// re-resolves; the caller holds the engine lock, this takes the store's. A pass that answered under the old
    /// instance is refused by the store's epoch check or recorded before this runs and dropped here. Returns true
    /// only when the persisted dedup state equals the purged state: a failed write stays pending (the next
    /// `persist_dedup`, or `flush_runtime_provider_purge`, retries). Before `Start` nothing is loaded and nothing is
    /// durable: `Start` applies the registry's `forgotten` ids after loading instead.
    fn forget_provider_verdicts(
        &self,
        inner: &mut EngineInner,
        registry: &ProviderRegistry,
        provider_id: &str,
    ) -> bool {
        if !inner.started {
            return registry.forgotten().is_empty();
        }
        if let Some(snapshot) = self
            .store
            .forget_typed_provider_verdicts(provider_id, self.host.clock.now())
        {
            self.apply(inner, snapshot);
        }
        self.persist_dedup(inner)
    }

    /// Called under the engine lock after the registry changed. Re-keys the store's pending pairs to the new eligible
    /// engine (or none), republishes the inference status and asks for resolution when inference is on.
    fn selection_changed(&self, inner: &mut EngineInner) {
        if inner.stopped || !inner.started {
            return;
        }
        let enabled = inner.settings.inference_enabled;
        let snapshot = self.set_store_inference(enabled, self.host.clock.now());
        inner.inference_status = self.store.inference_status();
        self.apply(inner, snapshot);
        if enabled {
            self.start_inference_resolution(inner);
        }
    }

    /// For the other runtime operations, which change only the registry.
    fn runtime_selection_changed(&self) {
        let mut inner = self.lock();
        self.selection_changed(&mut inner);
    }
}
