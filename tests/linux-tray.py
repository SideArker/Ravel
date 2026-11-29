#!/usr/bin/env python3
"""Opt-in daemon/tray check on Hyprland with a running StatusNotifier host.

Usage: python3 tests/linux-tray.py /absolute/path/to/ravel
Uses temporary state and only closes its own windows. No input is injected.
"""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

binary = str(Path(sys.argv[1]).resolve())


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs)


def wait(predicate, message, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError(message)


def services():
    return {line.split()[0] for line in run('busctl', '--user', '--no-pager', 'list').splitlines()
            if line.startswith('org.kde.StatusNotifierItem-')}


def bus(*args):
    output = run('busctl', '--user', '--json=short', '--', *args)
    return json.loads(output)['data'] if output.strip() else None


def property_(service, name):
    return bus('get-property', service, '/StatusNotifierItem', 'org.kde.StatusNotifierItem', name)


def menu(service, label):
    tree = bus('call', service, '/MenuBar', 'com.canonical.dbusmenu', 'GetLayout', 'iias', '0', '-1', '0')
    for child in tree[1][2]:
        item, props, _ = child['data']
        if props.get('label', {}).get('data') == label:
            bus('call', service, '/MenuBar', 'com.canonical.dbusmenu', 'Event', 'isvu',
                str(item), 'clicked', 'i', '0', '0')
            return
    raise AssertionError(f'Menu item missing: {label}')


for mode in ('normal', 'daemon', 'missing-bus'):
    with tempfile.TemporaryDirectory(prefix='ravel-tray-check-') as directory:
        state = Path(directory)
        prefs = state / 'peers.json'
        prefs.write_text('{"peers":{},"autostart_prompted":true}')
        prefs.chmod(0o600)
        environment = dict(os.environ, HTTPS_PROXY='http://127.0.0.1:9')
        if mode == 'missing-bus':
            environment['DBUS_SESSION_BUS_ADDRESS'] = 'unix:path=/nonexistent-ravel-test-bus'
        before = services()
        common = ['--state-dir', directory, '--name', 'Ravel isolated tray check', '--port', '0']
        child = subprocess.Popen([binary, *common, *([] if mode == 'normal' else ['--daemon'])],
                                 env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def own_windows():
            own_pids = set()
            for proc in Path('/proc').glob('[0-9]*'):
                try:
                    if directory.encode() in proc.joinpath('cmdline').read_bytes().split(b'\0'):
                        own_pids.add(int(proc.name))
                except (OSError, ValueError):
                    pass
            return [window for window in json.loads(run('hyprctl', 'clients', '-j'))
                    if window.get('pid') in own_pids]

        def close_own_windows():
            for window in own_windows():
                run('hyprctl', 'eval', 'hl.dispatch(hl.dsp.window.close({window = "address:' + window['address'] + '"}))')

        try:
            wait(lambda: (state / 'daemon.json').is_file(), 'Daemon did not publish IPC')
            time.sleep(0.25)
            assert not own_windows(), 'Startup mapped a GUI window'
            if mode != 'missing-bus':
                service = wait(lambda: next(iter(services() - before), None), 'Tray not registered')
                pixels = property_(service, 'IconPixmap')[0][2]
                assert all(pixels[i+1] == pixels[i+2] == pixels[i+3] for i in range(0, len(pixels), 4)), 'Disconnected icon is not gray'
                if 'sharing stopped' in property_(service, 'ToolTip')[3]:
                    menu(service, 'Start sharing')
                wait(lambda: 'no active connections' in property_(service, 'ToolTip')[3], 'Idle status missing')
                menu(service, 'Open Ravel')
                window = wait(own_windows, 'Tray did not open GUI')[0]
                menu(service, 'Open Ravel')
                time.sleep(0.3)
                assert [w['pid'] for w in own_windows()] == [window['pid']], 'Open duplicated GUI'
                close_own_windows()
                wait(lambda: not own_windows(), 'GUI did not close')
                assert (state / 'daemon.json').is_file(), 'Closing GUI stopped daemon'
                menu(service, 'Stop sharing')
                wait(lambda: 'sharing stopped' in property_(service, 'ToolTip')[3], 'Stop status missing')
                menu(service, 'Start sharing')
                wait(lambda: 'no active connections' in property_(service, 'ToolTip')[3], 'Start status missing')
                menu(service, 'Hide tray icon')
                wait(lambda: service not in services(), 'Tray did not hide')
                endpoint = json.loads((state / 'daemon.json').read_text())
                with socket.create_connection(('127.0.0.1', endpoint['port'])) as connection:
                    connection.sendall((json.dumps(endpoint['token']) + '\n' +
                                        json.dumps({'kind': 'SetHideTray', 'data': False}) + '\n').encode())
                    wait(lambda: services() - before, 'Tray did not return after IPC preference change')
                service = next(iter(services() - before))
                menu(service, 'Quit Ravel')
                wait(lambda: not (state / 'daemon.json').exists(), 'Tray quit did not stop daemon')
            else:
                gui = subprocess.Popen([binary, '--gui', *common], env=environment,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                wait(own_windows, 'Explicit GUI failed without tray')
                close_own_windows()
                gui.wait(timeout=5)
                assert 'Running: true' in run(binary, '--status', '--state-dir', directory)
                run(binary, '--kill-all', '--state-dir', directory)
                wait(lambda: not (state / 'daemon.json').exists(), 'Headless fallback did not stop')
            print(f'{mode}: startup without window, daemon lifecycle and applicable tray/GUI checks passed')
        finally:
            try:
                close_own_windows()
            except subprocess.CalledProcessError:
                pass
            if (state / 'daemon.json').exists():
                subprocess.run([binary, '--kill-all', '--state-dir', directory], stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, check=False)
                wait(lambda: not (state / 'daemon.json').exists(), 'Test daemon did not clean up')
            child.wait(timeout=5)
