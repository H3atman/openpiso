# ADR-0095: Client Update from the Server PC, installed by the Client Guard

- Status: Accepted; Rule and Source amended 2026-12-22 (skip rule)
- Date: 2026-11-30
- Deciders: shop owner (product)
- Supersedes: [ADR-0086](0086-admin-app-update.md)'s "Clients keep their manual
  path … has no updater", in part. The Admin App Update itself stands.
- Relates to: [ADR-0048](0048-client-guard-tamper-kill.md) (the Guard and clean
  exits), [ADR-0077](0077-client-recovery-escalation.md) (the Guard poll and its
  authority limit), [ADR-0005](0005-tamper-and-expiry-handling-diskless.md)
  (diskless), [ADR-0031](0031-client-config-persistence-and-identity.md) (no
  provisioned secret)

## Context

Updating the Client means running a `perMachine` installer under UAC on every
PC. On a **Diskless** shop it also means enabling superuser, installing, and
re-saving the image, onsite, for every release. The Owner can already update
the Admin remotely; the Client is what keeps them travelling.

A diskless PC discards disk writes at reboot, so no updater can make a new
Client persist there. What can work is re-applying the current Client on each
boot.

## Decision

- **Rule (amended 2026-12-22):** a PC's Client runs the version of the Client
  installer the Admin it serves carries, upward or downward. That is the
  Admin's own version, or an earlier one when no release since changed
  anything the Client build reads (the **skip rule**). Releases still share one
  workspace version; a carried Client newer than the Admin cannot come from a
  correct release, so the Admin names nothing. If the downward path proves
  unreliable in testing it becomes upgrade-only. Reason for the amendment: of
  the 17 releases before it, 9 changed nothing the Client build reads (by the
  check below), yet each would have reinstalled the Client on every PC.
- **Source (amended 2026-12-22):** the Admin installer carries a signed Client
  installer and serves it on `:3210`. The release workflow builds and signs it
  fresh, or, when `scripts/client-build-changed.ts` finds no change to the
  Client's build inputs since the previous release, reuses that release's
  installer and `.sig` once the signature verifies against the release key;
  it never signs a downloaded installer. Updating the Admin is the whole
  remote action; there is no second download from the internet.
- **Actor:** the **Client Guard** performs the **Client Update**. It is already
  SYSTEM, already in the image, already launches the Client, and already polls
  the Admin. It runs the ordinary NSIS installer silently, which replaces the
  Guard too, so the pair never drifts and a protocol change between them never
  forces an image re-save.
- **Authority:** the Guard poll response names the version the PC should run,
  and the Admin names it only while the PC has no session of any kind. The
  Guard never decides timing.
- **Trust:** the Guard installs only a payload whose minisign signature verifies
  against the release public key compiled into it (the Admin's existing key;
  one CI secret). The poll stays unauthenticated: it selects among genuine
  releases and cannot introduce code.
- **Update Cover:** before stopping the Client, the Guard starts a plain Win32
  full-screen topmost window in the customer's session, from a copy of its own
  binary that the installer does not replace. It covers every display including the
  taskbar, shows one fixed line, and closes when the new Fullscreen Lock is up
  or after 2 minutes.
- **Staging:** the installer, the cover copy, the attempt record and the
  "new Client is up" marker live in `update` inside the install directory. It
  inherits the install directory's ACL, so only SYSTEM and administrators can
  write there, and the Guard runs exactly the installer bytes it verified.
  Whoever can write there can already replace the Guard itself.
- **Failure:** the PC keeps its current Client, stays rentable, reports the
  failure, and tries again at the next boot or idle period. No retry loop.
  Success is the Client itself reporting the named version, never the
  installer's exit code (a silent install skips a Client file it cannot open
  and still exits 0). An attempt record holds the next attempt off for 10
  minutes; after 3 attempts at one named version in one boot the Guard stops
  until the named version changes or the PC reboots. Reaching the named
  version clears the record. The Client sends its version to the Guard as its
  own pipe message, so a Guard from before Client Update still learns the
  endpoint.
- **Always on, shop-wide:** no setting, no staging, no per-PC trigger; all idle
  PCs update together. The PC list shows each PC's Client version and marks
  those not on the carried version (the Admin's own when it carries none) and
  failed updates.
- **Diskless:** identical mechanism, repeated every boot. The image is re-sealed
  only to refresh its baseline.

## Considered options

- **Tauri updater in the Client.** Rejected: the Client runs as the standard
  kiosk user and cannot write to `%ProgramFiles%`, and its exit would be a
  Tamper Kill.
- **Swap only `openpiso-client.exe`.** Rejected: it leaves the Guard and the
  installer hooks behind, which brings the image re-save back the first time
  they change.
- **Accept the uncovered seconds during install.** Rejected by the Owner: the
  PC must never be usable between locks.
- **gpui for the cover.** Rejected: a GPU UI framework inside the most
  privileged process, for one static screen. The Guard is raw Win32 by design.
- **A provisioned per-shop secret for the poll.** Rejected: it must be baked
  into every image and changing it is onsite work again.

## Consequences

- One last manual install and image re-save is required to get the first
  release with this feature onto each PC.
- The Guard gains a signature-verification dependency (`minisign-verify`) and a
  download path. ADR-0077's rule holds: the poll gains no authority beyond
  choosing a signed release.
- Someone impersonating the Server PC on the LAN can make a PC install an older
  genuine release. Accepted: the same position already lets them power it off.
- The Update Cover can be killed through Task Manager and nothing restores it,
  because the Guard is being replaced. Exposure ends when the new Client locks.
- A coin inserted during the cover starts a session that waits out the install
  on paid time.
- On diskless, every boot costs the install time until the baseline is
  refreshed.
- A PC with no working Guard, or an Admin rolled back to a release that carries
  no Client, receives no Client Update.
- With the skip rule, a release that changes nothing in the Client updates no
  PC. The Client a PC runs can be older than the Admin, so its version alone
  no longer says which Admin release it came with.
- The skip rule trusts a short list of paths that feed no Client or Guard
  build; a wrong entry would ship a stale Client. The list errs towards
  "changed", which only costs a reinstall. Each release publishes the Client's
  `.sig`; the first release with the skip rule has none to reuse and builds
  fresh.
