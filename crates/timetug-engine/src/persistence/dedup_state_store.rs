//! Port of `Persistence/DedupStateStore.swift`.

use std::path::Path;

use timetug_core::DedupState;

use super::json_file::{DetailedLoad, JsonFile, LoadOutcome, file_in};
use crate::diagnostic::EngineDiagnosticSink;

/// Detailed read result used by the engine to distinguish a repairable corrupt file from an unknown baseline.
pub(crate) enum DedupRead {
    /// The complete decoded state.
    Loaded(DedupState),
    /// The file genuinely does not exist.
    Missing,
    /// The file was read completely but is malformed JSON.
    Corrupt { kind: &'static str },
    /// The read failed or the document shape is unsupported.
    Unavailable { kind: &'static str },
}

/// Persists lessons and model verdicts as JSON so corrections survive a relaunch.
pub struct DedupStateStore {
    file: JsonFile<DedupState>,
}

impl DedupStateStore {
    /// Name of the file inside the data directory.
    pub const FILE_NAME: &'static str = "dedup-state.json";

    /// Creates a store for `dedup-state.json` in `directory`; problems are reported to `diagnostics`.
    pub fn new(directory: impl AsRef<Path>, diagnostics: EngineDiagnosticSink) -> DedupStateStore {
        DedupStateStore {
            file: JsonFile::new(
                file_in(directory.as_ref(), Self::FILE_NAME),
                diagnostics,
                "dedup",
            ),
        }
    }

    /// Empty state for a missing or unreadable file (corruption is reported, never fatal).
    pub fn load(&self) -> DedupState {
        self.file.load().unwrap_or_default()
    }

    /// The state and whether it is known to match the disk: `false` when the file exists but could not be read, so
    /// the disk may hold something the returned (empty) state does not. A missing file is `true` (nothing is owed).
    pub fn load_checked(&self) -> (DedupState, bool) {
        match self.file.load_outcome() {
            LoadOutcome::Loaded(state) => (state, true),
            LoadOutcome::Missing => (DedupState::default(), true),
            LoadOutcome::Unreadable => (DedupState::default(), false),
        }
    }

    /// `false` when the file could not be written.
    pub fn save(&self, state: &DedupState) -> bool {
        self.file.save(state)
    }

    /// One-read classification for the engine's recovery guard; reports nothing.
    pub(crate) fn read_detailed(&self) -> DedupRead {
        match self.file.read_detailed() {
            DetailedLoad::Loaded(state) => DedupRead::Loaded(state),
            DetailedLoad::Missing => DedupRead::Missing,
            DetailedLoad::Corrupt { kind } => DedupRead::Corrupt { kind },
            DetailedLoad::Unavailable { kind } => DedupRead::Unavailable { kind },
        }
    }

    /// Emits the redacted read warning.
    pub(crate) fn report_read_error(&self, kind: &'static str) {
        self.file.report_read_error(kind);
    }

    /// Atomic save without reporting; the engine reports only transitions.
    pub(crate) fn save_quiet(&self, state: &DedupState) -> Result<(), &'static str> {
        self.file.write_quiet(state)
    }

    /// Emits the redacted write error.
    pub(crate) fn report_write_error(&self, kind: &'static str) {
        self.file.report_write_error(kind);
    }
}
