"""Public package contract. No real executable, system bus or host service is used."""
from pathlib import Path
import contextlib
import io
import sys
import struct
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_artifact as artifact
import installer


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.stage = self.base / 'stage'
        self.root = self.base / 'root'
        self.web = self.base / 'web'
        for directory in (self.stage, self.root, self.web):
            directory.mkdir()
        (self.web / 'index.html').write_text('fixture')
        (self.web / '.hidden').write_text('asset')
        self.binary = self.base / 'dummy'
        self.calls = []

    def prepare(self, arch='amd64', machine=62):
        data = bytearray(120)
        data[:7] = b'\x7fELF\x02\x01\x01'
        struct.pack_into('<HHIQ', data, 16, 2, machine, 1, 0)
        struct.pack_into('<Q', data, 32, 64)
        struct.pack_into('<HHH', data, 52, 64, 56, 1)
        self.binary.write_bytes(data)
        artifact.assemble(self.stage, self.binary, self.web, arch, '1.2.3', 'a' * 40)

    def run_fake(self, argv):
        self.calls.append(argv[1])
        if argv[1] == 'show':
            return 'inactive' if argv[3] == '--property=ActiveState' else 'disabled'
        return {'--version': 'simadmin 1.2.3', 'modem-backend-mode': 'native', 'daemon-reload': ''}[argv[1]]

    def install(self, **kwargs):
        with contextlib.redirect_stdout(io.StringIO()):
            installer.install(self.stage, self.root, run=self.run_fake, machine='amd64', **kwargs)

    def test_complete_artifact_and_digest(self):
        self.prepare('arm64', 183)
        path = self.base / 'release' / 'arm.tar.gz'
        artifact.publish(self.stage, path)
        self.assertEqual(Path(str(path) + '.sha256').read_text().strip(), installer.digest(path) + '  arm.tar.gz')
        with tarfile.open(path) as package:
            names = package.getnames()
            self.assertIn('www/.hidden', names)
            self.assertIn('system/simadmin.service', names)
            self.assertIn('devices/qcm410/system/simadmin-secondary-qmi.service', names)
            self.assertFalse(any('tests/' in n or 'scripts/' in n for n in names))

    def test_wrong_architecture_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, 'architecture mismatch'):
            self.prepare('arm64')

    def test_changed_payload_rejected_before_commands(self):
        self.prepare()
        (self.stage / 'www/index.html').write_text('changed')
        with self.assertRaisesRegex(RuntimeError, 'checksum'):
            self.install()
        self.assertEqual(self.calls, [])

    def test_extra_file_rejected(self):
        self.prepare()
        (self.stage / 'www/extra').touch()
        with self.assertRaisesRegex(RuntimeError, 'cover every'):
            self.install()

    def test_preflight_does_not_install_or_start(self):
        self.prepare()
        self.install(check_only=True)
        self.assertEqual(self.calls, ['--version', 'modem-backend-mode'])
        self.assertFalse(list(self.root.iterdir()))

    def test_files_only_preserves_database(self):
        self.prepare()
        db = self.root / 'opt/simadmin/data.db'
        db.parent.mkdir(parents=True)
        db.write_bytes(b'unchanged')
        self.install()
        self.assertEqual(db.read_bytes(), b'unchanged')
        self.assertNotIn('start', self.calls)
        self.assertTrue((db.parent / 'www/index.html').is_file())

    def test_custom_unit_is_not_replaced(self):
        self.prepare()
        unit = self.root / 'etc/systemd/system' / installer.SERVICE
        unit.parent.mkdir(parents=True)
        unit.write_text('[Service]\nExecStart=/bin/false\n')
        with self.assertRaisesRegex(RuntimeError, 'custom service'):
            self.install()
        self.assertEqual(self.calls, [])

    def test_failed_reload_restores_old_program(self):
        self.prepare()
        app = self.root / 'opt/simadmin/simadmin'
        app.parent.mkdir(parents=True)
        app.write_bytes(b'previous')
        normal = self.run_fake
        def fail_once(argv):
            if argv[1] == 'daemon-reload' and 'daemon-reload' not in self.calls:
                self.calls.append(argv[1])
                raise RuntimeError('injected reload failure')
            return normal(argv)
        self.run_fake = fail_once
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaisesRegex(RuntimeError, 'injected reload'):
            self.install()
        self.assertEqual(app.read_bytes(), b'previous')


if __name__ == '__main__':
    unittest.main()
