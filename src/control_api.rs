//! 后端 WebUI v1 调度器控制通道。
//!
//! 托盘菜单与语言设置向本机后端建立一条短连接至
//! `ws://127.0.0.1:<port>/api/v1/ws?channel=control`，复用后端已有的
//! `instances.list` / `scheduler.start` / `scheduler.stop`。客户端不带 Origin，
//! 通过后端的来源校验；设置了访问密码时仍需执行 `auth.login`。
//!
//! 每条操作独立握手，批量操作复用本次连接；托盘使用频率很低，无需长连接的
//! 心跳/重连状态。支持当前后端的文本 JSON，并兼容旧版二进制分片响应
//! （首字节 0=还有后续、1=末片）。
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig, Message, WebSocket};

/// 查询与鉴权保持短等待；启停还需等待后端回收 worker 并生成 overview。
const CONTROL_CALL_TIMEOUT: Duration = Duration::from_secs(3);
const SCHEDULER_CALL_TIMEOUT: Duration = Duration::from_secs(15);

fn call_timeout(method: &str) -> Duration {
    match method {
        "scheduler.start" | "scheduler.stop" => SCHEDULER_CALL_TIMEOUT,
        _ => CONTROL_CALL_TIMEOUT,
    }
}

fn validate_instance(instance: &str) -> Result<()> {
    // 后端 Pydantic 按 Unicode 字符数限制，而 Rust str::len() 返回 UTF-8 字节数。
    if !(1..=64).contains(&instance.chars().count()) {
        bail!("invalid instance name");
    }
    Ok(())
}

/// `instances.list` 返回的最小字段集；其余字段无需关心。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct InstanceInfo {
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, rename = "currentTask", skip_serializing)]
    pub current_task: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub stagger: Option<StaggerState>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum StaggerState {
    Independent,
    Idle,
    Waiting,
    Running,
    Exempt,
}

#[derive(Deserialize)]
struct StaggerSnapshot {
    config: StaggerConfig,
    queue: Vec<QueueEntry>,
}

#[derive(Deserialize)]
struct StaggerConfig {
    enabled: bool,
    groups: Vec<StaggerGroup>,
}

#[derive(Deserialize)]
struct StaggerGroup {
    members: Vec<String>,
}

#[derive(Deserialize)]
struct QueueEntry {
    name: String,
    state: String,
}

impl StaggerSnapshot {
    fn state_for(&self, item: &InstanceInfo) -> Option<StaggerState> {
        if !self.config.enabled || item.status != "running" {
            return None;
        }
        if !self.config.groups.iter().any(|g| g.members.contains(&item.name)) {
            return Some(StaggerState::Independent);
        }
        match self.queue.iter().find(|e| e.name == item.name).map(|e| e.state.as_str()) {
            Some("waiting") => Some(StaggerState::Waiting),
            Some("running") => Some(StaggerState::Running),
            Some("exempt") => Some(StaggerState::Exempt),
            None if item.current_task.as_deref().unwrap_or_default().is_empty() => Some(StaggerState::Idle),
            _ => None,
        }
    }
}

/// 批量操作结果：成功数 + 失败明细（实例名、错误原因）。
#[derive(Clone, Debug, Serialize)]
pub(crate) struct BatchResult {
    pub succeeded: usize,
    pub failed: Vec<(String, String)>,
}

struct Connection {
    socket: WebSocket<TcpStream>,
    counter: u64,
}

impl Connection {
    fn open(port: u16) -> Result<Self> {
        // 与启动后端使用同一配置；不把密码写入 URL 或日志。
        let config = crate::backend::WebuiLaunchConfig::from_deploy_config(
            crate::setup::get_deploy_config().as_ref(),
        );
        Self::open_with_password(port, config.password.as_deref())
    }

    fn open_with_password(port: u16, password: Option<&str>) -> Result<Self> {
        let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
            .context("connect backend control channel")?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let request = format!("ws://127.0.0.1:{port}/api/v1/ws?channel=control")
            .into_client_request()
            .context("build backend control request")?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        let (mut socket, _) = tungstenite::client::client_with_config(request, stream, Some(config))
            .context("backend control handshake failed")?;
        socket
            .get_mut()
            .set_read_timeout(Some(Duration::from_millis(500)))?;
        let mut connection = Self { socket, counter: 0 };
        // 没有 Origin 只通过来源校验，不等于已通过访问密码认证。
        if let Some(password) = password {
            connection.call("auth.login", json!({"password": password}))?;
        }
        Ok(connection)
    }

