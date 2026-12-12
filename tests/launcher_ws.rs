//! 无 WebView 的真实回环 WS 回归；同时验证协议和可取消的会话生命周期。
#[path = "../src/launcher_control.rs"]
mod launcher_control;
#[path = "../src/launcher_protocol.rs"]
mod launcher_protocol;

use anyhow::Result;
use launcher_control::{start_launcher_channel, ChannelHandler};
use serde_json::{json, Value};
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    handshake::server::{Request, Response},
    Message, WebSocket,
};

#[derive(Default)]
struct Handler {
    writes: AtomicUsize,
    notices: AtomicUsize,
}

impl ChannelHandler for Handler {
    fn autostart(&self, enabled: Option<bool>) -> Result<Value> {
        if enabled.is_some() {
            self.writes.fetch_add(1, Ordering::SeqCst);
        }
        Ok(json!({"supported":true,"enabled":enabled.unwrap_or(false)}))
    }

    fn notification(&self, _data: Value) -> Result<()> {
        self.notices.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

fn accept_pending_hello(listener: &TcpListener) -> WebSocket<TcpStream> {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut socket = tungstenite::accept_hdr(stream, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/api/v2/launcher/ws");
        assert_eq!(request.headers()["authorization"], "Bearer fixture-secret");
        Ok(response)
    })
    .unwrap();
    let hello = read(&mut socket);
    assert_eq!(hello["method"], "session.hello");
    assert_eq!(hello["params"]["protocolVersion"], 2);
    assert_eq!(
        hello["params"]["launcherVersion"],
        env!("CARGO_PKG_VERSION")
    );
    socket
}

fn accept(listener: &TcpListener) -> WebSocket<TcpStream> {
    let mut socket = accept_pending_hello(listener);
    write(
        &mut socket,
        json!({"type":"response","id":"hello","ok":true,
                              "result":{"protocolVersion":2,"heartbeatSeconds":15}}),
    );
    socket
}

fn read(socket: &mut WebSocket<TcpStream>) -> Value {
    serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap()
}

fn write(socket: &mut WebSocket<TcpStream>, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .unwrap();
}

fn response(socket: &mut WebSocket<TcpStream>, id: &str, login: &mut bool) -> Value {
    loop {
        let message = read(socket);
        if message["type"] == "request" && message["method"] == "login.issue" {
            write(
                socket,
                json!({"type":"response","id":message["id"],"ok":true,
                                 "result":{"ticket":"safe_ticket","ttl":60}}),
            );
            *login = true;
        } else {
            assert_eq!(message["id"], id);
            return message;
        }
    }
}

struct ReadinessFixture {
    channel: Arc<launcher_control::LauncherChannel>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ReadinessFixture {
    fn start(port: u16) -> Self {
        let (channel, worker) = start_launcher_channel(
            port,
            "fixture-secret".into(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Handler::default()),
        );
        Self {
            channel,
            worker: Some(worker),
        }
    }
}

impl Drop for ReadinessFixture {
    fn drop(&mut self) {
        self.channel.close();
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

fn wait_for_ready(channel: &launcher_control::LauncherChannel, expected: bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while channel.is_ready() != expected {
        assert!(
            Instant::now() < deadline,
            "channel readiness did not become {expected}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn assert_peer_closed(socket: &mut WebSocket<TcpStream>) {
    match socket.read() {
        Ok(Message::Close(_))
        | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed)
        | Err(tungstenite::Error::Protocol(
            tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
        )) => {}
        Err(tungstenite::Error::Io(error))
            if !matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) => {}
        other => panic!("expected the client to close its connection, got {other:?}"),
    }
}

#[test]
fn readiness_requires_a_successful_hello_and_close_clears_it_immediately() {
    let listener = listener();
    let fixture = ReadinessFixture::start(listener.local_addr().unwrap().port());
    assert!(!fixture.channel.is_ready());
    let mut socket = accept_pending_hello(&listener);
    assert!(
        !fixture.channel.is_ready(),
        "the WebSocket upgrade alone is insufficient"
    );
    write(
        &mut socket,
        json!({"type":"response","id":"unrelated","ok":true,"result":{"protocolVersion":2}}),
    );
    // Pong proves the preceding response has been processed without accepting it as hello.
    socket.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
    assert_eq!(socket.read().unwrap(), Message::Pong(vec![1, 2, 3].into()));
    assert!(!fixture.channel.is_ready());
    write(
        &mut socket,
        json!({"type":"response","id":"hello","ok":true,"result":{"protocolVersion":2}}),
    );
    wait_for_ready(&fixture.channel, true);
    fixture.channel.close();
    assert!(
        !fixture.channel.is_ready(),
        "close must not wait for the worker to finish"
    );
}

#[test]
fn rejected_or_malformed_hellos_never_make_the_channel_ready() {
    for (name, reply) in [
        ("rejected", json!({"type":"response","id":"hello","ok":false,
            "error":{"code":"REJECTED","message":"fixture rejection"}})),
        ("contradictory error", json!({"type":"response","id":"hello","ok":true,
            "result":{"protocolVersion":2},"error":{"code":"REJECTED","message":"not successful"}})),
        ("wrong version", json!({"type":"response","id":"hello","ok":true,"result":{"protocolVersion":1}})),
        ("string version", json!({"type":"response","id":"hello","ok":true,"result":{"protocolVersion":"2"}})),
        ("missing result", json!({"type":"response","id":"hello","ok":true})),
        ("malformed envelope", json!({"type":"response","id":"hello","ok":"true","result":{"protocolVersion":2}})),
        ("unknown field", json!({"type":"response","id":"hello","ok":true,"result":{"protocolVersion":2},"extra":true})),
    ] {
        let listener = listener();
        let fixture = ReadinessFixture::start(listener.local_addr().unwrap().port());
        let mut socket = accept_pending_hello(&listener);
        assert!(!fixture.channel.is_ready(), "{name}");
        write(&mut socket, reply);
        // The disconnect is the acknowledgement that the invalid hello has been rejected.
        assert_peer_closed(&mut socket);
        assert!(
            !fixture.channel.is_ready(),
            "{name} must not authenticate the connection"
        );
    }
}

#[test]
fn a_rejected_websocket_upgrade_never_makes_the_channel_ready() {
    let listener = listener();
    let fixture = ReadinessFixture::start(listener.local_addr().unwrap().port());
    assert!(!fixture.channel.is_ready());
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let rejected = tungstenite::accept_hdr(stream, |request: &Request, _response: Response| {
        assert_eq!(request.headers()["authorization"], "Bearer fixture-secret");
        Err(tungstenite::http::Response::builder()
            .status(403)
            .body(Some("fixture handshake rejection".to_owned()))
            .unwrap())
    });
    assert!(rejected.is_err());
    assert!(!fixture.channel.is_ready());
}

#[test]
fn disconnect_clears_readiness_and_reconnect_requires_its_own_hello() {
    let listener = listener();
    let fixture = ReadinessFixture::start(listener.local_addr().unwrap().port());
    let mut socket = accept(&listener);
    wait_for_ready(&fixture.channel, true);
    socket.close(None).unwrap();
    assert_peer_closed(&mut socket);
    wait_for_ready(&fixture.channel, false);

    let mut socket = accept_pending_hello(&listener);
    assert!(
        !fixture.channel.is_ready(),
        "a previous connection's hello must not be reused"
    );
    write(
        &mut socket,
        json!({"type":"response","id":"hello","ok":true,"result":{"protocolVersion":2}}),
    );
    wait_for_ready(&fixture.channel, true);
    drop(socket); // Abrupt TCP disconnect, without a WebSocket close frame.
    wait_for_ready(&fixture.channel, false);
}

#[test]
fn protocol_failure_clears_previously_established_readiness() {
    let listener = listener();
    let fixture = ReadinessFixture::start(listener.local_addr().unwrap().port());
    let mut socket = accept(&listener);
    wait_for_ready(&fixture.channel, true);
    write(
        &mut socket,
        json!({"type":"event","id":"invalid-event","topic":"unknown","data":{}}),
    );
    assert_peer_closed(&mut socket);
    wait_for_ready(&fixture.channel, false);
}

#[test]
fn commands_are_strict_correlated_and_deduplicated_and_login_uses_same_socket() {
    let listener = listener();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(Handler::default());
    let checked = handler.clone();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        let mut login = false;
        let command = json!({"type":"request","id":"command-1","method":"autostart.set",
                             "params":{"enabled":true}});
        write(&mut socket, command.clone());
        let reply = response(&mut socket, "command-1", &mut login);
        assert_eq!(reply["id"], "command-1");
        assert_eq!(reply["result"]["enabled"], true);
        write(&mut socket, command);
        assert_eq!(response(&mut socket, "command-1", &mut login), reply);
        assert_eq!(checked.writes.load(Ordering::SeqCst), 1);
        write(
            &mut socket,
            json!({"type":"request","id":"bad","method":"autostart.set","params":{"enabled":"yes"}}),
        );
        assert_eq!(
            response(&mut socket, "bad", &mut login)["error"]["code"],
            "INVALID_PARAMS"
        );
        write(
            &mut socket,
            json!({"type":"request","id":"unknown","method":"__dict__","params":{}}),
        );
        assert_eq!(
            response(&mut socket, "unknown", &mut login)["error"]["code"],
            "METHOD_NOT_FOUND"
        );
        write(
            &mut socket,
            json!({"type":"request","id":"expired","method":"autostart.set",
                                 "params":{"enabled":false},"deadline":1.0}),
        );
        assert_eq!(
            response(&mut socket, "expired", &mut login)["error"]["code"],
            "TIMEOUT"
        );
        if !login {
            let request = read(&mut socket);
            assert_eq!(request["method"], "login.issue");
            write(
                &mut socket,
                json!({"type":"response","id":request["id"],"ok":true,
                                     "result":{"ticket":"safe_ticket","ttl":60}}),
            );
        }
    });
    let (channel, worker) = start_launcher_channel(
        port,
        "fixture-secret".into(),
        Arc::new(AtomicBool::new(false)),
        handler.clone(),
    );
    assert_eq!(channel.login_ticket().unwrap(), "safe_ticket");
    server.join().unwrap();
    let started = Instant::now();
    channel.close();
    worker.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(handler.writes.load(Ordering::SeqCst), 1);
}

#[test]
fn notification_is_acknowledged_and_not_displayed_twice_after_reconnect() {
    let listener = listener();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(Handler::default());
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let mut socket = accept(&listener);
            write(
                &mut socket,
                json!({"type":"request","id":"replayed-command",
                                     "method":"autostart.set","params":{"enabled":true}}),
            );
            assert_eq!(read(&mut socket)["ok"], true);
            write(
                &mut socket,
                json!({"type":"event","id":"notification-1","topic":"notification",
                                     "data":{"instance":"fixture","title":"title","content":"body"}}),
            );
            let ack = read(&mut socket);
            assert_eq!(ack["method"], "notifications.ack");
            assert_eq!(ack["params"]["ids"], json!(["notification-1"]));
        }
    });
    let (channel, worker) = start_launcher_channel(
        port,
        "fixture-secret".into(),
        Arc::new(AtomicBool::new(false)),
        handler.clone(),
    );
    server.join().unwrap();
    channel.close();
    worker.join().unwrap();
    assert_eq!(handler.notices.load(Ordering::SeqCst), 1);
    assert_eq!(handler.writes.load(Ordering::SeqCst), 1);
}

