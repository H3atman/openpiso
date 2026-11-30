//! Screen Monitoring relay (ADR-0094).
//!
//! A shop-wide switch in Settings, off by default, gates everything. While it
//! is on, a PC is wanted at `enlarged` while some open Screens page has it
//! enlarged, else at `grid` while some page reports its tile on screen, else
//! `off`: each PC captures once, at the highest tier any viewer wants. The wanted state rides
//! on every per-PC event stream update and every heartbeat response
//! ([`ScreenFeeds::wanted`]). A Client told any tier other than `off` opens a
//! capture socket on `:3210`, is told the tier (again on every change) or
//! `off` down it, and sends Screen Frames up as binary JPEG messages. The Screens page lists its tiles from
//! `GET /web-admin/screens`, holds one viewer socket on `:8080`, reports its
//! tiles on screen and its enlarged PC up it, and receives those PCs' frames, each prefixed with
//! its PC id.
//!
//! Screen Frames live only in this process's memory, in a small broadcast
//! ring; nothing is written to SQLite or disk. Which Clients support Screen
//! Monitoring is also memory only, refreshed by every heartbeat. Watching
//! writes no Audit Log entry; flipping the switch does.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::{
        rejection::JsonRejection,
        ws::{Message, WebSocket, WebSocketUpgrade},
        FromRef, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, watch};

use crate::{
    auth::OwnerTokens,
    db,
    errors::{AppError, AppResult},
    web_admin::OwnerSession,
};

/// Largest Screen Frame the capture socket accepts. Set as the socket's
/// message and frame limit, because the library default is 64 MiB.
const MAX_FRAME_BYTES: usize = 512 * 1024;

/// Frames buffered per viewer between relay turns: about a second of 50 PCs
/// at 2 fps. A viewer that lags past it loses the oldest; each PC's next
/// frame takes their place.
const FRAME_RING: usize = 128;

/// How often an open viewer socket re-checks its Owner Session.
const SESSION_RECHECK: Duration = Duration::from_secs(1);

/// How often the Admin pings an open capture socket. A live Client answers
/// with a pong even while it has no frame to send.
const CAPTURE_PING: Duration = Duration::from_secs(2);

/// How long a capture socket may go without a message from its Client (a
/// frame or a pong) before the Admin closes it and frees the PC's slot, so a
/// Client that vanished without closing cannot hold it.
const CAPTURE_IDLE: Duration = Duration::from_secs(6);

/// Most tiles one visibility report may name.
const MAX_VISIBLE_TILES: usize = 512;

/// The capture state the Admin wants from a PC. Serialized on the event
/// stream and heartbeat as `screen_capture`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCapture {
    Off,
    Grid,
    Enlarged,
}

impl ScreenCapture {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Grid => "grid",
            Self::Enlarged => "enlarged",
        }
    }

    /// The frame interval of this tier (grid: 2 fps; enlarged: 10 fps), or
    /// `None` when the Admin wants no frames.
    fn frame_interval(self) -> Option<Duration> {
        match self {
            Self::Off => None,
            Self::Grid => Some(Duration::from_millis(500)),
            Self::Enlarged => Some(Duration::from_millis(100)),
        }
    }
}

/// Thins one capture socket's frames to its tier's rate on average. Each kept
/// frame books the next slot one interval on; a frame may come up to a fifth
/// of an interval early (Client jitter), but early frames cannot add up.
#[derive(Default)]
struct Thinning {
    /// The tier being thinned for and the next frame's slot.
    due: Option<(ScreenCapture, tokio::time::Instant)>,
}

impl Thinning {
    /// Whether to keep a frame arriving `now` while `tier` is wanted.
    fn keep(&mut self, tier: ScreenCapture, now: tokio::time::Instant) -> bool {
        let Some(interval) = tier.frame_interval() else {
            return false;
        };
        // A new tier starts its own schedule.
        let due = match self.due {
            Some((thinned, due)) if thinned == tier => due,
            _ => now,
        };
        if now + interval / 5 < due {
            return false;
        }
        self.due = Some((tier, due.max(now) + interval));
        true
    }
}

/// Who is watching what: the switch and what each open viewer reported.
#[derive(Default)]
struct Watching {
    enabled: bool,
    /// How many times the switch has gone off.
    switched_off: u64,
    next_viewer: u64,
    viewers: HashMap<u64, VisibilityReport>,
}

/// The wanted state of the whole shop, republished on every change.
#[derive(Clone, Default, PartialEq, Eq)]
struct Wanted {
    enabled: bool,
    /// Counts every off, so a socket opened before one closes even when the
    /// switch is back on by the time it looks (a `watch` keeps only the
    /// latest value).
    switched_off: u64,
    grid: BTreeSet<String>,
    enlarged: BTreeSet<String>,
}

impl Wanted {
    fn capture(&self, pc_id: &str) -> ScreenCapture {
        if self.enlarged.contains(pc_id) {
            ScreenCapture::Enlarged
        } else if self.grid.contains(pc_id) {
            ScreenCapture::Grid
        } else {
            ScreenCapture::Off
        }
    }
}

/// The in-memory hub shared by both servers: the switch and the viewers'
/// tiles on screen decide the wanted state, Screen Frames flow up to viewers.
#[derive(Clone)]
pub struct ScreenFeeds {
    watching: Arc<Mutex<Watching>>,
    wanted: watch::Sender<Wanted>,
    frames: broadcast::Sender<(String, Bytes)>,
    /// PCs whose latest heartbeat reported Screen Monitoring support.
    supported: Arc<Mutex<HashSet<String>>>,
    /// PCs with an open capture socket; a second one is refused.
    capturing: Arc<Mutex<HashSet<String>>>,
    /// Held while the switch is stored and published, so the relay follows
    /// SQLite's order of commits.
    switching: Arc<tokio::sync::Mutex<()>>,
}

impl ScreenFeeds {
    /// A hub with the switch off.
    pub fn off() -> Self {
        Self {
            watching: Arc::default(),
            wanted: watch::Sender::new(Wanted::default()),
            frames: broadcast::channel(FRAME_RING).0,
            supported: Arc::default(),
            capturing: Arc::default(),
            switching: Arc::default(),
        }
    }

    /// The hub with the stored switch.
    pub async fn load(pool: &SqlitePool) -> AppResult<Self> {
        let feeds = Self::off();
        let enabled = db::screen_monitoring::enabled(pool).await?;
        feeds.update(|watching| watching.enabled = enabled);
        Ok(feeds)
    }

    /// What `pc_id` should capture right now.
    pub fn wanted(&self, pc_id: &str) -> ScreenCapture {
        self.wanted.borrow().capture(pc_id)
    }

    /// `pc_id`'s wanted state each time it changes (not its current value).
    /// Rides a `watch`, which never drops its latest value.
    pub fn changes_for(&self, pc_id: String) -> impl Stream<Item = ScreenCapture> + use<> {
        let mut changes = self.wanted.subscribe();
        let last = changes.borrow_and_update().capture(&pc_id);
        futures_util::stream::unfold(
            (changes, last, pc_id),
            |(mut changes, last, pc_id)| async move {
                loop {
                    changes.changed().await.ok()?;
                    let next = changes.borrow_and_update().capture(&pc_id);
                    if next != last {
                        return Some((next, (changes, next, pc_id)));
                    }
                }
            },
        )
    }

    /// Record what `pc_id`'s heartbeat said about Screen Monitoring support.
    pub fn report_support(&self, pc_id: &str, supported: bool) {
        let mut set = self
            .supported
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if supported {
            set.insert(pc_id.to_owned());
        } else {
            set.remove(pc_id);
        }
    }

    fn supports(&self, pc_id: &str) -> bool {
        self.supported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(pc_id)
    }

    fn enabled(&self) -> bool {
        self.watching
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .enabled
    }

    fn update<T>(&self, change: impl FnOnce(&mut Watching) -> T) -> T {
        let mut watching = self.watching.lock().unwrap_or_else(PoisonError::into_inner);
        let was_enabled = watching.enabled;
        let result = change(&mut watching);
        if was_enabled && !watching.enabled {
            watching.switched_off += 1;
        }
        let mut next = Wanted {
            enabled: watching.enabled,
            switched_off: watching.switched_off,
            ..Wanted::default()
        };
        if watching.enabled {
            for report in watching.viewers.values() {
                next.grid.extend(report.visible.iter().cloned());
                next.enlarged.extend(report.enlarged.iter().cloned());
            }
        }
        self.wanted
            .send_if_modified(|wanted| std::mem::replace(wanted, next.clone()) != next);
        result
    }
}

/// A PC's one capture socket, from upgrade until the relay ends (or the
/// upgrade fails); `None` from [`CaptureClaim::take`] while another holds it.
struct CaptureClaim(ScreenFeeds, String);

impl CaptureClaim {
    fn take(feeds: &ScreenFeeds, pc_id: String) -> Option<Self> {
        let mut capturing = feeds
            .capturing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        capturing
            .insert(pc_id.clone())
            .then(|| Self(feeds.clone(), pc_id))
    }
}

