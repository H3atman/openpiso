# ADR-0086: Owner-initiated Admin App Update from public signed GitHub releases

- Status: Accepted; Egress and Install amended 2026-12-22 (download ahead of
  the Owner); source-privacy decision superseded by [ADR-0087](0087-source-available-license.md);
  manual-only Client superseded by [ADR-0095](0095-client-update-from-the-server-pc.md)
- Date: 2026-10-13
- Deciders: shop owner (product)
- Relates to: [ADR-0083](0083-install-telemetry.md) (the other sanctioned
  outbound call), [ADR-0085](0085-migration-version-guard.md) (why rollback is
  schema-bounded), [ADR-0054](0054-backup-and-restore.md) (Pre-Migration
  Backups), [ADR-0024](0024-web-admin-sole-owner-surface.md),
  [ADR-0045](0045-offline-shutdown-countdown.md).

## Context

Admin installs are updated by hand-copying an NSIS installer. There is no CI,
no release host, and no updater. The source repository was initially private;
a separate public feed avoids shipping repository tokens to installed Admins.
Source publication is now governed by ADR-0087.

## Decision

- **Updater:** `tauri-plugin-updater`, Admin only. Clients keep their manual
  path. Stable releases only; no release channel.
- **Host (amended 2026-10-14):** CI publishes Releases in the **public source**
  repository (`H3atman/openpiso`), using the built-in `GITHUB_TOKEN` with
  job-scoped Contents write permission: the Admin NSIS installer,
  its minisign `.sig`, a per-release Tauri `latest.json`, and a `release.json`
  carrying `version`, `schema_version`, `notes`, and `pub_date`. Source is
  published under PolyForm Shield 1.0.0 (ADR-0087). The same release also
  includes the Client NSIS installer with its Guard service, for manual
  installation only (`perMachine`, UAC required). Client is never included
  in `latest.json` and has no updater. (Since ADR-0095 the Client installer
  also carries its minisign `.sig`, and a release that changed nothing in the
  Client republishes the previous release's installer under its own, older
  version name.)
- **Signing:** the Admin updater installer is minisign-signed; the public key ships in the
  Admin config. The private key lives in GitHub secrets with an offline backup.
  Losing it strands every installed Admin.
- **Egress (amended 2026-12-22):** the second sanctioned outbound call. Admin
  anonymously lists public releases on startup and every 6 hours, and on
  demand. An automatic check that finds a newer release also downloads and
  verifies it straight away (never a Compatible Rollback); a failed automatic
  check or download is retried after 15 minutes instead of 6 hours. Owners can
  turn automatic checks, and with them these downloads, off in the update
  panel; the default is on. Nothing about the shop is sent. Reason: a shop's
  internet is unreliable, and an update already on the Server PC can be
  installed, and carries the Client to every PC (ADR-0095), while it is down.
- **Compatible Rollback:** only older stable releases whose `schema_version`
  equals the database's are offered. Crossing a schema boundary backwards
  stays a Pre-Migration Backup restore (ADR-0085). The new feed starts at the
  bridge release; versions published only in the legacy repository are no
  longer offered, even when their Schema Version matches.
- **Gates:** an App Update that raises the Schema Version requires an explicit
  "no rollback below this version" acknowledgement. A Compatible Rollback
  requires typing the target version. Running sessions produce a warning
  with the PC count, not a block.
- **Surface:** owner-authenticated web-admin routes on `:8080` only, never on
  `:3210`. Rust checks, verifies, gates, and installs; the browser shows
  state and sends intents.
- **Install (amended 2026-11-20, 2026-12-22):** NSIS `passive` in the
  existing `currentUser` mode (no UAC, and the HKCU autostart stays valid).
  Download and signature verification happen first while the Admin keeps
  serving; the verified installer then waits. The download no longer waits
  for the Owner, the restart still does: a download the Owner did not ask for
  becomes restartable only after the Owner passes Install, with its Schema
  Version acknowledgement, for that version, which reuses the download
  instead of fetching it again. The installer handoff, which closes and
  relaunches the Admin, happens only when the Owner explicitly chooses
  restart. The kiosk window is hidden first. A restart marker, written at
  handoff, lets the next start report success or failure. Reason: the handoff
  kills the server mid-request, so it cannot share a request with the
  download, and the Owner should pick the moment.
- **Restart impact:** Clients lose the server briefly and return to the
  Fullscreen Lock under the existing Offline Shutdown Countdown. Time is
  server-authoritative and preserved. The restart starts only on the Owner's
  explicit restart action, never on download. A planned-restart notice is
  deferred.
- **Release notes:** drafted locally by `bun run version:*` (AI draft with a
  conventional-commit fallback), reviewed by the maintainer, committed to
  `docs/releases/vX.Y.Z.md`, and used by CI as the release body. CI adds a
  database-change warning when the Schema Version rose.

## Considered Options

- Publish source: originally deferred; superseded by ADR-0087.
- Embed a read-only token: rejected (secret on the client).
- Unrestricted downgrade or auto-restore of backups: rejected (loses money
  records written since the update).
- Block installs while sessions run: rejected; a short lock is acceptable
  because time is preserved.
- AI notes generated in CI: rejected (needs an API key secret, and publishes
  unreviewed text).

## Consequences

- Shops without internet never see updates; sideloading the NSIS installer
  stays supported.
- The automatically downloaded update is held in memory, never on disk, so an
  Admin restart before installing means it is downloaded again at the next
  check. It stays offered while later checks fail.
- Every release must record its Schema Version, so CI derives it from the
  migration table.
- The signing key stays unchanged. A feed change requires a bridge: installs
  ≤0.12.0 hardcode `H3atman/openpiso-releases` and validate its asset URL prefix.
  Publish the first source-repo release to both repositories, regenerating the
  legacy `latest.json` with immutable legacy-repo download URLs. That signed
  installer switches the Admin to the source feed. After verifying a 0.12.0
  Admin can update, remove the optional mirror step and its PAT secret, then
  archive (never delete) the legacy repository so old downloads still work.
  See [Bridge release](../releasing.md#bridge-release-v0121).