    fn recv_json(&mut self, deadline: Instant) -> Result<Value> {
        let mut chunks: Vec<u8> = Vec::new();
        loop {
            if Instant::now() >= deadline {
                bail!("backend control response timed out");
            }
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(&text).context("invalid backend control message")
                }
                Ok(Message::Binary(data)) => {
                    let (last, payload) = data
                        .split_first()
                        .context("empty backend control fragment")?;
                    chunks.extend_from_slice(payload);
                    if *last == 1 {
                        return serde_json::from_slice(&chunks)
                            .context("invalid backend control fragments");
                    }
                    if *last != 0 {
                        bail!("invalid backend control fragment marker");
                    }
                }
                Ok(Message::Ping(_)) => self.socket.flush()?,
                Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
                Ok(Message::Close(_)) => bail!("backend control connection closed"),
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    continue
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.counter += 1;
        let id = format!("tray-{}", self.counter);
        let request = json!({"v":1, "type":"request", "id":id, "method":method, "params":params});
        self.socket.send(Message::Text(request.to_string().into()))?;
        let deadline = Instant::now() + call_timeout(method);
        loop {
            let message = self.recv_json(deadline)?;
            if message.get("type").and_then(Value::as_str) != Some("response") {
                continue;
            }
            if message.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                continue;
            }
            if message.get("ok") == Some(&Value::Bool(true)) {
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
            let error = message.get("error");
            let code = error
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN");
            let detail = error
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            bail!("backend control error {code}: {detail}");
        }
    }

    fn set_language(&mut self, language: &str) -> Result<()> {
        self.call("settings.patch", json!({"values": {"Language": language}}))?;
        Ok(())
    }

    fn schedulers(&mut self) -> Result<Vec<InstanceInfo>> {
        let result = self.call("instances.list", json!({}))?;
        serde_json::from_value(result).context("invalid instances.list result")
    }

    // 错峰状态仅用于显示。旧版后端、权限不足或暂时读不到队列时照常提供启停操作。
    fn list(&mut self) -> Result<Vec<InstanceInfo>> {
        let mut items = self.schedulers()?;
        if items.iter().any(|item| item.status == "running") {
            if let Some(snapshot) = self.call("stagger.get", json!({})).ok()
                .and_then(|data| serde_json::from_value::<StaggerSnapshot>(data).ok())
            {
                for item in &mut items {
                    item.stagger = snapshot.state_for(item);
                }
            }
        }
        Ok(items)
    }

    fn set_scheduler(&mut self, instance: &str, start: bool) -> Result<()> {
        validate_instance(instance)?;
        let method = if start { "scheduler.start" } else { "scheduler.stop" };
        self.call(method, json!({"instance": instance}))?;
        Ok(())
    }

    fn set_all(&mut self, start: bool) -> Result<BatchResult> {
        let instances = self.schedulers()?;
        let mut failed = Vec::new();
        let mut succeeded = 0;
        for item in instances {
            // 后端 alive 时总是 running；error/updating 都没有活 worker。
            // 更新期间不重启，停止全部时也不改未运行实例的恢复标记。
            let should_change = if start {
                matches!(item.status.as_str(), "stopped" | "error")
            } else {
                item.status == "running"
            };
            if !should_change {
                continue;
            }
            match self.set_scheduler(&item.name, start) {
                Ok(()) => succeeded += 1,
                Err(error) => failed.push((item.name, format!("{error:#}"))),
            }
        }
        Ok(BatchResult { succeeded, failed })
    }
}

pub(crate) fn set_language(port: u16, language: &str) -> Result<()> {
    Connection::open(port)?.set_language(language)
}

pub(crate) fn instances(port: u16) -> Result<Vec<InstanceInfo>> {
    Connection::open(port)?.list()
}

pub(crate) fn set_scheduler(port: u16, instance: &str, start: bool) -> Result<()> {
    validate_instance(instance)?;
    Connection::open(port)?.set_scheduler(instance, start)
}

