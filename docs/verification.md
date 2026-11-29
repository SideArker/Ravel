# Implementation evidence and release gates

## 2026-11-29 daemon tray and opt-in text clipboard (protocol 7)

Implementation covers normal launch, the `--daemon` autostart entrypoint,
GUI open/restore through authenticated loopback IPC, daemon-owned tray menus,
connection count/gray-color status, per-fingerprint opt-in, native daemon
clipboard ownership, and bounded text messages on the existing TLS session.
Both endpoints must opt in. The GUI never receives clipboard content.

Only the Linux toolchain and desktop were available for this run. Windows and
macOS builds and execution were not performed here; their native CI and physical
acceptance gates remain open.

The handoff's autostart flags already used `--daemon` on all three platforms;
those flags are retained. Linux additionally imports available session D-Bus,
runtime-directory and Xauthority environment variables. The production session
path is a multi-peer hub; clipboard handling is integrated there, rather than
only in the older single-session loop.

| Area | Evidence gathered | Acceptance still open |
| --- | --- | --- |
| Startup, tray and GUI lifecycle | `tests/linux-tray.py` passed against both debug and release binaries on live Hyprland with temporary state. Normal launch and direct `--daemon` mapped no window and registered a gray StatusNotifier icon. Open reused one GUI; closing it kept the daemon alive. Start/stop, hide/restore through authenticated IPC, and tray quit passed. Deliberately missing session D-Bus left the daemon usable through explicit `--gui`. | Actual login/autostart execution; native Windows and macOS tray and GUI lifecycle. The user's installed daemon and autostart configuration were not changed. |
| Connection indication | The opt-in native tray test passed 0 → 2 → 0 connection states and verified actual D-Bus pixmap RGB and tooltip changes. Ordinary tests cover menu routing and status. The server derives tray state directly from worker connection events, independent of GUI clients. | The native color test uses synthetic connection state, not physical peer connections. Physical connect/disconnect while GUI is open and closed remains to check. |
| Clipboard authorization and transport | Tests cover old-config default-off, trusted-only per-peer settings, persistence/revocation, local and remote refusal, exclusion of an active trusted peer without local opt-in, payload/UTF-8/JSON-escape limits, rate limiting, echo, stale policy/session invalidation, and disconnect. A real mutually authenticated TLS socket test transfers text between two production hubs using fake clipboard/input adapters, proves no echo, and checks no marker appears in persisted state. IPC rejects clipboard-content message variants. | Physical two-computer LAN clipboard transfer, simultaneous multiple enabled peers, reconnect under real network loss, native Windows/macOS clipboard behavior. |
| Native clipboard API | The separately enabled native text test passed on this Wayland session: local observation, applying received text and echo suppression. It restored the original text clipboard. Native API review used Arboard 3.7.0 sources: Windows clipboard, macOS NSPasteboard, Wayland data-control/X11. | Native X11-only and GNOME/KDE fallback coverage; Windows/macOS desktop sessions. Pure Wayland without data-control or Xwayland is unsupported by this clipboard backend. |
| Privacy boundaries | Protocol 7 rejects old hello versions and unauthorized clipboard frames before session handling. Only bounded text uses existing TLS 1.3; no custom cipher was added. Runtime logging was inspected: clipboard messages are not formatted or logged, and Store has only a boolean setting. Native history exclusion is requested where supported, plus Windows cloud exclusion. | OS and third-party clipboard managers can retain content despite hints; endpoint compromise is outside TLS protection. No packet-capture or external security audit is claimed. |

The ordinary suite currently passes **89 tests**, with **5 opt-in tests ignored**
(LAN discovery, isolated X11, GitHub network, native clipboard, native tray).
The two new native tests were run separately and passed. Earlier verification
runs found Clippy issues, a dropped test capture channel, a missing remote-consent
transition in a test, and a restore request closing before server delivery;
these were corrected before the passing checks. An existing selected-monitor
test also assumed Enter arrived before a heartbeat; it now skips Ping, like the
neighboring session tests, while retaining its entry-coordinate assertion.
GUI restore now waits for an authenticated Show acknowledgement. No unresolved test failure is being accepted.

Linux gate results:

- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace --locked`: passed, 89 tests; 5 opt-in tests skipped.
- `cargo build --release --locked`: passed.
- `git diff --check` and `sh tests/install.sh`: passed.

The new native clipboard and tray tests were also explicitly enabled and passed;
they remain ignored in ordinary headless CI runs.

Repeat local native checks with a live graphical session and a running
StatusNotifier host (the Python check specifically requires Hyprland):

```sh
python3 tests/linux-tray.py /absolute/path/to/ravel
cargo test --locked native_tray_tracks_connection_state -- --ignored --exact tray::tests::native_tray_tracks_connection_state
RAVEL_TEST_CLIPBOARD=1 cargo test --locked native_text_clipboard_roundtrip -- --ignored --exact clipboard::tests::native_text_clipboard_roundtrip
```

The clipboard test temporarily replaces the real text clipboard and restores it;
on Wayland it requires `wl-copy` to keep the restored text available after exit.
Run it with ordinary text present, not image/file or sensitive clipboard content.
For physical acceptance on each OS, start without a window, open/close GUI from
the tray, connect/disconnect peers with and without the GUI, then enable clipboard
on both endpoints for one selected trusted pair. Copy text both ways; check
opt-out on each side, oversized text, disconnect/reconnect, no echo, and no
forwarding to an unselected peer. Finally check actual login startup.

Native event-loop design follows [tray-icon 0.26.1 platform requirements](https://docs.rs/tray-icon/0.26.1/tray_icon/):
Linux KSNI has its own worker; Windows uses a windowless winit loop; macOS uses
that loop on the main thread with accessory activation policy. Clipboard ownership
follows [Arboard's platform behavior](https://docs.rs/arboard/3.7.0/arboard/struct.Clipboard.html)
and [Wayland support requirements](https://docs.rs/crate/arboard/3.7.0).
No eframe event loop is used by the daemon.

## Historical baseline: 2026-11-29 headless daemon and on-demand GUI

Normal `ravel` startup launches a detached `--daemon` process when needed, then
starts a separate `--gui` client. The daemon owns the listener, discovery,
pairing, and active sessions. The client uses a loopback TCP endpoint whose port
and random authentication token are stored in a private state file. Closing
the client releases its UI lock and process memory without stopping the daemon;
the GUI's Stop/Kill switch sends a separate stop-sharing command. Autostart now
starts `--daemon` without opening a window.

The lifecycle regression test sends a settings command through the client,
drops the client, confirms the daemon still owns the state lock, then requests
daemon shutdown and confirms the lock is released. Current local checks:
`cargo fmt --all -- --check`, `cargo check`, `cargo build`, `cargo test` (79
passed, 3 ignored), and `git diff --check`. The Windows target is not installed
on this host, and no Windows CPU/RAM measurement or native GUI close/reopen test
was available; Windows process behavior still needs a native PC check.

## 2026-11-29 delayed key releases on Hyprland / wlroots Wayland

The wlroots receiver now installs its existing layout with per-key repeat disabled,
and injects repeat presses only when the sender sends them. Keys and modifiers
remain held until release. Layer-shell and portal senders generate repeats locally;
Windows, macOS and X11 senders already capture native repeat events. Capture release
or disarm cancels synthesized repeats. A queued physical release takes priority
over an overdue repeat, and missed intervals do not produce catch-up bursts.
Protocol 6 requires both computers to update; saved pairing state is unchanged.

The regression command `cargo test --locked receiver_keymap_cannot_repeat` failed
before the fix because the receiver map allowed repeat. It now passes for US,
Polish, German and a combined US/Polish map, checking every key's repeat flag,
symbols across groups and levels, and Shift/Caps Lock state. Paused-time capture
tests cover letters/spaces, a two-second source stall with a queued release,
intentional holds, repeat spacing, capture release, modifiers and locks. Session
tests with delayed releases cover the single-peer loop and production hub loop;
they use test input adapters rather than native keyboard injection.

Local checks: `cargo test --workspace --locked` passed 78 tests with the three
existing opt-in checks ignored; formatting, Clippy with warnings denied and the
debug build passed. `target/debug/ravel --probe-backend` successfully constructed
the layer-shell / wlroots backend on this Hyprland session (1920 x 1080); it did
not inject input. The real two-laptop Wi-Fi failure has not been replayed, and
no signal-strength or packet-delay measurements were taken. Native application
typing, hold-to-repeat and held-key gestures still need a physical pair check
with both laptops on protocol 6. X11 and GNOME/KDE portal receivers retain their
existing repeat mechanisms and are outside this receiver-specific fix.

## 2026-11-23 working checkpoint, settings and Linux session support

The user confirmed the `e49f883` development build restores physical mouse
sharing. Before further changes, its executable and matching private
`peers.json` were copied to
`~/.local/share/ravel-build-backups/working-e49f883/`, and the local tag
`checkpoint-working-handoff-e49f883` was created. No release tag was created.
Restoring the old executable also requires its matching `peers.json`: the new
local handoff settings field is intentionally rejected by the older strict reader.
Stop both copies before restoring; keep any newer configuration backup too.

The 0.5.3-dev candidate adds a Settings tab with validated, atomically saved
push strength and timeout. Defaults remain 96 units / 1500 ms, transfer modes
and protocol 5 are unchanged. Tests cover old config defaults, invalid values,
trust preservation, configured gate strength/expiry and worker command handling.
Invalid settings do not terminate the worker.

On this host, an isolated native Wayland window repeatedly stopped dispatching
compositor pings after being moved offscreen. GDB showed its main thread blocked
inside EGL `SwapBuffers`; sharing runs on a separate worker. Disabling vsync
for the native Wayland GUI restored dispatch. The repeatable native check is:

```sh
python3 tests/hyprland-ui.py /absolute/path/to/ravel
```

It uses empty temporary state, moves only its own window, keeps only ping/pong
messages, and cleans up its child. It requires Hyprland 0.57+ and a live session.
The checkpoint fails this 30-second check; the candidate answers pings throughout.
The old executable dispatched one ping/reply before stalling; the candidate
answered 20 pings in the saved check. This checks the reported offscreen stall,
not every possible UI hang.

Linux startup now uses a systemd user service instead of relying on an XDG
autostart desktop entry that this Hyprland session did not launch. The real host
previously reported `ravel.service` as not found; it now reports enabled, and
`systemd-analyze --user verify` passes. Next-login execution still needs a login
check. Startup changes run outside the UI thread.

CLI aliases cover version, status, stop, quit, startup and uninstall. The Linux
uninstall test preserves state, unrelated files and development symlink targets.
An actual uninstall is deliberately not performed on the user's installation.

Linux-physical-mouse → Windows entry remains unconfirmed: the configured edge
is Left and its layer is armed, and saved transfer mode is Both. The existing
hub regression passes with simulated capture. Debug logs now distinguish native
edge entry, rejected layout/monitor matching, push progress and timeout. Physical
capture and Windows receiver logs from the failing attempt are still needed;
no speculative native input change was made for this symptom.

Local gates passed: 72 tests (three existing opt-in checks ignored), Clippy with
warnings denied, formatting, debug build, CLI version/help/status and conflict
checks. Windows-only uninstall script syntax is checked by its native test;
real removal is not invoked by the test.


## 2026-11-23 single-peer hub regression and development testing

A deterministic single-peer regression failed on the v0.5.1 code: a peer was
reported connected after its input backend had been closed. The multi-peer hub
introduced in `4d3344d` used separate completion and Ready queues. Its biased
select handled handshake completion first and interpreted the empty peer map as
an unused backend, then installed the queued Ready peer without capture.
The hub now installs the handshake result directly from its JoinSet, before
considering cleanup. A Ready result cannot create a connection without a backend.

`cargo test single_peer --locked` checks capture survives the first connection,
edge push sends Enter then mouse motion, and capture closes on shutdown. Separate
cases enforce send-only and receive-only modes at the production hub boundary.
Store and geometry tests cover saved choices, reciprocal directions, and old
layouts defaulting to bidirectional transfer. Existing multiple-peer tests cover
live layout updates. These tests use test input adapters, not physical devices.

Development builds use protocol 5 for the saved transfer-mode field; both PCs
must use the new build. The foreground flag, opt-in stage logs, and manual
`development-builds` workflow provide a test loop without publishing a release.
See [operation](operation.md#testing-changes-without-a-release) for commands and
the physical two-PC acceptance check. Local checks passed: 67 workspace tests, Clippy with warnings denied, formatting,
a debug build, and CLI help exposing `--foreground`. The focused single-peer
regressions finish in well under a second after compilation. Native capture,
remote cursor movement, and the new visible controls still require testing on
the user's physical pair.

## 2026-11-23 v0.5.1 handoff safeguards

The outward push requirement is now 96 motion units within 1.5 seconds on all
backends. Session tests cover insufficient motion, inward motion reducing the
push, successful transfer, multiple peers, and the authenticated input stream.
The animation removal did not remove this gate.

Windows now reads relative mouse motion through Raw Input, so outward movement
continues at the last desktop pixel. The motion that first reaches the edge
is excluded from the push threshold. Geometry tests cover all four edges,
negative origins, and adjacent monitors. Stale monitor selections fall back to
an active output and are saved; invalid interior handoff edges are reported.
Tray menu actions use stable IDs across recreation and wake hidden Windows GUIs.
A removed capture edge no longer leaves newer capture events pending.

Fullscreen protection covers Windows foreground windows spanning their monitor
and native X11 windows advertising `_NET_WM_STATE_FULLSCREEN`. Capture is
blocked before activation; maintenance stops active connections, and incoming
mouse motion is refused. The isolated Xvfb lifecycle check passed fullscreen
blocking, resuming capture after fullscreen clears, and releasing held keys,
buttons, and grabs even while fullscreen is active. It uses synthetic EWMH
properties rather than a real game or window manager. Windows rectangle tests
are included in native CI; physical Windows game behavior still needs QA.

Linux checks passed: workspace tests (63 passed; three opt-in checks skipped),
the separate vendored capture regression, Clippy with warnings denied, formatting,
installer checks, and the isolated X11 lifecycle check. The opt-in LAN multicast
and GitHub update checks were not run. Release builds and native CI are tracked
in GitHub Actions for this version.

Wayland/macOS fullscreen detection and physical two-PC interoperability are not
covered by this release's checks. The exact earlier user-reported failure was
not reproduced; the fixes address concrete failure mechanisms found in code.

## Historical evidence: single-process GUI lifecycle (2026-11-15)

At that time, plain `ravel` spawned a detached process containing the GUI and network worker.
The GUI stays visible without a connection and hides after connection; tray
activation or another `ravel` launch reopens it.
On this Hyprland/Wayland host, winit's native Wayland visibility command had no
effect. Ravel now uses Xwayland for the GUI when `DISPLAY` is present, while
its input backend continues to select Wayland. In an isolated state directory,
the tray item registered on D-Bus, no Ravel window was mapped while backgrounded,
and activating the tray item remapped the window. The tray menu's **Quit**
event stopped and exited Ravel. A new isolated run confirmed plain `ravel`
returned within three seconds, the detached child became its own session leader
with stdin on `/dev/null`, its unpaired GUI was mapped, a second launch reused
that child, and `--kill-all` exited it.

Current checks: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace --locked` (49 passed, 3 environment checks ignored),
`cargo build --release --locked`, and `git diff --check` passed. The Stop path
is covered by a session test that reads the Stop frame from the peer and checks
held-input cleanup.

