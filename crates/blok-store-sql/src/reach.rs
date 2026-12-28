//! Finding a PostgreSQL server the moment the network to it works (BLOK-695).
//!
//! A replica may start before its network does: an app that wakes from zero on a private network
//! waits several seconds for a route to its database. A connection opened meanwhile gets no answer,
//! and the kernel asks again ever more rarely (Linux: 7, 11, 19, then 35 seconds after the first), so
//! a route that opens at 12 s went unnoticed until 19 s.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::str::FromStr as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt as _};
use sqlx::postgres::PgConnectOptions;
use tokio::net::TcpStream;

/// The pause between two asks. The earlier ones go on: a far server may need longer to answer.
const KNOCK_EVERY: Duration = Duration::from_millis(500);
/// How long boot knocks when nobody set a patience: what the pool waits for its first connection.
pub(crate) const KNOCK_FOR: Duration = Duration::from_secs(30);
/// A wait worth a line in the log.
const WORTH_SAYING: Duration = Duration::from_secs(1);

/// Returns once the server's address answers, yes or no, or `patience` ends. It decides nothing: the
/// connection that follows says what is wrong, if anything is.
pub(crate) async fn knock(database_url: &str, patience: Duration) {
    let Ok(options) = PgConnectOptions::from_str(database_url) else {
        return;
    };
    let host = options.get_host();
    if options.get_socket().is_some() || host.starts_with('/') {
        return;
    }
    // An IPv6 address comes in the brackets of its URL.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = options.get_port();
    let began = Instant::now();
    let found = OnceLock::new();
    let answered = first_answer(patience, || async {
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
        found.get_or_init(|| began.elapsed());
        TcpStream::connect(&addresses[..]).await
    })
    .await;
    if let Some(line) = said(answered, began.elapsed(), found.get().copied()) {
        eprintln!("{line}");
    }
}

/// What a wait worth saying says: how long it was, and how much of it went to finding the address of
/// the server's name (a private network has a name server of its own, as late as its routes).
fn said(answered: bool, waited: Duration, found: Option<Duration>) -> Option<String> {
    if waited < WORTH_SAYING {
        return None;
    }
    let name = found.map_or_else(
        || "its name was not found".to_owned(),
        |after| format!("its name was found after {:.1} s", after.as_secs_f32()),
    );
    let what = if answered {
        "answered after"
    } else {
        "gave no answer in"
    };
    Some(format!(
        "blok: the database {what} {:.1} s ({name})",
        waited.as_secs_f32()
    ))
}

/// Asks every [`KNOCK_EVERY`] without giving up on the earlier asks, until one is answered.
async fn first_answer<T, F>(patience: Duration, mut ask: impl FnMut() -> F) -> bool
where
    F: Future<Output = io::Result<T>>,
{
    let asked = FuturesUnordered::new();
    tokio::pin!(asked);
    let knocking = async {
        loop {
            asked.push(ask());
            if tokio::time::timeout(KNOCK_EVERY, asked.next())
                .await
                .is_ok()
            {
                return;
            }
        }
    };
    tokio::time::timeout(patience, knocking).await.is_ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A network that drops every packet until `opens`, as an ask sent before then never hears back.
    async fn ask_through(opens: tokio::time::Instant) -> io::Result<()> {
        if tokio::time::Instant::now() < opens {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_route_that_opens_late_is_noticed_at_once() {
        let began = tokio::time::Instant::now();
        let opens = began + Duration::from_millis(12_100);
        assert!(first_answer(KNOCK_FOR, || ask_through(opens)).await);
        assert!(began.elapsed() <= Duration::from_millis(12_600));
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_slower_than_the_pause_is_not_dropped() {
        let began = tokio::time::Instant::now();
        let slow = || async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(())
        };
        assert!(first_answer(KNOCK_FOR, slow).await);
        assert_eq!(began.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_is_an_answer_and_silence_ends_with_the_patience() {
        let began = tokio::time::Instant::now();
        let refuse = || async { Err::<(), _>(io::Error::from(io::ErrorKind::ConnectionRefused)) };
        assert!(first_answer(KNOCK_FOR, refuse).await);
        assert_eq!(began.elapsed(), Duration::ZERO);
        let silent = std::future::pending::<io::Result<()>>;
        assert!(!first_answer(Duration::from_secs(4), silent).await);
        assert_eq!(began.elapsed(), Duration::from_secs(4));
    }

    #[test]
    fn a_long_wait_says_where_it_went_and_whether_it_ended() {
        let s = Duration::from_secs_f32;
        assert_eq!(said(true, s(0.4), Some(s(0.1))), None);
        assert_eq!(
            said(true, s(12.1), Some(s(11.9))).unwrap(),
            "blok: the database answered after 12.1 s (its name was found after 11.9 s)"
        );
        assert_eq!(
            said(false, s(30.0), None).unwrap(),
            "blok: the database gave no answer in 30.0 s (its name was not found)"
        );
    }
}
