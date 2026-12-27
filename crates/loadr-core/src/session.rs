//! Connections that a script holds open, such as WebSockets and gRPC streams.
//!
//! A protocol handler returns a future for each connection. It runs on the VU's
//! own runtime, so it only makes progress while the script waits for something.

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::metrics::MetricKind;

#[derive(Debug, Clone, Default)]
pub enum Payload {
    #[default]
    None,
    Text(String),
    Binary(Bytes),
    Json(serde_json::Value),
}

/// What a script wants a connection to do.
#[derive(Debug, Clone)]
pub struct SessionCommand {
    pub kind: String,
    pub payload: Payload,
}

/// What happened on a connection.
#[derive(Debug, Clone, Default)]
pub struct SessionEvent {
    /// Empty for events that only carry samples.
    pub kind: &'static str,
    pub payload: Payload,
    /// Built-in metrics to record.
    pub samples: Vec<(&'static str, f64)>,
    /// The `status` tag of these samples and the later ones.
    pub status: Option<i64>,
    /// Nothing follows: the connection is gone.
    pub last: bool,
}

impl SessionEvent {
    pub fn new(kind: &'static str, payload: Payload) -> Self {
        SessionEvent {
            kind,
            payload,
            ..Default::default()
        }
    }

    pub fn last(mut self) -> Self {
        self.last = true;
        self
    }

    pub fn sample(mut self, metric: &'static str, value: f64) -> Self {
        self.samples.push((metric, value));
        self
    }
}

/// The handler's end of a connection.
pub struct SessionIo {
    /// Ends when the script or the VU lets go of the connection.
    pub commands: mpsc::UnboundedReceiver<SessionCommand>,
    pub events: SessionEvents,
    /// For what has to outlive the VU.
    pub shared: tokio::runtime::Handle,
}

#[derive(Clone)]
pub struct SessionEvents {
    pub(crate) id: u32,
    pub(crate) tx: mpsc::Sender<(u32, SessionEvent)>,
}

impl SessionEvents {
    /// Waits while the script is behind with reading. `false`: it has stopped.
    pub async fn send(&self, event: SessionEvent) -> bool {
        self.tx.send((self.id, event)).await.is_ok()
    }
}

/// Events the script has not read yet, over all connections of a VU.
pub(crate) const QUEUE: usize = 1024;

pub(crate) fn kind_of(metric: &str) -> MetricKind {
    crate::metrics::BUILTIN_METRIC_DEFS
        .iter()
        .find(|(name, ..)| *name == metric)
        .map_or(MetricKind::Counter, |(_, kind, _)| *kind)
}
