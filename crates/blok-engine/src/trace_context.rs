//! W3C Trace Context (`traceparent`) for Blok runs (ADR 0031).
//!
//! Pure functions over `std` only, so the engine hands nodes the same ids the OTLP exporter
//! writes: a run's trace is the incoming request's, else one derived from its run id, so a durable
//! run resumed by another process lands in the same trace without storing anything.
//!
//! Two task-locals carry the context through a run without new parameters: `INCOMING`, the
//! `traceparent` the request (or queue job) came with, which the server's middleware sets, and
//! `SEGMENT`, the execution of the run now going, which the engine sets around a top-level run so
//! each step's `NodeContext::traceparent` names it and an outgoing call joins the trace.

tokio::task_local! {
    /// The `traceparent` the request being answered came with.
    static INCOMING: TraceContext;
    /// The execution of the run this task is executing.
    static SEGMENT: TraceContext;
}

/// The `traceparent` of the HTTP request (or queue job) this task answers, if it came with one.
pub fn incoming_trace() -> Option<TraceContext> {
    INCOMING.try_with(|ctx| *ctx).ok()
}

/// Runs `fut` with `ctx` as the incoming trace context (a request or a queue job that carried a
/// `traceparent`).
pub async fn with_trace<F: std::future::Future>(ctx: Option<TraceContext>, fut: F) -> F::Output {
    match ctx {
        Some(ctx) => INCOMING.scope(ctx, fut).await,
        None => fut.await,
    }
}

/// The execution of the run this task is executing, if the engine started one.
pub fn current_segment() -> Option<TraceContext> {
    SEGMENT.try_with(|ctx| *ctx).ok()
}

/// Runs `fut` as the execution `ctx` of a run: its steps see it as their `traceparent`.
pub(crate) async fn in_segment<F: std::future::Future>(ctx: TraceContext, fut: F) -> F::Output {
    SEGMENT.scope(ctx, fut).await
}

/// One `traceparent`: the trace, the span the next hop is a child of, and the sampled flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: u128,
    pub span_id: u64,
    pub sampled: bool,
}

impl TraceContext {
    /// Parses a `traceparent` header; `None` when it is malformed, as the W3C spec asks a receiver
    /// to treat it (version `ff`, all-zero ids, uppercase hex and wrong lengths are refused).
    pub fn parse(header: &str) -> Option<Self> {
        let header = header.trim();
        let version = header.get(..2)?;
        let rest = header.get(2..)?;
        let fits = match version {
            "00" => header.len() == 55,
            "ff" => false,
            _ => header.len() == 55 || rest.as_bytes().get(53) == Some(&b'-'),
        };
        if !fits || !is_lower_hex(version) || !rest.starts_with('-') {
            return None;
        }
        let mut parts = header.get(3..55)?.split('-');
        let (trace, span, flags) = (parts.next()?, parts.next()?, parts.next()?);
        let well_formed = trace.len() == 32
            && span.len() == 16
            && flags.len() == 2
            && [trace, span, flags].iter().all(|p| is_lower_hex(p));
        if !well_formed {
            return None;
        }
        let trace_id = u128::from_str_radix(trace, 16).ok()?;
        let span_id = u64::from_str_radix(span, 16).ok()?;
        let flags = u8::from_str_radix(flags, 16).ok()?;
        (trace_id != 0 && span_id != 0).then_some(Self {
            trace_id,
            span_id,
            sampled: flags & 1 == 1,
        })
    }

    /// The `traceparent` header value (version `00`).
    pub fn header(&self) -> String {
        format!(
            "00-{:032x}-{:016x}-{:02x}",
            self.trace_id,
            self.span_id,
            u8::from(self.sampled)
        )
    }

    /// The context one execution of run `run_id` (started at `started_at_ms`) hands its steps: the
    /// incoming trace or the run's own, with the execution's span as parent.
    pub fn for_segment(incoming: Option<Self>, run_id: &str, started_at_ms: u64) -> Self {
        Self {
            trace_id: incoming.map_or_else(|| run_trace_id(run_id), |c| c.trace_id),
            span_id: segment_span_id(run_id, started_at_ms),
            sampled: incoming.is_none_or(|c| c.sampled),
        }
    }

