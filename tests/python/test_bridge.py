"""Isolated security/protocol tests; no real GUI, config or emulator is started.

Run from the launcher root:
  python -B -m unittest discover -s tests/python -v
Optional real Gateway coverage (imports only socket/protocol, no application):
  AP_BRIDGE_ALAS_TEST_ROOT=<Alas root> python -B -m unittest discover -s tests/python -v
"""
import asyncio
import functools
import hmac
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import types
import unittest
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("launcher_bridge_test_subject", str(ROOT / "python" / "bridge.py"))
bridge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bridge)
SECRET = "isolated-launcher-secret-" + "a" * 40
PASSWORD = "never-send-this-browser-password"


def scope(kind="websocket", path=None, **changes):
    value = {"type": kind, "asgi": {"version": "3.0"}, "scheme": "ws" if kind == "websocket" else "http",
             "path": path or bridge.V2_PATH, "raw_path": (path or bridge.V2_PATH).encode(),
             "query_string": b"", "root_path": "", "client": ("127.0.0.1", 12345),
             "server": ("127.0.0.1", 22267), "headers": [(b"host", b"127.0.0.1:22267")],
             "http_version": "1.1", "method": "GET", "subprotocols": []}
    value.update(changes)
    return value


def with_headers(value, *headers):
    value = dict(value)
    value["headers"] = list(value["headers"]) + list(headers)
    return value


def request(request_id, method, params=None, version=False, **extra):
    result = {"type": "request", "id": request_id, "method": method, "params": params or {}}
    if version:
        result["v"] = 1
    result.update(extra)
    return result


def async_test(function):
    @functools.wraps(function)
    def wrapper(self):
        loop = asyncio.new_event_loop()
        asyncio.set_event_loop(loop)
        try:
            return loop.run_until_complete(function(self))
        finally:
            tasks = asyncio.all_tasks(loop)
            for task in tasks:
                task.cancel()
            if tasks:
                loop.run_until_complete(asyncio.gather(*tasks, return_exceptions=True))
            loop.run_until_complete(loop.shutdown_asyncgens())
            loop.close()
            asyncio.set_event_loop(None)
    return wrapper


class Clock:
    def __init__(self):
        self.value = 100.0

    def __call__(self):
        return self.value


class FakeApp:
    """Small password-protected v1 peer with the actual Gateway's auth flow."""
    def __init__(self, password=PASSWORD):
        self.state = types.SimpleNamespace(gateway=types.SimpleNamespace(password=password))
        self.password = password
        self.calls = []

    async def __call__(self, current_scope, receive, send):
        if current_scope["type"] != "websocket":
            await send({"type": "http.response.start", "status": 200, "headers": []})
            await send({"type": "http.response.body", "body": b"plain application"})
            return
        await receive()
        await send({"type": "websocket.accept"})
        authenticated = not self.password
        await send({"type": "websocket.send", "text": json.dumps({"v": 1, "type": "event", "seq": 1,
                    "topic": "session", "data": {"authRequired": not authenticated}})})
        while True:
            packet = await receive()
            if packet["type"] == "websocket.disconnect":
                return
            value = json.loads(packet["text"])
            self.calls.append(value)
            if value["method"] == "auth.login":
                authenticated = hmac.compare_digest(value["params"].get("password", ""), self.password)
                result = {"authenticated": True}
            elif value["method"] == "instances.list":
                result = [{"name": "isolated", "status": "stopped"}]
            else:
                result = {"pong": True}
            reply = {"v": 1, "type": "response", "id": value["id"], "ok": authenticated}
            if authenticated:
                reply["result"] = result
            else:
                reply["error"] = {"code": "UNAUTHORIZED", "message": "Authentication required"}
            await send({"type": "websocket.send", "text": json.dumps(reply)})


