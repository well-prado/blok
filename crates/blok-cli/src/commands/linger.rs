//! What `serve` does between `SIGTERM` and closing its port (BLOK-464). A load balancer takes some
//! seconds to stop sending requests to a replica it is removing, and those would meet a closed port.

use std::time::Duration;

use blok_domain::BlokError;

/// How long the port stays open after `SIGTERM` where a balancer sits in front.
const BEHIND_BALANCER: Duration = Duration::from_secs(5);
/// Platforms give 30 s between `SIGTERM` and `SIGKILL`, and requests in flight need their share.
const LONGEST_SECONDS: u32 = 300;

/// `BLOK_STOP_DELAY_SECONDS`, else 5 s in Kubernetes and Azure Container Apps, else none. No
/// balancer sends requests to `dev`, wherever it runs, so it never waits (BLOK-492).
pub(crate) fn from_env(dev: bool) -> Result<Duration, BlokError> {
    if dev {
        return Ok(Duration::ZERO);
    }
    let set = std::env::var("BLOK_STOP_DELAY_SECONDS").ok();
    let balanced = ["KUBERNETES_SERVICE_HOST", "CONTAINER_APP_NAME"]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    delay(set.as_deref(), balanced)
}

fn delay(set: Option<&str>, balanced: bool) -> Result<Duration, BlokError> {
    let Some(raw) = set else {
        return Ok(if balanced {
            BEHIND_BALANCER
        } else {
            Duration::ZERO
        });
    };
    match raw.trim().parse::<u32>() {
        Ok(seconds) if seconds <= LONGEST_SECONDS => Ok(Duration::from_secs(seconds.into())),
        _ => Err(BlokError::invalid_input(
            format!(
                "BLOK_STOP_DELAY_SECONDS must be a whole number of seconds up to {LONGEST_SECONDS}, not \"{raw}\""
            ),
            "cli.serve",
        )),
    }
}

/// Holds the port open for `delay` after a `SIGTERM`; Ctrl-C, or a second signal, ends it at once.
pub(crate) async fn hold(signal: super::dev::StopSignal, delay: Duration) {
    if signal == super::dev::StopSignal::Terminate && !delay.is_zero() {
        tokio::select! {
            () = tokio::time::sleep(delay) => {},
            _ = super::dev::shutdown_signal() => {},
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_replica_behind_a_balancer_waits_unless_told_otherwise() {
        assert_eq!(delay(None, false).unwrap(), Duration::ZERO);
        assert_eq!(delay(None, true).unwrap(), BEHIND_BALANCER);
        assert_eq!(delay(Some("0"), true).unwrap(), Duration::ZERO);
        assert_eq!(delay(Some("12"), false).unwrap(), Duration::from_secs(12));
        for wrong in ["", "-1", "5s", "301"] {
            assert!(delay(Some(wrong), false).is_err(), "{wrong}");
        }
    }
}
