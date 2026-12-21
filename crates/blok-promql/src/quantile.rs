//! Prometheus' `BucketQuantile` for classic histograms (`promql/quantile.go`, v3.5).

/// One cumulative bucket: observations `<= upper`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bucket {
    /// The `le` bound.
    pub upper: f64,
    /// The cumulative count.
    pub count: f64,
}

/// Relative differences below this between successive buckets are float noise (Prometheus'
/// `smallDeltaTolerance`).
const SMALL_DELTA_TOLERANCE: f64 = 1e-12;

/// The φ-quantile of cumulative buckets, exactly as Prometheus computes it: buckets sorted by
/// bound, a `+Inf` bucket required (else NaN), equal bounds merged, float noise and decreases
/// flattened, then linear interpolation inside the bucket holding the rank, the lowest bucket
/// starting at 0 (or answering its bound when that is `<= 0`).
pub fn bucket_quantile(q: f64, buckets: &mut Vec<Bucket>) -> f64 {
    if q.is_nan() {
        return f64::NAN;
    }
    if q < 0.0 {
        return f64::NEG_INFINITY;
    }
    if q > 1.0 {
        return f64::INFINITY;
    }
    buckets.sort_by(|a, b| {
        a.upper
            .partial_cmp(&b.upper)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    match buckets.last() {
        Some(b) if b.upper == f64::INFINITY => {}
        _ => return f64::NAN,
    }
    coalesce(buckets);
    ensure_monotonic(buckets);
    let n = buckets.len();
    if n < 2 {
        return f64::NAN;
    }
    let observations = buckets[n - 1].count;
    if observations == 0.0 {
        return f64::NAN;
    }
    let mut rank = q * observations;
    // sort.Search over the first n-1 buckets: the first whose count reaches the rank.
    let b = buckets[..n - 1].partition_point(|x| x.count < rank);
    if b == n - 1 {
        return buckets[n - 2].upper;
    }
    if b == 0 && buckets[0].upper <= 0.0 {
        return buckets[0].upper;
    }
    let mut start = 0.0;
    let end = buckets[b].upper;
    let mut count = buckets[b].count;
    if b > 0 {
        start = buckets[b - 1].upper;
        count -= buckets[b - 1].count;
        rank -= buckets[b - 1].count;
    }
    start + (end - start) * (rank / count)
}

fn coalesce(buckets: &mut Vec<Bucket>) {
    let mut out: Vec<Bucket> = Vec::with_capacity(buckets.len());
    for b in buckets.iter() {
        match out.last_mut() {
            Some(last) if last.upper == b.upper => last.count += b.count,
            _ => out.push(*b),
        }
    }
    *buckets = out;
}

fn ensure_monotonic(buckets: &mut [Bucket]) {
    let Some(first) = buckets.first() else {
        return;
    };
    let mut prev = first.count;
    for b in buckets.iter_mut().skip(1) {
        let curr = b.count;
        if curr == prev {
            continue;
        }
        if almost_equal(prev, curr, SMALL_DELTA_TOLERANCE) || curr < prev {
            b.count = prev;
            continue;
        }
        prev = curr;
    }
}

/// Prometheus' `almost.Equal`.
fn almost_equal(a: f64, b: f64, epsilon: f64) -> bool {
    const MIN_NORMAL: f64 = f64::MIN_POSITIVE;
    if a.is_nan() && b.is_nan() {
        return true;
    }
    if a == b {
        return true;
    }
    let abs_sum = a.abs() + b.abs();
    let diff = (a - b).abs();
    if a == 0.0 || b == 0.0 || abs_sum < MIN_NORMAL {
        return diff < epsilon * MIN_NORMAL;
    }
    diff / abs_sum.min(f64::MAX) < epsilon
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(q: f64, b: &[(f64, f64)]) -> f64 {
        let mut v: Vec<Bucket> = b
            .iter()
            .map(|&(upper, count)| Bucket { upper, count })
            .collect();
        bucket_quantile(q, &mut v)
    }

    #[test]
    fn interpolates_and_needs_inf() {
        let b = [(1.0, 2.0), (2.0, 6.0), (f64::INFINITY, 10.0)];
        assert_eq!(q(0.5, &b), 1.75);
        assert_eq!(q(0.1, &b), 0.5); // lowest bucket starts at 0
        assert_eq!(q(0.9, &b), 2.0); // rank in +Inf: the highest finite bound
        assert!(q(0.5, &[(1.0, 2.0), (2.0, 6.0)]).is_nan());
        assert!(q(0.5, &[(f64::INFINITY, 0.0), (1.0, 0.0)]).is_nan());
        assert_eq!(q(-1.0, &b), f64::NEG_INFINITY);
        assert_eq!(q(2.0, &b), f64::INFINITY);
    }

    #[test]
    fn sorts_and_fixes_monotonicity() {
        let b = [(f64::INFINITY, 10.0), (2.0, 4.0), (1.0, 6.0)];
        // (1,6) (2,4->6) (+Inf,10): rank 5 lies in the first bucket.
        assert!((q(0.5, &b) - 5.0 / 6.0).abs() < 1e-15);
        assert_eq!(q(0.5, &[(-1.0, 8.0), (f64::INFINITY, 10.0)]), -1.0);
    }
}