class Socket:
    def __init__(self, app, current_scope):
        self.inbox, self.outbox = asyncio.Queue(), asyncio.Queue()
        self.task = asyncio.ensure_future(app(current_scope, self.inbox.get, self.outbox.put))
        self.inbox.put_nowait({"type": "websocket.connect"})

    async def packet(self):
        return await asyncio.wait_for(self.outbox.get(), 2)

    async def message(self):
        packet = await self.packet()
        if packet["type"] != "websocket.send":
            raise AssertionError("Expected websocket.send, got {}".format(packet))
        return json.loads(packet["text"])

    async def send(self, value):
        await self.inbox.put({"type": "websocket.receive", "text": json.dumps(value)})

    async def close(self):
        if not self.task.done():
            await self.inbox.put({"type": "websocket.disconnect", "code": 1000})
        await asyncio.wait_for(self.task, 2)


async def http(app, current_scope, body=b""):
    incoming = asyncio.Queue()
    incoming.put_nowait({"type": "http.request", "body": body})
    output = []

    async def send(packet):
        output.append(packet)
    await app(current_scope, incoming.get, send)
    return output


async def launcher(app, params=None):
    connection = Socket(app, with_headers(scope(), (b"authorization", ("Bearer " + SECRET).encode())))
    accepted = await connection.packet()
    if accepted["type"] != "websocket.accept":
        raise AssertionError(accepted)
    hello = {"protocolVersion": 2, "launcherVersion": "test", "platform": "win32",
             "capabilities": ["autostart", "notifications", "login"],
             "autostart": {"supported": True, "enabled": False}}
    hello.update(params or {})
    await connection.send(request("hello", "session.hello", hello))
    response = await connection.message()
    if not response["ok"]:
        raise AssertionError(response)
    return connection


class TrustTests(unittest.TestCase):
    def setUp(self):
        self.clock = Clock()
        self.state = bridge.BridgeState(SECRET, clock=self.clock)
        self.binding = bridge._local_context(scope())

    def cookie(self):
        ticket = self.state.issue_ticket(self.binding)["ticket"]
        return self.state.exchange_ticket(ticket, self.binding)

    def test_ticket_single_use_and_host_peer_binding(self):
        ticket = self.state.issue_ticket(self.binding)["ticket"]
        self.assertIsNone(self.state.exchange_ticket(ticket, (("localhost", 22267), "127.0.0.1")))
        self.assertIsNotNone(self.state.exchange_ticket(ticket, self.binding))
        self.assertIsNone(self.state.exchange_ticket(ticket, self.binding))

    def test_expired_tickets_are_not_accepted(self):
        ticket = self.state.issue_ticket(self.binding)["ticket"]
        self.clock.value += bridge.TICKET_TTL
        self.assertIsNone(self.state.exchange_ticket(ticket, self.binding))

    def test_cookie_expiration_and_port_binding(self):
        token = self.cookie()
        value = with_headers(scope(path=bridge.V1_PATH), (b"cookie", (bridge.COOKIE_NAME + "=" + token).encode()))
        self.assertTrue(self.state.trusted_cookie(value))
        changed = dict(value, server=("127.0.0.1", 22268), headers=[(b"host", b"127.0.0.1:22268"), value["headers"][-1]])
        self.assertFalse(self.state.trusted_cookie(changed))
        self.clock.value += bridge.COOKIE_TTL
        self.assertFalse(self.state.trusted_cookie(value))

    def test_stores_are_bounded_and_restart_invalidates_credentials(self):
        for _ in range(150):
            self.state.issue_ticket(self.binding)
        self.assertEqual(128, len(self.state.tickets))
        token = self.cookie()
        other_state = bridge.BridgeState(SECRET)
        value = with_headers(scope(), (b"cookie", (bridge.COOKIE_NAME + "=" + token).encode()))
        self.assertFalse(other_state.trusted_cookie(value))

    def test_local_context_rejects_remote_forwarded_conflicting_and_cross_origin(self):
        variations = [dict(scope(), client=("192.168.1.3", 1234)),
                      with_headers(scope(), (b"origin", b"http://attacker.example")),
                      with_headers(scope(), (b"forwarded", b"for=127.0.0.1")),
                      with_headers(scope(), (b"x-forwarded-for", b"127.0.0.1")),
                      with_headers(scope(), (b"host", b"127.0.0.1:22267")),
                      with_headers(scope(), (b"sec-fetch-site", b"cross-site")),
                      dict(scope(), headers=[(b"host", b"evil.example:22267")]),
                      dict(scope(), headers=[(b"host", b"127.0.0.1:22268")])]
        for value in variations:
            with self.subTest(value=value):
                self.assertIsNone(bridge._local_context(value))
        self.assertIsNotNone(bridge._local_context(with_headers(scope(), (b"origin", b"http://127.0.0.1:22267"))))

    @async_test
    async def test_ticket_redirect_removes_secret_and_sets_short_http_only_cookie(self):
        app = bridge.BridgeApplication(FakeApp(), state=self.state)
        ticket = self.state.issue_ticket(self.binding)["ticket"]
        value = scope("http", "/", query_string=urlencode({"launcherTicket": ticket, "page": "overview"}).encode())
        output = await http(app, value)
        self.assertEqual(303, output[0]["status"])
        headers = dict(output[0]["headers"])
        self.assertEqual(b"/?page=overview", headers[b"location"])
        cookie = headers[b"set-cookie"]
        for attribute in (b"HttpOnly", b"SameSite=Strict", b"Path=/api/v1", b"Max-Age=300"):
            self.assertIn(attribute, cookie)
        self.assertNotIn(ticket.encode(), cookie)
        self.assertNotIn(PASSWORD.encode(), cookie)
        self.assertEqual(b"no-store", headers[b"cache-control"])
        self.assertEqual(b"no-referrer", headers[b"referrer-policy"])
        repeated = await http(app, value)
        self.assertEqual(403, repeated[0]["status"])

    @async_test
    async def test_ticket_exchange_denies_remote_origin_post_and_duplicate_query(self):
        app = bridge.BridgeApplication(FakeApp(), state=self.state)
        token = self.state.issue_ticket(self.binding)["ticket"]
        original = scope("http", "/", query_string=("launcherTicket=" + token).encode())
        values = [dict(original, client=("10.0.0.1", 12)), dict(original, method="POST"),
                  with_headers(original, (b"origin", b"http://evil.example")),
                  dict(original, query_string=("launcherTicket=" + token + "&launcherTicket=" + token).encode())]
        for value in values:
            self.assertEqual(403, (await http(app, value))[0]["status"])
        self.assertIsNotNone(self.state.exchange_ticket(token, self.binding))