impl Drop for CaptureClaim {
    fn drop(&mut self) {
        self.0
            .capturing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1);
    }
}

/// Removes a viewer's tiles when its socket ends, however it ends.
struct ViewerGuard(ScreenFeeds, u64);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.update(|watching| watching.viewers.remove(&self.1));
    }
}

#[derive(Clone)]
struct CaptureState {
    pool: SqlitePool,
    feeds: ScreenFeeds,
}

/// The `:3210` capture route, merged into the client/device API.
pub fn capture_router(pool: SqlitePool, feeds: ScreenFeeds) -> Router {
    Router::new()
        .route("/api/screen/capture", get(capture_socket))
        .with_state(CaptureState { pool, feeds })
}

fn switched_off() -> Response {
    (StatusCode::FORBIDDEN, "Screen Monitoring is off").into_response()
}

async fn capture_socket(
    State(state): State<CaptureState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !state.feeds.enabled() {
        return switched_off();
    }
    // Read-only identity, like Forwarded Diagnostics: a bound MAC only.
    let Some(mac) = header_str(&headers, "x-openpiso-mac") else {
        return (StatusCode::UNAUTHORIZED, "expected X-OpenPiso-Mac").into_response();
    };
    let pc_id = match db::pcs::pc_id_by_mac(&state.pool, mac).await {
        Ok(Some(pc_id)) => pc_id,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "unknown device").into_response(),
        Err(error) => return error.into_response(),
    };
    // A bound MAC is accepted from any address, so this cannot tell the real
    // Client from an impostor; it stops a late one displacing the first.
    let Some(claim) = CaptureClaim::take(&state.feeds, pc_id) else {
        return (StatusCode::CONFLICT, "this PC already has a capture socket").into_response();
    };
    // The cap applies as each frame header is read, before any payload is
    // buffered; the library default is 64 MiB.
    ws.max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| relay_capture(socket, claim, state.feeds))
}

