//! Port of `Persistence/JSONFile.swift`.

use std::io::ErrorKind;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use calendar_core::files::write_atomic;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::diagnostic::{EngineDiagnostic, EngineDiagnosticSink, Level};

/// What [`JsonFile::load_outcome`] found.
pub enum LoadOutcome<Value> {
    /// There is no file: nothing was ever saved here.
    Missing,
    /// The file exists but could not be read or decoded; it may still hold data this process does not know.
    Unreadable,
    /// The file's value.
    Loaded(Value),
}

/// The detailed result of one read attempt, shared privately with the dedup store and engine.
pub(crate) enum DetailedLoad<Value> {
    /// The file decoded successfully.
    Loaded(Value),
    /// The file genuinely does not exist.
    Missing,
    /// The file was read completely but is not valid JSON (the existing repair path).
    Corrupt { kind: &'static str },
    /// The file could not be read completely or has a JSON shape this process does not support.
    Unavailable { kind: &'static str },
}

/// One serde value persisted as a JSON file. Corruption and write failures are reported through the diagnostic sink
/// (with the error's type name only, never its description or the path) and never returned as errors.
///
/// Swift reports `String(describing: type(of: error))`. The Rust names are fixed by what failed: `IoError` for a read
/// or a write the file system refused, `DecodingError` for a file that is not the expected JSON, `EncodingError` for a
/// value that cannot be written as JSON.
pub struct JsonFile<Value> {
    /// Path of the file.
    pub url: PathBuf,
    /// Where load and save problems are reported.
    pub diagnostics: EngineDiagnosticSink,
    /// Used as the diagnostic category and in messages, for example "ledger".
    pub label: String,
    value: PhantomData<fn() -> Value>,
}

impl<Value: Serialize + DeserializeOwned> JsonFile<Value> {
    /// Creates a handle for the file at `url`; `label` names it in diagnostics. Nothing is read yet.
    pub fn new(
        url: impl Into<PathBuf>,
        diagnostics: EngineDiagnosticSink,
        label: impl Into<String>,
    ) -> JsonFile<Value> {
        JsonFile {
            url: url.into(),
            diagnostics,
            label: label.into(),
            value: PhantomData,
        }
    }

    /// `None` for a missing, unreadable or corrupt file.
    pub fn load(&self) -> Option<Value> {
        match self.load_outcome() {
            LoadOutcome::Loaded(value) => Some(value),
            LoadOutcome::Missing | LoadOutcome::Unreadable => None,
        }
    }

    /// Like [`load`](Self::load), but tells a missing file from one that exists and could not be read or decoded
    /// (the latter is reported to the diagnostic sink, as before).
    pub fn load_outcome(&self) -> LoadOutcome<Value> {
        match self.read_detailed() {
            DetailedLoad::Loaded(value) => LoadOutcome::Loaded(value),
            DetailedLoad::Missing => LoadOutcome::Missing,
            DetailedLoad::Corrupt { kind } | DetailedLoad::Unavailable { kind } => {
                self.report_read_error(kind);
                LoadOutcome::Unreadable
            }
        }
    }

    /// One `fs::read` per attempt: only `NotFound` is missing, malformed JSON is corrupt, and read failures or
    /// unsupported document shapes are unavailable. Reports nothing; the caller decides when to report.
    pub(crate) fn read_detailed(&self) -> DetailedLoad<Value> {
        let bytes = match std::fs::read(&self.url) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return DetailedLoad::Missing,
            Err(_) => {
                return DetailedLoad::Unavailable { kind: "IoError" };
            }
        };
        let document: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(document) => document,
            Err(_) => {
                return DetailedLoad::Corrupt {
                    kind: "DecodingError",
                };
            }
        };
        match serde_json::from_value(document) {
            Ok(value) => DetailedLoad::Loaded(value),
            Err(_) => DetailedLoad::Unavailable {
                kind: "DecodingError",
            },
        }
    }

    /// Emits the existing redacted read warning.
    pub(crate) fn report_read_error(&self, kind: &'static str) {
        (self.diagnostics)(EngineDiagnostic::new(
            Level::Warning,
            self.label.as_str(),
            format!("{} could not be read ({kind})", self.label),
        ));
    }

    /// Creates the directory and writes atomically. `false` (and an `error` diagnostic) on failure.
    pub fn save(&self, value: &Value) -> bool {
        let written = self.write_quiet(value);
        if let Err(kind) = written {
            self.report_write_error(kind);
        }
        written.is_ok()
    }

    /// Emits the existing write error diagnostic.
    pub(crate) fn report_write_error(&self, kind: &'static str) {
        (self.diagnostics)(EngineDiagnostic::new(
            Level::Error,
            self.label.as_str(),
            format!("{} could not be written ({kind})", self.label),
        ));
    }

    /// Atomic write without reporting; the caller emits the error only on a state transition.
    pub(crate) fn write_quiet(&self, value: &Value) -> Result<(), &'static str> {
        self.write(value)
    }

    fn write(&self, value: &Value) -> Result<(), &'static str> {
        if let Some(parent) = self.url.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "IoError")?;
        }
        let bytes = serde_json::to_vec(value).map_err(|_| "EncodingError")?;
        write_atomic(&self.url, &bytes).map_err(|_| "IoError")
    }
}

/// The path of `name` inside `directory` (`directory.appendingPathComponent(name)`).
pub(crate) fn file_in(directory: &Path, name: &str) -> PathBuf {
    directory.join(name)
}
