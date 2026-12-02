# Running and pairing Ravel

Ravel currently implements one selected handoff monitor per device and multiple trusted connections. **This is a development build, not a certified two-laptop release.**
See [verification](verification.md) for exactly what has been exercised.

## First connection

1. Run `ravel` on each device on the same trusted LAN, then choose **Open Ravel**
   from the tray (or run `ravel --gui`). Startup itself opens no window. Set a preferred name under
   **Settings → Startup, tray & updates**. The default TCP port is 4243; `--port` changes it.
2. In **Find device**, select the discovered peer on each machine, or enter
   `192.168.x.y:4243` if discovery is unavailable. Continue to **PIN**.
3. On one machine select **Show PIN on this device**. On the other, enter that
   eight-digit PIN and choose **Pair using PIN**.
4. In **Check fingerprint**, compare the full peer fingerprint in each approval dialog against the
   fingerprint shown as **This device's fingerprint** on the other screen. Approve
   on **both** devices only when they match. A discovery name or fingerprint hint
   is not proof.
5. Choose **Find monitors / check input** on each device. If there are multiple
   active monitors, select the monitor whose outer edge should connect to the peer.
   Fix any reported missing protocol, display, or permission issue before sharing.
   Configure Left/Right/Top/Bottom under **Handoff edge**. Adjust **Fine tune alignment**
   if needed and choose **Save handoff edge**. Then choose **Start sharing** on the receiving
   device and **Connect to device** on the initiating device. Connecting also
   allows sharing locally.
6. Under **Mouse & keyboard transfer**, choose **This PC → Other PC**, the reverse,
   or **Both directions** (the UI uses the actual device names). Set this while
   connected: the choice is saved for this pair and synced to the other PC for
   future connections. Return to local control before changing it. Either PC can
   reclaim its own input with **Take control on this device**, regardless of mode.
7. Push outward through the configured edge by 192 motion units within 1.5 seconds until the handoff indicator fills. Moving inward reduces the accumulated push.
   Mouse and keyboard input then go to the other device. Both devices can be the
   sender; the header shows which device currently controls the other. The
   receiving device can press **Take control on this device** to return control
   locally; crossing back also returns control. Local capture is disabled while
   receiving. The indicator animates inside both Ravel windows when control moves.

The connection panel shows one step title at a time: **Find device**, **Enter
PIN**, **Check fingerprint**, then **Ready to connect**. Paired devices appear
in green. Selecting one skips PIN and fingerprint approval; choose **Connect to
device** if it is not connected. With exactly one paired device saved, Ravel
also tries to reconnect automatically on startup. A PIN is only needed for
first pairing or after unpairing.

Both devices must run this development build (protocol version 8). Older released builds cannot connect to it. The connection is
OS-neutral: Linux↔Linux, Windows↔Windows, macOS↔macOS and mixed-OS pairs use the same pairing
and TLS session, subject to the local backend working on each endpoint. See the
[compatibility plan](compatibility.md) for desktop coverage and remaining native QA.
After replacing the executable, run `ravel quit`, then `ravel` on each machine.
Closing only the GUI does not update an already running daemon.

Plain `ravel` starts the daemon and tray without a GUI. **Open Ravel** or
`ravel --gui` opens the separate GUI process or restores its existing window.
Closing it frees its memory while the daemon keeps running. The gray tray logo
means no active connections; the normal colored logo means at least one peer is
connected. The tooltip shows count/status. If tray registration fails, the daemon
continues running and `--gui` still works. Login autostart also launches the
daemon with its tray; see [background operation](background.md).

## Text clipboard (optional)

In **Devices**, enable **Sync text clipboard with …** for the trusted peer on
**both computers**. Each endpoint's setting defaults off and is saved per
certificate fingerprint. Pairing alone never enables it. Unpairing removes it.
Only active authenticated sessions whose two endpoints opted in can sync text.
Stop sharing, disconnect, disable on either side, or unpair to stop transfer.
Disabling on one side takes effect there immediately and at the other side when
its consent update arrives; bytes already in flight cannot be recalled.

The daemon reads and writes the standard copy/paste clipboard, without opening
a window. It polls every 250 ms, sends at most two changes per second, and
accepts at most two updates per second per peer. Text is limited to 16 KiB of
UTF-8 (no NUL); images, files, rich formatting and primary/middle-click selection
are excluded. Oversized text stays local. Enabling or changing the active peer
set establishes a fresh baseline instead of sending preexisting contents.
Rapid copies may be coalesced. Received text is not forwarded to other peers;
recent-content hashes suppress echoes for five seconds, so deliberately copying
the same text again within that interval may also be suppressed.

