//! Engine error types.

use thiserror::Error;

/// Why a run did not pass. The numbers are the exit codes of `loadr run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Thresholds = 99,
    SetupTimeout = 100,
    TeardownTimeout = 101,
    /// The test's settings are wrong.
    Config = 104,
    /// By Ctrl-C, a signal, the web UI or the controller.
    Stopped = 105,
    /// The script does not load, or its `setup()` or `teardown()` failed.
    Script = 107,
    /// By the test itself.
    Aborted = 108,
    MarkedFailed = 110,
}

/// Fatal engine errors (a failing request is NOT an error — it's a sample).
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("data source `{source_name}`: {message}")]
    Data {
        source_name: String,
        message: String,
    },
    #[error("script error: {0}")]
    Script(String),
    #[error("script error: {0}")]
    SetupTimeout(String),
    #[error("protocol `{protocol}` is not registered{hint}")]
    UnknownProtocol { protocol: String, hint: String },
    #[error("template error: {0}")]
    Template(#[from] loadr_config::TemplateError),
    #[error("i/o error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("run aborted: {0}")]
    Aborted(String),
    #[error("{0}")]
    Other(String),
}

impl EngineError {
    pub fn cause(&self) -> Option<Cause> {
        match self {
            EngineError::Config(_)
            | EngineError::Data { .. }
            | EngineError::UnknownProtocol { .. }
            | EngineError::Template(_) => Some(Cause::Config),
            EngineError::Script(_) => Some(Cause::Script),
            EngineError::SetupTimeout(_) => Some(Cause::SetupTimeout),
            EngineError::Aborted(_) => Some(Cause::Aborted),
            EngineError::Io { .. } | EngineError::Other(_) => None,
        }
    }
}

/// Errors from a protocol handler executing one request.
/// These mark the request failed; they don't stop the run.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("tls error: {0}")]
    Tls(String),
    #[error("dns error: {0}")]
    Dns(String),
    #[error("request timed out after {0:?}")]
    Timeout(std::time::Duration),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("transport error: {0}")]
    Transport(String),
}

/// Errors from the embedded script runtime.
#[derive(Debug, Error)]
pub enum ScriptError {
    #[error("javascript exception: {0}")]
    Exception(String),
    #[error("script timed out (limit {0:?})")]
    Timeout(std::time::Duration),
    #[error("script exceeded memory limit")]
    OutOfMemory,
    #[error("function `{0}` is not exported by the test script")]
    NoSuchFunction(String),
    #[error("script runtime error: {0}")]
    Runtime(String),
}
