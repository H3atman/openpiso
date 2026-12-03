//! Screen Monitoring capture session (ADR-0094).
//!
//! The Admin puts the wanted capture state (`off`, `grid`, or `enlarged`) on
//! every event stream update and heartbeat response; [`follow`] records it.
//! While it is not `off` the Client opens one outbound WebSocket to the
//! Admin's `/api/screen/capture` (it opens no listener), and the Admin tells
//! the tier, again on every change, or says `off` down that socket. A capture
//! thread takes the next frame from a [`FrameSource`] at the told tier's rate,
//! shrinks it to the tier's width, encodes it as JPEG, and the socket sends it
//! as one binary Screen Frame; a tier change keeps the socket. Capture stops
//! on `off`, from either path, and when the socket drops. Nothing is written
//! to disk. There is no Client UI.

// Only Windows has a frame source, so off Windows the session is unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

use crate::{client_connection::IdentityMac, state::SharedState};

const JPEG_QUALITY: u8 = 70;
/// Pause before reopening a capture socket that dropped while still wanted.
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// The capture state the Admin wants from this PC. A tier this Client does
/// not know reads as `off`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCapture {
    Grid,
    Enlarged,
    #[default]
    #[serde(other)]
    Off,
}

impl ScreenCapture {
    /// The frame interval and widest frame of a tier, or `None` for `off`.
    /// Grid: about 2 fps at 480 px; enlarged: about 10 fps at 1280 px.
    fn pace(self) -> Option<(Duration, u32)> {
        match self {
            Self::Off => None,
            Self::Grid => Some((Duration::from_millis(500), 480)),
            Self::Enlarged => Some((Duration::from_millis(100), 1280)),
        }
    }
}

/// Record the wanted state from an event stream update or heartbeat.
pub(crate) fn follow(shared: &SharedState, wanted: ScreenCapture) {
    shared
        .screen_capture
        .send_if_modified(|current| std::mem::replace(current, wanted) != wanted);
}

/// Why a capture step failed. Logged; the session retries on its own.
#[derive(Debug)]
pub(crate) enum CaptureError {
    /// The capture socket could not be requested or opened.
    Socket(tokio_tungstenite::tungstenite::Error),
    /// The identity MAC does not fit an HTTP header.
    InvalidMac,
    /// A frame wider or taller than JPEG allows (65535 px).
    FrameTooLarge,
    Encode(jpeg_encoder::EncodingError),
    #[cfg(windows)]
    Windows(windows::core::Error),
    /// Direct3D returned success without the object it was asked for.
    #[cfg(windows)]
    Missing(&'static str),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Socket(error) => write!(f, "capture socket: {error}"),
            Self::InvalidMac => f.write_str("invalid MAC header"),
            Self::FrameTooLarge => f.write_str("frame too large to encode"),
            Self::Encode(error) => write!(f, "JPEG encode: {error}"),
            #[cfg(windows)]
            Self::Windows(error) => f.write_str(&error.message()),
            #[cfg(windows)]
            Self::Missing(what) => write!(f, "no {what}"),
        }
    }
}

/// One captured desktop image: tightly packed BGRA, `width * height * 4` bytes.
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// The one seam of the capture session: something that yields the current
/// picture of the primary display. Desktop Duplication on Windows; a fake in
/// tests.
pub(crate) trait FrameSource {
    fn next_frame(&mut self) -> Result<&Frame, CaptureError>;
}

/// Run the capture session for the Client's lifetime.
pub(crate) async fn run(shared: Arc<SharedState>, boot_mac: IdentityMac) {
    #[cfg(windows)]
    run_with(
        shared,
        boot_mac,
        desktop_duplication::DesktopDuplication::open,
    )
    .await;
    #[cfg(not(windows))]
    let _ = (shared, boot_mac);
}