Ravel does not log or persist clipboard contents, and content never enters GUI
IPC. Only the opt-in setting does. Text travels through the existing mutually
authenticated TLS 1.3 peer session, without a relay or cloud service. There is no
additional cipher or use of the identity private key as a payload encryption key.
Device names, fingerprint hints and ports are still public mDNS metadata.

Opt-in includes passwords and other sensitive text you copy while connected.
A trusted endpoint, applications on it, and its OS clipboard manager can read
or retain the received text. Ravel requests exclusion from clipboard history
where supported (and OS cloud clipboard on Windows); OS and third-party tools
may ignore these hints. These endpoints remain the privacy boundary.

Linux uses Wayland data-control when supported, with X11/Xwayland fallback;
pure Wayland sessions without data-control cannot provide background clipboard
access. A missing desktop clipboard reports unavailability without stopping
input sharing. Windows uses its native clipboard, and macOS uses NSPasteboard
in the logged-in desktop session. Native platform coverage is tracked in
[verification](verification.md).

A positive alignment shifts the peer down along a vertical edge, or right along
a horizontal edge. Values are fractions of the edge length, so 0.25 is 25%.
Handoff position is proportional between the selected monitors' logical sizes;
subsequent motion spans the receiving device's desktop. Nonoverlapping
edge segments do not transfer. The initiating device's saved layout determines
that connection, and the receiver saves the reciprocal layout. Changes apply on
reconnection. Mixed scales, rotation, and physical pointer speed require native
calibration; they have not been certified. The OS continues to handle movement
between local monitors. Ravel captures only the selected monitor's handoff edge;
the selected monitor must be at the outer edge in the chosen direction. A monitor
change takes effect on the next connection.

## Testing changes without a release

A tag is not needed. On a machine with Rust and the build prerequisites installed:

```sh
cargo test single_peer --locked
cargo build --locked
# Stop the installed background copy before running the new binary.
target/debug/ravel --kill-all
RAVEL_DEBUG=1 target/debug/ravel --foreground
```

On Windows PowerShell:

```powershell
cargo test single_peer --locked
cargo build --locked
.\target\debug\ravel.exe --kill-all
$env:RAVEL_DEBUG = '1'
.\target\debug\ravel.exe --foreground
```

Use the same development build on both PCs. Reuse the normal state directory to
keep pairing and layouts. `--foreground` prevents spawning a detached copy and
reports a running-instance conflict instead of silently reopening an old build.
With `RAVEL_DEBUG=1`, the window stays visible on automatic connection. Console
logs show backend selection, armed edges, connected peers, handoff progress,
and Sending/Receiving state; they do not log typed keys or PINs. The Settings tab identifies the app and protocol versions.

Without a Rust setup on Windows, open GitHub Actions → **development-builds** →
**Run workflow**, choose the desired branch, and download `ravel-dev-Windows`
and `ravel-dev-Linux` from the completed run. Extract and run `ravel.exe` or
`ravel` with `--foreground`. These are debug binaries; the workflow creates no
tag and publishes no release. On subsequent edits, repeat this workflow or
`cargo build`; an incremental local debug build avoids release optimization.

For a physical check, connect the two PCs and verify logs show an armed edge,
then push through it: progress must reach 100%, the sender must show its peer as
controlled, the receiver must name the input host, and the receiving cursor
must actually move. Cross back, test the reverse direction in **Both directions**,
then test each one-way choice and restart both apps to check it persists.
The fast `single_peer` regression checks the real hub handshake and motion
frames using test input adapters; it does not certify physical capture/injection.

### Collecting a two-PC connection trace

Run the same protocol-8 development build on both PCs and stop any installed
background copy first. Each PC writes its own console log; no clock sync or
manual timestamp matching is needed for RTT because the initiator measures a
Ping/Pong round trip. Logs contain transport timings and counters, not input or
clipboard contents.

Linux/macOS shell on PC A (change `pc-a` to `pc-b` on PC B):

```sh
RAVEL_DEBUG=1 target/debug/ravel --foreground 2>&1 | tee "$HOME/ravel-pc-a.log"
```

Windows PowerShell on PC A (change `pc-a` to `pc-b` on PC B):

