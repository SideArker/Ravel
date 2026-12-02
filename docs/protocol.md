# Protocol and threat model (version 8)

Ravel is an IPv4 LAN application for paired devices. Discovery is an untrusted hint.
Names and addresses never authorize input. No backend, UDP input, plaintext
fallback, file transfer or remote shell exists. Clipboard text is a separate opt-in.

## Identity and transport

Each installation owns one persistent ECDSA P-256 self-signed TLS certificate and
private key. The stable identity is SHA-256 of the exact certificate DER; renewal
is an identity change. Linux files are private to the user (directory 0700, files
0600); Windows private identity material uses current-user DPAPI. Trust, layout and clipboard opt-in
are stored per fingerprint. Revocation removes trust and stops the active session.
Corrupt identity files cause an error, never silent identity rotation.

Every socket starts with rustls TLS 1.3, mutual certificates, signature validation,
no 0-RTT and no session resumption. During first pairing certificates are not yet
trusted: TLS is confidential but peer authorization is pending. Application state
permits only a versioned hello and CPace, never input or clipboard, in this state. For ordinary
connections both sides require a stored fingerprint before entering the session.
The initiating side additionally pins its selected fingerprint when available.

## Pairing

The receiver opens a five-minute offer with a random eight-digit PIN. PINs exist
only in memory. Global offer budget: five admitted exchanges (including abandoned
exchanges), exponential admission delay 1,2,4,8,16 seconds, at most one pairing
exchange in progress. The budget is global rather than per spoofable LAN IP.

Use pinned 1Password CPace with its built-in mutual key confirmation. Channel
identities are the client/server certificate SHA-256 digests. Extra context is
`ravel-pair-v1` and the 32-byte TLS exporter labeled `EXPORTER-Ravel-pair-v1`.
This binds the PAKE to the certificate holders and the particular TLS session,
preventing a TLS-terminating relay from transplanting a successful PIN exchange.
No PIN or derived password verifier crosses the network. A fresh random session
ID is included using the CPace library's SessionAD encoding. No bespoke cipher,
PAKE math or key-confirmation algorithm is implemented in Ravel.

After both CPace tags verify, the offer is consumed. Each user must explicitly
compare the full displayed peer fingerprint against the other machine's local
fingerprint and approve. Approval must occur before the original deadline.
Cancellation, expiry, wrong PIN, concurrent reuse, changed offer, or failure to
persist trust cannot authorize control. Pairing ends the socket; control requires
a new mutually trusted TLS session. Partial approvals may leave one-sided trust;
re-pair explicitly on both devices. Revoked identities cannot reconnect without a
new PIN and explicit approval. A changed fingerprint is a different device; it
must never inherit trust by name or address.

CPace's implementation audit is not a review of this application composition.
An independent composition/state-machine review is a release gate.

## Frames and control

TLS contains a big-endian u32 byte length and JSON enum. Ordinary control frames
remain limited to 4096 encoded bytes. `ClipboardText(String)` accepts at most
16,384 UTF-8 bytes, without NUL. The absolute encoded frame cap is 98,432 bytes
(6 × 16,384 + 128), allowing JSON escape expansion. The absolute length is checked
before allocation; decoded clipboard length and the smaller control-frame cap
are checked before delivery. Malformed or oversized messages fail the connection. Protocol version must match exactly; no
downgrade. Hello names: at most 64 printable characters. Finite pointer coordinates
and scroll deltas are bounded; scancodes, buttons, states, and modifier masks are
allowlisted. Unknown enums/fields and invalid transitions fail the connection.
Multiple trusted sessions can be connected; only one has input ownership. Both sides send the selected handoff
monitor and full desktop geometry before arming capture. Motion coordinates use
the full desktop; only the selected monitor's outer edge transfers control.
Each input stream needs an Enter before Input and Leave before
another Enter. Receiving disables capture to prevent echo. All keys, modifiers
and mouse buttons are released on leave, error, stop, timeout and normal exit.
An outward 48-unit push at the edge is required before Enter. A receiving device
can send ReturnControl over the authenticated session; the sender responds with
Leave and releases capture. The receiver releases held input on Leave. A return
request after Leave is harmless. Conflicting ownership still fails the session.
Older peers are excluded
by the version check and discovery filter, so both devices must update together.

