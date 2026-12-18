"""Offline checks for the standalone phone tool. Never invoke adb or su."""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
from io import StringIO
import json
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest


TOOL = (Path(__file__).resolve().parents[2] /
        'backend/src/connectivity/app_voice/providers/jegotrip/tools/read_phone.py')
spec = importlib.util.spec_from_file_location('read_phone', TOOL)
phone = importlib.util.module_from_spec(spec)
spec.loader.exec_module(phone)


class Device:
    def __init__(self):
        self.listing = 'List of devices attached\nmobile\tdevice'
        self.calls = []
        self.answers = {
            'am get-current-user': '10',
            f'pm path --user 10 {phone.PACKAGE}': 'package:/example/base.apk',
            'getprop gsm.sim.state': 'ABSENT,LOADED',
            'getprop gsm.sim.operator.numeric': '12345,123456',
            "su -c 'id -u'": '0',
            'su -c ': 'scan_done',
            'dumpsys package ': 'versionName=custom preview\nversionCode=rc1 minSdk=42',
            'getprop ro.build.version.sdk': 'Preview',
            'getprop ro.build.version.release': '',
            'getprop ro.product.model': 'test phone',
            'cmd appops ': 'RUN_ANY_IN_BACKGROUND: allow',
        }

    def __call__(self, *args):
        self.calls.append(args)
        if args == ('devices',):
            return self.listing
        flag, device, action, command = args
        if flag != '-s' or action != 'shell':
            raise AssertionError(args)
        if command == phone.ANDROID:
            return 'android'
        for prefix, answer in self.answers.items():
            if command.startswith(prefix):
                if isinstance(answer, Exception):
                    raise answer
                return answer.pop(0) if isinstance(answer, list) else answer
        raise AssertionError(args)


