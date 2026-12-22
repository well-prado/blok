//! Counters of the store, read by `/-/metrics` on the admin address.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// What happened since the process started.
#[derive(Debug, Default)]
pub struct Metrics {
    pub requests: AtomicU64,
    pub client_errors: AtomicU64,
    pub server_errors: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    /// Copies whose bytes were not the ones written.
    pub corrupt: AtomicU64,
    /// Copies made again.
    pub repaired: AtomicU64,
    /// Reads and repairs that found no whole copy.
    pub unreadable: AtomicU64,
    /// Blobs deleted because nothing refers to them.
    pub collected: AtomicU64,
    /// Blobs whose copies the scrub read whole.
    pub scrubbed: AtomicU64,
}

impl Metrics {
    /// Prometheus text format.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, help, value) in [
            ("requests", "S3 requests", &self.requests),
            (
                "client_errors",
                "S3 requests answered 4xx",
                &self.client_errors,
            ),
            (
                "server_errors",
                "S3 requests answered 5xx",
                &self.server_errors,
            ),
            ("received_bytes", "Object bytes received", &self.bytes_in),
            ("sent_bytes", "Object bytes sent", &self.bytes_out),
            (
                "corrupt_copies",
                "Copies whose bytes were not the ones written",
                &self.corrupt,
            ),
            ("repaired_copies", "Copies made again", &self.repaired),
            (
                "unreadable_blobs",
                "Reads and repairs that found no whole copy",
                &self.unreadable,
            ),
            ("collected_blobs", "Unused blobs deleted", &self.collected),
            (
                "scrubbed_blobs",
                "Blobs whose copies were read and checked",
                &self.scrubbed,
            ),
        ] {
            let value = value.load(Ordering::Relaxed);
            let _ = write!(
                out,
                "# HELP blok_objects_{name}_total {help}.\n# TYPE blok_objects_{name}_total counter\nblok_objects_{name}_total {value}\n"
            );
        }
        out
    }
}
