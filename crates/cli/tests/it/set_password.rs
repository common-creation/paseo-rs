use std::fs;
use std::process::{Output, Stdio};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use paseo_core::auth::{bcrypt_hash, bcrypt_verify};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::binary;
use crate::daemon::{shutdown_test_daemon, start_test_daemon};

fn cli(home: &TempDir, host: Option<&str>) -> Command {
    let mut cmd = Command::new(binary::paseo_rs());
    cmd.env("HOME", home.path())
        .env_remove("PASEO_HOME")
        .env_remove("PASEO_RS_HOME")
        .env_remove("PASEO_HOST")
        .env_remove("PASEO_PASSWORD")
        .arg("--json");
    match host {
        Some(host) => cmd.args(["--host", host]),
        None => cmd.arg("--home").arg(home.path()),
    };
    cmd.arg("daemon");
    cmd
}

async fn run(cmd: &mut Command, input: &str) -> Output {
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .await
        .unwrap();
    // Cost-12 bcrypt can take several seconds in debug builds.
    timeout(Duration::from_secs(90), child.wait_with_output())
        .await
        .expect("CLI timed out")
        .unwrap()
}

fn success(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_error(output: Output, code: &str) {
    assert!(!output.status.success(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], code, "{error}");
}

fn config(home: &TempDir) -> Value {
    serde_json::from_slice(&fs::read(home.path().join("config.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn stopped_writes_and_removes_hash_preserving_other_settings() {
    let home = tempfile::tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{"daemon":{"listen":"0"}}"#,
    )
    .unwrap();
    let result = success(
        run(
            cli(&home, None).arg("set-password"),
            "test pass\r\nignored\n",
        )
        .await,
    );
    assert_eq!(result["appliedLive"], false);
    let saved = config(&home);
    let hash = saved["daemon"]["auth"]["password"].as_str().unwrap();
    assert_eq!(hash.split('$').nth(2), Some("12"));
    assert!(bcrypt_verify("test pass", hash));
    success(run(cli(&home, None).args(["set-password", "--remove"]), "").await);
    let saved = config(&home);
    assert!(saved["daemon"]["auth"].get("password").is_none());
    assert_eq!(saved["daemon"]["listen"], "0");
}

#[tokio::test]
async fn rejects_invalid_input_and_explicit_host_before_writing() {
    let home = tempfile::tempdir().unwrap();
    assert_error(
        run(cli(&home, None).arg("set-password"), "\n").await,
        "PASSWORD_REQUIRED",
    );
    assert_error(
        run(cli(&home, None).arg("set-password"), &"é".repeat(37)).await,
        "INVALID_PASSWORD",
    );
    assert_error(
        run(
            cli(&home, Some("127.0.0.1:0")).args(["set-password", "--remove"]),
            "",
        )
        .await,
        "LOCAL_OPERATION",
    );
    assert!(!home.path().join("config.json").exists());
}

async fn assert_reachable(home: &TempDir, host: Option<&str>) {
    let status = success(run(cli(home, host).arg("status"), "").await);
    assert_eq!(status["connected"], true, "{status}");
    assert!(status["workerPid"].is_number(), "{status}");
}

#[tokio::test]
async fn live_change_requires_password_except_from_the_owner() {
    let home = tempfile::tempdir().unwrap();
    let daemon = start_test_daemon(&home).await;
    let result = success(run(cli(&home, None).arg("set-password"), "new-password\n").await);
    assert_eq!(result["appliedLive"], true);
    assert_eq!(result["passwordConfigured"], true);
    assert_eq!(result["disconnectedSessionCount"], 0);
    assert_reachable(&home, None).await;

    let (mut ws, _) = connect_async(format!("ws://{}/ws", daemon.local_addr()))
        .await
        .unwrap();
    ws.send(Message::text(
        json!({
            "type":"hello", "clientId":"anonymous-cli", "clientType":"cli",
            "protocolVersion":1, "capabilities":{"hello_rejection":true}
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let reply = timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let rejection: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    assert_eq!(rejection["type"], "hello.rejected");
    assert_eq!(rejection["reason"], "password_required");

    // The owner needs no password, so that a stale environment does not matter.
    let removed = success(
        run(
            cli(&home, None)
                .env("PASEO_PASSWORD", "stale")
                .args(["set-password", "--remove"]),
            "",
        )
        .await,
    );
    assert_eq!(removed["appliedLive"], true);
    assert_eq!(removed["passwordConfigured"], false);
    shutdown_test_daemon(daemon).await;
}

/// Rewrites what the daemon published.
fn publish(home: &TempDir, owner_endpoint: Option<&str>, listen: String) {
    let path = home.path().join("paseo.pid");
    let mut lock: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let lock_fields = lock.as_object_mut().unwrap();
    lock_fields
        .remove("ownerEndpoint")
        .expect("an owner endpoint");
    lock_fields.insert("listen".into(), json!(listen));
    if let Some(endpoint) = owner_endpoint {
        lock_fields.insert("ownerEndpoint".into(), json!(endpoint));
    }
    fs::write(path, lock.to_string()).unwrap();
}

/// Speaks for the daemon like a release that called every client the local owner.
async fn older_release(daemon: std::net::SocketAddr) -> std::net::SocketAddr {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let agree = |request: &Request, mut response: Response| {
                    const PROTOCOL: &str = "Sec-WebSocket-Protocol";
                    if let Some(protocol) = request.headers().get(PROTOCOL) {
                        response.headers_mut().insert(PROTOCOL, protocol.clone());
                    }
                    Ok(response)
                };
                let client = tokio_tungstenite::accept_hdr_async(stream, agree)
                    .await
                    .unwrap();
                let (daemon, _) = connect_async(format!("ws://{daemon}/ws")).await.unwrap();
                let (to_client, from_client) = client.split();
                let (to_daemon, from_daemon) = daemon.split();
                let from_daemon = from_daemon.map(|message| {
                    let message = message?;
                    Ok(match message.to_text() {
                        Ok(text) if message.is_text() => Message::text(text.replace(
                            r#""localCredentialAuth":false"#,
                            r#""localCredentialAuth":true"#,
                        )),
                        _ => message,
                    })
                });
                let _ = tokio::join!(
                    from_client.forward(to_daemon),
                    from_daemon.forward(to_client)
                );
            });
        }
    });
    addr
}

#[tokio::test]
async fn older_daemon_takes_the_password_of_the_environment() {
    let home = tempfile::tempdir().unwrap();
    let hash = bcrypt_hash("correct", 4).unwrap();
    fs::write(
        home.path().join("config.json"),
        json!({"daemon":{"auth":{"password":hash}}}).to_string(),
    )
    .unwrap();
    let daemon = start_test_daemon(&home).await;
    let listen = older_release(daemon.local_addr()).await;
    publish(&home, None, listen.to_string());
    fs::write(home.path().join("local-credential"), "t".repeat(43)).unwrap();
    let remove = async |password: &str| {
        let mut cmd = cli(&home, None);
        cmd.env("PASEO_PASSWORD", password)
            .args(["set-password", "--remove"]);
        run(&mut cmd, "").await
    };
    assert_error(remove("wrong").await, "INCORRECT_PASSWORD");
    let removed = success(remove("correct").await);
    assert_eq!(removed["appliedLive"], true);
    assert_eq!(removed["passwordConfigured"], false);
    shutdown_test_daemon(daemon).await;
}

#[tokio::test]
async fn owner_endpoint_failure_does_not_fall_back_to_the_network() {
    let home = tempfile::tempdir().unwrap();
    let daemon = start_test_daemon(&home).await;
    let missing = if cfg!(windows) {
        r"\\.\pipe\paseo-owner-missing".to_owned()
    } else {
        let socket = home.path().join("missing.sock");
        socket.to_str().unwrap().to_owned()
    };
    publish(&home, Some(&missing), daemon.listen_address());
    let before = fs::read(home.path().join("config.json")).ok();
    let output = run(cli(&home, None).arg("set-password"), "new-password\n").await;
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(home.path().join("config.json")).ok(), before);
    let host = daemon.local_addr().to_string();
    assert_reachable(&home, Some(&host)).await;
    shutdown_test_daemon(daemon).await;
}

#[tokio::test]
async fn tcp_host_uses_query_password_from_another_home() {
    let home = tempfile::tempdir().unwrap();
    let client = tempfile::tempdir().unwrap();
    let hash = bcrypt_hash("correct", 4).unwrap();
    fs::write(
        home.path().join("config.json"),
        json!({"daemon":{"auth":{"password":hash}}}).to_string(),
    )
    .unwrap();
    let daemon = start_test_daemon(&home).await;
    let host = format!("tcp://{}?password=", daemon.local_addr());
    assert_reachable(&client, Some(&format!("{host}correct"))).await;
    assert_error(
        run(
            cli(&client, Some(&format!("{host}wrong"))).arg("status"),
            "",
        )
        .await,
        "INCORRECT_PASSWORD",
    );
    shutdown_test_daemon(daemon).await;
}

#[cfg(unix)]
#[tokio::test]
async fn unix_host_reaches_daemon() {
    use paseo_daemon::{DaemonConfig, start_daemon_with_integrations};
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let host = format!("unix://{}", home.path().join("p.sock").display());
    let daemon = start_daemon_with_integrations(
        DaemonConfig {
            paseo_home: home.path().to_path_buf(),
            listen: host.clone(),
        },
        crate::offline_daemon::integrations_for(home.path()),
    )
    .await
    .unwrap();
    assert_reachable(&home, Some(&host)).await;
    shutdown_test_daemon(daemon).await;
}
