"""No Docker daemon or Android device required."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

script = Path(__file__).resolve().parents[2] / 'docker/linux-arm64/redroid_bridge.py'
spec = importlib.util.spec_from_file_location('redroid_bridge', script)
bridge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bridge)
UID = 'a' * 64


class ControllerTest(unittest.TestCase):
    def setUp(self):
        mock = patch.object(bridge, 'docker', side_effect=self.docker)
        mock.start()
        self.addCleanup(mock.stop)
        self.posts = []
        self.data = dict(Id=UID, Name='/android-1', Config=dict(Image='cnflysky/redroid-rk3588@sha256:test'),
                         NetworkSettings=dict(Networks={'android': {}}), HostConfig=dict(AutoRemove=False),
                         State=dict(Status='exited'), Mounts=[dict(Destination='/data', Source='/srv/android')])
        self.service = bridge.Controller('android', 'android-1')

    def docker(self, method, route):
        if route == '/version':
            return {'ApiVersion': '1.41'}
        if route.endswith('json?all=1'):
            return [dict(Id=UID, Names=['/android-1']), dict(Id='b' * 64, Names=['/private'])]
        if method == 'GET':
            self.assertEqual(route, '/v1.41/containers/' + UID + '/json')
            return self.data
        self.posts.append(route)
        self.data['State']['Status'] = 'exited' if '/stop?' in route else 'running'

    def command(self, action):
        return self.service.handle(dict(action=action, id=UID, name='android-1'))

    def test_offline_discovery_idempotence_and_restart(self):
        items = self.service.handle({'action': 'list'})
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]['path'], '/srv/android')
        self.assertFalse(items[0]['running'])
        self.assertNotIn('Config', items[0])
        self.assertFalse(self.command('stop')['running'])
        self.assertTrue(self.command('start')['running'])
        self.assertTrue(self.command('start')['running'])
        self.assertTrue(self.command('restart')['running'])
        self.assertFalse(self.command('stop')['running'])
        self.assertEqual([path.split('/')[-1] for path in self.posts], ['start', 'restart?t=15', 'stop?t=15'])

    def test_never_controls_another_container(self):
        for request in [dict(action='exec', name='android-1', id=UID),
                        dict(action='start', name='android-1', id='../other'),
                        dict(action='stop', name='private', id=UID)]:
            with self.assertRaises(ValueError):
                self.service.handle(request)
        for key, value in [('Config', dict(Image='redis:7')), ('HostConfig', dict(AutoRemove=True)),
                           ('State', dict(Status='paused')), ('Name', '/private'), ('Id', 'c' * 64),
                           ('NetworkSettings', dict(Networks={'other': {}}))]:
            with patch.dict(self.data, {key: value}):
                self.assertEqual(self.service.handle({'action': 'list'}), [])
                with self.assertRaises(ValueError):
                    self.command('start')
        self.assertFalse(self.posts)

    def test_cannot_enable_without_allowlist(self):
        with self.assertRaises(ValueError):
            bridge.Controller('android', ' ')
