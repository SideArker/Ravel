# Running Ravel in the background

Run `ravel` to start the background daemon if needed and open the GUI. The daemon
owns the network listener, LAN discovery, pairing state, and active sharing
sessions. The GUI is a separate process that connects to the daemon over an
authenticated loopback connection.

Closing the GUI window exits the GUI process and releases its memory. The daemon
continues running and keeps trusted devices connected. Run `ravel` again when
you want to pair or change settings; if its window is already open, Ravel brings
that window forward. `ravel --status` reports whether the daemon is running.
Release checks and self-updates run when the GUI opens and hourly while it stays
open.

Run `ravel --daemon` to start the headless service directly, for example from a
service manager. `ravel --foreground` remains available for development and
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

Autostart launches the headless daemon, not the GUI. On Linux this installs a
`ravel.service` user unit under `graphical-session.target`. On Windows it creates
a shortcut in the user's Startup folder with `--daemon`. On macOS it creates a
LaunchAgent with `--daemon`.

The Linux service starts after the graphical session is available so the input
backend can access the desktop. Inspect it with `systemctl --user status
ravel.service` and `journalctl --user -u ravel.service -b`.