class ProtocolTests(unittest.TestCase):
    @async_test
    async def test_hello_ticket_ping_state_report_and_request_id_reuse(self):
        app = bridge.BridgeApplication(FakeApp(), SECRET)
        connection = await launcher(app)
        await connection.send(request("ticket", "login.issue"))
        ticket = await connection.message()
        self.assertTrue(bridge._valid_token(ticket["result"]["ticket"]))
        self.assertEqual(60, ticket["result"]["ttl"])
        await connection.send(request("ticket", "login.issue"))
        self.assertEqual(ticket, await connection.message())
        await connection.send(request("ticket", "system.ping"))
        self.assertEqual("DUPLICATE_REQUEST", (await connection.message())["error"]["code"])
        await connection.send(request("ping", "system.ping"))
        self.assertEqual({"pong": True}, (await connection.message())["result"])
        await connection.send(request("state", "state.report", {"autostart": {"supported": True, "enabled": True}}))
        self.assertEqual({"accepted": True}, (await connection.message())["result"])
        self.assertTrue(app.state.autostart["enabled"])
        await connection.close()
        self.assertFalse(app.state.status()["connected"])

    @async_test
    async def test_requires_hello_and_rejects_invalid_parameters(self):
        app = bridge.BridgeApplication(FakeApp(), SECRET)
        connection = Socket(app, with_headers(scope(), (b"authorization", ("Bearer " + SECRET).encode())))
        await connection.packet()
        await connection.send(request("before", "login.issue"))
        self.assertEqual("NOT_READY", (await connection.message())["error"]["code"])
        await connection.send(request("bad", "session.hello", {"protocolVersion": 2}))
        self.assertEqual("INVALID_PARAMS", (await connection.message())["error"]["code"])
        await connection.close()

    @async_test
    async def test_handshake_requires_secret_loopback_host_and_local_origin(self):
        values = [scope(), with_headers(scope(), (b"authorization", b"Bearer wrong")),
                  with_headers(scope(), (b"authorization", ("Bearer " + SECRET).encode()), (b"origin", b"http://evil.example")),
                  with_headers(dict(scope(), client=("10.0.0.1", 12)), (b"authorization", ("Bearer " + SECRET).encode()))]
        for value in values:
            app = bridge.BridgeApplication(FakeApp(), SECRET)
            connection = Socket(app, value)
            self.assertEqual(1008, (await connection.packet())["code"])
            await connection.close()
        app = bridge.BridgeApplication(FakeApp(), "")
        connection = Socket(app, with_headers(scope(), (b"authorization", ("Bearer " + SECRET).encode())))
        self.assertEqual(1008, (await connection.packet())["code"])
        await connection.close()

    @async_test
    async def test_oversize_binary_unknown_fields_and_rate_limit_disconnect(self):
        for kind in ("size", "binary", "unknown", "rate"):
            app = bridge.BridgeApplication(FakeApp(), SECRET)
            connection = await launcher(app)
            if kind == "size":
                await connection.inbox.put({"type": "websocket.receive", "text": "x" * (bridge.MAX_MESSAGE + 1)})
                self.assertEqual(1009, (await connection.packet())["code"])
            elif kind == "binary":
                await connection.inbox.put({"type": "websocket.receive", "bytes": b"binary"})
                self.assertEqual(1003, (await connection.packet())["code"])
            elif kind == "unknown":
                await connection.send(request("unknown", "system.ping", v=2))
                self.assertEqual(1008, (await connection.packet())["code"])
            else:
                for index in range(30):
                    await connection.send(request("ping-" + str(index), "system.ping"))
                for _ in range(29):
                    self.assertTrue((await connection.message())["ok"])
                self.assertEqual(1008, (await connection.packet())["code"])
            await connection.close()

    @async_test
    async def test_notifications_replay_until_acknowledged_and_cache_is_bounded(self):
        app = bridge.BridgeApplication(FakeApp(), SECRET)
        for index in range(110):
            app.state.notify({"instance": "isolated", "title": "event", "content": str(index)})
        self.assertEqual(100, len(app.state.notifications))
        connection = await launcher(app)
        messages = [await connection.message() for _ in range(100)]
        self.assertEqual("10", messages[0]["data"]["content"])
        await connection.close()
        connection = await launcher(app)
        replayed = [await connection.message() for _ in range(100)]
        self.assertEqual(messages, replayed)
        await connection.send(request("ack", "notifications.ack", {"ids": [message["id"] for message in messages]}))
        self.assertEqual({"accepted": True}, (await connection.message())["result"])
        self.assertEqual(0, len(app.state.notifications))
        await connection.close()

    @async_test
    async def test_notification_http_requires_bearer_and_validates_payload(self):
        app = bridge.BridgeApplication(FakeApp(), SECRET)
        value = scope("http", bridge.NOTIFY_PATH, method="POST")
        payload = {"instance": "test", "title": "Real event", "content": "hello"}
        self.assertEqual(403, (await http(app, value, json.dumps(payload).encode()))[0]["status"])
        authorized = with_headers(value, (b"authorization", ("Bearer " + SECRET).encode()))
        self.assertEqual(202, (await http(app, authorized, json.dumps(payload).encode()))[0]["status"])
        payload["password"] = "forbidden field"
        self.assertEqual(400, (await http(app, authorized, json.dumps(payload).encode()))[0]["status"])
        self.assertEqual(413, (await http(app, authorized, b"x" * (bridge.MAX_MESSAGE + 1)))[0]["status"])
        self.assertEqual(1, len(app.state.notifications))

    @async_test
    async def test_session_replacement_and_heartbeat_expiration(self):
        clock = Clock()
        app = bridge.BridgeApplication(FakeApp(), state=bridge.BridgeState(SECRET, clock))
        first = await launcher(app)
        second = await launcher(app)
        self.assertEqual(1001, (await first.packet())["code"])
        await first.close()
        self.assertTrue(app.state.status()["connected"])
        clock.value += 46
        self.assertEqual(1008, (await second.packet())["code"])
        await second.close()

    @async_test
    async def test_autostart_command_tracks_actual_launcher_response(self):
        app = bridge.BridgeApplication(FakeApp(), SECRET)
        connection = await launcher(app)
        record = app.state.submit_autostart(True)
        self.assertEqual("pending", record["status"])
        command = await connection.message()
        self.assertEqual("autostart.set", command["method"])
        self.assertEqual({"enabled": True}, command["params"])
        await connection.send({"type": "response", "id": command["id"], "ok": True,
                               "result": {"supported": True, "enabled": True}})
        # A following request makes sure the response has been processed.
        await connection.send(request("sync", "system.ping"))
        await connection.message()
        for _ in range(3):
            await asyncio.sleep(0)
        self.assertEqual("succeeded", app.state.commands[record["commandId"]]["status"])
        self.assertTrue(app.state.autostart["enabled"])
        await connection.close()