```powershell
$env:RAVEL_DEBUG = '1'
.\target\debug\ravel.exe --foreground 2>&1 | Tee-Object -FilePath "$env:TEMP\ravel-pc-a.log"
```

Connect the peers, use the pointer normally for about a minute, then reproduce
the cuts/lag and note the approximate moment. Stop Ravel on both PCs and compare
the log lines for that interval. `rtt_ms` points to network delay/jitter;
persistently nonzero `tx_queue` or high `write_max_ms` points to outbound
transport backlog; high `inject_max_ms` points to the receiving OS input backend.
Only the connection initiator reports RTT; the other log reports the responder
role and its local write/injection measurements. Share both files together with
the OS, Wi-Fi band, and whether either PC was on Ethernet.

## Fullscreen applications

On Windows and native X11, a focused fullscreen app blocks edge capture. If one
becomes focused during sharing, Ravel stops the connection and releases held
input. Incoming mouse movement is also refused while fullscreen is focused.
Reconnect after leaving fullscreen. Windows detects a foreground window covering
its monitor (including borderless games); X11 uses the window manager's
`_NET_WM_STATE_FULLSCREEN` flag. Games that do not expose fullscreen this way
still require manual disconnect. Wayland and macOS fullscreen detection is not
implemented; disconnect sharing before gaming on those platforms.

## Stop and revoke

**Stop sharing** disables incoming control, sends Stop to the connected peer,
closes sessions, cancels PINs, releases held keys/buttons, and pauses automatic
reconnect. The button then becomes **Start sharing**, which re-enables control
and resumes connection attempts to the selected device. The **Kill switch**
button sends Stop and closes the GUI; closing the window alone leaves the daemon
running. Ctrl+Alt+Shift+Esc stops while sending; Windows and native X11
and macOS also poll the chord while receiving. Local `ravel --stop` is an independent path
that the worker checks every 100 ms. `ravel --kill-all` stops sharing on the
connected peer and exits the daemon. Use the same `--state-dir` if one was supplied.
Do not kill the process to stop normal sharing: OS-level abrupt termination cannot
guarantee release delivery.

Wayland does not permit an arbitrary app to monitor all local keys. Configure a
compositor binding to `ravel --stop` so the receiving user has an immediate stop
hotkey even when Ravel is unfocused. For Hyprland, using the installed absolute
binary path:

```ini
bind = CTRL ALT SHIFT, Escape, exec, /absolute/path/to/ravel --stop
```

For Sway:

```text
bindsym Ctrl+Mod1+Shift+Escape exec /absolute/path/to/ravel --stop
```

The in-capture chord remains available when shortcut inhibition is active. Verify
both local stop paths before sharing passwords or using an unattended receiver.

**Unpair selected device** under **Settings → Startup, tray & updates** removes the
selected certificate fingerprint and stops all
sharing. Revoking on one side prevents reconnection. Re-pair explicitly with a
new PIN and approvals on both devices if needed. A different fingerprint never
inherits trust from a matching name or address.

## Backend setup and limits

| Session | Implemented path | Setup and boundary |
| --- | --- | --- |
| Hyprland / Sway-class Wayland | layer-shell capture; wlroots virtual keyboard/pointer | Needs layer-shell v3+, relative-pointer, pointer-constraints, xdg-output, shortcuts-inhibit, virtual-keyboard, virtual-pointer, seat v7+, local XKB keymap. Native constructor tested on Hyprland 0.56.2. Full physical input/handoff not yet certified. |
| Native X11 | X11 grabs; XTest injection; RandR geometry | Requires XTest and RandR 1.5 and a usable DISPLAY/Xauthority. Multi-monitor handoff requires native testing; isolated Xvfb covers one monitor. Xwayland is deliberately rejected. |
| Windows | Raw Input motion; low-level button/keyboard hooks; SendInput | Multi-monitor handoff requires native Windows validation. Standard desktop only; elevated apps and UAC/secure desktops are unsupported. Windows key repeat currently uses a fixed 500 ms delay/32 ms interval. |
| GNOME/KDE Plasma Wayland | InputCapture portal edge barriers and libei capture; RemoteDesktop portal and EIS injection | Requires InputCapture keyboard/pointer capabilities and RemoteDesktop v2 with ConnectToEIS. The compositor asks for separate capture and injection permissions; denial is shown by **Check input backend**. Native GNOME and Plasma QA is pending. A portal barrier becomes active only when the compositor detects crossing. |
| macOS | Core Graphics event tap and event posting | Requires Accessibility, Input Monitoring, and Input Control permissions. The constructor reports denied permissions; after granting them, relaunch Ravel. Native CI build and tests passed; signing and physical input QA are pending. |

