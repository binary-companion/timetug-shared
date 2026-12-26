//! `TimeTugEngine/Inference`: the `TextGenerator` seam (a field of `EngineHost`), the prompt builder and the adjudicator.

pub mod local_decision;
pub mod prompt_builder;
pub mod provider_registry;
pub mod remote_provider;
pub(crate) mod same_appointment;
pub mod text_generator;
pub mod text_generator_adjudicator;
