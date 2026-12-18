"""Standalone, read-only Android inventory for one Jegotrip installation."""

import argparse
import json
from pathlib import Path
import re
import shlex
import subprocess
import sys


PACKAGE = 'com.cmi.jegotrip'
ANDROID = 'test -x /system/bin/pm && test -x /system/bin/getprop && echo android'
NUMERIC_SETTINGS = (
    'FirstConnType', 'AlwaysTryAlive', 'TlsOnly', 'RTCPPortMultiplex', 'RTPBreakTime',
    'CallSessionTimerLength', 'PacketTime', 'MaxPacketTime', 'PeerPacketTime',
    'JitterBufferDelay', 'JitterBufferMaxSize', 'AuthenticatedSRTP', 'EncryptedSRTP',
)
CODECS = ('PCMA', 'PCMU', 'G729', 'G.729', 'AMR', 'AMR-WB', 'OPUS', 'EVS')


class CheckError(Exception):
    pass


def adb(*args):
    try:
        result = subprocess.run(['adb', *args], stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=20, check=False)
    except FileNotFoundError:
        raise CheckError('未找到 adb，请检查 Android Platform Tools 的 PATH。') from None
    except (OSError, subprocess.TimeoutExpired):
        raise CheckError('ADB 未响应，请检查 USB 调试及手机授权。') from None
    if result.returncode:
        return ''
    return result.stdout.decode('utf-8', errors='replace').replace('\r', '').strip()


def select_phone(run, serial):
    listing = run('devices')
    if not listing:
        raise CheckError('ADB 没有返回设备清单，请检查 adb devices。')
    entries = [line.split() for line in listing.splitlines()
               if re.fullmatch(r'\S+\s+(device|offline|unauthorized)\s*', line)]
    if serial is not None:
        entries = [row for row in entries if row[0] == serial]
        if not entries:
            raise CheckError('未找到指定设备，请用 adb devices 核对序列号。')
    online = [device for device, state in entries if state == 'device']
    if not online:
        if any(state == 'unauthorized' for _, state in entries):
            raise CheckError('手机未授权 USB 调试，请在手机上核对并允许这台电脑。')
        raise CheckError('没有在线的 ADB 设备，请检查 USB 连接。')
    if len(online) > 1:
        raise CheckError('有多台 ADB 设备在线，请用 -s 或 --serial 指定手机序列号。')
    device = online[0]
    if run('-s', device, 'shell', ANDROID) != 'android':
        raise CheckError('所选设备无法使用 Android 命令，请核对 adb devices。')
    return device


def read_slots(shell):
    return (shell('getprop gsm.sim.state'), shell('getprop gsm.sim.operator.numeric'))


def parse_slots(snapshot, slot):
    states, operators = (field.split(',') for field in snapshot)
    slots = []
    for index in range(max(len(states), len(operators))):
        if slot is not None and index + 1 != slot:
            continue
        state = states[index].strip() if index < len(states) else ''
        operator = operators[index].strip() if index < len(operators) else ''
        if not state and not operator:
            continue
        if state not in {'READY', 'LOADED', 'ABSENT', 'NOT_READY', 'PIN_REQUIRED',
                         'PUK_REQUIRED', 'CARD_IO_ERROR', 'NETWORK_LOCKED'}:
            state = 'UNKNOWN'
        # Some devices retain the old operator temporarily after a SIM is removed.
        ready = state in {'READY', 'LOADED'}
        if slot is not None and not ready:
            raise CheckError('所选卡槽尚未就绪，请核对卡槽并等待 SIM 可用。')
        slots.append({'slot': index + 1, 'state': state,
                      'mcc_mnc': operator if ready and re.fullmatch(r'[0-9]{5,6}', operator) else None})
    if slot is not None and not slots:
        raise CheckError('所选卡槽没有读数，请核对 --slot。')
    return slots


def parse_version(info):
    """Both fields are informational. An ambiguous field stays unset."""
    def single(pattern):
        values = {s.strip() for s in re.findall(pattern, info, re.MULTILINE) if s.strip()}
        return values.pop() if len(values) == 1 else None

    name = single(r'^[ \t]*versionName[ \t]*=[ \t]*(.*)$')
    code = single(r'^[ \t]*versionCode[ \t]*=[ \t]*(\S+)')
    return name, code


def settings_command(user):
    # Keep the projection on Android. Never transfer the XML, profile names or paths.
    if not re.fullmatch(r'[0-9]{1,6}', user):
        raise CheckError('无法确定当前 Android 用户。')
    tags = '(' + '|'.join(NUMERIC_SETTINGS) + ')'
    codecs = '(' + '|'.join(c.replace('.', '[.]') for c in CODECS) + ')'
    pattern = (f'<{tags}>[[:blank:]]*[0-9]{{1,5}}[[:blank:]]*</{tags}>'
               f'|<AudioCodec>[[:blank:]]*{codecs}[[:blank:]]*</AudioCodec>')
    script = f'''exec 2>/dev/null
export LC_ALL=C
cd /storage/emulated/{user}/Android/data/{PACKAGE}/files/profiles || exit 1
count=0
for f in ./*/provision*.xml; do
    [ -f "$f" ] && [ ! -L "$f" ] && [ ! -L "${{f%/*}}" ] || continue
    count=$((count + 1))
    [ "$count" -le 16 ] || break
    head -c 262144 "$f" | tr '\\r\\n' '  ' | grep -ioE {shlex.quote(pattern)} | head -n 128
done
echo scan_done'''
    return 'su -c ' + shlex.quote(script)