class PhoneSettingsTests(unittest.TestCase):
    def setUp(self):
        self.device = Device()

    def test_single_device_no_root_and_no_version_gate(self):
        data = phone.collect(self.device)
        self.assertEqual(data['app_version'], 'custom preview')
        self.assertEqual(data['app_version_code'], 'rc1')
        self.assertEqual(data['android_api'], 'Preview')
        self.assertIsNone(data['android_release'])
        self.assertIsNone(data['slots'][0]['mcc_mnc'])
        self.assertEqual(data['background_app_op'], 'allow')
        self.assertEqual(data['sdk_settings']['state'], 'not_requested')
        self.assertFalse(any(call[-1].startswith('su ') for call in self.device.calls))
        self.assertNotIn('mobile', json.dumps(data))

    def test_missing_versions_and_failed_optional_commands_still_read_settings(self):
        for answer in ['', 'unknown', phone.CheckError('timeout')]:
            with self.subTest(answer=answer):
                self.device.answers['dumpsys package '] = answer
                self.device.answers['getprop ro.build.version.sdk'] = answer
                self.device.answers['su -c '] = '<PacketTime>20</PacketTime>\nscan_done'
                data = phone.collect(self.device, root=True, slot=2)
                self.assertIsNone(data['app_version'])
                self.assertIsNone(data['app_version_code'])
                self.assertEqual(data['sdk_settings']['values'], {'PacketTime': [20]})
                self.assertEqual(data['slots'], [{'slot': 2, 'state': 'LOADED', 'mcc_mnc': '123456'}])
                self.assertEqual(data['hosting_status'], 'not_checked')

    def test_conflicting_version_fields_are_independent(self):
        self.assertEqual(phone.parse_version('versionName=a\nversionName=b\nversionCode=001'),
                         (None, '001'))
        self.assertEqual(phone.parse_version('versionCode=1\nversionCode=2\nversionName=next'),
                         ('next', None))

    def test_device_selection_precedes_all_shell_commands(self):
        self.device.listing += '\nother\tdevice'
        with self.assertRaisesRegex(phone.CheckError, '--serial'):
            phone.collect(self.device, root=True)
        self.assertEqual(self.device.calls, [('devices',)])
        for option in ('-s', '--serial'):
            self.device.calls.clear()
            with redirect_stdout(StringIO()):
                self.assertEqual(phone.main([option, 'other', '--root'], run=self.device), 0)
            self.assertTrue(all(call[:2] == ('-s', 'other') for call in self.device.calls[1:]))

    def test_invalid_selection_does_not_fall_back_to_online_device(self):
        self.device.listing += '\nwaiting\tunauthorized\ndisconnected\toffline'
        for serial in ('missing', '', 'waiting', 'disconnected'):
            self.device.calls.clear()
            with self.assertRaises(phone.CheckError):
                phone.collect(self.device, root=True, serial=serial)
            self.assertEqual(self.device.calls, [('devices',)])

    def test_invalid_slot_never_requests_elevation(self):
        for slot in (1, 3):
            with self.assertRaises(phone.CheckError):
                phone.collect(self.device, root=True, slot=slot)
        self.assertFalse(any(call[-1].startswith('su ') for call in self.device.calls))

    def test_change_during_read_discards_report(self):
        for command, after in [('getprop gsm.sim.state', 'ABSENT,ABSENT'),
                               ('getprop gsm.sim.operator.numeric', ',00000'),
                               ('am get-current-user', '11'),
                               (f'pm path --user 10 {phone.PACKAGE}', 'package:/other.apk')]:
            with self.subTest(command=command):
                device = Device()
                device.answers[command] = [device.answers[command], after]
                with self.assertRaisesRegex(phone.CheckError, '丢弃'):
                    phone.collect(device, slot=2)

    def test_root_not_granted(self):
        self.device.answers["su -c 'id -u'"] = '2000'
        with self.assertRaisesRegex(phone.CheckError, 'root'):
            phone.collect(self.device, root=True)
        self.assertEqual(self.device.calls[-1][-1], "su -c 'id -u'")

    def test_readable_empty_and_interrupted_are_distinct(self):
        self.assertEqual(phone.collect(self.device, root=True)['sdk_settings']['state'], 'no_readable_fields')
        for answer in ['', '<PacketTime>30</PacketTime>', phone.CheckError('timeout')]:
            self.device.answers['su -c '] = answer
            self.assertEqual(phone.collect(self.device, root=True)['sdk_settings'],
                             {'state': 'unavailable', 'values': {}})

    def test_keep_only_known_values_and_show_conflicts(self):
        self.device.answers['su -c '] = '\n'.join([
            '<AudioCodec>opus</AudioCodec>', '<AudioCodec>OPUS</AudioCodec>',
            '<AudioCodec>1234</AudioCodec>', '<Other>1</Other>', '<TlsOnly>1</TlsOnly>',
            '<PacketTime>999999</PacketTime>', '<PacketTime>0</TlsOnly>',
            '<TlsOnly>0</TlsOnly>', 'unrecognized diagnostic', 'scan_done'])
        data = phone.collect(self.device, root=True)
        self.assertEqual(data['sdk_settings'], {'state': 'observed', 'values': {
            'AudioCodec': ['OPUS'], 'TlsOnly': [1, 0]}})

    @unittest.skipUnless(shutil.which('sh'), 'POSIX shell required for synthetic XML')
    def test_phone_side_projection_on_synthetic_xml(self):
        with self.assertRaises(phone.CheckError):
            phone.settings_command('10;exit')
        prefix, option, command = shlex.split(phone.settings_command('10'))
        self.assertEqual((prefix, option), ('su', '-c'))
        # Use the isolated working directory and execute only the filter, without su.
        cd = f'cd /storage/emulated/10/Android/data/{phone.PACKAGE}/files/profiles || exit 1'
        self.assertIn(cd, command)
        with tempfile.TemporaryDirectory() as folder:
            profile = Path(folder) / 'private profile'
            profile.mkdir()
            (profile / 'provision-future.xml').write_text(
                '<X>private</X><TlsOnly>1</TlsOnly>\n<PacketTime>\n20\n</PacketTime>'
                '<AudioCodec>Opus</AudioCodec><AudioCodec>private</AudioCodec>'
                '<PacketTime>123456</PacketTime>', encoding='utf-8')
            (profile / 'unrelated.xml').write_text('<TlsOnly>2</TlsOnly>', encoding='utf-8')
            result = subprocess.run(['sh', '-c', command.replace(cd, ':')], cwd=folder,
                                    text=True, capture_output=True, timeout=10, check=True)
        self.assertNotIn('private', result.stdout + result.stderr)
        self.device.answers['su -c '] = result.stdout
        self.assertEqual(phone.collect(self.device, root=True)['sdk_settings']['values'],
                         {'TlsOnly': [1], 'PacketTime': [20], 'AudioCodec': ['OPUS']})

    def test_save_once_no_overwrite(self):
        with tempfile.TemporaryDirectory() as folder, redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            path = Path(folder) / 'report.json'
            args = ['--output', str(path), '--slot', '2']
            self.assertEqual(phone.main(args, run=self.device), 0)
            before = path.read_bytes()
            self.assertEqual(json.loads(before)['slots'][0]['slot'], 2)
            self.device.calls.clear()
            self.assertEqual(phone.main(args, run=self.device), 1)
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(self.device.calls, [])


if __name__ == '__main__':
    unittest.main()
