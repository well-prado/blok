//! `BLOK_DB_WAIT_SECONDS` (CLOUD-252): boot waits for a Postgres server that is still starting, and
//! does not wait for one that answered no. The server here is a socket that speaks just enough.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use blok_store_sql::SqlStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A Postgres `ErrorResponse` with this SQLSTATE.
fn refusal(code: &str) -> Vec<u8> {
    let fields = format!("SFATAL\0VFATAL\0C{code}\0Mno\0\0");
    let mut out = vec![b'E'];
    out.extend(u32::try_from(fields.len() + 4).unwrap().to_be_bytes());
    out.extend(fields.as_bytes());
    out
}

/// The next client that says something: boot first knocks, and leaves without a word (BLOK-695).
async fn client(listener: &TcpListener) -> TcpStream {
    loop {
        let (socket, _) = listener.accept().await.unwrap();
        if socket.peek(&mut [0_u8; 1]).await.is_ok_and(|n| n > 0) {
            return socket;
        }
    }
}

async fn answer(mut socket: TcpStream, reply: &[u8]) {
    let mut startup = [0_u8; 1024];
    let _ = socket.read(&mut startup).await;
    let _ = socket.write_all(reply).await;
    let _ = socket.read(&mut startup).await;
}

fn url(port: u16) -> String {
    format!("postgres://app@127.0.0.1:{port}/app?sslmode=disable")
}

#[tokio::test]
async fn waits_while_the_server_starts() {
    let port = {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        free.local_addr().unwrap().port()
    };
    // Refused at first, then "the database system is starting up", then in.
    let server = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let socket = client(&listener).await;
        answer(socket, &refusal("57P03")).await;
        let socket = client(&listener).await;
        // AuthenticationOk, ReadyForQuery.
        answer(socket, b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I").await;
    });
    SqlStore::wait_until_reachable(&url(port), Duration::from_secs(20))
        .await
        .unwrap();
    server.abort();
}

#[tokio::test]
async fn a_refused_password_fails_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let socket = client(&listener).await;
        answer(socket, &refusal("28P01")).await;
    });
    let began = Instant::now();
    let err = SqlStore::wait_until_reachable(&url(port), Duration::from_mins(1))
        .await
        .unwrap_err();
    assert!(!err.retryable, "{err:?}");
    assert!(began.elapsed() < Duration::from_secs(5));
    server.abort();
}

#[tokio::test]
async fn gives_up_when_the_patience_ends() {
    let port = {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        free.local_addr().unwrap().port()
    };
    let began = Instant::now();
    let err = SqlStore::wait_until_reachable(&url(port), Duration::from_secs(3))
        .await
        .unwrap_err();
    assert_eq!(err.code, "store_sql_error");
    let took = began.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(8),
        "{took:?}"
    );
}