pub(crate) fn set_all(port: u16, start: bool) -> Result<BatchResult> {
    Connection::open(port)?.set_all(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};
    use tungstenite::handshake::server::{Request, Response};

    struct Exchange {
        method: &'static str,
        params: Value,
        result: Value,
        error: Option<(&'static str, &'static str)>,
        delay: Duration,
    }

    impl Exchange {
        fn success(method: &'static str, params: Value, result: Value) -> Self {
            Self {
                method,
                params,
                result,
                error: None,
                delay: Duration::ZERO,
            }
        }
    }

    /// 每个测试仅连接自己的随机 loopback 端口，不读取实际部署配置或密码。
    fn fake_backend(exchanges: Vec<Exchange>) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut socket = tungstenite::accept_hdr(
                stream,
                |request: &Request, response: Response| {
                    assert_eq!(request.uri().to_string(), "/api/v1/ws?channel=control");
                    assert!(request.headers().get("Origin").is_none());
                    Ok(response)
                },
            ).unwrap();
            let auth_required = exchanges.first().is_some_and(|item| item.method == "auth.login");
            socket.send(Message::Text(json!({
                "v": 1, "type": "event", "seq": 1, "topic": "session",
                "data": {"authRequired": auth_required}
            }).to_string().into())).unwrap();
            for (index, exchange) in exchanges.into_iter().enumerate() {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("expected a JSON text request");
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(request, json!({
                    "v": 1, "type": "request", "id": format!("tray-{}", index + 1),
                    "method": exchange.method, "params": exchange.params
                }));
                // 与会话事件一样，不属于当前请求的响应也必须忽略。
                socket.send(Message::Text(json!({
                    "v": 1, "type": "response", "id": "other-client", "ok": true,
                    "result": {"ignored": true}
                }).to_string().into())).unwrap();
                if !exchange.delay.is_zero() {
                    thread::sleep(exchange.delay);
                }
                let reply = if let Some((code, message)) = exchange.error {
                    json!({"v": 1, "type": "response", "id": request["id"], "ok": false,
                        "error": {"code": code, "message": message}})
                } else {
                    json!({"v": 1, "type": "response", "id": request["id"], "ok": true,
                        "result": exchange.result})
                };
                socket.send(Message::Text(reply.to_string().into())).unwrap();
            }
            // 调用方先释放连接再 join；任何额外的调度请求都算协议测试失败。
            assert!(matches!(socket.read(), Err(_) | Ok(Message::Close(_))));
        });
        (port, worker)
    }

    #[test]
    fn language_sync_uses_deploy_patch() {
        let (port, worker) = fake_backend(vec![Exchange::success(
            "settings.patch", json!({"values": {"Language": "ja-JP"}}),
            json!({"updated": {"Language": "ja-JP"}}),
        )]);
        Connection::open_with_password(port, None).unwrap().set_language("ja-JP").unwrap();
        worker.join().unwrap();
    }

    fn instance_snapshot() -> Value {
        json!([
            {"name": "running", "status": "running", "currentTask": "Main"},
            {"name": "待启动", "status": "stopped"},
            {"name": "failed", "status": "error"},
            {"name": "updating", "status": "updating"},
            {"name": "unknown", "status": "unknown"},
            {"name": "missing-status"},
            {"name": "last", "status": "stopped"}
        ])
    }

    #[test]
    fn tray_reads_live_stagger_states_without_changing_scheduler_status() {
        let (port, worker) = fake_backend(vec![
            Exchange::success("instances.list", json!({}), json!([
                {"name":"a","status":"running"}, {"name":"b","status":"running"},
                {"name":"c","status":"running"}, {"name":"d","status":"running","currentTask":null},
                {"name":"e","status":"running"}, {"name":"f","status":"stopped"},
                {"name":"g","status":"running","currentTask":"Tool"}
            ])),
            Exchange::success("stagger.get", json!({}), json!({
                "config":{"enabled":true,"groups":[{"members":["a","b","c","d","f","g"]}]},
                "queue":[{"name":"a","state":"waiting"},{"name":"b","state":"running"},
                         {"name":"c","state":"exempt"},{"name":"f","state":"running"},
                         {"name":"e","state":"waiting"}]
            })),
        ]);
        let mut connection = Connection::open_with_password(port, None).unwrap();
        let items = connection.list().unwrap();
        let rows = serde_json::to_value(&items).unwrap();
        assert_eq!(rows[0]["status"], "running");
        assert_eq!(rows[0]["stagger"], "waiting");
        assert_eq!(rows[1]["stagger"], "running");
        assert_eq!(rows[2]["stagger"], "exempt");
        assert_eq!(rows[3]["stagger"], "idle");
        assert_eq!(rows[4]["stagger"], "independent");
        assert!(rows[5]["stagger"].is_null());
        assert!(rows[6]["stagger"].is_null());
        drop(connection);
        worker.join().unwrap();
    }

    #[test]
    fn tray_preserves_status_when_stagger_is_disabled_unknown_or_missing() {
        for result in [Value::Null, json!({"config":{"enabled":false, "groups":[]},"queue":[]}),
                       json!({"config":{"enabled":true, "groups":[]},"queue":42})] {
            let mut lookup = Exchange::success("stagger.get", json!({}), result);
            if lookup.result.is_null() {
                lookup.error = Some(("METHOD_NOT_FOUND", "unknown method"));
            }
            let (port, worker) = fake_backend(vec![
                Exchange::success("instances.list", json!({}), instance_snapshot()), lookup,
            ]);
            let mut connection = Connection::open_with_password(port, None).unwrap();
            let rows = connection.list().unwrap();
            assert_eq!(rows[0].status, "running");
            assert!(rows.iter().all(|item| item.stagger.is_none()));
            drop(connection);
            worker.join().unwrap();
        }
    }

    #[test]
    fn authenticates_before_listing_and_accepts_plain_json_snapshots() {
        let (port, worker) = fake_backend(vec![
            Exchange::success("auth.login", json!({"password": "fixture-password"}),
                json!({"authenticated": true})),
            Exchange::success("instances.list", json!({}), instance_snapshot()),
        ]);
        let mut connection = Connection::open_with_password(port, Some("fixture-password")).unwrap();
        let items = connection.schedulers().unwrap();
        assert_eq!(items.len(), 7);
        assert_eq!(items[1].name, "待启动");
        assert_eq!(items[3].status, "updating");
        assert_eq!(items[5].status, "");
        drop(connection);
        worker.join().unwrap();
    }

    #[test]
    fn scheduler_accepts_64_unicode_characters_and_rejects_65() {
        let name = "中".repeat(64);
        assert!(name.len() > 64);
        let (port, worker) = fake_backend(vec![
            Exchange::success("scheduler.start", json!({"instance": name}), json!({"status": "running"})),
            Exchange::success("scheduler.stop", json!({"instance": name}), json!({"status": "stopped"})),
        ]);
        let mut connection = Connection::open_with_password(port, None).unwrap();
        connection.set_scheduler(&name, true).unwrap();
        connection.set_scheduler(&name, false).unwrap();
        for invalid in [String::new(), "中".repeat(65), "a".repeat(65)] {
            // 无效输入必须在连接前被拒绝；端口 0 不会指向真实后端。
            let error = set_scheduler(0, &invalid, true).unwrap_err();
            assert_eq!(error.to_string(), "invalid instance name");
        }
        drop(connection);
        worker.join().unwrap();
    }

    #[test]
    fn start_all_skips_running_and_updating_and_continues_after_an_error() {
        let mut rejected = Exchange::success("scheduler.start", json!({"instance": "failed"}), Value::Null);
        rejected.error = Some(("START_FAILED", "fixture worker did not start"));
        let (port, worker) = fake_backend(vec![
            Exchange::success("instances.list", json!({}), instance_snapshot()),
            Exchange::success("scheduler.start", json!({"instance": "待启动"}), json!({"status": "running"})),
            rejected,
            Exchange::success("scheduler.start", json!({"instance": "last"}), json!({"status": "running"})),
        ]);
        let mut connection = Connection::open_with_password(port, None).unwrap();
        let result = connection.set_all(true).unwrap();
        assert_eq!(result.succeeded, 2);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].0, "failed");
        assert!(result.failed[0].1.contains("START_FAILED: fixture worker did not start"));
        drop(connection);
        worker.join().unwrap();
    }

    #[test]
    fn stop_all_only_stops_running_workers() {
        let (port, worker) = fake_backend(vec![
            Exchange::success("instances.list", json!({}), instance_snapshot()),
            Exchange::success("scheduler.stop", json!({"instance": "running"}), json!({"status": "stopped"})),
        ]);
        let mut connection = Connection::open_with_password(port, None).unwrap();
        let result = connection.set_all(false).unwrap();
        assert_eq!(result.succeeded, 1);
        assert!(result.failed.is_empty());
        drop(connection);
        worker.join().unwrap();
    }

    #[test]
    fn scheduler_stop_waits_beyond_the_query_deadline() {
        let mut stop = Exchange::success("scheduler.stop", json!({"instance": "running"}),
            json!({"instance": "running", "status": "stopped"}));
        stop.delay = CONTROL_CALL_TIMEOUT + Duration::from_millis(250);
        let (port, worker) = fake_backend(vec![stop]);
        let mut connection = Connection::open_with_password(port, None).unwrap();
        connection.set_scheduler("running", false).unwrap();
        drop(connection);
        worker.join().unwrap();
    }
}