/// Tell the Client its wanted tier whenever it changes, and publish the
/// binary messages it sends as that PC's newest Screen Frames, discarding
/// any the Admin does not want right now or that come faster than the
/// wanted tier's rate. On `off`, or once the switch has gone off since the
/// socket opened, the Admin says `off` and closes the socket. It pings the
/// Client and closes a socket that stays silent for [`CAPTURE_IDLE`].
async fn relay_capture(mut socket: WebSocket, claim: CaptureClaim, feeds: ScreenFeeds) {
    let pc_id = &claim.1;
    let mut changes = feeds.wanted.subscribe();
    let opened_in = changes.borrow().switched_off;
    let mut told = None;
    let mut thinning = Thinning::default();
    let mut ping = tokio::time::interval(CAPTURE_PING);
    let mut heard = tokio::time::Instant::now();
    loop {
        let wanted = {
            let shop = changes.borrow_and_update();
            if shop.switched_off == opened_in {
                shop.capture(pc_id)
            } else {
                ScreenCapture::Off
            }
        };
        if told != Some(wanted) {
            if socket
                .send(Message::Text(wanted.as_str().into()))
                .await
                .is_err()
            {
                return;
            }
            if wanted == ScreenCapture::Off {
                let _ = socket.send(Message::Close(None)).await;
                // Read on until the Client closes too, so a pong or frame
                // already on its way is not answered with a reset that
                // would hide the `off` from it.
                let _ = tokio::time::timeout(CAPTURE_PING, async {
                    while let Some(Ok(_)) = socket.recv().await {}
                })
                .await;
                return;
            }
            told = Some(wanted);
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { return },
            _ = ping.tick() => {
                let ping = tokio::time::timeout(CAPTURE_IDLE, socket.send(Message::Ping(Bytes::new())));
                if heard.elapsed() >= CAPTURE_IDLE || !matches!(ping.await, Ok(Ok(()))) {
                    return;
                }
            }
            message = socket.recv() => {
                heard = tokio::time::Instant::now();
                match message {
                    Some(Ok(Message::Binary(jpeg))) => {
                        // Judged by the wanted state now, which may have
                        // changed since the Client was last told.
                        let tier = changes.borrow().capture(pc_id);
                        if thinning.keep(tier, heard) {
                            // No receivers is fine: nobody is watching right now.
                            let _ = feeds.frames.send((pc_id.clone(), jpeg));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return,
                }
            }
        }
    }
}

#[derive(Clone)]
struct OwnerState {
    pool: SqlitePool,
    owner_tokens: OwnerTokens,
    feeds: ScreenFeeds,
}

impl FromRef<OwnerState> for OwnerTokens {
    fn from_ref(state: &OwnerState) -> Self {
        state.owner_tokens.clone()
    }
}

impl FromRef<OwnerState> for SqlitePool {
    fn from_ref(state: &OwnerState) -> Self {
        state.pool.clone()
    }
}

/// The `:8080` routes, merged into the Web Admin server: the Settings switch,
/// the Screens page's tile list, and the viewer socket.
pub fn owner_router(pool: SqlitePool, owner_tokens: OwnerTokens, feeds: ScreenFeeds) -> Router {
    Router::new()
        .route(
            "/web-admin/screen-monitoring",
            get(get_switch).put(set_switch),
        )
        .route("/web-admin/screens", get(list_tiles))
        .route("/web-admin/screens/feed", get(viewer_socket))
        .with_state(OwnerState {
            pool,
            owner_tokens,
            feeds,
        })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    enabled: bool,
}

/// `GET /web-admin/screen-monitoring`.
async fn get_switch(
    State(state): State<OwnerState>,
    _session: OwnerSession,
) -> Result<Json<Switch>, AppError> {
    Ok(Json(Switch {
        enabled: db::screen_monitoring::enabled(&state.pool).await?,
    }))
}

/// `PUT /web-admin/screen-monitoring` — Owner Session, audited, no PIN
/// step-up (the feature grants no input). Turning it off ends every viewer
/// and capture socket at once.
async fn set_switch(
    State(state): State<OwnerState>,
    _session: OwnerSession,
    input: Result<Json<Switch>, JsonRejection>,
) -> Result<Json<Switch>, AppError> {
    let Json(input) = input.map_err(|error| AppError::InvalidInput(error.body_text()))?;
    let _switching = state.feeds.switching.lock().await;
    let enabled = db::screen_monitoring::set_enabled(&state.pool, input.enabled).await?;
    state.feeds.update(|watching| watching.enabled = enabled);
    Ok(Json(Switch { enabled }))
}

/// Whether a tile can show a Screen Feed, or why it cannot.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum TileFeed {
    Available,
    Offline,
    /// Online, but its Client has not reported Screen Monitoring support.
    ClientNeedsUpdate,
}

#[derive(Serialize)]
struct Tile {
    pc_id: String,
    name: String,
    feed: TileFeed,
}

/// `GET /web-admin/screens` — one tile per visible PC, in name order, so the
/// grid never rearranges with session state. `403` while the switch is off.
async fn list_tiles(
    State(state): State<OwnerState>,
    _session: OwnerSession,
) -> Result<Response, AppError> {
    if !state.feeds.enabled() {
        return Ok(switched_off());
    }
    let tiles: Vec<Tile> = db::pcs(&state.pool)
        .await?
        .into_iter()
        .map(|pc| {
            let feed = if pc.status == "offline" {
                TileFeed::Offline
            } else if state.feeds.supports(&pc.id) {
                TileFeed::Available
            } else {
                TileFeed::ClientNeedsUpdate
            };
            Tile {
                pc_id: pc.id,
                name: pc.name,
                feed,
            }
        })
        .collect();
    Ok(Json(tiles).into_response())
}

async fn viewer_socket(
    State(state): State<OwnerState>,
    session: OwnerSession,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // The mutation-only Origin check does not cover an upgrade, and the owner
    // cookie reaches pages on the same host at another port: require the
    // exact origin, port included.
    let same_origin = header_str(&headers, header::ORIGIN.as_str())
        .zip(header_str(&headers, header::HOST.as_str()))
        .is_some_and(|(origin, host)| origin.eq_ignore_ascii_case(&format!("http://{host}")));
    if !same_origin {
        return (StatusCode::FORBIDDEN, "same-origin upgrade required").into_response();
    }
    if !state.feeds.enabled() {
        return switched_off();
    }
    ws.on_upgrade(move |socket| {
        relay_viewer(socket, state.feeds, state.owner_tokens, session.token)
    })
}

/// What the page sends up the viewer socket.
#[derive(Deserialize)]
#[serde(untagged)]
enum ViewerMessage {
    /// Its tiles on screen: the whole set, every time it changes.
    Visible(VisibilityReport),
    /// It has shown the last frame of this PC.
    Ack(Acknowledgement),
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct VisibilityReport {
    visible: HashSet<String>,
    /// The PC the page shows enlarged, if any; watched whether or not its
    /// tile is also on screen.
    #[serde(default)]
    enlarged: Option<String>,
}

impl VisibilityReport {
    /// Every PC this viewer is watching, at either tier.
    fn watched(&self) -> HashSet<String> {
        self.visible.iter().chain(&self.enlarged).cloned().collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    ack: String,
}

/// Newest frame wins, by acknowledgement: at most one unacknowledged frame
/// per PC is out to the page. Frames arriving meanwhile replace each other,
/// and the newest goes out when the page acknowledges the one before.
#[derive(Default)]
struct Outbox {
    unacknowledged: HashSet<String>,
    newest: HashMap<String, Bytes>,
}

impl Outbox {
    /// The frame to send now, if `pc_id` has none out.
    fn offer(&mut self, pc_id: String, jpeg: Bytes) -> Option<(String, Bytes)> {
        if self.unacknowledged.contains(&pc_id) {
            self.newest.insert(pc_id, jpeg);
            return None;
        }
        self.unacknowledged.insert(pc_id.clone());
        Some((pc_id, jpeg))
    }

    /// The held frame to send now that `pc_id`'s last one was shown.
    fn acknowledge(&mut self, pc_id: &str) -> Option<(String, Bytes)> {
        self.unacknowledged.remove(pc_id);
        let jpeg = self.newest.remove(pc_id)?;
        self.offer(pc_id.to_owned(), jpeg)
    }

    /// Forget PCs no longer watched.
    fn keep_only(&mut self, visible: &HashSet<String>) {
        self.unacknowledged.retain(|pc_id| visible.contains(pc_id));
        self.newest.retain(|pc_id, _| visible.contains(pc_id));
    }
}

/// `[id length: u8][PC id][JPEG]`, or `None` for an id too long to tag.
fn tagged(pc_id: &str, jpeg: &[u8]) -> Option<Message> {
    let id = pc_id.as_bytes();
    let id_len = u8::try_from(id.len()).ok()?;
    let mut message = Vec::with_capacity(1 + id.len() + jpeg.len());
    message.push(id_len);
    message.extend_from_slice(id);
    message.extend_from_slice(jpeg);
    Some(Message::Binary(message.into()))
}

/// When an open viewer socket must close: the switch went off after it
/// opened, or its Owner Session ended.
struct Revocation {
    changes: watch::Receiver<Wanted>,
    opened_in: u64,
    session_check: tokio::time::Interval,
    owner_tokens: OwnerTokens,
    owner_token: String,
}

impl Revocation {
    /// Resolves once the socket must close. Cancel-safe, so it can race
    /// anything the relay is waiting on, a stalled send included.
    async fn revoked(&mut self) {
        loop {
            let open = {
                let shop = self.changes.borrow_and_update();
                shop.enabled && shop.switched_off == self.opened_in
            };
            if !open {
                return;
            }
            tokio::select! {
                changed = self.changes.changed() => if changed.is_err() { return },
                _ = self.session_check.tick() => {
                    // Expiry is otherwise judged only when a request arrives.
                    if self.owner_tokens.csrf_for(&self.owner_token).await.is_none() {
                        return;
                    }
                }
            }
        }
    }
}

/// Forward the Screen Frames of the PCs this viewer watches (tiles on screen
/// and the enlarged PC), newest first by acknowledgement ([`Outbox`]), until the viewer
/// leaves, sends something that is not a [`ViewerMessage`], the switch goes
/// off, or its Owner Session ends. Sends are awaited, so nothing queues
/// behind a slow page, and raced against [`Revocation`], so a stalled page
/// cannot hold its PCs past the switch or its session. Nothing the page sends
/// counts as human input.
async fn relay_viewer(
    mut socket: WebSocket,
    feeds: ScreenFeeds,
    owner_tokens: OwnerTokens,
    owner_token: String,
) {
    let mut frames = feeds.frames.subscribe();
    let changes = feeds.wanted.subscribe();
    let opened_in = changes.borrow().switched_off;
    let mut revocation = Revocation {
        changes,
        opened_in,
        session_check: tokio::time::interval(SESSION_RECHECK),
        owner_tokens,
        owner_token,
    };
    let id = feeds.update(|watching| {
        watching.next_viewer += 1;
        watching
            .viewers
            .insert(watching.next_viewer, VisibilityReport::default());
        watching.next_viewer
    });
    let _guard = ViewerGuard(feeds.clone(), id);
    let mut watched = HashSet::new();
    let mut outbox = Outbox::default();
    loop {
        let send = tokio::select! {
            () = revocation.revoked() => {
                say_goodbye(&mut socket).await;
                return;
            }
            frame = frames.recv() => match frame {
                Ok((pc_id, jpeg)) if watched.contains(&pc_id) => outbox.offer(pc_id, jpeg),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => None,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<ViewerMessage>(text.as_str()) {
                        Ok(ViewerMessage::Visible(report))
                            if report.watched().len() <= MAX_VISIBLE_TILES =>
                        {
                            watched = report.watched();
                            outbox.keep_only(&watched);
                            feeds.update(|watching| {
                                watching.viewers.insert(id, report);
                            });
                            None
                        }
                        Ok(ViewerMessage::Ack(Acknowledgement { ack })) => outbox.acknowledge(&ack),
                        _ => {
                            say_goodbye(&mut socket).await;
                            return;
                        }
                    }
                }
                // The library answers pings itself.
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => None,
                Some(Ok(Message::Binary(_))) => {
                    say_goodbye(&mut socket).await;
                    return;
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
            },
        };
        if let Some(message) = send.and_then(|(pc_id, jpeg)| tagged(&pc_id, &jpeg)) {
            tokio::select! {
                sent = socket.send(message) => if sent.is_err() { return },
                // A stalled page is dropped without a goodbye.
                () = revocation.revoked() => return,
            }
        }
    }
}

/// Send a close frame to a page, but never wait on a stalled one.
async fn say_goodbye(socket: &mut WebSocket) {
    let _ = tokio::time::timeout(SESSION_RECHECK, socket.send(Message::Close(None))).await;
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

#[cfg(test)]
mod tests {
    //! The Admin's HTTP boundary: a stand-in Client (heartbeat, event stream,
    //! capture socket) and a stand-in viewer against the real routers.

    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

    use crate::screen_monitoring_harness::{
        spawn_screen_monitoring_fixture, ScreenMonitoringFixture,
    };

    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    const WAIT: Duration = Duration::from_secs(3);

    /// Every observation, written as the run's repeatable artifact.
    #[derive(Default, serde::Serialize)]
    struct Transcript(Vec<serde_json::Value>);

    impl Transcript {
        fn note(&mut self, step: &str, value: impl serde::Serialize) {
            self.0
                .push(serde_json::json!({ "step": step, "observed": value }));
        }

        fn write(&self, name: &str) {
            let dir = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../target/tmp/screen-monitoring"
            );
            std::fs::create_dir_all(dir).expect("artifact dir");
            std::fs::write(
                format!("{dir}/{name}.json"),
                serde_json::to_string_pretty(&self.0).expect("transcript"),
            )
            .expect("artifact write");
        }
    }

    /// Open a WebSocket; `Err` carries the refusal's HTTP status.
    async fn open(url: &str, headers: &[(&str, &str)]) -> Result<Ws, u16> {
        let mut request = url.into_client_request().expect("ws request");
        for (name, value) in headers {
            request.headers_mut().insert(
                tungstenite::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                value.parse().expect("header value"),
            );
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((socket, _)) => Ok(socket),
            Err(tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
            Err(error) => panic!("unexpected socket error: {error}"),
        }
    }

    async fn open_viewer(admin: &ScreenMonitoringFixture) -> Result<Ws, u16> {
        open(
            &admin.feed_url(),
            &[
                ("cookie", &admin.owner_cookie),
                ("origin", &admin.owner_url),
            ],
        )
        .await
    }

    async fn open_capture(admin: &ScreenMonitoringFixture) -> Result<Ws, u16> {
        open(
            &admin.capture_url(),
            &[("x-openpiso-mac", ScreenMonitoringFixture::MAC)],
        )
        .await
    }

    async fn open_capture_as(admin: &ScreenMonitoringFixture, mac: &str) -> Result<Ws, u16> {
        open(&admin.capture_url(), &[("x-openpiso-mac", mac)]).await
    }

    /// Report the tiles on screen, as the Screens page does.
    async fn show(viewer: &mut Ws, pc_ids: &[&str]) {
        let report = serde_json::json!({ "visible": pc_ids }).to_string();
        viewer
            .send(tungstenite::Message::Text(report.into()))
            .await
            .expect("visibility report should send");
    }

    /// The heartbeat wanted state for `mac`, polled until it says `want` or
    /// [`WAIT`] passes; returns the last value seen.
    async fn wanted_soon(admin: &ScreenMonitoringFixture, mac: &str, want: &str) -> String {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let seen = wanted(&admin.heartbeat_as(mac, true).await);
            if seen == want || tokio::time::Instant::now() > deadline {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The next binary message on a viewer socket.
    async fn next_frame(viewer: &mut Ws) -> Vec<u8> {
        loop {
            match tokio::time::timeout(WAIT, viewer.next()).await {
                Ok(Some(Ok(tungstenite::Message::Binary(frame)))) => return frame.to_vec(),
                Ok(Some(Ok(_))) => {}
                other => panic!("expected a frame, got {other:?}"),
            }
        }
    }

    /// `pc-01`'s event stream, yielding the `screen_capture` of each `pc.updated`.
    struct EventStream {
        body: std::pin::Pin<
            Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>,
        >,
        buffer: String,
    }

    impl EventStream {
        async fn open(admin: &ScreenMonitoringFixture) -> Self {
            let response = reqwest::Client::new()
                .get(format!("{}/api/identity/events", admin.api_url))
                .header("X-OpenPiso-Mac", ScreenMonitoringFixture::MAC)
                .send()
                .await
                .expect("event stream should open");
            assert!(response.status().is_success());
            Self {
                body: Box::pin(response.bytes_stream()),
                buffer: String::new(),
            }
        }

        /// The next `pc.updated` event's `screen_capture` value.
        async fn next(&mut self) -> String {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let event: String = self.buffer.drain(..end + 2).collect();
                    if !event.contains("event: pc.updated") {
                        continue;
                    }
                    let data = event
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .expect("pc.updated data");
                    let pc: serde_json::Value = serde_json::from_str(data).expect("pc JSON");
                    return pc["screen_capture"]
                        .as_str()
                        .unwrap_or("<absent>")
                        .to_owned();
                }
                let chunk = tokio::time::timeout(WAIT, self.body.next())
                    .await
                    .expect("event should arrive")
                    .expect("stream should stay open")
                    .expect("chunk should read");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk));
            }
        }

        /// Read events until one says `wanted`, returning how many it took.
        async fn until(&mut self, wanted: &str) -> usize {
            let mut seen = 0;
            loop {
                seen += 1;
                if self.next().await == wanted {
                    return seen;
                }
            }
        }
    }

    fn wanted(heartbeat: &serde_json::Value) -> String {
        heartbeat["screen_capture"]
            .as_str()
            .unwrap_or("<absent>")
            .to_owned()
    }

    #[tokio::test]
    async fn fresh_database_is_off_refuses_both_sockets_and_says_off() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();

        let mut stream = EventStream::open(&admin).await;
        let streamed = stream.next().await;
        let heartbeat = wanted(&admin.heartbeat().await);
        let viewer = open_viewer(&admin).await.err();
        let capture = open_capture(&admin).await.err();
        transcript.note("event stream wanted state", &streamed);
        transcript.note("heartbeat wanted state", &heartbeat);
        transcript.note("viewer socket refused with", viewer);
        transcript.note("capture socket refused with", capture);
        transcript.write("fresh-database-off");

        assert_eq!(streamed, "off");
        assert_eq!(heartbeat, "off");
        assert_eq!(viewer, Some(403));
        assert_eq!(capture, Some(403));
    }

    /// The close (or end) of a socket the Admin shuts, within [`WAIT`].
    async fn closed_by_admin(socket: &mut Ws) -> bool {
        tokio::time::timeout(WAIT, async {
            loop {
                match socket.next().await {
                    Some(Ok(tungstenite::Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await
        .is_ok()
    }

    /// The text messages on a capture socket until the Admin closes it.
    async fn told(socket: &mut Ws) -> Option<String> {
        loop {
            match tokio::time::timeout(WAIT, socket.next()).await.ok()?? {
                Ok(tungstenite::Message::Text(text)) => return Some(text.as_str().to_owned()),
                Ok(tungstenite::Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    #[tokio::test]
    async fn a_viewer_makes_the_pc_wanted_on_stream_and_heartbeat_until_it_leaves() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let switched = admin.set_enabled(true).await;
        assert!(switched.status().is_success());
        let mut stream = EventStream::open(&admin).await;
        transcript.note("switch on, nobody watching: stream", stream.next().await);
        transcript.note(
            "switch on, nobody watching: heartbeat",
            wanted(&admin.heartbeat().await),
        );

        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        show(&mut viewer, &["pc-01"]).await;
        // The heartbeat above queued an `off` update; `grid` follows it.
        let streamed = stream.until("grid").await;
        let heartbeat = wanted(&admin.heartbeat().await);
        transcript.note("viewer connected: stream events until grid", streamed);
        transcript.note("viewer connected: heartbeat", &heartbeat);
        assert_eq!(heartbeat, "grid");

        // A stand-in Client opens its capture socket and sends a frame, which
        // reaches the viewer tagged with its PC id.
        let mut capture = open_capture(&admin).await.expect("capture should open");
        assert_eq!(told(&mut capture).await.as_deref(), Some("grid"));
        capture
            .send(tungstenite::Message::Binary(b"jpeg".to_vec().into()))
            .await
            .expect("frame should send");
        assert_eq!(&next_frame(&mut viewer).await[..], b"\x05pc-01jpeg");

        viewer.close(None).await.expect("viewer should close");
        let streamed = stream.until("off").await;
        let heartbeat = wanted(&admin.heartbeat().await);
        let capture_told = told(&mut capture).await;
        transcript.note("viewer left: stream events until off", streamed);
        transcript.note("viewer left: heartbeat", &heartbeat);
        transcript.note("viewer left: capture socket told", &capture_told);
        transcript.write("viewer-wanted");
        assert_eq!(heartbeat, "off");
        assert_eq!(capture_told.as_deref(), Some("off"));
        assert!(closed_by_admin(&mut capture).await);
    }

    #[tokio::test]
    async fn switching_off_while_watched_closes_viewer_and_capture_sockets() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        show(&mut viewer, &["pc-01"]).await;
        assert_eq!(
            wanted_soon(&admin, ScreenMonitoringFixture::MAC, "grid").await,
            "grid"
        );
        let mut capture = open_capture(&admin).await.expect("capture should open");
        assert_eq!(told(&mut capture).await.as_deref(), Some("grid"));

        let switched: serde_json::Value =
            admin.set_enabled(false).await.json().await.expect("JSON");
        let viewer_closed = closed_by_admin(&mut viewer).await;
        let capture_told = told(&mut capture).await;
        let capture_closed = closed_by_admin(&mut capture).await;
        let viewer_again = open_viewer(&admin).await.err();
        transcript.note("switch response", &switched);
        transcript.note("viewer socket closed", viewer_closed);
        transcript.note("capture socket told", &capture_told);
        transcript.note("capture socket closed", capture_closed);
        transcript.note("new viewer refused with", viewer_again);
        transcript.write("switch-off-closes");
        assert_eq!(switched, serde_json::json!({ "enabled": false }));
        assert!(viewer_closed);
        assert_eq!(capture_told.as_deref(), Some("off"));
        assert!(capture_closed);
        assert_eq!(viewer_again, Some(403));
    }

    #[tokio::test]
    async fn a_lagging_stream_still_learns_the_wanted_state() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut stream = EventStream::open(&admin).await;
        assert_eq!(stream.next().await, "off");

        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        show(&mut viewer, &["pc-01"]).await;
        assert_eq!(
            wanted_soon(&admin, ScreenMonitoringFixture::MAC, "grid").await,
            "grid"
        );
        // Overflow the shared queue (128) in one synchronous burst, so this
        // stream's receiver falls behind and the queue drops messages for it.
        let pc = crate::db::pc(&admin.pool, "pc-01").await.expect("pc-01");
        for _ in 0..300 {
            admin.events.publish_pc_updated(pc.clone());
        }
        let heartbeat = wanted(&admin.heartbeat().await);
        drop(viewer);
        let events_until_grid = stream.until("grid").await;
        transcript.note("heartbeat after the burst", &heartbeat);
        transcript.note("stream events read until grid", events_until_grid);
        transcript.write("lagging-stream");
        assert_eq!(heartbeat, "grid");
    }

    #[tokio::test]
    async fn only_pcs_whose_tiles_are_on_screen_are_wanted_and_fed() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        assert!(admin.set_enabled(true).await.status().is_success());

        // An open page with nothing reported on screen wants no PC.
        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        let nothing_shown = [
            wanted(&admin.heartbeat_as(pc01, true).await),
            wanted(&admin.heartbeat_as(pc02, true).await),
        ];
        transcript.note(
            "viewer open, no tile on screen: pc-01, pc-02",
            &nothing_shown,
        );
        assert_eq!(nothing_shown, ["off", "off"]);

        // pc-01's tile on screen: only pc-01 is wanted, and its frames reach
        // the viewer.
        show(&mut viewer, &["pc-01"]).await;
        let shown = [
            wanted_soon(&admin, pc01, "grid").await,
            wanted(&admin.heartbeat_as(pc02, true).await),
        ];
        transcript.note("pc-01 on screen: pc-01, pc-02", &shown);
        assert_eq!(shown, ["grid", "off"]);
        let mut capture01 = open_capture_as(&admin, pc01).await.expect("pc-01 capture");
        assert_eq!(told(&mut capture01).await.as_deref(), Some("grid"));
        capture01
            .send(tungstenite::Message::Binary(b"one".to_vec().into()))
            .await
            .expect("frame should send");
        assert_eq!(&next_frame(&mut viewer).await[..], b"\x05pc-01one");

        // Scrolled: pc-01 out of view, pc-02 in. pc-01's capture is told off
        // and closed; pc-02 goes live.
        show(&mut viewer, &["pc-02"]).await;
        let capture01_told = told(&mut capture01).await;
        let scrolled = [
            wanted_soon(&admin, pc01, "off").await,
            wanted_soon(&admin, pc02, "grid").await,
        ];
        transcript.note("scrolled to pc-02: pc-01 capture told", &capture01_told);
        transcript.note("scrolled to pc-02: pc-01, pc-02", &scrolled);
        assert_eq!(capture01_told.as_deref(), Some("off"));
        assert!(closed_by_admin(&mut capture01).await);
        assert_eq!(scrolled, ["off", "grid"]);
        let mut capture02 = open_capture_as(&admin, pc02).await.expect("pc-02 capture");
        assert_eq!(told(&mut capture02).await.as_deref(), Some("grid"));
        capture02
            .send(tungstenite::Message::Binary(b"two".to_vec().into()))
            .await
            .expect("frame should send");
        assert_eq!(&next_frame(&mut viewer).await[..], b"\x05pc-02two");

        // Scrolled back: pc-01 is live again.
        show(&mut viewer, &["pc-01"]).await;
        let back = [
            wanted_soon(&admin, pc01, "grid").await,
            wanted_soon(&admin, pc02, "off").await,
        ];
        transcript.note("scrolled back to pc-01: pc-01, pc-02", &back);
        transcript.write("visible-tiles");
        assert_eq!(back, ["grid", "off"]);
    }

    #[tokio::test]
    async fn a_viewer_only_receives_frames_for_its_own_tiles_on_screen() {
        let admin = spawn_screen_monitoring_fixture().await;
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut sees_01 = open_viewer(&admin).await.expect("viewer should open");
        show(&mut sees_01, &["pc-01"]).await;
        let mut sees_02 = open_viewer(&admin).await.expect("viewer should open");
        show(&mut sees_02, &["pc-02"]).await;
        assert_eq!(wanted_soon(&admin, pc01, "grid").await, "grid");
        assert_eq!(wanted_soon(&admin, pc02, "grid").await, "grid");
        let mut capture01 = open_capture_as(&admin, pc01).await.expect("pc-01 capture");
        let mut capture02 = open_capture_as(&admin, pc02).await.expect("pc-02 capture");
        assert_eq!(told(&mut capture01).await.as_deref(), Some("grid"));
        assert_eq!(told(&mut capture02).await.as_deref(), Some("grid"));
        for (capture, body) in [(&mut capture01, b"one"), (&mut capture02, b"two")] {
            capture
                .send(tungstenite::Message::Binary(body.to_vec().into()))
                .await
                .expect("frame should send");
        }
        assert_eq!(&next_frame(&mut sees_01).await[..], b"\x05pc-01one");
        assert_eq!(&next_frame(&mut sees_02).await[..], b"\x05pc-02two");
    }

    /// Acknowledge `pc_id`'s last frame, as the page does once it is shown.
    async fn ack(viewer: &mut Ws, pc_id: &str) {
        let ack = serde_json::json!({ "ack": pc_id }).to_string();
        viewer
            .send(tungstenite::Message::Text(ack.into()))
            .await
            .expect("acknowledgement should send");
    }

    /// Every frame the viewer receives within `window`, as text.
    async fn frames_within(viewer: &mut Ws, window: Duration) -> Vec<String> {
        let mut frames = Vec::new();
        let _ = tokio::time::timeout(window, async {
            while let Some(Ok(message)) = viewer.next().await {
                if let tungstenite::Message::Binary(frame) = message {
                    frames.push(String::from_utf8_lossy(&frame[1..]).into_owned());
                }
            }
        })
        .await;
        frames
    }

    /// `pc-01` and `pc-02` on screen for one viewer, both capturing.
    async fn watching_two(admin: &ScreenMonitoringFixture) -> (Ws, Ws, Ws) {
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut viewer = open_viewer(admin).await.expect("viewer should open");
        show(&mut viewer, &["pc-01", "pc-02"]).await;
        assert_eq!(wanted_soon(admin, pc01, "grid").await, "grid");
        assert_eq!(wanted_soon(admin, pc02, "grid").await, "grid");
        let mut capture01 = open_capture_as(admin, pc01).await.expect("pc-01 capture");
        let mut capture02 = open_capture_as(admin, pc02).await.expect("pc-02 capture");
        assert_eq!(told(&mut capture01).await.as_deref(), Some("grid"));
        assert_eq!(told(&mut capture02).await.as_deref(), Some("grid"));
        (viewer, capture01, capture02)
    }

    async fn send_frames(capture: &mut Ws, bodies: impl IntoIterator<Item = String>) {
        for body in bodies {
            capture
                .send(tungstenite::Message::Binary(body.into_bytes().into()))
                .await
                .expect("frame should send");
        }
    }

    #[tokio::test]
    async fn a_viewer_that_never_acknowledges_gets_one_frame_per_pc_and_no_backlog() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, mut capture02) = watching_two(&admin).await;

        // Three rounds of 20 frames per PC, the viewer never acknowledging.
        let mut received = Vec::new();
        for round in 0..3 {
            send_frames(
                &mut capture01,
                (0..20).map(|n| format!("pc-01 {round}.{n}")),
            )
            .await;
            send_frames(
                &mut capture02,
                (0..20).map(|n| format!("pc-02 {round}.{n}")),
            )
            .await;
            received.extend(frames_within(&mut viewer, Duration::from_millis(300)).await);
        }
        received.sort();
        transcript.note(
            "frames received over 120 sent, never acknowledged",
            &received,
        );
        transcript.write("never-acknowledged");
        assert_eq!(received, ["pc-01pc-01 0.0", "pc-02pc-02 0.0"]);
    }

    #[tokio::test]
    async fn a_slow_viewer_always_gets_the_newest_frame_next() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, mut capture02) = watching_two(&admin).await;
        send_frames(&mut capture01, ["pc-01 first".to_owned()]).await;
        send_frames(&mut capture02, ["pc-02 first".to_owned()]).await;
        let mut first = frames_within(&mut viewer, Duration::from_millis(300)).await;
        first.sort();
        transcript.note("first frames", &first);
        assert_eq!(first, ["pc-01pc-01 first", "pc-02pc-02 first"]);

        // Each round both PCs send three frames at the grid rate while the
        // viewer is busy, then it acknowledges pc-01 only: it gets pc-01's
        // newest, and nothing of pc-02, whose first frame is still
        // unacknowledged.
        for round in 0..3 {
            for n in 0..3 {
                tokio::time::sleep(Duration::from_millis(450)).await;
                send_frames(&mut capture01, [format!("pc-01 {round}.{n}")]).await;
                send_frames(&mut capture02, [format!("pc-02 {round}.{n}")]).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            ack(&mut viewer, "pc-01").await;
            let next = frames_within(&mut viewer, Duration::from_millis(300)).await;
            transcript.note(&format!("round {round}: after acknowledging pc-01"), &next);
            assert_eq!(next, [format!("pc-01pc-01 {round}.2")]);
        }
        ack(&mut viewer, "pc-02").await;
        let next = frames_within(&mut viewer, Duration::from_millis(300)).await;
        transcript.note("after acknowledging pc-02", &next);
        transcript.write("slow-viewer");
        assert_eq!(next, ["pc-02pc-02 2.2"]);
    }

    #[tokio::test]
    async fn the_viewer_upgrade_needs_the_exact_origin_and_a_live_owner_session() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        assert!(admin.set_enabled(true).await.status().is_success());
        let url = admin.feed_url();
        let cookie = admin.owner_cookie.as_str();
        let other_port = admin.owner_url.rsplit_once(':').expect("port").0.to_owned() + ":5173";
        let attempts = [
            ("no Origin", open(&url, &[("cookie", cookie)]).await.err()),
            (
                "foreign Origin",
                open(
                    &url,
                    &[("cookie", cookie), ("origin", "http://evil.example")],
                )
                .await
                .err(),
            ),
            (
                "same host, other port",
                open(&url, &[("cookie", cookie), ("origin", &other_port)])
                    .await
                    .err(),
            ),
            (
                "no Owner Session",
                open(&url, &[("origin", &admin.owner_url)]).await.err(),
            ),
            (
                "unknown Owner Session",
                open(
                    &url,
                    &[("cookie", "op_owner=nope"), ("origin", &admin.owner_url)],
                )
                .await
                .err(),
            ),
            ("own origin", open_viewer(&admin).await.err()),
        ];
        transcript.note("refused with (null = opened)", attempts);
        transcript.write("viewer-upgrade");
        assert_eq!(
            attempts.map(|(_, status)| status),
            [Some(403), Some(403), Some(403), Some(401), Some(401), None]
        );
    }

    #[tokio::test]
    async fn an_idle_owner_session_closes_the_viewer_though_frames_and_acks_flow() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;
        // A page showing and acknowledging a frame every 150 ms for `ticks`;
        // whether the Admin closed the socket meanwhile.
        async fn watch_for(viewer: &mut Ws, capture: &mut Ws, ticks: usize) -> bool {
            for n in 0..ticks {
                if capture
                    .send(tungstenite::Message::Binary(
                        format!("frame {n}").into_bytes().into(),
                    ))
                    .await
                    .is_err()
                {
                    return true;
                }
                match tokio::time::timeout(Duration::from_millis(500), viewer.next()).await {
                    Ok(Some(Ok(tungstenite::Message::Binary(_)))) => ack(viewer, "pc-01").await,
                    Ok(Some(Ok(tungstenite::Message::Close(_)) | Err(_)) | None) => return true,
                    Ok(Some(Ok(_))) | Err(_) => {}
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            false
        }

        // Most of the idle limit passes with frames and acknowledgements
        // flowing: still open, since neither counts as human input.
        admin.advance_owner_clock(crate::auth::OWNER_IDLE_LIMIT - Duration::from_secs(60));
        let closed_early = watch_for(&mut viewer, &mut capture01, 15).await;
        transcript.note("idle limit minus a minute: viewer closed", closed_early);
        assert!(!closed_early);

        // Past the limit: the Admin closes the viewer and the PCs go off.
        admin.advance_owner_clock(Duration::from_secs(61));
        let closed = closed_by_admin(&mut viewer).await;
        let capture_told = told(&mut capture01).await;
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        let wanted_after = [
            wanted_soon(&admin, pc01, "off").await,
            wanted_soon(&admin, pc02, "off").await,
        ];
        transcript.note("past the idle limit: viewer closed", closed);
        transcript.note("past the idle limit: pc-01 capture told", &capture_told);
        transcript.note("past the idle limit: pc-01, pc-02", &wanted_after);
        transcript.write("owner-session-expiry");
        assert!(closed);
        assert_eq!(capture_told.as_deref(), Some("off"));
        assert_eq!(wanted_after, ["off", "off"]);
    }

    #[tokio::test]
    async fn a_second_capture_socket_for_a_pc_is_refused_and_the_first_keeps_working() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;

        // Another LAN device poses as pc-01 with its bound MAC.
        let impostor = open_capture(&admin).await.err();
        transcript.note("impostor posing as pc-01 refused with", impostor);
        assert_eq!(impostor, Some(409));
        send_frames(&mut capture01, ["pc-01 real".to_owned()]).await;
        let after = frames_within(&mut viewer, Duration::from_millis(300)).await;
        transcript.note("first socket's frame after the refusal", &after);
        assert_eq!(after, ["pc-01pc-01 real"]);

        // Once the first socket ends, the PC can be claimed again.
        capture01.close(None).await.expect("capture should close");
        drop(capture01);
        let deadline = tokio::time::Instant::now() + WAIT;
        let reclaimed = loop {
            match open_capture(&admin).await {
                Ok(socket) => break Ok(socket),
                Err(409) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(status) => break Err(status),
            }
        };
        transcript.note(
            "after the first closed, a new socket opened",
            reclaimed.is_ok(),
        );
        transcript.write("one-capture-socket");
        assert!(reclaimed.is_ok());
    }

    #[tokio::test]
    async fn a_message_over_the_cap_ends_the_capture_socket_and_one_under_is_relayed() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, mut capture02) = watching_two(&admin).await;

        // Exactly the cap goes through.
        capture01
            .send(tungstenite::Message::Binary(
                vec![b'j'; super::MAX_FRAME_BYTES].into(),
            ))
            .await
            .expect("frame at the cap should send");
        let at_cap = next_frame(&mut viewer).await.len();
        transcript.note("viewer message for a frame at the cap (bytes)", at_cap);
        assert_eq!(at_cap, 1 + "pc-01".len() + super::MAX_FRAME_BYTES);

        // pc-02 announces a 64 MiB message: only the frame header is written,
        // so a close means the Admin refused it before buffering any of it.
        let header = {
            let mut header = vec![0x82, 0x80 | 127];
            header.extend_from_slice(&(64u64 << 20).to_be_bytes());
            header.extend_from_slice(&[1, 2, 3, 4]); // mask key
            header
        };
        let tokio_tungstenite::MaybeTlsStream::Plain(tcp) = capture02.get_mut() else {
            panic!("plain TCP expected");
        };
        tokio::io::AsyncWriteExt::write_all(tcp, &header)
            .await
            .expect("header should write");
        let header_only_closed = closed_by_admin(&mut capture02).await;
        transcript.note(
            "64 MiB header, no payload: socket closed",
            header_only_closed,
        );
        assert!(header_only_closed);

        // One byte over the cap ends pc-01's socket; nothing reaches the viewer.
        ack(&mut viewer, "pc-01").await;
        let _ = capture01
            .send(tungstenite::Message::Binary(
                vec![b'x'; super::MAX_FRAME_BYTES + 1].into(),
            ))
            .await;
        let over_closed = closed_by_admin(&mut capture01).await;
        let relayed = frames_within(&mut viewer, Duration::from_millis(300)).await;
        transcript.note("one byte over the cap: socket closed", over_closed);
        transcript.note("one byte over the cap: frames relayed", relayed.len());
        transcript.write("frame-size-cap");
        assert!(over_closed);
        assert!(relayed.is_empty());
    }

    #[tokio::test]
    async fn frames_for_a_pc_nobody_watches_never_reach_a_viewer() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        show(&mut viewer, &["pc-01"]).await;
        assert_eq!(wanted_soon(&admin, pc01, "grid").await, "grid");
        let mut capture01 = open_capture_as(&admin, pc01).await.expect("pc-01 capture");
        assert_eq!(told(&mut capture01).await.as_deref(), Some("grid"));

        // A device posing as pc-02, which nobody watches, sends frames anyway,
        // and pc-01 keeps sending after its tile leaves the screen.
        // Sends may fail once the Admin closes the socket.
        async fn send_anyway(capture: &mut Ws, label: &str) {
            for n in 0..20 {
                let body = format!("unasked {label} {n}").into_bytes();
                let _ = capture
                    .send(tungstenite::Message::Binary(body.into()))
                    .await;
            }
        }
        let mut impostor02 = open_capture_as(&admin, pc02).await.expect("pc-02 upgrade");
        send_anyway(&mut impostor02, "pc-02").await;
        let impostor_told = told(&mut impostor02).await;
        show(&mut viewer, &[]).await;
        assert_eq!(wanted_soon(&admin, pc01, "off").await, "off");
        send_anyway(&mut capture01, "pc-01").await;

        // Both tiles come on screen: no frame sent while unwatched shows up.
        show(&mut viewer, &["pc-01", "pc-02"]).await;
        let received = frames_within(&mut viewer, Duration::from_millis(500)).await;
        transcript.note("pc-02 impostor told", &impostor_told);
        transcript.note("frames received once both tiles are on screen", &received);
        transcript.write("unwatched-frames");
        assert_eq!(impostor_told.as_deref(), Some("off"));
        assert!(
            received.iter().all(|frame| !frame.contains("unasked")),
            "{received:?}"
        );
    }

    #[tokio::test]
    async fn frames_faster_than_the_grid_rate_are_thinned() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;

        // 20 fps for 2 s, the viewer acknowledging every frame at once.
        let sender = tokio::spawn(async move {
            for n in 0..40 {
                send_frames(&mut capture01, [format!("frame {n}")]).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            capture01
        });
        let mut received = Vec::new();
        let _ = tokio::time::timeout(Duration::from_millis(2100), async {
            while let Some(Ok(message)) = viewer.next().await {
                if let tungstenite::Message::Binary(frame) = message {
                    received.push(String::from_utf8_lossy(&frame[6..]).into_owned());
                    ack(&mut viewer, "pc-01").await;
                }
            }
        })
        .await;
        let _capture01 = sender.await.expect("sender");
        transcript.note("40 frames sent at 20 fps; relayed", &received);
        transcript.write("rate-thinned");
        // About 2 fps over 2 s, with slack for timing.
        assert!((3..=6).contains(&received.len()), "{received:?}");
    }

    /// Row count of every table, and how many cells contain `marker`.
    async fn database_census(pool: &sqlx::SqlitePool, marker: &str) -> (Vec<(String, i64)>, i64) {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .expect("tables");
        let mut counts = Vec::new();
        let mut hits = 0;
        for table in tables {
            let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM \"{table}\""))
                .fetch_one(pool)
                .await
                .expect("count");
            let columns: Vec<String> =
                sqlx::query_scalar(&format!("SELECT name FROM pragma_table_info('{table}')"))
                    .fetch_all(pool)
                    .await
                    .expect("columns");
            for column in columns {
                let found: i64 = sqlx::query_scalar(&format!(
                    "SELECT count(*) FROM \"{table}\" WHERE instr(CAST(\"{column}\" AS BLOB), CAST(? AS BLOB)) > 0"
                ))
                .bind(marker)
                .fetch_one(pool)
                .await
                .expect("scan");
                hits += found;
            }
            counts.push((table, count));
        }
        (counts, hits)
    }

    #[tokio::test]
    async fn watching_leaves_no_screen_data_or_new_rows_in_the_database() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let marker = "SCREEN-FRAME-MARKER";
        let (before, _) = database_census(&admin.pool, marker).await;

        let (mut viewer, mut capture01, mut capture02) = watching_two(&admin).await;
        // Setup writes the switch and its audit row, and two PCs come online.
        let (after_switch, _) = database_census(&admin.pool, marker).await;
        for n in 0..30 {
            send_frames(&mut capture01, [format!("{marker} pc-01 {n}")]).await;
            send_frames(&mut capture02, [format!("{marker} pc-02 {n}")]).await;
            for frame in frames_within(&mut viewer, Duration::from_millis(30)).await {
                ack(&mut viewer, &frame[..5]).await;
            }
        }
        drop(viewer);
        let (after, hits) = database_census(&admin.pool, marker).await;
        let grown: Vec<_> = before
            .iter()
            .zip(&after)
            .filter(|(old, new)| old.1 != new.1)
            .map(|(old, new)| (old.0.clone(), old.1, new.1))
            .collect();
        transcript.note(
            "tables whose row count changed (table, before, after)",
            &grown,
        );
        let audited: Vec<String> =
            sqlx::query_scalar("SELECT event_type FROM audit_log ORDER BY created_at")
                .fetch_all(&admin.pool)
                .await
                .expect("audit events");
        transcript.note("audit events (all from setup)", &audited);
        transcript.note("cells containing the frame marker", hits);
        transcript.write("no-screen-data-stored");
        assert_eq!(after, after_switch, "watching itself wrote rows");
        assert_eq!(hits, 0);
        assert!(
            grown
                .iter()
                .all(|(table, ..)| table == "audit_log" || table == "settings"),
            "{grown:?}"
        );
    }

    /// Report the tiles on screen and the enlarged PC, as the Screens page does.
    async fn enlarge(viewer: &mut Ws, pc_ids: &[&str], enlarged: Option<&str>) {
        let report = serde_json::json!({ "visible": pc_ids, "enlarged": enlarged }).to_string();
        viewer
            .send(tungstenite::Message::Text(report.into()))
            .await
            .expect("visibility report should send");
    }

    /// Send `pc-01` frames at `fps` for `window` from a background task while
    /// the viewer acknowledges each at once; the frames it received.
    async fn relayed_at(
        viewer: &mut Ws,
        capture: Ws,
        fps: u64,
        window: Duration,
    ) -> (Vec<String>, Ws) {
        let sender = tokio::spawn(async move {
            let mut capture = capture;
            let deadline = tokio::time::Instant::now() + window;
            let mut n = 0;
            while tokio::time::Instant::now() < deadline {
                send_frames(&mut capture, [format!("frame {n}")]).await;
                n += 1;
                tokio::time::sleep(Duration::from_millis(1000 / fps)).await;
            }
            capture
        });
        let mut received = Vec::new();
        let _ = tokio::time::timeout(window + Duration::from_millis(100), async {
            while let Some(Ok(message)) = viewer.next().await {
                if let tungstenite::Message::Binary(frame) = message {
                    received.push(String::from_utf8_lossy(&frame[6..]).into_owned());
                    ack(viewer, "pc-01").await;
                }
            }
        })
        .await;
        (received, sender.await.expect("sender"))
    }

    #[tokio::test]
    async fn enlarging_a_tile_wants_that_pc_enlarged_at_the_enlarged_rate_until_back_to_grid() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;
        let mut stream = EventStream::open(&admin).await;

        // The owner opens pc-01: the grid is hidden behind the enlarged view.
        enlarge(&mut viewer, &[], Some("pc-01")).await;
        let told_enlarged = told(&mut capture01).await;
        let wanted_enlarged = [
            wanted_soon(&admin, pc01, "enlarged").await,
            wanted_soon(&admin, pc02, "off").await,
        ];
        let streamed = stream.until("enlarged").await;
        transcript.note("enlarged pc-01: capture socket told", &told_enlarged);
        transcript.note("enlarged pc-01: pc-01, pc-02", &wanted_enlarged);
        transcript.note("enlarged pc-01: stream events until enlarged", streamed);
        assert_eq!(told_enlarged.as_deref(), Some("enlarged"));
        assert_eq!(wanted_enlarged, ["enlarged", "off"]);

        // 20 fps for 2 s: about 10 fps get through.
        let (enlarged, mut capture01) =
            relayed_at(&mut viewer, capture01, 20, Duration::from_secs(2)).await;
        transcript.note("enlarged: 20 fps for 2 s, frames relayed", enlarged.len());
        assert!((16..=24).contains(&enlarged.len()), "{enlarged:?}");

        // Back to the grid: pc-01 drops to the grid tier and rate.
        enlarge(&mut viewer, &["pc-01", "pc-02"], None).await;
        let told_grid = told(&mut capture01).await;
        let wanted_grid = [
            wanted_soon(&admin, pc01, "grid").await,
            wanted_soon(&admin, pc02, "grid").await,
        ];
        transcript.note("back to grid: capture socket told", &told_grid);
        transcript.note("back to grid: pc-01, pc-02", &wanted_grid);
        assert_eq!(told_grid.as_deref(), Some("grid"));
        assert_eq!(wanted_grid, ["grid", "grid"]);
        let (grid, _capture01) =
            relayed_at(&mut viewer, capture01, 20, Duration::from_secs(2)).await;
        transcript.note("grid: 20 fps for 2 s, frames relayed", grid.len());
        transcript.write("enlarged-tier");
        assert!((3..=6).contains(&grid.len()), "{grid:?}");
    }

    #[tokio::test]
    async fn one_enlarged_capture_feeds_every_viewer_and_drops_to_grid_when_its_enlarger_leaves() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, ..] = ScreenMonitoringFixture::MACS;
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut on_grid = open_viewer(&admin).await.expect("grid viewer should open");
        show(&mut on_grid, &["pc-01"]).await;
        assert_eq!(wanted_soon(&admin, pc01, "grid").await, "grid");
        let mut capture01 = open_capture_as(&admin, pc01).await.expect("pc-01 capture");
        assert_eq!(told(&mut capture01).await.as_deref(), Some("grid"));

        // A second browser enlarges pc-01: the one socket is told the higher tier.
        let mut enlarging = open_viewer(&admin)
            .await
            .expect("second viewer should open");
        enlarge(&mut enlarging, &[], Some("pc-01")).await;
        let told_enlarged = told(&mut capture01).await;
        let second_socket = open_capture_as(&admin, pc01).await.err();
        transcript.note("second viewer enlarged pc-01: capture told", &told_enlarged);
        transcript.note(
            "a second capture socket for pc-01 refused with",
            second_socket,
        );
        assert_eq!(told_enlarged.as_deref(), Some("enlarged"));
        assert_eq!(wanted_soon(&admin, pc01, "enlarged").await, "enlarged");
        assert_eq!(second_socket, Some(409));

        // Both viewers get the same frame from the one capture.
        send_frames(&mut capture01, ["pc-01 shared".to_owned()]).await;
        let both = [
            next_frame(&mut on_grid).await,
            next_frame(&mut enlarging).await,
        ];
        transcript.note(
            "frame received by the grid viewer and the enlarging viewer",
            both.iter()
                .map(|f| String::from_utf8_lossy(f).into_owned())
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            both,
            [
                b"\x05pc-01pc-01 shared".to_vec(),
                b"\x05pc-01pc-01 shared".to_vec()
            ]
        );

        // The enlarging viewer leaves: back to grid, the grid viewer still fed.
        enlarging.close(None).await.expect("viewer should close");
        let told_after = told(&mut capture01).await;
        let wanted_after = wanted_soon(&admin, pc01, "grid").await;
        ack(&mut on_grid, "pc-01").await;
        // Past the grid tier's frame gap since the shared frame.
        tokio::time::sleep(Duration::from_millis(450)).await;
        send_frames(&mut capture01, ["pc-01 after".to_owned()]).await;
        let after = frames_within(&mut on_grid, Duration::from_millis(300)).await;
        transcript.note("enlarger left: capture told", &told_after);
        transcript.note("enlarger left: pc-01 wanted", &wanted_after);
        transcript.note("enlarger left: grid viewer received", &after);
        transcript.write("enlarged-shared");
        assert_eq!(told_after.as_deref(), Some("grid"));
        assert_eq!(wanted_after, "grid");
        assert_eq!(after, ["pc-01pc-01 after"]);
    }

    #[tokio::test]
    async fn a_capture_socket_that_goes_silent_frees_its_pc_for_the_restarted_client() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (_viewer, vanished, _capture02) = watching_two(&admin).await;

        // The Client vanished without closing: its socket is never read again,
        // so it answers no ping. Its restarted Client is refused at first...
        let started = tokio::time::Instant::now();
        let at_once = open_capture(&admin).await.err();
        transcript.note("restarted Client at once refused with", at_once);
        assert_eq!(at_once, Some(409));
        // ...and gets the PC back once the Admin gives up on the silent one.
        let deadline = started + super::CAPTURE_IDLE + WAIT;
        let mut restarted = loop {
            match open_capture(&admin).await {
                Ok(socket) => break socket,
                Err(409) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(status) => panic!("restarted Client refused with {status}"),
            }
        };
        let reclaimed_after = started.elapsed();
        transcript.note(
            "restarted Client reclaimed the PC after (ms)",
            reclaimed_after.as_millis(),
        );
        drop(vanished);

        // A Client that keeps reading answers the pings, so it keeps its
        // socket through a quiet spell longer than the idle deadline.
        assert_eq!(told(&mut restarted).await.as_deref(), Some("grid"));
        let quiet = super::CAPTURE_IDLE + Duration::from_secs(2);
        let closed = tokio::time::timeout(quiet, async {
            loop {
                match restarted.next().await {
                    Some(Ok(tungstenite::Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await
        .is_ok();
        transcript.note(
            "a reading Client, quiet past the idle deadline: closed",
            closed,
        );
        transcript.write("silent-capture-socket");
        assert!(reclaimed_after <= super::CAPTURE_IDLE + WAIT);
        assert!(!closed);
    }

    #[tokio::test]
    async fn a_quick_off_then_on_still_closes_every_socket() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;

        // Off and on again before either relay runs: a `watch` keeps only
        // the latest value, so each relay must notice the off anyway.
        admin.feeds.update(|watching| watching.enabled = false);
        admin.feeds.update(|watching| watching.enabled = true);
        let viewer_closed = closed_by_admin(&mut viewer).await;
        let capture_told = told(&mut capture01).await;
        let capture_closed = closed_by_admin(&mut capture01).await;
        transcript.note("viewer socket closed", viewer_closed);
        transcript.note("capture socket told", &capture_told);
        transcript.note("capture socket closed", capture_closed);
        transcript.write("quick-off-on");
        assert!(viewer_closed);
        assert_eq!(capture_told.as_deref(), Some("off"));
        assert!(capture_closed);
    }

    #[tokio::test]
    async fn a_viewer_report_naming_more_than_512_pcs_or_a_binary_message_closes_it() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        assert!(admin.set_enabled(true).await.status().is_success());
        let ids: Vec<String> = (0..super::MAX_VISIBLE_TILES)
            .map(|n| format!("pc-{n:03}"))
            .collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        async fn closes_after(
            admin: &ScreenMonitoringFixture,
            message: tungstenite::Message,
        ) -> bool {
            let mut viewer = open_viewer(admin).await.expect("viewer should open");
            viewer.send(message).await.expect("message should send");
            closed_by_admin(&mut viewer).await
        }
        let report = |enlarged: &str| {
            let report = serde_json::json!({ "visible": ids, "enlarged": enlarged });
            tungstenite::Message::Text(report.to_string().into())
        };
        let cases = [
            (
                "512 ids, enlarged among them",
                closes_after(&admin, report(ids[0])).await,
            ),
            (
                "512 ids and a distinct enlarged",
                closes_after(&admin, report("pc-999")).await,
            ),
            (
                "a binary message",
                closes_after(&admin, tungstenite::Message::Binary(b"{}".to_vec().into())).await,
            ),
        ];
        transcript.note("closed by the Admin", cases);
        transcript.write("viewer-report-rules");
        assert_eq!(cases.map(|(_, closed)| closed), [false, true, true]);
    }

    #[tokio::test]
    async fn an_expired_owner_session_releases_a_viewer_stalled_mid_send() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, ..] = ScreenMonitoringFixture::MACS;
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;
        enlarge(&mut viewer, &[], Some("pc-01")).await;
        assert_eq!(told(&mut capture01).await.as_deref(), Some("enlarged"));

        // The page acknowledges every frame but never reads one, so the Admin's
        // sends of large frames stall once the socket buffers are full.
        let (mut acks, _unread) = viewer.split();
        let feeding = tokio::spawn(async move {
            let frame = vec![b'j'; super::MAX_FRAME_BYTES - 1024];
            loop {
                if capture01
                    .send(tungstenite::Message::Binary(frame.clone().into()))
                    .await
                    .is_err()
                {
                    return;
                }
                let ack = serde_json::json!({ "ack": "pc-01" }).to_string();
                let _ = acks.send(tungstenite::Message::Text(ack.into())).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        });
        tokio::time::sleep(Duration::from_secs(3)).await;

        admin.advance_owner_clock(crate::auth::OWNER_IDLE_LIMIT + Duration::from_secs(1));
        let wanted_after = wanted_soon(&admin, pc01, "off").await;
        feeding.abort();
        transcript.note(
            "stalled viewer, session expired: pc-01 wanted",
            &wanted_after,
        );
        transcript.write("stalled-viewer-expiry");
        assert_eq!(wanted_after, "off");
    }

    #[tokio::test]
    async fn frames_just_over_the_old_minimum_gap_are_thinned_to_two_per_second() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let (mut viewer, mut capture01, _capture02) = watching_two(&admin).await;

        // A frame every 410 ms for 4 s: 2.4 fps, above the grid rate of 2.
        let sender = tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            let mut n = 0;
            while started.elapsed() < Duration::from_secs(4) {
                send_frames(&mut capture01, [format!("frame {n}")]).await;
                n += 1;
                tokio::time::sleep(Duration::from_millis(410)).await;
            }
            (n, capture01)
        });
        let mut received = Vec::new();
        let _ = tokio::time::timeout(Duration::from_millis(4100), async {
            while let Some(Ok(message)) = viewer.next().await {
                if let tungstenite::Message::Binary(frame) = message {
                    received.push(String::from_utf8_lossy(&frame[6..]).into_owned());
                    ack(&mut viewer, "pc-01").await;
                }
            }
        })
        .await;
        let (sent, _capture01) = sender.await.expect("sender");
        transcript.note("frames sent every 410 ms over 4 s", sent);
        transcript.note("relayed", &received);
        transcript.write("rate-thinned-on-average");
        // 2 fps over 4 s, plus the first frame.
        assert!((7..=9).contains(&received.len()), "{received:?}");
    }

    #[tokio::test]
    async fn a_malformed_visibility_report_closes_the_viewer() {
        let admin = spawn_screen_monitoring_fixture().await;
        assert!(admin.set_enabled(true).await.status().is_success());
        let mut viewer = open_viewer(&admin).await.expect("viewer should open");
        viewer
            .send(tungstenite::Message::Text(r#"{"visible":"pc-01"}"#.into()))
            .await
            .expect("report should send");
        assert!(closed_by_admin(&mut viewer).await);
    }

    #[tokio::test]
    async fn tiles_list_every_visible_pc_and_say_why_one_has_no_picture() {
        let admin = spawn_screen_monitoring_fixture().await;
        let mut transcript = Transcript::default();
        let [pc01, pc02, _] = ScreenMonitoringFixture::MACS;
        // Off: no Screens page, so no tile list either.
        let refused = admin.tiles().await.status().as_u16();
        transcript.note("tiles while off", refused);
        assert_eq!(refused, 403);
        assert!(admin.set_enabled(true).await.status().is_success());
        sqlx::query("UPDATE pcs SET visible = 0 WHERE id = 'pc-04'")
            .execute(&admin.pool)
            .await
            .expect("pc-04 hidden");

        // pc-01 reports support, pc-02 is an older Client, pc-03 never came
        // online, pc-04 is hidden from the shop.
        admin.heartbeat_as(pc01, true).await;
        admin.heartbeat_as(pc02, false).await;
        let tiles: serde_json::Value = admin.tiles().await.json().await.expect("tiles JSON");
        transcript.note("tiles", &tiles);
        assert_eq!(
            tiles,
            serde_json::json!([
                { "pc_id": "pc-01", "name": "PC 01", "feed": "available" },
                { "pc_id": "pc-02", "name": "PC 02", "feed": "client_needs_update" },
                { "pc_id": "pc-03", "name": "PC 03", "feed": "offline" },
            ])
        );

        // The older Client updates: its next heartbeat reports support.
        admin.heartbeat_as(pc02, true).await;
        let tiles: serde_json::Value = admin.tiles().await.json().await.expect("tiles JSON");
        transcript.note("tiles after pc-02 reports support", &tiles);
        transcript.write("tiles");
        assert_eq!(tiles[1]["feed"], "available");
    }
}
