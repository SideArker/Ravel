# Running Ravel in the background

Run `ravel` to start the background daemon and its system tray icon without
opening a window. The daemon owns the tray, network listener, LAN discovery,
pairing state, clipboard access, and active sharing sessions. The GUI is a separate
process that connects to the daemon over an authenticated loopback connection.

Closing the GUI window exits the GUI process and releases its memory. The daemon
continues running and keeps trusted devices connected. Choose **Open Ravel** in
the tray or run `ravel --gui` to pair or change settings. An existing GUI window
is brought forward; `--gui` starts the daemon first if necessary. `ravel --status`
reports whether the daemon is running.
Release checks and self-updates run when the GUI opens and hourly while it stays
open.

The tray is gray with no active connections and uses the normal colored logo
when at least one peer is connected. Its tooltip reports connection count or
stopped sharing. The menu offers **Open Ravel**, **Start/Stop sharing**, **Hide
tray icon**, and **Quit Ravel**. Quit terminates the daemon and its GUI clients.
A missing tray host or failed tray registration leaves the daemon running;
`ravel --gui` remains available. After hiding the tray, use `--gui` and **Show
daemon tray icon** in Settings to restore it.

Run `ravel --daemon` to start the service with the same tray directly, for example
from a service manager. `ravel --foreground` remains available for development and
runs the worker and GUI together in one foreground process.

The GUI's **Stop sharing** button stops active control while leaving the daemon
available. Its **Kill switch** button also closes that GUI window. Use
`ravel --stop` to stop sharing without opening the GUI, or `ravel --kill-all` to
stop sharing and terminate the daemon. If a custom `--state-dir` was used, use
it with these commands too.

## Start the daemon on login

Use **Settings → Startup, tray & updates → Enable autostart**, or:

```sh
ravel autostart enable
ravel autostart status
ravel autostart disable
```

Autostart launches the windowless daemon with its tray icon. On Linux this installs a
`ravel.service` user unit under `graphical-session.target`. On Windows it creates
a shortcut in the user's Startup folder with `--daemon`. On macOS it creates a
LaunchAgent with `--daemon`.

The Linux service starts after the graphical session is available so the input
backend, tray, and clipboard can access the desktop session. Enabling autostart
imports available display, Xauthority, runtime-directory and session D-Bus
variables into the user service manager. Inspect it with `systemctl --user status
ravel.service` and `journalctl --user -u ravel.service -b`.
