//! loadr on Kubernetes.
//!
//! - [`Kube`]: the part of the Kubernetes API that this needs.
//! - [`proxy`]: a proxy that delays, fails and drops what goes through it.
//! - [`chaos`]: puts that proxy in front of a service for a while, and kills pods.
//! - [`operator`]: runs the tests that `LoadTest` resources describe.

mod client;

pub mod chaos;
pub mod operator;
pub mod proxy;

pub use client::{Error, Kube};