That implementation's manual close/hide checks were not completed. Its tray
Windows and macOS behavior, login autostart after reboot, and a live two-device
reconnection needed native checks. A run with
`DISPLAY` unset confirmed the native Wayland fallback leaves the GUI visible;
winit cannot hide and later restore that toplevel.

The device-name update stores the local name in the private state file and
restarts the mDNS advertisement. A worker test changes the name through its
command channel and checks the saved value after shutdown; the store test
checks that a renamed trusted peer keeps its handoff layout. The GUI now shows
only the active connection step and skips PIN for a selected trusted peer.
Those visual transitions still need a manual desktop check.

## 2026-11-07 compatibility implementation

The Linux Wayland selector now tries the complete wlroots capture/injection
pair, then the InputCapture and RemoteDesktop portal pair if wlroots protocols
are unavailable. The portal capture adapter discovers zones, limits barriers to
the selected monitor, handles version 1 and 2 session starts, checks granted
capabilities and rejected barriers, reports activation coordinates, and
invalidates geometry on zone changes. Capture errors and EIS disconnects now
reach the session loop, including failures before the barrier is enabled. The
EIS injector checks granted keyboard and pointer control, waits for active
devices, sends motion, keys, buttons and
scroll, and fails on device loss. Permission failures reach the GUI backend
status. This code compiles on Linux. It has not been exercised on GNOME or
Plasma, so portal behavior is a candidate pending native QA.