No root/input group access is required by the chosen Linux backends. Wayland
protocol and portal availability is controlled by the compositor. A missing or refused
backend is an error, not a supported zero-event backend. The GUI stays usable for
pairing and diagnostics even when a backend is unavailable.

## Discovery, reconnect and firewall

mDNS/DNS-SD uses UDP 5353 multicast (`_ravel._tcp.local.`). It announces a public
fingerprint hint, name and service port. The library checks local addresses every
two seconds and reannounces changes; the browser verifies known services every
15 seconds. Graceful shutdown withdraws the advertised service. Network loss also
closes a control session after four seconds without inbound frames, releasing held
input. Explicit connections retry every three seconds while sharing stays allowed,
using newly discovered addresses for the selected fingerprint. Stop cancels this.

Allow TCP 4243 (or the configured port) and UDP 5353 on the **private LAN profile /
interface only** in the existing firewall. Ravel never changes firewall rules or
opens router ports. Manual host:port entry works when multicast is blocked, but a
literal IP cannot discover its replacement if multicast remains unavailable.
IPv4 private/link-local source and local endpoint checks reject public-interface
connections. IPv6, loopback in normal operation, public Internet, CGNAT addressing
and routed/cloud relays are outside this build's supported network scope.

mDNS can be blocked by Wi-Fi client isolation, VPN routing or multicast filtering.
The GUI reports discovery errors and retains manual entry. A spoofed announcement
can cause a failed connection, but it cannot authorize input.

## State and identity

Default state is the per-user data-local directory resolved by `directories`:
Linux normally `$XDG_DATA_HOME/ravel` or `~/.local/share/ravel`; Windows normally
`%LOCALAPPDATA%\Ravel\Ravel\data`. `--state-dir PATH` selects an explicit directory.
The directory contains `identity.json`, `peers.json`, `instance.lock` and transient
`stop.request`. One process owns the directory at a time, using an OS file lock
acquired before loading identity or trust state. A second instance is refused.
Closing or crashing releases the lock automatically; the empty lock file remains
and must not be deleted while the application is running.
Linux enforces directory 0700 and files 0600; overly public files are refused.
The private identity key is additionally protected with current-user DPAPI on
Windows. Use separate state directories only when separate device identities are intended.

The PIN is single-use, lives only in memory, and expires five minutes after the
receiver generates it. All admitted exchanges count toward a global five-attempt
limit, including abandoned exchanges. Backoff is 1/2/4/8/16 seconds, with one PIN
exchange admitted at a time. A local user may explicitly issue a fresh offer.
Expiry, cancellation or replacement invalidates a pending authorization. Restart
closes the offer. Losing/corrupting identity state is an error; deleting it manually
creates a new identity that must be paired again. Keep backups private.

The PIN runs audited-library CPace bound to both identities and the TLS session;
it is never an encryption key or a substitute for fingerprint comparison. Read
[the protocol/threat model](protocol.md) and [release evidence](verification.md).


## Settings and command line maintenance

**Settings** saves local push strength (8–512 motion units) and push timeout
(250–5000 ms). The defaults are 192 units and 1500 ms. Lower strength makes
crossing easier; inward motion reduces accumulated progress. Changes apply to
the next edge attempt, without re-pairing. Each PC uses its own settings.

```sh
ravel version
ravel status
ravel stop                 # Pause sharing, keep the app running.
ravel quit                 # Stop sharing and exit.
ravel autostart enable     # Also supports disable and status.
ravel uninstall            # --uninstall is an alias.
```

Uninstall disables startup, shuts down sharing, and removes the installed command,
launcher and icon (Windows: installed executable, shortcut and user PATH entry).
It keeps pairing and settings. Linux development symlinks are unlinked without
deleting their target build. Custom Linux install directories require the same
`RAVEL_INSTALL_DIR` used when installing. Uninstall currently supports Linux and
Windows; it does not recursively remove arbitrary directories.

For Linux → Windows failures, run `RAVEL_DEBUG=1 ravel --foreground` after
`ravel quit`. Push once, then inspect the `[ravel]` lines: armed edge → native
edge entered → progress → Sending. No edge event points to native capture;
a rejected edge points to monitor/layout/direction; a timeout points to strength
or timing. Reaching Sending without remote motion needs Windows-side logs too.
