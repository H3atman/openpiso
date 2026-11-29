# ADR-0093: Screen Monitoring built into the Client

- Status: Accepted
- Date: 2026-11-30
- Deciders: shop owner (product)
- Relates to: [ADR-0024](0024-web-admin-sole-owner-surface.md),
  [ADR-0074](0074-owner-session-hardening.md),
  [ADR-0075](0075-web-admin-remote-control.md), and
  [ADR-0090](0090-client-adoption-and-server-discovery.md)

## Context

The owner wants to glance at what every PC is showing, from the Web Admin, on
the LAN only. ADR-0075 already accepts a way to see one PC's screen (Remote
Control through TightVNC), but it is unbuilt, depends on a third-party install
on every PC, allows one session shop-wide, and exists to take control. Watching
a whole shop at once is a different job. Shops in the field run 50 or more PCs,
well past the 4 to 20 that earlier ADRs sized against.

## Decision

**Screen Monitoring** is a separate, view-only feature. The Client captures its
own screen; no TightVNC, no input path. ADR-0075 stands unchanged as the design
for control.

### Authority and privacy

- A shop-wide switch in Settings, **off by default**. While off, the Screens
  page is hidden and no Client captures.
- Silent: no indicator on the PC and no customer notice from OpenPiso, matching
  ADR-0075. The owner guide suggests shops post their own notice.
- On demand and ephemeral: a Client captures only while an owner is watching
  that PC. **Screen Frames** live in Admin memory only, newest per PC, never in
  SQLite or on disk. There is no history.
- Any PC whose Client is online is watchable, whatever its session state.
- An ordinary Owner Session is enough; there is no PIN step-up, because the
  feature grants no input. Frame traffic is not human input (ADR-0074), so
  watching ends when the Owner Session idles out.
- No Audit Log entry: there is one Owner and no staff accounts.
- **Frames are not evidence.** Client identity is a spoofable MAC hint, so a
  customer could forge their own PC's frames. This is accepted; fixing it needs
  device authentication, which is out of scope.

### Picture

Motion JPEG, primary display only, in two tiers:

- **Grid**: about 2 fps, about 480 px wide.
- **Enlarged**: the one PC the owner opened, about 10 fps, about 1280 px wide.

The Client captures with Windows Desktop Duplication inside the Client process
and encodes JPEG itself.

### Transport

- **Browser to Admin**: the Screens page opens one WebSocket on `:8080` that
  carries every PC's frames tagged by PC id. The page reports which tiles are on
  screen and which PC is enlarged. "The owner is watching" means this socket is
  open; closing, navigating away, hiding the tab, or Owner Session end stops it.
- **Client to Admin**: the existing per-PC event stream tells a Client to start.
  The Client then opens a WebSocket to `:3210`, sends frames up, and receives
  the wanted tier or stop down the same socket. It closes the socket on stop and
  stops capturing if the socket drops. The Client still opens no listener.
- Only tiles visible on the page are fed. Each PC captures once, at the highest
  tier any viewer wants; the Admin fans frames out to any number of viewers.
- A slow viewer gets the newest frame per PC; older frames are dropped.
- The Admin discards frames it did not ask for, frames over about 512 KB, and
  frames faster than the requested rate.

### UI

A dedicated **Screens** page: a grid with one tile per visible PC, two per row
on a phone; selecting a tile enlarges it. A tile with no picture says why:
Offline, Client needs update, or No picture.

## Unverified

Rates, sizes, and the 512 KB cap are estimates. Exclusive-fullscreen games and
copy-protected video may capture as black. The first build is a thin end-to-end
slice on a real PC; measurements that disprove these numbers amend this ADR.

## Rejected alternatives

- **TightVNC view-only for the grid** (ADR-0075's path): one connection and one
  third-party service per PC, and ADR-0075 allows a single session shop-wide.
- **H.264 video**: competes with the customer's game for CPU or GPU on low-end
  PCs and adds a codec and stream packaging, for a picture nobody needs sharper.
- **Windows Graphics Capture**: draws a visible border on Windows 10, which
  breaks the silent decision.
- **Capture from the Client Guard**: a SYSTEM service cannot see the customer's
  desktop.
- **One image stream per PC to the browser**: browsers cap connections per host
  far below 50.
- **Frame per HTTP POST from the Client**: workable, but the owner chose a
  socket for shops of 50 or more PCs.
- **Always-on capture or stored history**: creates a store of customer screens
  to protect, for no stated need.