/// Open the capture socket whenever the Admin wants a picture, and keep it
/// only while it does. `open_source` runs on the capture thread, because a
/// Windows source is not `Send`.
async fn run_with<S, F>(shared: Arc<SharedState>, boot_mac: IdentityMac, open_source: F)
where
    S: FrameSource + 'static,
    F: Fn() -> Result<S, CaptureError> + Clone + Send + 'static,
{
    let mut wanted = shared.screen_capture.subscribe();
    loop {
        if wanted
            .wait_for(|wanted| *wanted != ScreenCapture::Off)
            .await
            .is_err()
        {
            return;
        }
        let server_url = shared.config.read().await.server_url.clone();
        let mac = crate::client_connection::resolve_request_mac(&boot_mac, &server_url);
        match connect(&server_url, &mac).await {
            Ok(socket) => capture_while_connected(socket, &mut wanted, open_source.clone()).await,
            Err(error) => tracing::debug!("screen capture socket unavailable: {error}"),
        }
        // Still wanted after a drop: retry, but not before the delay.
        let _ = tokio::time::timeout(
            RECONNECT_DELAY,
            wanted.wait_for(|wanted| *wanted == ScreenCapture::Off),
        )
        .await;
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(server_url: &str, mac: &IdentityMac) -> Result<Socket, CaptureError> {
    let base = server_url.trim_end_matches('/');
    let ws_base = base
        .strip_prefix("http://")
        .map(|rest| format!("ws://{rest}"))
        .unwrap_or_else(|| base.to_owned());
    let mut request = format!("{ws_base}/api/screen/capture")
        .into_client_request()
        .map_err(CaptureError::Socket)?;
    if let Some(mac) = mac {
        let value = mac.parse().map_err(|_| CaptureError::InvalidMac)?;
        request.headers_mut().insert("x-openpiso-mac", value);
    }
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(CaptureError::Socket)?;
    Ok(socket)
}

/// Send frames at the tier the Admin tells on the socket, until either path
/// says `off` or the socket ends; then stop the capture thread.
async fn capture_while_connected<S, F>(
    socket: Socket,
    wanted: &mut watch::Receiver<ScreenCapture>,
    open_source: F,
) where
    S: FrameSource + 'static,
    F: Fn() -> Result<S, CaptureError> + Send + 'static,
{
    let tier = Arc::new(Mutex::new(ScreenCapture::Off));
    let stop = Arc::new(AtomicBool::new(false));
    // Capacity 1: a frame the socket has not taken yet is replaced by skipping
    // the next one, so nothing queues behind a slow link.
    let (frames_tx, mut frames) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    {
        let (tier, stop) = (tier.clone(), stop.clone());
        std::thread::spawn(move || capture_loop(open_source, &tier, &stop, &frames_tx));
    }

    let (mut write, mut read) = socket.split();
    loop {
        tokio::select! {
            changed = wanted.changed() => {
                if changed.is_err() || *wanted.borrow() == ScreenCapture::Off {
                    let _ = write.send(Message::Close(None)).await;
                    break;
                }
            }
            message = read.next() => match message {
                Some(Ok(Message::Text(told))) => match serde_json::from_value(told.as_str().into()) {
                    Ok(told @ (ScreenCapture::Grid | ScreenCapture::Enlarged)) => {
                        *tier.lock().unwrap_or_else(PoisonError::into_inner) = told;
                    }
                    _ => break,
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            Some(jpeg) = frames.recv() => {
                if write.send(Message::Binary(jpeg.into())).await.is_err() {
                    break;
                }
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
}

/// The blocking capture thread, paced by the told tier. Opens the source
/// only while capturing and drops it as soon as capture is off or the
/// session stops.
fn capture_loop<S, F>(
    open_source: F,
    tier: &Mutex<ScreenCapture>,
    stop: &AtomicBool,
    frames: &tokio::sync::mpsc::Sender<Vec<u8>>,
) where
    S: FrameSource,
    F: Fn() -> Result<S, CaptureError>,
{
    let mut source: Option<S> = None;
    while !stop.load(Ordering::Relaxed) {
        let pace = tier.lock().unwrap_or_else(PoisonError::into_inner).pace();
        let Some((interval, max_width)) = pace else {
            source = None;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        let started = Instant::now();
        if source.is_none() {
            match open_source() {
                Ok(opened) => source = Some(opened),
                Err(error) => tracing::warn!("screen capture source unavailable: {error}"),
            }
        }
        if let Some(active) = source.as_mut() {
            match active
                .next_frame()
                .and_then(|frame| encode(frame, max_width))
            {
                Ok(jpeg) => {
                    let _ = frames.try_send(jpeg);
                }
                Err(error) => {
                    tracing::warn!("screen capture frame failed: {error}");
                    source = None;
                }
            }
        }
        std::thread::sleep(interval.saturating_sub(started.elapsed()));
    }
}

/// Shrink by averaging each output pixel's source box to at most
/// `max_width` wide (never enlarging), keeping the aspect ratio, and encode
/// as JPEG.
fn encode(frame: &Frame, max_width: u32) -> Result<Vec<u8>, CaptureError> {
    let (source_width, source_height) = (frame.width as usize, frame.height as usize);
    let width = source_width.min(max_width as usize);
    let height = source_height * width / source_width.max(1);
    if width == source_width {
        return jpeg(
            &frame.bgra,
            frame.width,
            frame.height,
            jpeg_encoder::ColorType::Bgra,
        );
    }
    // The source span `[start, end)` behind output index `i` of `out`.
    let span = |i: usize, out: usize, source: usize| {
        let start = i * source / out;
        start..((i + 1) * source / out).max(start + 1)
    };
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let rows = span(y, height, source_height);
        for x in 0..width {
            let columns = span(x, width, source_width);
            let (mut red, mut green, mut blue) = (0u32, 0u32, 0u32);
            for row in rows.clone() {
                let line = &frame.bgra[(row * source_width + columns.start) * 4
                    ..(row * source_width + columns.end) * 4];
                for [b, g, r, _] in line.as_chunks::<4>().0 {
                    blue += u32::from(*b);
                    green += u32::from(*g);
                    red += u32::from(*r);
                }
            }
            let samples = (rows.len() * columns.len()) as u32;
            rgb.extend([
                (red / samples) as u8,
                (green / samples) as u8,
                (blue / samples) as u8,
            ]);
        }
    }
    jpeg(
        &rgb,
        width as u32,
        height as u32,
        jpeg_encoder::ColorType::Rgb,
    )
}

fn jpeg(
    pixels: &[u8],
    width: u32,
    height: u32,
    color: jpeg_encoder::ColorType,
) -> Result<Vec<u8>, CaptureError> {
    let (Ok(width), Ok(height)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(CaptureError::FrameTooLarge);
    };
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY)
        .encode(pixels, width, height, color)
        .map_err(CaptureError::Encode)?;
    Ok(jpeg)
}

/// Windows Desktop Duplication of the primary display, inside the Client
/// process (not the Client Guard, which cannot see the customer's desktop).
#[cfg(windows)]
mod desktop_duplication {
    use windows::{
        core::Interface,
        Win32::{
            Foundation::HMODULE,
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_HARDWARE,
                Direct3D11::{
                    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
                    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
                },
                Dxgi::{
                    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
                    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
                },
            },
        },
    };

    use super::{CaptureError, Frame, FrameSource};

    pub(crate) struct DesktopDuplication {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging: Option<(ID3D11Texture2D, u32, u32)>,
        frame: Frame,
    }

    impl DesktopDuplication {
        pub(crate) fn open() -> Result<Self, CaptureError> {
            let mut device = None;
            let mut context = None;
            // SAFETY: plain Direct3D 11 / DXGI calls with out-pointers to
            // locals; every returned interface is reference counted.
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(CaptureError::Windows)?;
                let device: ID3D11Device =
                    device.ok_or(CaptureError::Missing("Direct3D device"))?;
                let context = context.ok_or(CaptureError::Missing("Direct3D context"))?;
                let adapter = device
                    .cast::<IDXGIDevice>()
                    .map_err(CaptureError::Windows)?
                    .GetAdapter()
                    .map_err(CaptureError::Windows)?;
                let output = adapter
                    .EnumOutputs(0)
                    .map_err(CaptureError::Windows)?
                    .cast::<IDXGIOutput1>()
                    .map_err(CaptureError::Windows)?;
                let duplication = output
                    .DuplicateOutput(&device)
                    .map_err(CaptureError::Windows)?;
                Ok(Self {
                    device,
                    context,
                    duplication,
                    staging: None,
                    frame: Frame {
                        width: 0,
                        height: 0,
                        bgra: Vec::new(),
                    },
                })
            }
        }

        /// Copy the acquired desktop texture into `self.frame` through a
        /// CPU-readable staging texture.
        unsafe fn copy(&mut self, resource: &IDXGIResource) -> Result<(), CaptureError> {
            unsafe {
                let texture = resource
                    .cast::<ID3D11Texture2D>()
                    .map_err(CaptureError::Windows)?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let (width, height) = (desc.Width, desc.Height);
                let staging = match &self.staging {
                    Some((staging, w, h)) if (*w, *h) == (width, height) => staging.clone(),
                    _ => {
                        desc.MipLevels = 1;
                        desc.ArraySize = 1;
                        desc.SampleDesc.Count = 1;
                        desc.SampleDesc.Quality = 0;
                        desc.Usage = D3D11_USAGE_STAGING;
                        desc.BindFlags = 0;
                        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                        desc.MiscFlags = 0;
                        let mut created = None;
                        self.device
                            .CreateTexture2D(&desc, None, Some(&mut created))
                            .map_err(CaptureError::Windows)?;
                        let created = created.ok_or(CaptureError::Missing("staging texture"))?;
                        self.staging = Some((created.clone(), width, height));
                        created
                    }
                };
                self.context.CopyResource(&staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(CaptureError::Windows)?;
                let row_bytes = width as usize * 4;
                self.frame.bgra.clear();
                self.frame.bgra.reserve(row_bytes * height as usize);
                for y in 0..height as usize {
                    let row = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                    self.frame
                        .bgra
                        .extend_from_slice(std::slice::from_raw_parts(row, row_bytes));
                }
                self.context.Unmap(&staging, 0);
                self.frame.width = width;
                self.frame.height = height;
                Ok(())
            }
        }
    }

    impl FrameSource for DesktopDuplication {
        fn next_frame(&mut self) -> Result<&Frame, CaptureError> {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let have_frame = !self.frame.bgra.is_empty();
            // SAFETY: the acquired frame is released before returning, on
            // every path after a successful acquire.
            unsafe {
                match self
                    .duplication
                    .AcquireNextFrame(100, &mut info, &mut resource)
                {
                    // Nothing changed on screen: the last picture is current.
                    Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT && have_frame => {
                        return Ok(&self.frame)
                    }
                    Err(error) => return Err(CaptureError::Windows(error)),
                    Ok(()) => {}
                }
                // A pointer-only update leaves the desktop image unchanged.
                let result = match resource {
                    Some(resource) if info.LastPresentTime != 0 || !have_frame => {
                        self.copy(&resource)
                    }
                    _ => Ok(()),
                };
                let _ = self.duplication.ReleaseFrame();
                result?;
            }
            Ok(&self.frame)
        }
    }
}

#[cfg(test)]
mod tests {
    //! The capture session with a fake frame source against a test Admin (the
    //! real routers), steered by real heartbeat responses.

    use std::sync::atomic::AtomicUsize;

    use openpiso_admin_lib::screen_monitoring_harness::{
        spawn_screen_monitoring_fixture, ScreenMonitoringFixture,
    };
    use tokio_tungstenite::tungstenite;

    use super::*;
    use crate::client_connection::PcResponse;

    /// A grey 960x540 desktop that counts every frame taken.
    struct FakeSource {
        frame: Frame,
        taken: Arc<AtomicUsize>,
    }

    impl FrameSource for FakeSource {
        fn next_frame(&mut self) -> Result<&Frame, CaptureError> {
            self.taken.fetch_add(1, Ordering::SeqCst);
            Ok(&self.frame)
        }
    }

    /// Feed the Client a real heartbeat response, as the heartbeat loop does.
    async fn heartbeat(admin: &ScreenMonitoringFixture, shared: &SharedState) -> ScreenCapture {
        let pc: PcResponse = serde_json::from_value(admin.heartbeat().await).expect("PcResponse");
        follow(shared, pc.screen_capture);
        pc.screen_capture
    }

    /// Heartbeat until the Admin says `want` (the viewer's report is applied
    /// asynchronously), for up to three seconds; returns the last answer.
    async fn heartbeat_until(
        admin: &ScreenMonitoringFixture,
        shared: &SharedState,
        want: ScreenCapture,
    ) -> ScreenCapture {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let seen = heartbeat(admin, shared).await;
            if seen == want || tokio::time::Instant::now() > deadline {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn open_viewer(admin: &ScreenMonitoringFixture) -> Socket {
        let mut request = admin.feed_url().into_client_request().expect("request");
        let headers = request.headers_mut();
        headers.insert("cookie", admin.owner_cookie.parse().expect("cookie"));
        headers.insert("origin", admin.owner_url.parse().expect("origin"));
        let mut viewer = tokio_tungstenite::connect_async(request)
            .await
            .expect("viewer should open")
            .0;
        // pc-01's tile is on screen.
        viewer
            .send(Message::Text(r#"{"visible":["pc-01"]}"#.into()))
            .await
            .expect("visibility report should send");
        viewer
    }

    /// The frame count once it has held still for a second and a half.
    async fn settled(taken: &AtomicUsize) -> usize {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let before = taken.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let after = taken.load(Ordering::SeqCst);
        assert_eq!(before, after, "capture should have stopped");
        after
    }

    async fn next_frame(viewer: &mut Socket) -> Vec<u8> {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), viewer.next())
                .await
                .expect("a frame should arrive")
            {
                Some(Ok(Message::Binary(frame))) => return frame.to_vec(),
                Some(Ok(_)) => {}
                other => panic!("viewer ended: {other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn capture_session_starts_on_grid_and_stops_on_off_and_on_socket_drop() {
        let admin = spawn_screen_monitoring_fixture().await;
        assert!(admin.set_enabled(true).await.status().is_success());
        let shared = Arc::new(SharedState::default());
        shared.config.write().await.server_url = admin.api_url.clone();
        let taken = Arc::new(AtomicUsize::new(0));
        let source_taken = taken.clone();
        let session = tokio::spawn(run_with(
            shared.clone(),
            Some(ScreenMonitoringFixture::MAC.to_owned()),
            move || {
                Ok(FakeSource {
                    frame: Frame {
                        width: 960,
                        height: 540,
                        bgra: vec![128; 960 * 540 * 4],
                    },
                    taken: source_taken.clone(),
                })
            },
        ));

        // Off: nobody watching, so nothing is captured.
        assert_eq!(heartbeat(&admin, &shared).await, ScreenCapture::Off);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(taken.load(Ordering::SeqCst), 0, "no frame while off");

        // Grid: a viewer opens, the next heartbeat says grid, frames flow.
        let mut viewer = open_viewer(&admin).await;
        assert_eq!(
            heartbeat_until(&admin, &shared, ScreenCapture::Grid).await,
            ScreenCapture::Grid
        );
        let frame = next_frame(&mut viewer).await;
        let id_len = usize::from(frame[0]);
        assert_eq!(&frame[1..=id_len], b"pc-01");
        assert_eq!(&frame[1 + id_len..3 + id_len], [0xFF, 0xD8], "a JPEG");

        // Off: the viewer leaves and the next heartbeat says off.
        viewer.close(None).await.expect("viewer should close");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(heartbeat(&admin, &shared).await, ScreenCapture::Off);
        let after_off = settled(&taken).await;

        // Socket drop: watched again, then the switch goes off. The Client
        // still believes grid (no heartbeat since), yet the dropped socket
        // stops capture and the refused reconnect starts none.
        let _viewer = open_viewer(&admin).await;
        assert_eq!(
            heartbeat_until(&admin, &shared, ScreenCapture::Grid).await,
            ScreenCapture::Grid
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while taken.load(Ordering::SeqCst) == after_off {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("capture should restart on grid");
        assert!(admin.set_enabled(false).await.status().is_success());
        settled(&taken).await;
        assert_eq!(*shared.screen_capture.borrow(), ScreenCapture::Grid);
        let refused = tokio_tungstenite::connect_async(admin.capture_url()).await;
        assert!(matches!(refused, Err(tungstenite::Error::Http(_))));

        session.abort();
    }

    /// A TCP forwarder to `target` that counts the connections through it.
    async fn counting_proxy(target: String) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("proxy bind");
        let url = format!("http://{}", listener.local_addr().expect("proxy addr"));
        let opened = Arc::new(AtomicUsize::new(0));
        let count = opened.clone();
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let target = target.clone();
                tokio::spawn(async move {
                    let mut outbound = tokio::net::TcpStream::connect(target)
                        .await
                        .expect("proxy connect");
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
        (url, opened)
    }

    /// A baseline JPEG's width, from its SOF0 header.
    fn jpeg_width(jpeg: &[u8]) -> u16 {
        let at = jpeg
            .windows(2)
            .position(|marker| marker == [0xFF, 0xC0])
            .expect("SOF0 marker");
        u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]])
    }

    async fn report(viewer: &mut Socket, enlarged: Option<&str>) {
        let visible: &[&str] = if enlarged.is_some() { &[] } else { &["pc-01"] };
        let report = serde_json::json!({ "visible": visible, "enlarged": enlarged });
        viewer
            .send(Message::Text(report.to_string().into()))
            .await
            .expect("report should send");
    }

    /// Wait for a frame `width` wide, then the widths of every frame over
    /// two seconds, acknowledging each as the page does.
    async fn widths_at(viewer: &mut Socket, width: u16) -> Vec<u16> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = next_frame(viewer).await;
                ack(viewer).await;
                if jpeg_width(&frame[6..]) == width {
                    return;
                }
            }
        })
        .await
        .expect("a frame of the new width should arrive");
        let mut widths = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let frame = next_frame(viewer).await;
                widths.push(jpeg_width(&frame[6..]));
                ack(viewer).await;
            }
        })
        .await;
        widths
    }

    async fn ack(viewer: &mut Socket) {
        viewer
            .send(Message::Text(r#"{"ack":"pc-01"}"#.into()))
            .await
            .expect("ack should send");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn capture_session_changes_tier_on_its_open_socket() {
        let admin = spawn_screen_monitoring_fixture().await;
        assert!(admin.set_enabled(true).await.status().is_success());
        let shared = Arc::new(SharedState::default());
        let api = admin.api_url.trim_start_matches("http://").to_owned();
        let (proxy_url, sockets_opened) = counting_proxy(api).await;
        shared.config.write().await.server_url = proxy_url;
        let session = tokio::spawn(run_with(
            shared.clone(),
            Some(ScreenMonitoringFixture::MAC.to_owned()),
            || {
                Ok(FakeSource {
                    frame: Frame {
                        width: 1280,
                        height: 720,
                        bgra: vec![128; 1280 * 720 * 4],
                    },
                    taken: Arc::default(),
                })
            },
        ));

        let mut viewer = open_viewer(&admin).await;
        assert_eq!(
            heartbeat_until(&admin, &shared, ScreenCapture::Grid).await,
            ScreenCapture::Grid
        );
        let grid = widths_at(&mut viewer, 480).await;

        report(&mut viewer, Some("pc-01")).await;
        assert_eq!(
            heartbeat_until(&admin, &shared, ScreenCapture::Enlarged).await,
            ScreenCapture::Enlarged
        );
        let enlarged = widths_at(&mut viewer, 1280).await;

        report(&mut viewer, None).await;
        assert_eq!(
            heartbeat_until(&admin, &shared, ScreenCapture::Grid).await,
            ScreenCapture::Grid
        );
        let back = widths_at(&mut viewer, 480).await;
        session.abort();

        // Grid: about 2 fps at 480 px; enlarged: about 10 fps at 1280 px. An
        // unoptimized 1280 px encode takes most of the 100 ms interval, so the
        // enlarged floor leaves room for a loaded test machine.
        assert!(
            grid.iter().all(|&w| w == 480) && (3..=5).contains(&grid.len()),
            "{grid:?}"
        );
        assert!(
            enlarged.iter().all(|&w| w == 1280) && (12..=21).contains(&enlarged.len()),
            "{enlarged:?}"
        );
        assert!(
            back.iter().all(|&w| w == 480) && (3..=5).contains(&back.len()),
            "{back:?}"
        );
        assert_eq!(
            sockets_opened.load(Ordering::SeqCst),
            1,
            "one capture socket throughout"
        );
    }
}