class V1Tests(unittest.TestCase):
    def make_app(self):
        return bridge.BridgeApplication(FakeApp(), SECRET)

    def cookie_scope(self, app):
        current_scope = scope(path=bridge.V1_PATH)
        binding = bridge._local_context(current_scope)
        token = app.state.issue_ticket(binding)["ticket"]
        cookie = app.state.exchange_ticket(token, binding)
        return with_headers(current_scope, (b"cookie", (bridge.COOKIE_NAME + "=" + cookie).encode()))

    @async_test
    async def test_cookie_authenticates_internally_and_never_sends_password(self):
        app = self.make_app()
        connection = Socket(app, self.cookie_scope(app))
        self.assertEqual("websocket.accept", (await connection.packet())["type"])
        session = await connection.message()
        self.assertFalse(session["data"]["authRequired"])
        self.assertEqual("auth.login", app.app.calls[0]["method"])
        await connection.send(request("list", "instances.list", version=True))
        response = await connection.message()
        self.assertTrue(response["ok"])
        self.assertEqual("list", response["id"])
        self.assertNotIn(PASSWORD, json.dumps([session, response]))
        await connection.close()

    @async_test
    async def test_ordinary_browser_password_remains_required(self):
        app = self.make_app()
        connection = Socket(app, scope(path=bridge.V1_PATH))
        await connection.packet()
        self.assertTrue((await connection.message())["data"]["authRequired"])
        await connection.send(request("list", "instances.list", version=True))
        self.assertEqual("UNAUTHORIZED", (await connection.message())["error"]["code"])
        self.assertEqual("instances.list", app.app.calls[0]["method"])
        await connection.send(request("login", "auth.login", {"password": PASSWORD}, version=True))
        self.assertTrue((await connection.message())["ok"])
        await connection.send(request("list2", "instances.list", version=True))
        self.assertTrue((await connection.message())["ok"])
        await connection.close()

    @async_test
    async def test_invalid_expired_or_remote_cookie_does_not_bypass_password(self):
        for kind in ("invalid", "expired", "remote", "cross-origin"):
            app = self.make_app()
            value = self.cookie_scope(app)
            if kind == "invalid":
                value["headers"][-1] = (b"cookie", b"alas_launcher_session=not-real")
            elif kind == "expired":
                app.state.cookies = {key: (0, entry[1]) for key, entry in app.state.cookies.items()}
            elif kind == "remote":
                value["client"] = ("10.0.0.2", 12)
            else:
                value = with_headers(value, (b"origin", b"http://evil.example"))
            connection = Socket(app, value)
            await connection.packet()
            self.assertTrue((await connection.message())["data"]["authRequired"])
            self.assertEqual([], app.app.calls)
            await connection.close()

    @async_test
    async def test_internal_auth_failure_is_not_reported_as_success(self):
        app = self.make_app()
        app.app.password = "changed-after-snapshot"
        connection = Socket(app, self.cookie_scope(app))
        await connection.packet()
        self.assertTrue((await connection.message())["data"]["authRequired"])
        await connection.send(request("list", "instances.list", version=True))
        self.assertFalse((await connection.message())["ok"])
        await connection.close()

    @async_test
    async def test_launcher_status_requires_auth_and_direct_loopback(self):
        app = self.make_app()
        connection = Socket(app, scope(path=bridge.V1_PATH))
        await connection.packet()
        await connection.message()
        await connection.send(request("status", "launcher.status", version=True))
        self.assertEqual("UNAUTHORIZED", (await connection.message())["error"]["code"])
        await connection.send(request("login", "auth.login", {"password": PASSWORD}, version=True))
        await connection.message()
        await connection.send(request("status2", "launcher.status", version=True))
        response = await connection.message()
        self.assertEqual(2, response["result"]["protocolVersion"])
        self.assertFalse(response["result"]["connected"])
        await connection.close()
        remote = Socket(app, dict(scope(path=bridge.V1_PATH), client=("10.0.0.1", 12)))
        await remote.packet()
        await remote.message()
        await remote.send(request("login", "auth.login", {"password": PASSWORD}, version=True))
        await remote.message()
        await remote.send(request("status", "launcher.status", version=True))
        self.assertEqual("FORBIDDEN", (await remote.message())["error"]["code"])
        await remote.close()


