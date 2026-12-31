"""Runtime-only ReDawnUI launcher adapter (Python 3.7+, standard library only).

Rust embeds this file, writes it to its controlled runtime directory, then runs:
    python -u bridge.py [gui.py] [the original gui arguments ...]
with the Alas repository as cwd. No Alas source or configuration is changed.
"""
import asyncio
from collections import OrderedDict, deque
import functools
import hmac
import http.client
from http.cookies import SimpleCookie
import importlib.abc
import importlib.machinery
import ipaddress
import json
import math
import os
import ntpath
from pathlib import Path
import re
import runpy
import shlex
import subprocess
import secrets
import sys
import threading
import time
from urllib.parse import parse_qsl, urlencode, urlsplit


MAX_MESSAGE = 65536
TICKET_TTL = 60
COOKIE_TTL = 300
COOKIE_NAME = "alas_launcher_session"
V1_PATH = "/api/v1/ws"
V2_PATH = "/api/v2/launcher/ws"
NOTIFY_PATH = "/api/v2/internal/notifications"
_BRIDGE_FILE = os.path.abspath(__file__)
_current_state = None


def _json(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def _reject_constant(_):
    raise ValueError("non-finite JSON number")


def _decode(text):
    if not isinstance(text, str) or len(text.encode("utf-8")) > MAX_MESSAGE:
        raise ValueError("invalid message size")
    return json.loads(text, parse_constant=_reject_constant)


def _valid_id(value):
    return isinstance(value, str) and 0 < len(value.encode("utf-8")) <= 100


def _valid_token(value):
    return (isinstance(value, str) and 0 < len(value) <= 128
            and all(c.isascii() and (c.isalnum() or c in "-_") for c in value))


def _loopback(host):
    try:
        address = ipaddress.ip_address(host)
        if getattr(address, "ipv4_mapped", None) is not None:
            address = address.ipv4_mapped
        return address.is_loopback
    except ValueError:
        return False


def _headers(scope):
    result = {}
    for key, value in scope.get("headers", []):
        name = key.decode("latin-1").lower()
        if name in result:
            # Never choose between conflicting authentication/authority headers.
            if name in ("host", "origin", "authorization", "cookie"):
                return None
            result[name] += "," + value.decode("latin-1")
        else:
            result[name] = value.decode("latin-1")
    return result


def _authority(value):
    try:
        parsed = urlsplit("http://" + value)
        host = parsed.hostname
        port = parsed.port or 80
        if (parsed.username is not None or parsed.password is not None
                or parsed.path or parsed.query or parsed.fragment
                or not host or (host.lower() != "localhost" and not _loopback(host))):
            return None
        return host.lower(), port
    except (ValueError, UnicodeError):
        return None


def _local_context(scope):
    """Return the exact host/peer binding only for direct loopback requests."""
    client = scope.get("client") or ("", 0)
    if not _loopback(client[0]):
        return None
    headers = _headers(scope)
    if headers is None or any(name == "forwarded" or name.startswith("x-forwarded-")
                              or name == "x-real-ip" for name in headers):
        return None
    authority = _authority(headers.get("host", ""))
    if authority is None:
        return None
    server = scope.get("server")
    if server and server[1] and authority[1] != server[1]:
        return None
    origin = headers.get("origin")
    if origin:
        try:
            parsed = urlsplit(origin)
            expected_scheme = "https" if scope.get("scheme") in ("https", "wss") else "http"
            if (parsed.scheme != expected_scheme or parsed.path not in ("", "/")
                    or parsed.query or parsed.fragment or _authority(parsed.netloc) != authority):
                return None
        except (ValueError, UnicodeError):
            return None
    if headers.get("sec-fetch-site") == "cross-site":
        return None
    return authority, client[0]


def _secret_from_environment():
    primary = os.environ.get("AP_WEBUI_TRUST_SECRET", "")
    legacy = os.environ.get("ALAS_WEBUI_TRUST_SECRET", "")
    if primary and legacy and not hmac.compare_digest(primary.encode(), legacy.encode()):
        return ""
    secret = primary or legacy
    return secret if 32 <= len(secret) <= 512 else ""


def _authorized(scope, secret):
    headers = _headers(scope)
    if not secret or headers is None or _local_context(scope) is None:
        return False
    supplied = headers.get("authorization", "")
    return hmac.compare_digest(supplied.encode("utf-8"), ("Bearer " + secret).encode("utf-8"))


def _autostart(value):
    if (not isinstance(value, dict) or set(value) != {"supported", "enabled"}
            or type(value["supported"]) is not bool
            or (value["enabled"] is not None and type(value["enabled"]) is not bool)
            or (value["supported"] and value["enabled"] is None)
            or (not value["supported"] and value["enabled"] is not None)):
        raise ValueError("invalid autostart state")
    return dict(value)


def _response(request_id, result=None, code=None, message=None):
    if code:
        return {"type": "response", "id": request_id, "ok": False,
                "error": {"code": code, "message": message}}
    return {"type": "response", "id": request_id, "ok": True, "result": result}


class BridgeState:
    """All credentials are ephemeral, app-local, bounded, and never logged."""
    def __init__(self, secret="", clock=None):
        self.secret = secret
        self.clock = clock or time.monotonic
        self.owner_pid = os.getpid()
        self.lock = threading.RLock()
        self.tickets = OrderedDict()
        self.cookies = OrderedDict()
        self.notifications = OrderedDict()
        self.commands = OrderedDict()
        self.active = None
        self.autostart = {"supported": False, "enabled": None}
        self.capabilities = []
        self.launcher_version = None

    def _prune(self, storage):
        now = self.clock()
        for key, value in list(storage.items()):
            if value[0] <= now:
                storage.pop(key, None)
        while len(storage) > 128:
            storage.popitem(last=False)

    def issue_ticket(self, binding):
        with self.lock:
            self._prune(self.tickets)
            token = secrets.token_urlsafe(32)
            self.tickets[token] = (self.clock() + TICKET_TTL, binding)
            self._prune(self.tickets)
            return {"ticket": token, "ttl": TICKET_TTL}

    def exchange_ticket(self, token, binding):
        if not _valid_token(token):
            return None
        with self.lock:
            self._prune(self.tickets)
            entry = self.tickets.get(token)
            if entry is None or entry[1] != binding:
                return None
            del self.tickets[token]
            cookie = secrets.token_urlsafe(32)
            self.cookies[cookie] = (self.clock() + COOKIE_TTL, binding)
            self._prune(self.cookies)
            return cookie

    def trusted_cookie(self, scope):
        binding = _local_context(scope)
        headers = _headers(scope)
        if binding is None or headers is None:
            return False
        try:
            parsed = SimpleCookie()
            parsed.load(headers.get("cookie", ""))
            token = parsed[COOKIE_NAME].value if COOKIE_NAME in parsed else ""
        except Exception:
            return False
        if not _valid_token(token):
            return False
        with self.lock:
            self._prune(self.cookies)
            entry = self.cookies.get(token)
            return entry is not None and entry[1] == binding

    def notify(self, data):
        if (not isinstance(data, dict) or set(data) != {"instance", "title", "content"}
                or any(not isinstance(data[key], str) or len(data[key]) > limit
                       for key, limit in (("instance", 128), ("title", 512), ("content", 8192)))):
            return False
        with self.lock:
            notification_id = "notify-" + secrets.token_hex(16)
            self.notifications[notification_id] = dict(data)
            while len(self.notifications) > 100:
                self.notifications.popitem(last=False)
        return True

    def status(self):
        session = self.active
        return {"connected": bool(session and session.ready and not session.closed),
                "protocolVersion": 2, "autostart": dict(self.autostart),
                "capabilities": list(self.capabilities), "launcherVersion": self.launcher_version}

    def submit_autostart(self, enabled):
        session = self.active
        if not session or not session.ready or session.closed or "autostart" not in self.capabilities:
            raise ValueError("launcher autostart is unavailable")
        if sum(item["status"] == "pending" for item in self.commands.values()) >= 32:
            raise ValueError("launcher command limit reached")
        command_id = "command-" + secrets.token_hex(16)
        record = {"commandId": command_id, "status": "pending"}
        self.commands[command_id] = record
        while len(self.commands) > 128:
            self.commands.popitem(last=False)

        async def execute():
            try:
                result = await session.command(command_id, "autostart.set", {"enabled": enabled})
                self.autostart = _autostart(result)
                record.update(status="succeeded", result=dict(result))
            except asyncio.TimeoutError:
                record.update(status="expired", error={"code": "TIMEOUT", "message": "launcher command expired"})
            except Exception:
                record.update(status="failed", error={"code": "AUTOSTART_FAILED", "message": "launcher command failed"})
        asyncio.ensure_future(execute())
        return dict(record)


class LauncherSession:
    def __init__(self, state, scope, receive, send):
        self.state, self.scope, self.receive, self.send = state, scope, receive, send
        self.ready, self.closed = False, False
        self.send_lock = asyncio.Lock()
        self.pending = {}
        self.completed = OrderedDict()
        self.sent_notifications = set()
        self.last_received = state.clock()
        self.started = self.last_received
        self.rate = deque()

    async def emit(self, message):
        text = _json(message)
        if len(text.encode("utf-8")) > MAX_MESSAGE:
            raise ValueError("outgoing message too large")
        async with self.send_lock:
            if not self.closed:
                await self.send({"type": "websocket.send", "text": text})

    async def close(self, code=1000):
        async with self.send_lock:
            if not self.closed:
                self.closed = True
                await self.send({"type": "websocket.close", "code": code})
        for future in self.pending.values():
            if not future.done():
                future.set_exception(ConnectionError("launcher disconnected"))

    async def command(self, command_id, method, params):
        if self.closed or not self.ready or len(self.pending) >= 32:
            raise ConnectionError("launcher unavailable")
        future = asyncio.get_event_loop().create_future()
        self.pending[command_id] = future
        try:
            await self.emit({"type": "request", "id": command_id, "method": method,
                             "params": params, "deadline": time.time() + 10})
            return await asyncio.wait_for(future, 10)
        finally:
            self.pending.pop(command_id, None)

    def request(self, value):
        request_id, method, params = value["id"], value["method"], value["params"]
        if method == "session.hello":
            if self.ready:
                return _response(request_id, code="INVALID_REQUEST", message="session already initialized")
            if set(params) != {"protocolVersion", "launcherVersion", "platform", "capabilities", "autostart"}:
                raise ValueError("invalid hello")
            caps = params["capabilities"]
            if (type(params["protocolVersion"]) is not int or params["protocolVersion"] != 2
                    or not isinstance(params["launcherVersion"], str) or len(params["launcherVersion"]) > 100
                    or params["platform"] not in ("win32", "darwin", "linux")
                    or not isinstance(caps, list) or len(caps) > 3
                    or any(not isinstance(c, str) or c not in ("autostart", "notifications", "login") for c in caps)
                    or len(set(caps)) != len(caps)):
                raise ValueError("invalid hello")
            self.state.autostart = _autostart(params["autostart"])
            self.state.capabilities = list(caps)
            self.state.launcher_version = params["launcherVersion"]
            self.ready = True
            return _response(request_id, {"protocolVersion": 2, "heartbeatSeconds": 15})
        if not self.ready:
            return _response(request_id, code="NOT_READY", message="session.hello is required")
        deadline = value.get("deadline")
        if deadline is not None and deadline <= time.time():
            return _response(request_id, code="TIMEOUT", message="request expired")
        if method in ("system.ping", "login.issue"):
            if params:
                raise ValueError("unexpected parameters")
            result = {"pong": True} if method == "system.ping" else self.state.issue_ticket(_local_context(self.scope))
        elif method == "state.report":
            if set(params) != {"autostart"}:
                raise ValueError("invalid state report")
            self.state.autostart = _autostart(params["autostart"])
            result = {"accepted": True}
        elif method == "notifications.ack":
            ids = params.get("ids")
            if set(params) != {"ids"} or not isinstance(ids, list) or len(ids) > 100 or not all(_valid_id(i) for i in ids):
                raise ValueError("invalid acknowledgement")
            with self.state.lock:
                for notification_id in ids:
                    self.state.notifications.pop(notification_id, None)
            result = {"accepted": True}
        else:
            return _response(request_id, code="METHOD_NOT_FOUND", message="unknown launcher method")
        return _response(request_id, result)

    async def process(self, text):
        value = _decode(text)
        if not isinstance(value, dict) or not _valid_id(value.get("id")):
            raise ValueError("invalid envelope")
        if value.get("type") == "response":
            if (set(value) - {"type", "id", "ok", "result", "error"}
                    or type(value.get("ok")) is not bool
                    or (value["ok"] and ("result" not in value or value.get("error") is not None))
                    or (not value["ok"] and (not isinstance(value.get("error"), dict)
                        or set(value["error"]) != {"code", "message"}
                        or any(not isinstance(v, str) for v in value["error"].values())))):
                raise ValueError("invalid response")
            future = self.pending.get(value["id"])
            if future is not None and not future.done():
                if value["ok"]:
                    future.set_result(value["result"])
                else:
                    future.set_exception(ValueError("launcher command rejected"))
            return
        if (value.get("type") != "request" or set(value) - {"type", "id", "method", "params", "deadline"}
                or not isinstance(value.get("method"), str) or len(value["method"]) > 100
                or not isinstance(value.get("params"), dict)):
            raise ValueError("invalid request")
        deadline = value.get("deadline")
        if deadline is not None and (type(deadline) not in (float, int) or not math.isfinite(deadline)):
            raise ValueError("invalid deadline")
        fingerprint = _json([value["method"], value["params"], deadline])
        cached = self.completed.get(value["id"])
        if cached:
            reply = cached[1] if cached[0] == fingerprint else _response(value["id"], code="DUPLICATE_REQUEST", message="request ID reused")
        else:
            try:
                reply = self.request(value)
            except (ValueError, TypeError):
                reply = _response(value["id"], code="INVALID_PARAMS", message="invalid parameters")
            self.completed[value["id"]] = (fingerprint, reply)
            while len(self.completed) > 128:
                self.completed.popitem(last=False)
        self.last_received = self.state.clock()
        await self.emit(reply)

    async def run(self):
        packet = await self.receive()
        if packet.get("type") != "websocket.connect" or not _authorized(self.scope, self.state.secret):
            await self.close(1008)
            return
        previous = self.state.active
        if previous is not None:
            await previous.close(1001)
        self.state.active = self
        await self.send({"type": "websocket.accept"})
        receiver = asyncio.ensure_future(self.receive())
        try:
            while not self.closed:
                now = self.state.clock()
                if (not self.ready and now - self.started > 5) or now - self.last_received > 45:
                    await self.close(1008)
                    break
                done, _ = await asyncio.wait([receiver], timeout=0.1)
                if receiver in done:
                    packet = receiver.result()
                    if packet.get("type") == "websocket.disconnect":
                        break
                    if packet.get("type") != "websocket.receive" or not isinstance(packet.get("text"), str):
                        await self.close(1003)
                        break
                    now = self.state.clock()
                    while self.rate and now - self.rate[0] >= 1:
                        self.rate.popleft()
                    self.rate.append(now)
                    if len(self.rate) > 30:
                        await self.close(1008)
                        break
                    text = packet["text"]
                    if len(text.encode("utf-8")) > MAX_MESSAGE:
                        await self.close(1009)
                        break
                    try:
                        await self.process(text)
                    except (ValueError, TypeError, KeyError, UnicodeError):
                        await self.close(1008)
                        break
                    receiver = asyncio.ensure_future(self.receive())
                if self.ready:
                    with self.state.lock:
                        notifications = list(self.state.notifications.items())
                    for notification_id, data in notifications:
                        if notification_id not in self.sent_notifications:
                            await self.emit({"type": "event", "id": notification_id, "topic": "notification", "data": data})
                            self.sent_notifications.add(notification_id)
                    self.sent_notifications.intersection_update(key for key, _ in notifications)
        finally:
            receiver.cancel()
            try:
                await receiver
            except (asyncio.CancelledError, Exception):
                pass
            await self.close()
            if self.state.active is self:
                self.state.active = None


class V1Connection:
    """Authenticate only ticket-bearing connections, without exposing a password."""
    def __init__(self, bridge, scope, receive, send):
        self.bridge, self.scope, self.receive, self.send = bridge, scope, receive, send
        self.trusted = bridge.state.trusted_cookie(scope)
        self.authenticated = False
        self.internal_id = "bridge-auth-" + secrets.token_hex(16)
        self.inject = False
        self.session = None
        self.authentication_ids = set()
        self.send_lock = asyncio.Lock()

    async def output(self, packet):
        async with self.send_lock:
            await self.send(packet)

    async def wrapped_send(self, packet):
        value = None
        if packet.get("type") == "websocket.send" and "text" in packet:
            try:
                value = json.loads(packet["text"])
            except (ValueError, TypeError):
                pass
        if isinstance(value, dict):
            if value.get("type") == "event" and value.get("topic") == "session":
                self.authenticated = value.get("data", {}).get("authRequired") is False
                if self.trusted and not self.authenticated:
                    self.session = value
                    self.inject = True
                    return
            if value.get("type") == "response" and value.get("id") == self.internal_id:
                successful = value.get("ok") is True and value.get("result", {}).get("authenticated") is True
                self.authenticated = successful
                if self.session is not None:
                    session, self.session = self.session, None
                    session["data"]["authRequired"] = not successful
                    await self.output({"type": "websocket.send", "text": _json(session)})
                return
            if value.get("type") == "response" and value.get("id") in self.authentication_ids:
                self.authentication_ids.discard(value["id"])
                if value.get("ok") is True and value.get("result", {}).get("authenticated") is True:
                    self.authenticated = True
        await self.output(packet)

    async def wrapped_receive(self):
        if self.inject:
            self.inject = False
            # Only the ASGI application's receive sees this packet. Never send it
            # to a browser or put it in a URL, cookie, log, or password store.
            return {"type": "websocket.receive", "text": _json({"v": 1, "type": "request", "id": self.internal_id,
                    "method": "auth.login", "params": {"password": self.bridge.password}})}
        while True:
            packet = await self.receive()
            if packet.get("type") != "websocket.receive" or "text" not in packet:
                return packet
            try:
                value = _decode(packet["text"])
            except (ValueError, UnicodeError):
                return packet
            if (not isinstance(value, dict) or value.get("v") != 1 or value.get("type") != "request"
                    or not _valid_id(value.get("id")) or not isinstance(value.get("params"), dict)):
                return packet
            method = value.get("method")
            if method == "auth.login":
                if len(self.authentication_ids) < 32:
                    self.authentication_ids.add(value["id"])
                return packet
            if (method not in ("launcher.status", "launcher.autostart.set", "launcher.command.get")
                    or not self.authenticated):
                return packet
            reply = await self.bridge.browser_command(self.scope, value)
            reply["v"] = 1
            await self.output({"type": "websocket.send", "text": _json(reply)})

    async def run(self):
        await self.bridge.app(self.scope, self.wrapped_receive, self.wrapped_send)


class BridgeApplication:
    def __init__(self, app, secret="", state=None):
        self.app = app
        self.state = state or BridgeState(secret)
        gateway = getattr(getattr(app, "state", None), "gateway", None)
        self.password = getattr(gateway, "password", "") or ""

    def __getattr__(self, name):
        return getattr(self.app, name)

    async def browser_command(self, scope, value):
        request_id, method, params = value["id"], value["method"], value["params"]
        if _local_context(scope) is None:
            return _response(request_id, code="FORBIDDEN", message="launcher controls require a direct local connection")
        if set(value) != {"v", "type", "id", "method", "params"}:
            return _response(request_id, code="INVALID_REQUEST", message="invalid request")
        if method == "launcher.status" and not params:
            return _response(request_id, self.state.status())
        if method == "launcher.command.get" and set(params) == {"commandId"} and _valid_id(params["commandId"]):
            result = self.state.commands.get(params["commandId"])
            if result:
                return _response(request_id, dict(result))
            return _response(request_id, code="NOT_FOUND", message="unknown launcher command")
        if method == "launcher.autostart.set" and set(params) == {"enabled"} and type(params["enabled"]) is bool:
            try:
                return _response(request_id, self.state.submit_autostart(params["enabled"]))
            except ValueError:
                return _response(request_id, code="UNAVAILABLE", message="launcher autostart is unavailable")
        return _response(request_id, code="INVALID_PARAMS", message="invalid launcher parameters")

    async def _http(self, send, status, headers=(), body=b""):
        await send({"type": "http.response.start", "status": status,
                    "headers": [(b"cache-control", b"no-store"), (b"referrer-policy", b"no-referrer")] + list(headers)})
        await send({"type": "http.response.body", "body": body})

    async def _ticket(self, scope, send, pairs):
        binding = _local_context(scope)
        tokens = [value for key, value in pairs if key == "launcherTicket"]
        if not self.state.secret or scope.get("method") != "GET" or binding is None or len(tokens) != 1:
            await self._http(send, 403)
            return
        token = self.state.exchange_ticket(tokens[0], binding)
        if token is None:
            await self._http(send, 403)
            return
        path = scope.get("path", "/")
        if not path.startswith("/") or path.startswith("//") or any(c in path for c in "\r\n\\"):
            path = "/"
        query = urlencode([(key, value) for key, value in pairs if key != "launcherTicket"])
        location = path + ("?" + query if query else "")
        cookie = "{}={}; Path=/api/v1; Max-Age={}; HttpOnly; SameSite=Strict".format(COOKIE_NAME, token, COOKIE_TTL)
        if scope.get("scheme") == "https":
            cookie += "; Secure"
        await self._http(send, 303, [(b"location", location.encode("utf-8")), (b"set-cookie", cookie.encode("ascii"))])

    async def _notification(self, scope, receive, send):
        if not _authorized(scope, self.state.secret) or scope.get("method") != "POST":
            await self._http(send, 403)
            return
        body = bytearray()
        while True:
            try:
                packet = await asyncio.wait_for(receive(), 5)
            except asyncio.TimeoutError:
                await self._http(send, 408)
                return
            if packet.get("type") != "http.request":
                return
            body.extend(packet.get("body", b""))
            if len(body) > MAX_MESSAGE:
                await self._http(send, 413)
                return
            if not packet.get("more_body"):
                break
        try:
            data = _decode(body.decode("utf-8"))
        except (ValueError, UnicodeError):
            await self._http(send, 400)
            return
        await self._http(send, 202 if self.state.notify(data) else 400)

    async def __call__(self, scope, receive, send):
        if scope.get("type") == "websocket":
            if scope.get("path") == V2_PATH:
                await LauncherSession(self.state, scope, receive, send).run()
                return
            if scope.get("path") == V1_PATH:
                await V1Connection(self, scope, receive, send).run()
                return
        if scope.get("type") == "http":
            if scope.get("path") == NOTIFY_PATH:
                await self._notification(scope, receive, send)
                return
            raw_query = scope.get("query_string", b"")
            if len(raw_query) > MAX_MESSAGE:
                await self._http(send, 414)
                return
            try:
                pairs = parse_qsl(raw_query.decode("utf-8"), keep_blank_values=True)
            except (UnicodeError, ValueError):
                await self._http(send, 400)
                return
            # 确认首页由本次启动的后端返回。此标识只用于进程区分，不用于授权。
            ready_id = os.environ.get("AP_READY_ID")
            if (ready_id and scope.get("path") == "/" and not raw_query
                    and _local_context(scope) is not None):
                async def ready_send(message):
                    if message.get("type") == "http.response.start":
                        headers = list(message.get("headers", ()))
                        headers.append((b"x-alas-session", ready_id.encode("ascii")))
                        message = dict(message, headers=headers)
                    await send(message)
                await self.app(scope, receive, ready_send)
                return
            if any(key == "launcherTicket" for key, _ in pairs):
                await self._ticket(scope, send, pairs)
                return
        if scope.get("type") == "lifespan":
            async def lifespan_receive():
                packet = await receive()
                if packet.get("type") == "lifespan.shutdown":
                    if self.state.active:
                        await self.state.active.close(1001)
                    self.state.tickets.clear()
                    self.state.cookies.clear()
                return packet
            await self.app(scope, lifespan_receive, send)
            return
        await self.app(scope, receive, send)


def _port_from_args(arguments):
    for index, arg in enumerate(arguments):
        try:
            if arg in ("-p", "--port"):
                value = int(arguments[index + 1])
            elif arg.startswith("--port="):
                value = int(arg.split("=", 1)[1])
            else:
                continue
            if 1 <= value <= 65535:
                return value
        except (ValueError, IndexError):
            pass
    return 22267


def _emit_notification(data):
    state = _current_state
    if state is not None and state.owner_pid == os.getpid():
        return state.notify(data)
    secret = _secret_from_environment()
    if not secret:
        return False
    connection = None
    try:
        port = int(os.environ.get("AP_BRIDGE_PORT", "22267"))
        if not 1 <= port <= 65535:
            return False
        # http.client uses a literal loopback address and ignores system proxies.
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
        connection.request("POST", NOTIFY_PATH, body=_json(data).encode("utf-8"),
                           headers={"Authorization": "Bearer " + secret, "Content-Type": "application/json"})
        response = connection.getresponse()
        return response.status == 202
    except Exception:
        return False
    finally:
        if connection:
            connection.close()


def _patch_notify(module):
    original = getattr(module, "handle_notify", None)
    if original is not None and not getattr(original, "_launcher_bridge", False):
        @functools.wraps(original)
        def handle_notify(*args, **kwargs):
            title, content = kwargs.get("title", ""), kwargs.get("content", "")
            if isinstance(title, str) and isinstance(content, str):
                _emit_notification({"instance": kwargs.get("instance", ""), "title": title[:512], "content": content[:8192]})
            return original(*args, **kwargs)
        handle_notify._launcher_bridge = True
        module.handle_notify = handle_notify
    if hasattr(module, "notify_webui"):
        def notify_webui(instance, title, content, **kwargs):
            return _emit_notification({"instance": instance, "title": title, "content": content})
        module.notify_webui = notify_webui


def _patch_app(module):
    original = getattr(module, "create_app", None)
    if original is None or getattr(original, "_launcher_bridge", False):
        return
    @functools.wraps(original)
    def create_app(*args, **kwargs):
        global _current_state
        app = original(*args, **kwargs)
        # 只影响此应用实例，保留用户的 deploy.yaml 和手动更新功能。
        if os.environ.get("AP_SKIP_REPOSITORY_UPDATE") == "1":
            updates = getattr(getattr(app, "state", None), "updates", None)
            if callable(getattr(updates, "start_scheduler", None)):
                updates.start_scheduler = lambda: None
        bridge = BridgeApplication(app, _secret_from_environment())
        _current_state = bridge.state
        return bridge
    create_app._launcher_bridge = True
    module.create_app = create_app


class _PatchLoader(importlib.abc.Loader):
    def __init__(self, delegate, patch):
        self.delegate, self.patch = delegate, patch

    def create_module(self, spec):
        creator = getattr(self.delegate, "create_module", None)
        return creator(spec) if creator else None

    def exec_module(self, module):
        self.delegate.exec_module(module)
        self.patch(module)


class _PatchFinder(importlib.abc.MetaPathFinder):
    patches = {"module.api.app": _patch_app, "module.notify.notify": _patch_notify}

    def find_spec(self, fullname, path=None, target=None):
        patch = self.patches.get(fullname)
        if patch is None:
            return None
        spec = importlib.machinery.PathFinder.find_spec(fullname, path)
        if spec is not None and spec.loader is not None:
            spec.loader = _PatchLoader(spec.loader, patch)
        return spec


_CHILD_PRIVATE_ENV = {
    "AP_READY_ID", "AP_SKIP_REPOSITORY_UPDATE", "AP_LAUNCHER_PID", "ALAS_LAUNCHER_PID", "AP_LAUNCHER_START", "ALAS_LAUNCHER_START",
    "AP_LAUNCHER_INSTALL", "ALAS_LAUNCHER_INSTALL", "AP_LAUNCHER_REPOSITORY", "ALAS_LAUNCHER_REPOSITORY",
    "AP_LAUNCHER_SESSION", "ALAS_LAUNCHER_SESSION", "AP_WEBUI_TRUST_SECRET", "ALAS_WEBUI_TRUST_SECRET",
    "AP_LAUNCHER_JOB_BREAKAWAY", "ALAS_LAUNCHER_JOB_BREAKAWAY", "AP_BRIDGE_PORT", "AP_BRIDGE_GUI",
}


def _isolated_popen_kwargs(command, kwargs, windows=None):
    """Detach explicitly independent external tools, never Python workers.

    Shell wrappers are deliberately left managed: proving that their eventual
    child is not Python is impossible here. No emulator names are hardcoded.
    """
    if not kwargs.get("start_new_session") or kwargs.get("shell"):
        return kwargs
    try:
        if isinstance(command, (list, tuple)):
            executable = command[0]
        elif isinstance(command, (str, bytes)):
            text = os.fsdecode(command)
            parts = shlex.split(text, posix=False)
            executable = parts[0].strip('"\'') if parts else ""
        else:
            return kwargs
        executable = os.fsdecode(kwargs.get("executable") or executable)
        filename = ntpath.basename(executable).lower()
        if (not filename or os.path.normcase(os.path.abspath(executable)) == os.path.normcase(os.path.abspath(sys.executable))
                or re.fullmatch(r"(?:pythonw?(?:\d+(?:\.\d+)*)?|pypy(?:\d+(?:\.\d+)*)?)(?:\.exe)?", filename)
                or filename in ("py.exe", "py", "cmd.exe", "powershell.exe", "pwsh.exe", "sh", "bash", "zsh", "dash")):
            return kwargs
    except (ValueError, TypeError, IndexError):
        return kwargs
    environment = dict(os.environ if kwargs.get("env") is None else kwargs["env"])
    can_breakaway = any(environment.get(key) == "1" for key in ("AP_LAUNCHER_JOB_BREAKAWAY", "ALAS_LAUNCHER_JOB_BREAKAWAY"))
    environment = {key: value for key, value in environment.items() if os.fsdecode(key).upper() not in _CHILD_PRIVATE_ENV}
    updated = dict(kwargs, env=environment)
    if (os.name == "nt" if windows is None else windows) and can_breakaway:
        updated["creationflags"] = updated.get("creationflags", 0) | 0x01000000  # CREATE_BREAKAWAY_FROM_JOB
    return updated


def _patch_subprocess():
    original = subprocess.Popen
    if getattr(original, "_launcher_bridge", False):
        return
    @functools.wraps(original)
    def popen(*args, **kwargs):
        command = args[0] if args else kwargs.get("args")
        return original(*args, **_isolated_popen_kwargs(command, kwargs))
    popen._launcher_bridge = True
    subprocess.Popen = popen


def install():
    """Install idempotent in-memory patches; no repository files are written."""
    _patch_subprocess()
    if not any(isinstance(finder, _PatchFinder) for finder in sys.meta_path):
        sys.meta_path.insert(0, _PatchFinder())
    for name, patch in _PatchFinder.patches.items():
        if name in sys.modules:
            patch(sys.modules[name])
    # gui.py may spawn a reloader and workers on Windows. Re-execute this bridge
    # before their gui definitions, so each interpreter installs its own hooks.
    import multiprocessing.spawn
    prepare = multiprocessing.spawn.get_preparation_data
    if not getattr(prepare, "_launcher_bridge", False):
        @functools.wraps(prepare)
        def get_preparation_data(name):
            data = prepare(name)
            if os.environ.get("AP_BRIDGE_GUI"):
                data.pop("init_main_from_name", None)
                data["init_main_from_path"] = _BRIDGE_FILE
            return data
        get_preparation_data._launcher_bridge = True
        multiprocessing.spawn.get_preparation_data = get_preparation_data


def main(spawned=False):
    arguments = list(sys.argv[1:])
    if spawned:
        target = os.environ.get("AP_BRIDGE_GUI")
        if not target:
            raise RuntimeError("launcher bridge target is missing")
    else:
        target = arguments.pop(0) if arguments and arguments[0].lower().endswith(".py") else "gui.py"
    target = str(Path(target).resolve())
    if not Path(target).is_file():
        raise RuntimeError("launcher bridge cannot locate gui.py")
    os.environ["AP_BRIDGE_GUI"] = target
    if not spawned or "AP_BRIDGE_PORT" not in os.environ:
        os.environ["AP_BRIDGE_PORT"] = str(_port_from_args(arguments))
    sys.path.insert(0, str(Path(target).parent))
    sys.argv = [target] + arguments
    install()
    namespace = runpy.run_path(target, run_name="__mp_main__" if spawned else "__main__")
    if spawned:
        # multiprocessing imports functions from __mp_main__ after preparing it.
        globals().update(namespace)


if __name__ == "__main__":
    main()
elif __name__ == "__mp_main__":
    main(spawned=True)
