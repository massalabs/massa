//! Copyright (c) 2026 MASSA LABS <info@massa.net>

use std::{
    net::SocketAddr,
    sync::{Arc, Condvar, Mutex},
};

use massa_api_exports::config::APIConfig;
use massa_execution_exports::MockExecutionController;
use massa_models::config::CHAINID;
use massa_protocol_exports::MockProtocolController;
use massa_wallet::Wallet;
use parking_lot::RwLock;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::{tests::mock::start_public_api, Private, RpcServer, StopHandle, API};

const REQUEST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"get_staking_addresses","params":[]}"#;

async fn start_private_api(addr: SocketAddr, allow_hosts_private: Vec<String>) -> StopHandle {
    let (_, config) = start_public_api(addr);
    let config = APIConfig {
        enable_ws: false,
        allow_hosts_private,
        ..config
    };
    let wallet_dir = tempfile::tempdir().unwrap();
    let wallet = Wallet::new(
        wallet_dir.path().join("wallet"),
        "password".to_string(),
        *CHAINID,
    )
    .unwrap();

    API::<Private>::new(
        Box::new(MockProtocolController::new()),
        Box::new(MockExecutionController::new()),
        config.clone(),
        Arc::new((Mutex::new(false), Condvar::new())),
        Arc::new(RwLock::new(wallet)),
    )
    .serve(&addr, &config)
    .await
    .expect("failed to start PRIVATE API")
}

/// Send a raw HTTP request, to control the `Host` header, and return the lowercase response
async fn send(addr: SocketAddr, method: &str, host: &str, headers: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} / HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Type: application/json\r\n\
        Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response.to_lowercase()
}

async fn is_accepted(addr: SocketAddr, host: &str) -> bool {
    let response = send(addr, "POST", host, "", REQUEST).await;
    let accepted = response.starts_with("http/1.1 200");
    assert!(
        accepted || response.starts_with("http/1.1 403"),
        "{response}"
    );
    accepted
}

#[tokio::test]
async fn private_api_no_cross_origin() {
    let addr: SocketAddr = "127.0.0.1:5083".parse().unwrap();
    let handle = start_private_api(addr, vec![]).await;

    let preflight = send(
        addr,
        "OPTIONS",
        "127.0.0.1:5083",
        "Origin: https://example.com\r\nAccess-Control-Request-Method: POST\r\n\
        Access-Control-Request-Headers: content-type\r\n",
        "",
    )
    .await;
    assert!(
        !preflight.contains("access-control-allow-origin"),
        "{preflight}"
    );

    handle.stop().await;
}

#[tokio::test]
async fn private_api_default_hosts() {
    let addr: SocketAddr = "127.0.0.1:5084".parse().unwrap();
    let handle = start_private_api(addr, vec![]).await;

    for host in ["127.0.0.1:5084", "localhost:5084", "[::1]:5084"] {
        assert!(is_accepted(addr, host).await, "{host} must be accepted");
    }
    // forwarded port
    assert!(is_accepted(addr, "localhost:8080").await);
    for host in ["example.com:5084", "localhost.example.com:5084"] {
        assert!(!is_accepted(addr, host).await, "{host} must be rejected");
    }

    handle.stop().await;
}

#[tokio::test]
async fn private_api_allow_hosts_private() {
    // bound to every interface: only the loopback and configured hosts are accepted
    let bind: SocketAddr = "0.0.0.0:5085".parse().unwrap();
    let addr: SocketAddr = "127.0.0.1:5085".parse().unwrap();
    let handle = start_private_api(bind, vec!["node.example.com:*".to_string()]).await;

    assert!(is_accepted(addr, "localhost:5085").await);
    assert!(is_accepted(addr, "node.example.com:5085").await);
    assert!(!is_accepted(addr, "example.com:5085").await);

    handle.stop().await;
}

#[test]
fn private_api_bind_address_host() {
    let (_, config) = start_public_api("[::]:0".parse().unwrap());
    let hosts = |bind: &str| crate::HttpAccess::private(&bind.parse().unwrap(), &config).hosts;

    assert!(hosts("192.168.1.10:33034").contains(&"192.168.1.10:*".to_string()));
    assert!(hosts("[fd00::1]:33034").contains(&"[fd00::1]:*".to_string()));
    assert_eq!(hosts("0.0.0.0:33034").len(), 3);
    assert_eq!(hosts("[::]:33034").len(), 3);
}