class BootstrapTests(unittest.TestCase):
    def test_ready_id_on_direct_local_homepage_only(self):
        from unittest.mock import patch
        async def app(request, receive, send):
            await send({"type": "http.response.start", "status": 200, "headers": []})
        async def run(remote):
            messages = []
            async def send(message):
                messages.append(message)
            request = scope("http", path="/")
            if remote:
                request["client"] = ("192.0.2.1", 12345)
            await bridge.BridgeApplication(app, SECRET)(request, None, send)
            return dict(messages[0]["headers"])
        with patch.dict(os.environ, AP_READY_ID="current"):
            self.assertEqual(asyncio.run(run(False))[b"x-alas-session"], b"current")
            self.assertNotIn(b"x-alas-session", asyncio.run(run(True)))

    def test_skip_repository_update_is_scoped_to_one_application(self):
        from unittest.mock import patch
        calls = []
        def create():
            service = types.SimpleNamespace(start_scheduler=lambda: calls.append("started"))
            return types.SimpleNamespace(state=types.SimpleNamespace(updates=service))
        module = types.SimpleNamespace(create_app=create)
        with patch.object(bridge, "_current_state", None):
            bridge._patch_app(module)
            for flag in ("1", "0"):
                with patch.dict(os.environ, AP_SKIP_REPOSITORY_UPDATE=flag):
                    module.create_app().app.state.updates.start_scheduler()
        self.assertEqual(calls, ["started"])

    def test_notification_hook_preserves_onepush_behavior_and_does_not_touch_config(self):
        old_state = bridge._current_state
        calls = []
        module = types.SimpleNamespace(handle_notify=lambda *args, **kwargs: calls.append((args, kwargs)) or "original-result",
                                       notify_webui=lambda *args, **kwargs: False)
        state = bridge.BridgeState(SECRET)
        try:
            bridge._current_state = state
            bridge._patch_notify(module)
            self.assertEqual("original-result", module.handle_notify("sensitive provider config", title="event", content="body"))
            self.assertEqual("sensitive provider config", calls[0][0][0])
            self.assertTrue(module.notify_webui("test", "second", "content"))
            self.assertEqual(2, len(state.notifications))
            self.assertNotIn("sensitive provider config", json.dumps(list(state.notifications.values())))
        finally:
            bridge._current_state = old_state

    def test_environment_secret_aliases_fail_closed_and_cli_port(self):
        saved = {key: os.environ.get(key) for key in ("AP_WEBUI_TRUST_SECRET", "ALAS_WEBUI_TRUST_SECRET")}
        try:
            os.environ["AP_WEBUI_TRUST_SECRET"] = SECRET
            os.environ["ALAS_WEBUI_TRUST_SECRET"] = SECRET
            self.assertEqual(SECRET, bridge._secret_from_environment())
            os.environ["ALAS_WEBUI_TRUST_SECRET"] = "mismatch"
            self.assertEqual("", bridge._secret_from_environment())
            del os.environ["ALAS_WEBUI_TRUST_SECRET"]
            os.environ["AP_WEBUI_TRUST_SECRET"] = "short"
            self.assertEqual("", bridge._secret_from_environment())
        finally:
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value
        self.assertEqual(23456, bridge._port_from_args(["--port", "23456"]))
        self.assertEqual(23457, bridge._port_from_args(["--port=23457"]))
        self.assertEqual(22267, bridge._port_from_args(["--port=0"]))

    def test_independent_external_tools_drop_private_environment_and_break_away(self):
        environment = {key: "secret" for key in bridge._CHILD_PRIVATE_ENV}
        environment.update(AP_LAUNCHER_JOB_BREAKAWAY="1", KEEP_THIS="unchanged")
        original = {"start_new_session": True, "close_fds": True, "env": environment,
                    "creationflags": 0x08000000}
        result = bridge._isolated_popen_kwargs('"C:\\Program Files\\Tool\\Player.exe" launch', original, windows=True)
        self.assertEqual({"KEEP_THIS": "unchanged"}, result["env"])
        self.assertEqual(0x09000000, result["creationflags"])
        self.assertEqual("secret", original["env"]["AP_WEBUI_TRUST_SECRET"])
        unix = bridge._isolated_popen_kwargs(["/opt/tool/player", "launch"], original, windows=False)
        self.assertEqual({"KEEP_THIS": "unchanged"}, unix["env"])
        self.assertEqual(0x08000000, unix["creationflags"])

    def test_python_shell_and_managed_commands_stay_in_backend_job(self):
        original = {"start_new_session": True, "env": {"AP_WEBUI_TRUST_SECRET": SECRET,
                    "AP_LAUNCHER_JOB_BREAKAWAY": "1"}}
        commands = [[sys.executable, "worker.py"], ["python.exe", "worker.py"],
                    ["python3.14", "worker.py"], ["pythonw.exe", "worker.py"],
                    ["pypy3", "worker.py"], ["py.exe", "worker.py"],
                    ["cmd.exe", "/c", "python worker.py"], ["bash", "-c", "python worker.py"]]
        for command in commands:
            self.assertIs(original, bridge._isolated_popen_kwargs(command, original, windows=True))
        managed = dict(original, start_new_session=False)
        self.assertIs(managed, bridge._isolated_popen_kwargs(["player.exe"], managed, windows=True))
        shell = dict(original, shell=True)
        self.assertIs(shell, bridge._isolated_popen_kwargs("player.exe", shell, windows=True))

    def test_popen_hook_only_changes_independent_tool_options(self):
        calls = []
        old_popen = bridge.subprocess.Popen
        try:
            def fake_popen(*args, **kwargs):
                calls.append((args, kwargs))
                return "fake-process"
            bridge.subprocess.Popen = fake_popen
            bridge._patch_subprocess()
            self.assertEqual("fake-process", bridge.subprocess.Popen(["player.exe"], start_new_session=True,
                             env={"AP_WEBUI_TRUST_SECRET": SECRET, "KEEP": "value"}))
            self.assertEqual({"KEEP": "value"}, calls[0][1]["env"])
            bridge.subprocess.Popen([sys.executable, "worker.py"], start_new_session=True,
                                    env={"AP_WEBUI_TRUST_SECRET": SECRET})
            self.assertEqual(SECRET, calls[1][1]["env"]["AP_WEBUI_TRUST_SECRET"])
        finally:
            bridge.subprocess.Popen = old_popen

    def test_bootstrap_and_spawn_install_hook_without_modifying_target(self):
        # Fixture writes and cleanup stay under this task's tests/python scope.
        with tempfile.TemporaryDirectory(prefix="bridge-fixture-", dir=str(Path(__file__).parent)) as directory:
            target = Path(directory)
            (target / "module" / "api").mkdir(parents=True)
            (target / "module" / "__init__.py").write_text("", encoding="utf-8")
            (target / "module" / "api" / "__init__.py").write_text("", encoding="utf-8")
            (target / "module" / "api" / "app.py").write_text("def create_app():\n    return object()\n", encoding="utf-8")
            gui = target / "gui.py"
            original = textwrap.dedent('''\
                import multiprocessing
                import os
                def worker(output):
                    from module.api.app import create_app
                    app = create_app()
                    output.put((type(app).__name__, os.environ['AP_BRIDGE_PORT']))
                if __name__ == '__main__':
                    context = multiprocessing.get_context('spawn')
                    output = context.Queue()
                    process = context.Process(target=worker, args=(output,))
                    process.start()
                    result = output.get(timeout=10)
                    process.join(timeout=10)
                    if process.exitcode != 0 or result != ('BridgeApplication', '23456'):
                        raise SystemExit(2)
                    print('isolated spawn bridge OK')
            ''')
            gui.write_text(original, encoding="utf-8")
            environment = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", AP_WEBUI_TRUST_SECRET=SECRET,
                               ALAS_WEBUI_TRUST_SECRET=SECRET)
            environment.pop("AP_BRIDGE_GUI", None)
            completed = subprocess.run([sys.executable, "-B", str(ROOT / "python" / "bridge.py"), str(gui), "--port", "23456"],
                                       cwd=str(target), env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                       universal_newlines=True, timeout=25)
            self.assertEqual(0, completed.returncode, completed.stdout + completed.stderr)
            self.assertIn("isolated spawn bridge OK", completed.stdout)
            self.assertEqual(original, gui.read_text(encoding="utf-8"))
            self.assertFalse((target / "config").exists())


