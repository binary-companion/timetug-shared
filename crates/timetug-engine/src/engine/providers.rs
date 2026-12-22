//! The additive runtime provider interface of `Engine` (see `docs/runtime-provider-lifecycle.md`). Every method is
//! synchronous, never calls the host's callback and never builds evidence. Each change that alters which model is
//! eligible makes the engine re-snapshot and, when inference is on, resolve again.

use std::sync::Arc;

use super::Engine;
use crate::inference::local_decision::LocalDecisionProvider;
use crate::inference::provider_registry::{
    ProviderRegistry, RuntimeProvider, RuntimeProviderError, RuntimeProviderSnapshot,
};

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

    /// Replaces a provider instance; its `revision` must be strictly greater than the current one.
    pub fn replace_runtime_provider(
        &self,
        provider: RuntimeProvider,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<(), RuntimeProviderError> {
        let id = provider.provider_id.clone();
        let result = self.registry()?.replace(provider, callback);
        if result.is_ok() {
            self.forget_provider_verdicts(&id);
        }
        self.after(result)
    }

    /// Removes a provider instance; a selection of it is cleared.
    pub fn remove_runtime_provider(&self, provider_id: &str) -> Result<(), RuntimeProviderError> {
        let result = self.registry()?.remove(provider_id);
        if result.is_ok() {
            self.forget_provider_verdicts(provider_id);
        }
        self.after(result)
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

    /// Durably drops the cached verdicts of a provider instance that was removed or replaced, so no later registration
    /// of the same provider id can read them, now or after a restart. Runs after the registry changed and before the
    /// engine re-resolves; takes the engine lock, then the store's. A pass that answered under the old instance is
    /// refused by the store's epoch check or recorded before this runs and dropped here. A failed write is retried by
    /// the next `persist_dedup` (the saved state still differs). Before `Start` nothing is loaded; `Start` applies
    /// the registry's `forgotten` ids after loading instead.
    fn forget_provider_verdicts(&self, provider_id: &str) {
        let mut inner = self.lock();
        if inner.stopped || !inner.started {
            return;
        }
        if let Some(snapshot) = self
            .store
            .forget_typed_provider_verdicts(provider_id, self.host.clock.now())
        {
            self.apply(&mut inner, snapshot);
        }
        self.persist_dedup(&mut inner);
    }

    /// Called after the registry's lock is released. Re-keys the store's pending pairs to the new eligible engine (or
    /// none), republishes the inference status and asks for resolution when inference is on.
    fn runtime_selection_changed(&self) {
        let mut inner = self.lock();
        if inner.stopped || !inner.started {
            return;
        }
        let enabled = inner.settings.inference_enabled;
        let snapshot = self.set_store_inference(enabled, self.host.clock.now());
        inner.inference_status = self.store.inference_status();
        self.apply(&mut inner, snapshot);
        if enabled {
            self.start_inference_resolution(&mut inner);
        }
    }
}