The macOS backend uses the upstream event tap capture with selected-monitor
geometry and event errors surfaced to the session. The new Core Graphics
injector maps evdev wire keys to virtual key codes, posts mouse and keyboard
events, and checks Accessibility and requests Input Control; capture requests
Input Monitoring when it is absent. The capture dependency and injector each
type-checked for `aarch64-apple-darwin` in isolation. A full Ravel cross-check
stopped in the `ring` build because this Linux host has no macOS SDK
(`TargetConditionals.h`). Native macOS CI later passed Clippy, tests, and a
release build. No signed app or physical input test has run. The package script
and release job are prepared for Developer ID credentials, and publishing waits
for the signed macOS artifact.

| Release gate | Evidence and remaining work |
| --- | --- |
| Platform-neutral protocol/session behavior | Existing ReturnControl, handoff, mutual TLS transport and held-input cleanup tests passed on Linux, Windows, and macOS CI. They use test input adapters, so platform APIs are not covered. |
| GNOME and Plasma portal backend | Linux compilation and CI tests only. Run permission denial, zones, layout, release, repeat and reconnect on both desktops in both sender and receiver roles. |
| macOS backend and signed app | Native macOS CI built the release binary and passed tests. Package/sign on a Mac with Developer ID credentials; run permission, key mapping, edge, repeat, sleep/wake and cleanup tests. |
| Two-machine interoperability | No physical pair was available. Test each backend in both directions, same-OS and mixed-OS pairs, and record compositor and OS versions before release. |