@unittest.skipUnless(os.environ.get("AP_BRIDGE_ALAS_TEST_ROOT"), "optional real Gateway imports are not enabled")
class RealGatewayTests(V1Tests):
    def make_app(self):
        # Imports no gui.py or runtime app and never initializes ConfigService.
        alas_root = os.environ["AP_BRIDGE_ALAS_TEST_ROOT"]
        if alas_root not in sys.path:
            sys.path.insert(0, alas_root)
        from module.api.socket import Gateway
        from starlette.routing import WebSocketRoute
        from starlette.applications import Starlette

        class Router:
            def dispatch(self, method, params):
                if method == "instances.list":
                    return [{"name": "isolated", "status": "stopped"}]
                from module.api.protocol import ApiError
                raise ApiError("METHOD_NOT_FOUND", "unknown method")
        gateway = Gateway(Router(), PASSWORD)
        application = Starlette(routes=[WebSocketRoute(bridge.V1_PATH, gateway.endpoint)])
        application.state.gateway = gateway
        # Keep the same test helper shape while using the actual Gateway.
        calls = []
        original_endpoint = gateway.endpoint

        async def recorded(current_scope, receive, send):
            async def recorded_receive():
                packet = await receive()
                if packet.get("type") == "websocket.receive" and "text" in packet:
                    calls.append(json.loads(packet["text"]))
                return packet
            await application(current_scope, recorded_receive, send)
        recorded.state = application.state
        recorded.calls = calls
        # This helper attribute is only for FakeApp-specific failure simulation.
        adapter = bridge.BridgeApplication(recorded, SECRET)
        return adapter

    def test_internal_auth_failure_is_not_reported_as_success(self):
        self.skipTest("covered by fake peer; real Gateway password is fixed for a connection")

    @async_test
    async def test_invalid_expired_or_remote_cookie_does_not_bypass_password(self):
        for kind in ("invalid", "expired", "remote"):
            app = self.make_app()
            value = self.cookie_scope(app)
            if kind == "invalid":
                value["headers"][-1] = (b"cookie", b"alas_launcher_session=not-real")
            elif kind == "expired":
                app.state.cookies = {key: (0, entry[1]) for key, entry in app.state.cookies.items()}
            else:
                value["client"] = ("10.0.0.2", 12)
            connection = Socket(app, value)
            await connection.packet()
            self.assertTrue((await connection.message())["data"]["authRequired"])
            self.assertEqual([], app.app.calls)
            await connection.close()
        app = self.make_app()
        value = with_headers(self.cookie_scope(app), (b"origin", b"http://evil.example"))
        connection = Socket(app, value)
        self.assertEqual(1008, (await connection.packet())["code"])
        await connection.close()


if __name__ == "__main__":
    unittest.main()
