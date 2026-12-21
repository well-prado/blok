//! The generation fence of `docs/hosts.md`: the agent refuses a `HostConfig` whose generation is lower
//! than the one in its ledger and keeps serving the old one. The same generation again is accepted
//! (re-applying a config is a no-op).

/// A config older than the one the agent already applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("stale generation {incoming}: the ledger is at {ledger}")]
pub struct StaleGeneration {
    pub ledger: u64,
    pub incoming: u64,
}

/// Whether a config of generation `incoming_gen` may replace the ledger's `ledger_gen`.
pub fn accept(ledger_gen: u64, incoming_gen: u64) -> Result<(), StaleGeneration> {
    if incoming_gen < ledger_gen {
        return Err(StaleGeneration {
            ledger: ledger_gen,
            incoming: incoming_gen,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_only_a_lower_generation() {
        assert_eq!(accept(0, 0), Ok(()));
        assert_eq!(accept(41, 42), Ok(()));
        assert_eq!(accept(42, 42), Ok(()));
        assert_eq!(
            accept(42, 41),
            Err(StaleGeneration {
                ledger: 42,
                incoming: 41
            })
        );
        assert_eq!(
            accept(u64::MAX, 0).map_err(|e| e.to_string()),
            Err(format!("stale generation 0: the ledger is at {}", u64::MAX))
        );
    }
}
