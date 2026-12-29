"""Local, allowlisted ReDroid controller. No network listener or ALAS imports."""
import http.client
import json
import os
from pathlib import Path
import re
import socket
import socketserver
import threading

SOCKET = '/run/alas-redroid/control.sock'


class DockerConnection(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect('/var/run/docker.sock')


def docker(method, path):
    """Only build routes from constants and validated immutable container IDs."""
    conn = DockerConnection('localhost', timeout=25 if method == 'POST' else 5)
    try:
        conn.request(method, path)
        response = conn.getresponse()
        body = response.read()
        if method == 'GET' and response.status == 200:
            return json.loads(body)
        if method == 'POST' and response.status in (204, 304):
            return
        raise ValueError(f'Docker HTTP {response.status}')
    finally:
        conn.close()


class Controller:
    def __init__(self, network, names):
        self.network = network
        self.names = {name.strip() for name in names.split(',') if name.strip()}
        if not network or not self.names or not all(
                re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]*', n) for n in self.names):
            raise ValueError('请指定 ReDroid 网络和允许管理的容器名称')
        version = docker('GET', '/version')['ApiVersion']
        if not re.fullmatch(r'1\.\d+', version):
            raise ValueError('Docker API 版本无效')
        self.prefix = '/v' + version + '/containers/'
        self.locks = {name: threading.Lock() for name in self.names}

    def inspect(self, uid):
        """Return only identity, data location and status, including offline instances."""
        if not isinstance(uid, str) or not re.fullmatch(r'[0-9a-f]{64}', uid):
            raise ValueError('容器 ID 无效')
        data = docker('GET', self.prefix + uid + '/json')
        name = data['Name'].lstrip('/')
        image = data['Config']['Image'].split('@')[0].split('/')[-1].split(':')[0]
        state = data['State']['Status']
        net = data['NetworkSettings']['Networks'].get(self.network)
        if (data['Id'] != uid or name not in self.names or net is None
                or not re.fullmatch(r'redroid(?:[-_.0-9][a-zA-Z0-9_.-]*)?', image)
                or data['HostConfig']['AutoRemove']
                or state not in ('created', 'running', 'exited')):
            return None
        path = next((m['Source'] for m in data['Mounts'] if m['Destination'] == '/data'), '')
        return dict(id=uid, name=name, running=state == 'running', path=path,
                    aliases=net.get('Aliases') or [])

    def handle(self, request):
        if request == {'action': 'list'}:
            items = docker('GET', self.prefix + 'json?all=1')
            instances = []
            for item in items:
                if any(n.lstrip('/') in self.names for n in item['Names']):
                    info = self.inspect(item['Id'])
                    if info:
                        instances.append(info)
            return instances
        action, uid, name = request['action'], request['id'], request['name']
        if (action not in ('start', 'stop', 'restart') or name not in self.names
                or set(request) != {'id', 'name', 'action'}):
            raise ValueError('操作或容器名称无效')
        with self.locks[name]:
            info = self.inspect(uid)
            if not info or info['name'] != name:
                raise ValueError('容器身份已变化或不允许管理')
            running = action != 'stop'
            if action == 'restart' or info['running'] != running:
                route = action if action == 'start' else action + '?t=15'
                docker('POST', self.prefix + uid + '/' + route)
                info = self.inspect(uid)
            if not info or info['name'] != name or info['running'] != running:
                raise ValueError('容器状态未达到预期')
            return info


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        self.request.settimeout(5)
        try:
            line = self.rfile.readline(1024)
            if not line.endswith(b'\n'):
                raise ValueError('请求过长或不完整')
            result = self.server.controller.handle(json.loads(line))
            response = {'result': result}
        except (ValueError, TypeError, KeyError, OSError, http.client.HTTPException) as exc:
            print(f'ReDroid control failed: {exc}', flush=True)
            response = {'error': 'ReDroid 操作失败，请检查控制服务日志、容器状态和允许名单'}
        self.wfile.write(json.dumps(response).encode() + b'\n')


def main():
    controller = Controller(os.environ['REDROID_NETWORK'], os.environ['REDROID_NAMES'])
    os.umask(0o077)
    Path(SOCKET).unlink(missing_ok=True)
    with socketserver.ThreadingUnixStreamServer(SOCKET, Handler) as server:
        server.controller = controller
        server.serve_forever()


if __name__ == '__main__':
    main()