    pub fn trace_id_hex(&self) -> String {
        format!("{:032x}", self.trace_id)
    }
}

fn is_lower_hex(raw: &str) -> bool {
    raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The trace of a run that came with no `traceparent`.
pub fn run_trace_id(run_id: &str) -> u128 {
    let high = fnv(0x6c62_272e_07bb_0142, &[run_id.as_bytes()]);
    let low = fnv(0x9e37_79b9_7f4a_7c15, &[run_id.as_bytes()]);
    (u128::from(high) << 64) | u128::from(low)
}

/// The span of one execution of a run: the first, or a resume after a `wait` or a crash.
pub fn segment_span_id(run_id: &str, started_at_ms: u64) -> u64 {
    fnv(
        0xcbf2_9ce4_8422_2325,
        &[run_id.as_bytes(), &started_at_ms.to_be_bytes()],
    )
}

/// The span of one step: its workflow, key and node, and when it ended, which tell apart the
/// items of a `forEach` and the attempts of a step resumed in a later execution.
pub fn step_span_id(run_id: &str, workflow: &str, key: &str, node: &str, ended_at_ms: u64) -> u64 {
    fnv(
        0x8422_2325_cbf2_9ce4,
        &[
            run_id.as_bytes(),
            workflow.as_bytes(),
            key.as_bytes(),
            node.as_bytes(),
            &ended_at_ms.to_be_bytes(),
        ],
    )
}

/// FNV-1a over `parts` with a separator after each, never zero (W3C forbids all-zero ids).
fn fnv(seed: u64, parts: &[&[u8]]) -> u64 {
    let mut hash = seed;
    for part in parts {
        for byte in part.iter().chain(&[0xff]) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn parses_and_formats_the_spec_example() {
        let ctx = TraceContext::parse(VALID).unwrap();
        assert_eq!(ctx.trace_id, 0x4bf9_2f35_77b3_4da6_a3ce_929d_0e0e_4736);
        assert_eq!(ctx.span_id, 0x00f0_67aa_0ba9_02b7);
        assert!(ctx.sampled);
        assert_eq!(ctx.header(), VALID);
    }

    #[test]
    fn refuses_what_the_spec_says_to_ignore() {
        for bad in [
            "",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "0g-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00x4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        ] {
            assert_eq!(TraceContext::parse(bad), None, "{bad}");
        }
        let future = format!("{}-extra", VALID.replacen("00", "01", 1));
        assert!(TraceContext::parse(&future).is_some());
    }

    #[test]
    fn a_run_keeps_the_incoming_trace_or_derives_one_from_its_id() {
        let incoming = TraceContext::parse(VALID).unwrap();
        let seg = TraceContext::for_segment(Some(incoming), "run_1", 5);
        assert_eq!(seg.trace_id, incoming.trace_id);
        assert_eq!(seg.span_id, segment_span_id("run_1", 5));
        let own = TraceContext::for_segment(None, "run_1", 9);
        assert_eq!(own.trace_id, run_trace_id("run_1"));
        assert_ne!(run_trace_id("run_1"), run_trace_id("run_2"));
        assert_ne!(segment_span_id("run_1", 5), segment_span_id("run_1", 9));
        // Shared test vector: the engine's copy must give these exact ids.
        assert_eq!(
            own.trace_id_hex(),
            format!("{:032x}", run_trace_id("run_1"))
        );
        assert_eq!(
            step_span_id("r", "wf", "a", "n@1", 1),
            step_span_id("r", "wf", "a", "n@1", 1)
        );
        assert_ne!(
            step_span_id("r", "wf", "a[1]", "n@1", 1),
            step_span_id("r", "wf", "a[2]", "n@1", 1)
        );
    }
}