#[test]
fn malformed_protocol_fields_and_unsafe_tickets_are_rejected() {
    assert!(
        serde_json::from_value::<launcher_protocol::Incoming>(json!({
            "type":"request","id":"x","method":"autostart.get","params":{},"unknown":true
        }))
        .is_err()
    );
    assert!(!launcher_protocol::valid_ticket("secret&password=leak"));
    assert!(!launcher_protocol::valid_ticket(""));
    assert!(launcher_protocol::valid_ticket("opaque_ticket-123"));
}

#[test]
fn idle_connection_is_cancelled_without_waiting_for_server_data() {
    let listener = listener();
    let port = listener.local_addr().unwrap().port();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        ready_tx.send(()).unwrap();
        let _ = socket.read();
    });
    let (channel, worker) = start_launcher_channel(
        port,
        "fixture-secret".into(),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Handler::default()),
    );
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    channel.close();
    worker.join().unwrap();
    server.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
#[ignore = "requires the Python launcher API fixture; run with AZURPILOT_TEST_BACKEND_PORT"]
fn python_backend_interop() {
    let port = std::env::var("AZURPILOT_TEST_BACKEND_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let handler = Arc::new(Handler::default());
    let (channel, worker) = start_launcher_channel(
        port,
        "fixture-secret".into(),
        Arc::new(AtomicBool::new(false)),
        handler.clone(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while handler.writes.load(Ordering::SeqCst) == 0 || handler.notices.load(Ordering::SeqCst) == 0
    {
        if Instant::now() >= deadline {
            channel.close();
            worker.join().unwrap();
            panic!("Python backend did not deliver command and notification");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(launcher_protocol::valid_ticket(
        &channel.login_ticket().unwrap()
    ));
    channel.close();
    worker.join().unwrap();
}
