# ADR-0094: Screen Monitoring built into the Client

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
- **Frames are not evidence.** Client identity is a spoofable MAC hint, and a
  bound MAC is accepted from any source address, so any device on the LAN can
  pose as any PC, receive its start signal, and send frames as it. This is
  accepted; fixing it needs device authentication, which is out of scope. The
  Admin accepts one capture socket per PC and refuses a second, which stops a
  late impostor from displacing a connected Client but not one that connects
  first.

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
  open and reports something on screen; closing, navigating away, or Owner
  Session end closes it, and hiding the tab reports nothing on screen until
  the tab is shown again.
- **Browser socket authority**: the upgrade requires a live Owner Session and
  an `Origin` equal to the Web Admin's exact origin, port included. The
  mutation-only Origin and CSRF check does not cover an upgrade, and the owner
  cookie is sent to pages on the same host at another port. Owner Session
  expiry is otherwise checked only when a request arrives, so the relay
  re-checks the session while the socket is open and closes it on expiry.
- **Client to Admin**: the wanted capture state for a PC (off, grid, or
  enlarged) rides on every per-PC event stream update and every heartbeat
  response, never as a one-off message, because the shared event queue drops
  messages silently for a stream that falls behind. A Client told to capture
  opens a WebSocket to `:3210`, sends frames up, and receives the wanted tier
  or stop down the same socket. It closes the socket on stop and stops
  capturing if the socket drops. The Client still opens no listener.
- Only tiles visible on the page are fed. Each PC captures once, at the highest
  tier any viewer wants; the Admin fans frames out to any number of viewers.
- **Newest frame wins, by acknowledgement**: the page acknowledges each frame
  it has shown, and the Admin sends a PC's newest frame to that viewer only
  after the previous one was acknowledged, dropping the frames in between.
  Dropping on socket pushback is not enough: a browser accepts and queues
  seconds of frames before the server sees any.
- The Admin discards frames it did not ask for and frames faster than the
  requested rate. The size cap of about 512 KB is set as the capture socket's
  maximum message and frame size, since the library otherwise accepts 64 MiB
  messages before any check runs. Sends are awaited, so no outgoing buffer
  grows without bound.

### UI

A dedicated **Screens** page: a grid with one tile per visible PC, two per row
on a phone; selecting a tile enlarges it. A tile with no picture says why:
Offline, Client needs update, or No picture.

## Unverified

Nothing here has run on a real shop PC. Exclusive-fullscreen games and
copy-protected video may capture as black. Rates, sizes, and the 512 KB cap are
estimates: a stand-in encoder on a Linux desktop put the enlarged tier near a
fifth of one CPU core, almost all of it shrinking the image, and a worst-case
1280x720 frame just under the cap. Measurements that disprove these numbers
amend this ADR.

A Windows 10 Pro VM (#62: QXL display at 1024x768, 2 vCPUs, no GPU, the Client
as a standard user) settled these for a plain desktop:

- The Fullscreen Lock, the desktop, and the Client as the user's Winlogon
  `Shell` all capture as pictures.
- The mouse pointer is absent from frames: Desktop Duplication leaves it out,
  so the Client would have to draw it.
- An elevated prompt on the secure desktop cannot be captured: duplication
  fails with "Access is denied" until the prompt closes, and the tile shows No
  picture. Capture resumes within a frame of the prompt closing. The first frame
  after duplication opens is sometimes all black.
- A grid frame (341x256 from 1024x768) is about 8.5 KB, and 4.8 KB for the
  mostly black shell. Grid capture cost the Client under 1% of one core. The
  enlarged tier was not built at the trial; the same screens encoded whole come
  to about 40 to 50 KB, far under the cap. It was built afterwards (#57); its
  Client pace (100 ms, 1280 px) is exercised only by a debug test with a fake
  1280x720 source, and it has not yet run on Windows. Exclusive-fullscreen
  games and copy-protected video remain untested pending a real shop PC
  (#54).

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