def read_settings(shell, user):
    try:
        lines = shell(settings_command(user)).splitlines()
    except CheckError:
        lines = []
    if not lines or lines[-1] != 'scan_done':
        return {'state': 'unavailable', 'values': {}}
    # Even a valid setting may be stale or shared by several profiles. Keep
    # observations separate from the SIM and never pick a winner on conflict.
    values = {}
    for line in lines[:-1]:
        match = re.fullmatch(r'<([A-Za-z]+)>[ \t]*([a-zA-Z0-9.-]+)[ \t]*</\1>', line)
        if not match:
            continue
        key, value = match.groups()
        if key == 'AudioCodec' and value.upper() in CODECS:
            value = value.upper()
        elif key in NUMERIC_SETTINGS and re.fullmatch(r'[0-9]{1,5}', value):
            value = int(value)
        else:
            continue
        if value not in values.setdefault(key, []):
            values[key].append(value)
    return {'state': 'observed' if values else 'no_readable_fields', 'values': values}


def collect(run=adb, serial=None, root=False, slot=None):
    device = select_phone(run, serial)

    def shell(command):
        return run('-s', device, 'shell', command)

    def optional(command):
        try:
            return shell(command)
        except CheckError:
            return ''

    user = shell('am get-current-user')
    if not re.fullmatch(r'[0-9]{1,6}', user):
        raise CheckError('无法确定当前 Android 用户。')
    location = f'pm path --user {user} {PACKAGE}'
    installed = shell(location)
    if not installed.startswith('package:'):
        raise CheckError('当前 Android 用户下未找到无忧行，或包管理器不可用。')

    versions = f'dumpsys package {PACKAGE} | grep -E "^[[:space:]]*version(Name|Code)[[:space:]]*="'
    background = f'cmd appops get --user {user} {PACKAGE} RUN_ANY_IN_BACKGROUND'
    snapshot = read_slots(shell)
    slots = parse_slots(snapshot, slot)
    settings = {'state': 'not_requested', 'values': {}}
    if root:
        if shell("su -c 'id -u'") != '0':
            raise CheckError('未获得 root 授权。可去掉 --root 读取普通权限可见的字段。')
        settings = read_settings(shell, user)
    name, code = parse_version(optional(versions))
    mode = re.search(r'\bRUN_ANY_IN_BACKGROUND:\s*(allow|ignore|deny|default|foreground)\b', optional(background))
    release = optional('getprop ro.build.version.release')
    sdk = optional('getprop ro.build.version.sdk')
    model = optional('getprop ro.product.model')
    if read_slots(shell) != snapshot:
        raise CheckError('读取期间 SIM 状态或运营商发生变化，本次结果已丢弃。')
    if shell(location) != installed:
        raise CheckError('读取期间无忧行安装状态发生变化，本次结果已丢弃。')
    if shell('am get-current-user') != user:
        raise CheckError('读取期间 Android 用户发生变化，本次结果已丢弃。')
    return {'package': PACKAGE, 'app_version': name, 'app_version_code': code,
            'android_api': sdk or None, 'android_release': release or None,
            'device_type': model if model.isprintable() and 0 < len(model.encode()) <= 128 else None,
            'background_app_op': mode[1] if mode else 'unknown', 'slots': slots,
            'sdk_settings': settings,
            'hosting_status': 'not_checked'}


def main(argv=None, run=adb):
    parser = argparse.ArgumentParser(description='只读核对无忧行安装、卡槽和可选的连接与音频设置。版本号仅供参考。')
    parser.add_argument('-s', '--serial', help='指定 ADB 设备序列号，只有一台在线时可省略')
    parser.add_argument('--root', action='store_true', help='使用已有的 su 权限在手机端筛选连接与音频设置')
    parser.add_argument('--slot', type=int, help='只输出指定就绪卡槽，从 1 开始')
    parser.add_argument('--output', type=Path, help='另存为新的 JSON 文件，默认只显示结果')
    args = parser.parse_args(argv)
    if args.slot is not None and args.slot < 1:
        parser.error('卡槽编号从 1 开始。')
    try:
        if args.output and args.output.exists():
            raise FileExistsError
        data = collect(run=run, serial=args.serial, root=args.root, slot=args.slot)
        report = json.dumps(data, ensure_ascii=False, indent=2) + '\n'
        if args.output:
            with args.output.open('x', encoding='utf-8') as f:
                f.write(report)
        print(report, end='')
    except CheckError as error:
        print(error, file=sys.stderr)
        return 1
    except FileExistsError:
        print('输出文件已存在，请更换文件名。', file=sys.stderr)
        return 1
    except OSError:
        print('无法保存结果，请检查输出目录与权限。', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