Checks on the final Linux tree: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace --locked` (45 passed, 3 environment checks ignored),
`cargo build --release --locked`, `git diff --check`, and `sh -n
package/macos.sh` passed. The release binary's `--probe-backend` selected the
wlroots path on Hyprland and reported one 1920×1080 logical output. That probe
did not capture or inject input. A standalone macOS-target check of the vendored
capture module and a separate type check of the injector passed; the core
evdev↔macOS key mapping round trip passed in a host-side check. A full
`aarch64-apple-darwin` Ravel check stopped in `ring` because the host lacks the
macOS SDK header `TargetConditionals.h`. A Windows GNU cross-check stopped in
`ring` because `x86_64-w64-mingw32-gcc` is absent. The
[native CI run](https://github.com/SideArker/Ravel/actions/runs/42402366789)
passed Linux, Windows, and macOS formatting, Clippy, tests, and release builds.
Its Linux job also passed the isolated Xvfb input lifecycle check. CI did not
exercise portal permissions, macOS event taps, signing, or two-machine input.

The animated handoff remains inside the Ravel window. A desktop-wide overlay
is outside this implementation. Windows elevated and secure desktops remain
excluded.

## 2026-11-07 follow-up (v0.3.0 development build)

Protocol version 3 adds authenticated ReturnControl and requires both peers to
update. Discovery now advertises and filters using the protocol constant. The
GUI labels the active controller and offers **Take control on this device** when
receiving. A 48-unit outward push guards edge transfer, with progress feedback
and a short animation inside each Ravel window. The earlier keyboard path now
has a press-and-release transport test. These are session-loop and GUI changes;
no desktop-wide overlay or new platform input backend was added.

Current ordinary tests: 44 passed, 3 ignored (LAN multicast, isolated X11, and
GitHub network). The LAN multicast opt-in test passed separately. `cargo fmt`
and Clippy passed. The isolated X11 check could not run on this host because
Xvfb and `xvfb-run` are absent; physical two-device input remains untested.

The reported Quickshell “Ravel isn't responding” notification was not reproduced
by switching from the Ravel workspace for 12 seconds while monitoring desktop
notifications. The live process had a polling GUI thread and no matching
Hyprland log entry. Its Wayland app ID is now set to `ravel` so shells can
identify the window, but this is not evidence that the warning is fixed.

See [compatibility](compatibility.md) for the GNOME/KDE portal and macOS release
gates. All results below are the earlier historical baseline and retain their
original dates and counts.

Status on 2026-10-29: **development implementation; first usable release acceptance
is incomplete.** The code and build path exist. Native Windows and two physical
laptops were not available, so input interoperability cannot be certified here.

## Coverage against the handoff

| Plan area | Implemented / evidence | Remaining acceptance evidence |
| --- | --- | --- |
| Bootstrap and commits | Rustup stable 1.99.1 installed, MSRV 1.99, Cargo lockfile, incremental scoped commits on existing main branch. | Native Windows clean-checkout build/launch. |
| Backend feasibility | Upstream lan-mouse source examined; upstream X11 capture was a stub. Own X11 backend implemented. Hyprland 0.56.2 constructor probe passed; isolated Xvfb capture/injection check passed; Windows GNU target check and Clippy passed. | Physical Windows hooks/SendInput/DPAPI, native X11 login session, physical Wayland input. Feasibility certification was deferred while implementation continued; source review/cross compilation were not treated as hardware proof. |
| Protocol and security state | Version 2 bounded JSON/TLS framing, threat model, certificate fingerprints, explicit pairing and control authorization, one-session ownership. | Independent review of the CPace/TLS identity binding and all injection paths. |
| Pairing | Five-minute eight-digit single-use PIN, global five-attempt budget and backoff, CPace mutual confirmation bound to TLS exporter and both fingerprints, two explicit GUI approvals, private persisted identity/trust, revoke. Tests use real mutual TLS sockets. | Human pairing exercise on two actual machines, native Windows DPAPI behavior. |
| Discovery/lifecycle | Actual LAN multicast resolution and graceful withdrawal passed; two-second interface checks, auto address updates, manual LAN-only resolution, fingerprint-pinned reconnect, timeouts, congestion/length checks. | Real DHCP reassignment, interface loss/return, multicast-blocked manual connection between laptops. |
| Input transport | All input follows authorized TLS; capture disabled while receiving; held keys/buttons tracked and released; stop disables reconnect. Full control-loop tests cover disconnect, stop, timeout, revocation, invalid input and injection errors; an actual mutual TLS test carries captured input and checks receiver cleanup. Xvfb tested capture, injection, stop chord and cleanup. | Both physical directions across Windows ↔ X11 and Windows ↔ Wayland; modifiers, repeat, wheels, failures and disconnect under load. |
| Geometry | Four placements, reciprocal alignment, proportional handoff mapping, full-desktop motion, nonoverlap rejection, persisted per-peer settings. Unit coverage includes negative origin, selected-monitor handoff and invalid geometry. | Native multi-monitor handoff on Windows, X11 and Wayland; mixed scale/DPI and edge calibration. |
| GUI/packaging | Arch release binary built; native Wayland window mapped and exited cleanly; isolated native X11 GUI screenshot inspected. Build/package documentation and native CI workflow added. | Native Windows GUI and packaged executable. The CI workflow has not been run remotely. |
| Documentation/history | Protocol/threat model, backend provenance, operation, firewall, stop bindings, key storage, revocation, release exclusions and packaging documented. Scoped commit history and tracked file hygiene reviewed. | Release notes must be updated after physical certification. |

## Checks performed

- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace`: 35 passed, 2 environment-specific checks ignored by
  default; those two were run separately and passed as described below.
