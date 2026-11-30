//! Screen Monitoring relay (ADR-0094), thin slice (#53).
//!
//! A Client holds one capture socket on `:3210` and is told `grid` while any
//! viewer is watching and `off` otherwise; it sends Screen Frames up as binary
//! JPEG messages. The Screens page holds one viewer socket on `:8080` and
//! receives every PC's frames, each prefixed with its PC id.
//!
//! Screen Frames live only in this process's memory, in a small broadcast
//! ring; nothing is written to SQLite or disk.

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        FromRef, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, watch};

use crate::{auth::OwnerTokens, db, web_admin::OwnerSession};

/// Largest Screen Frame the capture socket accepts. Set as the socket's
/// message and frame limit, because the library default is 64 MiB.
const MAX_FRAME_BYTES: usize = 512 * 1024;

/// Frames buffered per viewer before the oldest are dropped.
const FRAME_RING: usize = 8;

/// The in-memory hub shared by both servers: viewer count down to Clients,
/// Screen Frames up to viewers.
#[derive(Clone)]
pub struct ScreenFeeds {
    viewers: watch::Sender<usize>,
    frames: broadcast::Sender<(String, Bytes)>,
}

impl Default for ScreenFeeds {
    fn default() -> Self {
        Self {
            viewers: watch::Sender::new(0),
            frames: broadcast::channel(FRAME_RING).0,
        }
    }
}

/// Decrements the viewer count when a viewer socket ends, however it ends.
struct ViewerGuard(watch::Sender<usize>);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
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

async fn capture_socket(
    State(state): State<CaptureState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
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

/// Tell the Client `grid` or `off` as viewers come and go, and publish every
/// binary message it sends as that PC's newest Screen Frame.
async fn relay_capture(mut socket: WebSocket, pc_id: String, feeds: ScreenFeeds) {
    let mut viewers = feeds.viewers.subscribe();
    loop {
        let wanted = if *viewers.borrow_and_update() > 0 {
            "grid"
        } else {
            "off"
        };
        if socket.send(Message::Text(wanted.into())).await.is_err() {
            return;
        }
        // Wait for either a viewer change (resend the wanted state) or a frame.
        loop {
            tokio::select! {
                changed = viewers.changed() => {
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
struct ViewerState {
    pool: SqlitePool,
    owner_tokens: OwnerTokens,
    feeds: ScreenFeeds,
}

impl FromRef<ViewerState> for OwnerTokens {
    fn from_ref(state: &ViewerState) -> Self {
        state.owner_tokens.clone()
    }
}

impl FromRef<ViewerState> for SqlitePool {
    fn from_ref(state: &ViewerState) -> Self {
        state.pool.clone()
    }
}

/// The `:8080` viewer route, merged into the Web Admin server.
pub fn viewer_router(pool: SqlitePool, owner_tokens: OwnerTokens, feeds: ScreenFeeds) -> Router {
    Router::new()
        .route("/web-admin/screens/feed", get(viewer_socket))
        .with_state(ViewerState {
            pool,
            owner_tokens,
            feeds,
        })
}

async fn viewer_socket(
    State(state): State<ViewerState>,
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
    ws.on_upgrade(move |socket| relay_viewer(socket, state.feeds))
}

/// Forward every Screen Frame as `[id length: u8][PC id][JPEG]`.
async fn relay_viewer(mut socket: WebSocket, feeds: ScreenFeeds) {
    let mut frames = feeds.frames.subscribe();
    feeds.viewers.send_modify(|count| *count += 1);
    let _guard = ViewerGuard(feeds.viewers.clone());
    loop {
        tokio::select! {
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