Heartbeats use one-second `Ping`/`Pong` probes; the connection initiator measures
round-trip time with a sequence ID, so the two device clocks do not need to agree.
Inbound inactivity timeout is 4 seconds. Read/write and
handshake operations have deadlines. The complete display exchange (write and
read) has a five-second deadline and is interruptible by stop before capture is
armed. Trust and stop state are checked again after that exchange. Input queues are bounded; congestion closes
the session rather than dropping key-up events. Ctrl+Alt+Shift+Esc stops sharing
while capture is active; the GUI always has a stop/disconnect button. Input and
secret payloads are never logged. The OS can still revoke grabs/permissions or
terminate the process; abrupt process death cannot guarantee cleanup.

## Clipboard v1

Version 7 adds `ClipboardEnabled(bool)` and `ClipboardText(String)`. Both endpoints
must update; exact version matching and discovery filtering reject version 6.
TLS 1.3 already encrypts and authenticates payloads; the identity private key
proves certificate possession, not a separate clipboard cipher.

Clipboard is disabled by default per trusted fingerprint. Each active session
starts without remote consent and advertises local opt-in. Only mutual opt-in
allows sending or accepting clipboard text. Revocation, disable, stop and session
removal invalidate pending work. A session ID and local policy revision prevent
queued changes from reaching a replacement connection. Outbound authorization
is checked again immediately before writing. Already transmitted bytes cannot
be recalled when consent changes.

One daemon worker owns native clipboard access; no content travels through
loopback GUI IPC. Polling is every 250 ms; outbound changes are limited to two
per second, inbound updates to two per second per peer. Bounded queues discard
excess clipboard changes. Every eligible-peer-set change establishes a fresh
baseline; old clipboard content is not sent on enable/reconnect. SHA-256 hashes
of at most 32 recent values, held only in memory for five seconds, suppress echoes;
there is no clipboard history. Received values are not relayed to other peers.
No clipboard contents are logged or stored in Ravel's state files.

Only plain text on the regular clipboard is handled: no images, files, rich
formatting, primary selection or history sync. A trusted endpoint and local apps
can read copied secrets. Native history/cloud exclusion hints are best-effort;
OS clipboard managers can retain content. Local malware, endpoint compromise,
and account access remain outside transport protection. Ravel uses direct LAN
sessions without cloud or relay; mDNS still exposes discovery metadata.

## Network changes and abuse

mDNS/DNS-SD `_ravel._tcp.local.` advertises version, untrusted name, fingerprint
hint and current port. Refresh interfaces every two seconds, auto-update addresses,
and remove vanished services. Only private/link-local IPv4 peers/endpoints are
accepted; loopback is reserved for tests. Public Internet/IPv6 are not supported.
No UPnP or firewall changes are performed. Manual host:port resolves dynamically
and is subject to the same LAN restrictions and authentication gates.

## Opt-in connection diagnostics

With `RAVEL_DEBUG=1`, each peer logs one diagnostic summary per second: measured
round-trip time, outbound queue occupancy, maximum socket-write time, received
input count and maximum local input-injection time. These summaries contain no
input values, clipboard text, PINs or secrets. Redirect each machine's console
output to its own file when collecting a two-device trace.

An attacker can spoof discovery, flood sockets or consume a pairing offer's limited
guesses (denial of service), but cannot trigger injection without trust and an
active authenticated session. Bound concurrent handshakes and UI/event queues.
A compromised paired device can inject input intentionally; revoke it immediately.
Local malware and users with access to the account are outside the protection
boundary. OS elevation/secure desktops are unsupported.

## Source-controlled repeat on wlroots Wayland

The wlroots virtual keyboard uses the receiver's keymap with key repeat disabled.
Keys remain held until their physical release, including modifiers and shortcuts.
An additional key-down for an already held, repeatable key requests exactly one
repeat (a release/press pair). Network delay alone cannot request a repeat.
Windows, macOS and X11 capture supply native repeats; layer-shell and portal
capture synthesize them at the source after 500 ms, then every 32 ms. Queued
physical releases are processed before repeat timers, and timers skip missed
intervals rather than emitting catch-up bursts. Disarming or releasing capture
cancels its repeat timer.

Protocol 6 introduced source-controlled repeat: an older Wayland sender does not
send the repeat presses needed by the new wlroots receiver. This change does
not disable desktop repeat for X11 or portal receivers, whose injection paths
retain their existing repeat behavior.