- `cargo build --locked` and `cargo build --release --locked`: passed on Arch.
  A separate `git archive HEAD` source export also built with `cargo build
  --locked`, sharing only the compiled dependency cache; it contained no untracked
  project files or local identity state. After the lifecycle follow-up, the full
  35-test suite also passed from a fresh Git source export with the lockfile.
  The stripped Linux release executable is approximately 11.3 MiB.
- `cargo check --target x86_64-pc-windows-gnu --all-targets`: passed. Also ran
  Clippy for that target with `-D warnings`. Used the installed Clang/LLVM tools
  and a temporary extracted official Arch mingw headers sysroot for ring; the
  first attempt failed because a MinGW C compiler was not installed. This does
  not link or run a native MSVC executable.
- `ravel --probe-backend`: passed on the real Hyprland Wayland socket with one
  1920×1080 logical output; no input was injected by this check. A repeated live
  probe exposed a shared keymap-file offset bug: a normal read through a duplicated
  descriptor consumed the compositor-owned offset. Positional reads from offset
  zero fixed it; a regression test verifies offset independence and preservation,
  and consecutive live probes now pass.
- `ravel --smoke-gui --port 0 --state-dir <temporary-directory>`: exit 0. Hyprland
  reported a native Wayland Ravel window. The desktop lock screen prevented a
  useful visible Wayland screenshot. An isolated X11 launch under Xvfb exited 0;
  its screenshot was inspected and main controls/status fit the viewport.
