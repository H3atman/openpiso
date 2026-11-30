//! Screen Monitoring relay (ADR-0094).
//!
//! A shop-wide switch in Settings, off by default, gates everything. While it
//! is on, a PC is wanted at `grid` exactly while some open Screens page
//! reports that PC's tile on screen; otherwise `off`. The wanted state rides
//! on every per-PC event stream update and every heartbeat response
//! ([`ScreenFeeds::wanted`]). A Client told `grid` opens a capture socket on
//! `:3210`, is told the tier or `off` down it, and sends Screen Frames up as
//! binary JPEG messages. The Screens page lists its tiles from
//! `GET /web-admin/screens`, holds one viewer socket on `:8080`, reports its
//! tiles on screen up it, and receives those PCs' frames, each prefixed with
//! its PC id.
//!
//! Screen Frames live only in this process's memory, in a small broadcast
//! ring; nothing is written to SQLite or disk. Which Clients support Screen
//! Monitoring is also memory only, refreshed by every heartbeat. Watching
//! writes no Audit Log entry; flipping the switch does.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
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

/// Frames buffered per viewer before the oldest are dropped: about a second
/// of 50 PCs at 2 fps. The acknowledgement flow (#58) replaces this.
const FRAME_RING: usize = 128;

/// Most tiles one visibility report may name.
const MAX_VISIBLE_TILES: usize = 512;

/// The capture state the Admin wants from a PC. Serialized on the event
/// stream and heartbeat as `screen_capture`; the enlarged tier comes later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCapture {
    Off,
    Grid,
}

impl ScreenCapture {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Grid => "grid",
        }
    }
}

/// Who is watching what: the switch and each open viewer's tiles on screen.
#[derive(Default)]
struct Watching {
    enabled: bool,
    next_viewer: u64,
    viewers: HashMap<u64, HashSet<String>>,
}

/// The wanted state of the whole shop, republished on every change.
#[derive(Clone, Default, PartialEq, Eq)]
struct Wanted {
    enabled: bool,
    grid: BTreeSet<String>,
}

impl Wanted {
    fn capture(&self, pc_id: &str) -> ScreenCapture {
        if self.grid.contains(pc_id) {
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
}

impl ScreenFeeds {
    /// A hub with the switch off.
    pub fn off() -> Self {
        Self {
            watching: Arc::default(),
            wanted: watch::Sender::new(Wanted::default()),
            frames: broadcast::channel(FRAME_RING).0,
            supported: Arc::default(),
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
        let mut set = self.supported.lock().unwrap_or_else(PoisonError::into_inner);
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
        let result = change(&mut watching);
        let next = Wanted {
            enabled: watching.enabled,
            grid: if watching.enabled {
                watching.viewers.values().flatten().cloned().collect()
            } else {
                BTreeSet::new()
            },
        };
        self.wanted
            .send_if_modified(|wanted| std::mem::replace(wanted, next.clone()) != next);
        result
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
    ws.max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| relay_capture(socket, pc_id, state.feeds))
}

/// Tell the Client its wanted tier whenever it changes, and publish every
/// binary message it sends as that PC's newest Screen Frame. On `off` the
/// Admin says so and closes the socket.
async fn relay_capture(mut socket: WebSocket, pc_id: String, feeds: ScreenFeeds) {
    let mut changes = feeds.wanted.subscribe();
    let mut told = None;
    loop {
        let wanted = changes.borrow_and_update().capture(&pc_id);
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
                return;
            }
            told = Some(wanted);
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { return },
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(jpeg))) => {
                    // No receivers is fine: nobody is watching right now.
                    let _ = feeds.frames.send((pc_id.clone(), jpeg));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return,
            },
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
    _session: OwnerSession,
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
    ws.on_upgrade(move |socket| relay_viewer(socket, state.feeds))
}

/// The page's report of its tiles on screen: the whole set, every time it
/// changes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisibilityReport {
    visible: HashSet<String>,
}

/// Forward each Screen Frame of a PC whose tile this viewer has on screen as
/// `[id length: u8][PC id][JPEG]`, until the viewer leaves, sends a report
/// that is not a [`VisibilityReport`], or the switch goes off.
async fn relay_viewer(mut socket: WebSocket, feeds: ScreenFeeds) {
    let mut frames = feeds.frames.subscribe();
    let mut changes = feeds.wanted.subscribe();
    let id = feeds.update(|watching| {
        watching.next_viewer += 1;
        watching.viewers.insert(watching.next_viewer, HashSet::new());
        watching.next_viewer
    });
    let _guard = ViewerGuard(feeds.clone(), id);
    let mut visible = HashSet::new();
    loop {
        if !changes.borrow_and_update().enabled {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { return },
            frame = frames.recv() => match frame {
                Ok((pc_id, jpeg)) => {
                    if !visible.contains(&pc_id) { continue }
                    let id = pc_id.as_bytes();
                    let Ok(id_len) = u8::try_from(id.len()) else { continue };
                    let mut message = Vec::with_capacity(1 + id.len() + jpeg.len());
                    message.push(id_len);
                    message.extend_from_slice(id);
                    message.extend_from_slice(&jpeg);
                    if socket.send(Message::Binary(message.into())).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            },
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    let report = serde_json::from_str::<VisibilityReport>(text.as_str())
                        .ok()
                        .filter(|report| report.visible.len() <= MAX_VISIBLE_TILES);
                    let Some(report) = report else {
                        let _ = socket.send(Message::Close(None)).await;
                        return;
                    };
                    visible = report.visible;
                    feeds.update(|watching| {
                        watching.viewers.insert(id, visible.clone());
                    });
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return,
            },
        }
    }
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
        assert_eq!(wanted_soon(&admin, ScreenMonitoringFixture::MAC, "grid").await, "grid");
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
        assert_eq!(wanted_soon(&admin, ScreenMonitoringFixture::MAC, "grid").await, "grid");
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
        transcript.note("viewer open, no tile on screen: pc-01, pc-02", &nothing_shown);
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
