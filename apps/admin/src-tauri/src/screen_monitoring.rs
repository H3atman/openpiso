//! Screen Monitoring relay (ADR-0094).
//!
//! A shop-wide switch in Settings, off by default, gates everything. While it
//! is on and an Owner has the Screens page open, every PC is wanted at `grid`;
//! otherwise `off`. The wanted state rides on every per-PC event stream update
//! and every heartbeat response ([`ScreenFeeds::wanted`]). A Client told
//! `grid` opens a capture socket on `:3210`, is told the tier or `off` down
//! it, and sends Screen Frames up as binary JPEG messages. The Screens page
//! holds one viewer socket on `:8080` and receives every PC's frames, each
//! prefixed with its PC id.
//!
//! Screen Frames live only in this process's memory, in a small broadcast
//! ring; nothing is written to SQLite or disk. Watching writes no Audit Log
//! entry; flipping the switch does.

use std::sync::{Arc, Mutex, PoisonError};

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

/// Frames buffered per viewer before the oldest are dropped.
const FRAME_RING: usize = 8;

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

#[derive(Default)]
struct Watching {
    enabled: bool,
    viewers: usize,
}

/// The in-memory hub shared by both servers: the switch and viewer count
/// decide the wanted state, Screen Frames flow up to viewers.
#[derive(Clone)]
pub struct ScreenFeeds {
    watching: Arc<Mutex<Watching>>,
    wanted: watch::Sender<ScreenCapture>,
    frames: broadcast::Sender<(String, Bytes)>,
}

impl ScreenFeeds {
    /// A hub with the switch off.
    pub fn off() -> Self {
        Self {
            watching: Arc::default(),
            wanted: watch::Sender::new(ScreenCapture::Off),
            frames: broadcast::channel(FRAME_RING).0,
        }
    }

    /// The hub with the stored switch.
    pub async fn load(pool: &SqlitePool) -> AppResult<Self> {
        let feeds = Self::off();
        let enabled = db::screen_monitoring::enabled(pool).await?;
        feeds.update(|watching| watching.enabled = enabled);
        Ok(feeds)
    }

    /// What `pc_id` should capture right now. Every online PC is wanted while
    /// anyone watches; per-tile visibility comes later.
    pub fn wanted(&self, _pc_id: &str) -> ScreenCapture {
        *self.wanted.borrow()
    }

    /// Wakes whenever the wanted state may have changed for any PC.
    pub fn changes(&self) -> watch::Receiver<ScreenCapture> {
        self.wanted.subscribe()
    }

    fn enabled(&self) -> bool {
        self.watching
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .enabled
    }

    fn update(&self, change: impl FnOnce(&mut Watching)) {
        let mut watching = self.watching.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut watching);
        let next = if watching.enabled && watching.viewers > 0 {
            ScreenCapture::Grid
        } else {
            ScreenCapture::Off
        };
        self.wanted
            .send_if_modified(|wanted| std::mem::replace(wanted, next) != next);
    }
}

/// Decrements the viewer count when a viewer socket ends, however it ends.
struct ViewerGuard(ScreenFeeds);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0
            .update(|watching| watching.viewers = watching.viewers.saturating_sub(1));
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
    let mut changes = feeds.changes();
    loop {
        changes.borrow_and_update();
        let wanted = feeds.wanted(&pc_id);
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
        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() { return; }
                    break;
                }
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

/// The `:8080` routes, merged into the Web Admin server: the Settings switch
/// and the viewer socket.
pub fn owner_router(pool: SqlitePool, owner_tokens: OwnerTokens, feeds: ScreenFeeds) -> Router {
    Router::new()
        .route(
            "/web-admin/screen-monitoring",
            get(get_switch).put(set_switch),
        )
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

/// Forward every Screen Frame as `[id length: u8][PC id][JPEG]` until the
/// viewer leaves or the switch goes off.
async fn relay_viewer(mut socket: WebSocket, feeds: ScreenFeeds) {
    let mut frames = feeds.frames.subscribe();
    let mut changes = feeds.changes();
    feeds.update(|watching| watching.viewers += 1);
    let _guard = ViewerGuard(feeds.clone());
    loop {
        // With this viewer counted, `off` can only mean the switch is off.
        if *changes.borrow_and_update() == ScreenCapture::Off {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { return },
            frame = frames.recv() => match frame {
                Ok((pc_id, jpeg)) => {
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
        let frame = match tokio::time::timeout(WAIT, viewer.next()).await {
            Ok(Some(Ok(tungstenite::Message::Binary(frame)))) => frame,
            other => panic!("expected a frame, got {other:?}"),
        };
        assert_eq!(&frame[..], b"\x05pc-01jpeg");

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

        let _viewer = open_viewer(&admin).await.expect("viewer should open");
        // Overflow the shared queue (128) in one synchronous burst, so this
        // stream's receiver falls behind and the queue drops messages for it.
        let pc = crate::db::pc(&admin.pool, "pc-01").await.expect("pc-01");
        for _ in 0..300 {
            admin.events.publish_pc_updated(pc.clone());
        }
        let heartbeat = wanted(&admin.heartbeat().await);
        let events_until_grid = stream.until("grid").await;
        transcript.note("heartbeat after the burst", &heartbeat);
        transcript.note("stream events read until grid", events_until_grid);
        transcript.write("lagging-stream");
        assert_eq!(heartbeat, "grid");
    }
}