- `cargo test input::native_tests::x11_edge_capture_injection_stop_and_cleanup --
  --ignored`: passed on dedicated Xvfb :99 (1280×720), with WAYLAND_DISPLAY unset,
  XDG_SESSION_TYPE=x11 and RAVEL_TEST_X11=1. It proves capture, synthetic key/button
  injection, stop-chord detection, release of held inputs and ungrabbing on that
  isolated server; it is not a physical X11 desktop certification.
- `cargo test discovery::native_tests::lan_discovery_resolves_and_removes_services
  -- --ignored`: passed on this LAN. The first run failed removal; source tracing
  showed that mDNS shutdown does not withdraw advertisements. Ravel now unregisters
  the service before shutting down, and the unchanged check passed.
- State-directory locking: a second owner is rejected, another directory remains
  usable, dropping the guard permits restart, and Unix tests check private mode
  and rejection of lock-file symlinks. The worker acquires its lock before loading
  identity/trust state; Windows startup failures are displayed in a native dialog
  (cross-compiled, not displayed on native Windows here). A release GUI smoke
  check in isolated X11 also verified duplicate-process refusal, clean restart
  and unchanged identity bytes.
- Session startup: a regression test first reproduced an indefinitely blocked
  display-frame write. The complete exchange now has a five-second deadline and
  stop cancellation; both stalled-write tests pass and verify backend closure.
- Session lifecycle: test-only input adapters run the real event loop and held-input
  tracking. Disconnect, stop, inactivity timeout, malformed frames, active revocation
  and injection failure release held keys/buttons and disarm capture. Leave restores
  local capture. An actual mutual TLS connection transports captured key/button
  events between two session loops and proves receiver cleanup when the sender stops.
  These tests do not simulate the platform APIs or certify physical input behavior.
- Linux CI now defines an explicit Xvfb input lifecycle step in addition to the
  ordinary suite. The same native test passes locally; remote CI has not been run.
- Pairing/injection-gate tests: correct PIN plus both approvals succeeds; wrong,
  expired, reused, throttled and closed offers fail. Unknown, changed, revoked and
  stopped identities fail ordinary authorization. An untrusted input frame cannot
  pass the hello/authorization gate. Separate tests reject exporter/fingerprint
  substitution, invalid frames, NaN/range errors, and conflicting input ownership.

## Explicit boundaries

Implemented Wayland coverage is **wlroots-compatible protocols**, not all Wayland
compositors. GNOME/KDE portal/libei support is not implemented. Missing protocols
and multiple outputs report errors. Windows elevated/secure desktops are excluded.
There is no clipboard/file transfer, cloud relay, IPv6 or installer-managed autostart.

Mixed scale pointer speed is not calibrated on real machines. Wayland receiver
emergency stop requires the documented compositor binding; a generic unfocused
global hotkey is not available to an arbitrary Wayland client. Concurrent app
instances using one state directory are refused by an OS file lock. Manual literal-IP fallback
cannot learn DHCP replacements while multicast remains blocked.

TLS configuration and real TLS tests provide encryption/authentication evidence;
no independent packet-capture confidentiality audit, external security audit,
compositor matrix certification, or two-device sustained input test was performed.
The library's CPace audit does not certify Ravel's application composition. These
are release gates, not claims of completed acceptance.
