//! Screen Monitoring capture session (ADR-0094).
//!
//! The Admin puts the wanted capture state (`off` or `grid`) on every event
//! stream update and heartbeat response; [`follow`] records it. While it is
//! `grid` the Client opens one outbound WebSocket to the Admin's
//! `/api/screen/capture` (it opens no listener), and the Admin repeats the
//! tier or says `off` down that socket. While told `grid`, a capture thread
//! takes the next frame from a [`FrameSource`], shrinks it to about 480 px
//! wide, encodes it as JPEG, and the socket sends it as one binary Screen
//! Frame. Capture stops on `off`, from either path, and when the socket
//! drops. Nothing is written to disk. There is no Client UI.

// Only Windows has a frame source, so off Windows the session is unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

use crate::{client_connection::IdentityMac, state::SharedState};

/// Grid tier: about 2 fps, about 480 px wide.
const GRID_INTERVAL: Duration = Duration::from_millis(500);
const GRID_WIDTH: u32 = 480;
const JPEG_QUALITY: u8 = 70;
/// Pause before reopening a capture socket that dropped while still wanted.
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// The capture state the Admin wants from this PC. A tier this Client does
/// not know reads as `off`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCapture {
    Grid,
    #[default]
    #[serde(other)]
    Off,
}

/// Record the wanted state from an event stream update or heartbeat.
pub(crate) fn follow(shared: &SharedState, wanted: ScreenCapture) {
    shared
        .screen_capture
        .send_if_modified(|current| std::mem::replace(current, wanted) != wanted);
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
    fn next_frame(&mut self) -> Result<&Frame, String>;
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
    F: Fn() -> Result<S, String> + Clone + Send + 'static,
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

async fn connect(server_url: &str, mac: &IdentityMac) -> Result<Socket, String> {
    let base = server_url.trim_end_matches('/');
    let ws_base = base
        .strip_prefix("http://")
        .map(|rest| format!("ws://{rest}"))
        .unwrap_or_else(|| base.to_owned());
    let mut request = format!("{ws_base}/api/screen/capture")
        .into_client_request()
        .map_err(|error| error.to_string())?;
    if let Some(mac) = mac {
        let value = mac.parse().map_err(|_| "invalid MAC header".to_owned())?;
        request.headers_mut().insert("x-openpiso-mac", value);
    }
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|error| error.to_string())?;
    Ok(socket)
}

/// Send frames while the Admin says `grid` on the socket, until either path
/// says `off` or the socket ends; then stop the capture thread.
async fn capture_while_connected<S, F>(
    socket: Socket,
    wanted: &mut watch::Receiver<ScreenCapture>,
    open_source: F,
) where
    S: FrameSource + 'static,
    F: Fn() -> Result<S, String> + Send + 'static,
{
    let capturing = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    // Capacity 1: a frame the socket has not taken yet is replaced by skipping
    // the next one, so nothing queues behind a slow link.
    let (frames_tx, mut frames) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    {
        let (capturing, stop) = (capturing.clone(), stop.clone());
        std::thread::spawn(move || capture_loop(open_source, &capturing, &stop, &frames_tx));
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
                Some(Ok(Message::Text(tier))) => match tier.as_str() {
                    "grid" => capturing.store(true, Ordering::Relaxed),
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

/// The blocking capture thread. Opens the source only while capturing and
/// drops it as soon as capture is off or the session stops.
fn capture_loop<S, F>(
    open_source: F,
    capturing: &AtomicBool,
    stop: &AtomicBool,
    frames: &tokio::sync::mpsc::Sender<Vec<u8>>,
) where
    S: FrameSource,
    F: Fn() -> Result<S, String>,
{
    let mut source: Option<S> = None;
    while !stop.load(Ordering::Relaxed) {
        if !capturing.load(Ordering::Relaxed) {
            source = None;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let started = Instant::now();
        if source.is_none() {
            match open_source() {
                Ok(opened) => source = Some(opened),
                Err(error) => tracing::warn!("screen capture source unavailable: {error}"),
            }
        }
        if let Some(active) = source.as_mut() {
            match active.next_frame().and_then(encode_grid) {
                Ok(jpeg) => {
                    let _ = frames.try_send(jpeg);
                }
                Err(error) => {
                    tracing::warn!("screen capture frame failed: {error}");
                    source = None;
                }
            }
        }
        std::thread::sleep(GRID_INTERVAL.saturating_sub(started.elapsed()));
    }
}

/// Shrink by an integer box filter to at most [`GRID_WIDTH`] wide and encode
/// as JPEG.
fn encode_grid(frame: &Frame) -> Result<Vec<u8>, String> {
    let step = frame.width.div_ceil(GRID_WIDTH).max(1) as usize;
    let source_width = frame.width as usize;
    let (width, height) = (source_width / step, frame.height as usize / step);
    let samples = (step * step) as u32;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let (mut red, mut green, mut blue) = (0u32, 0u32, 0u32);
            for dy in 0..step {
                let row = (y * step + dy) * source_width * 4;
                for dx in 0..step {
                    let pixel = row + (x * step + dx) * 4;
                    blue += u32::from(frame.bgra[pixel]);
                    green += u32::from(frame.bgra[pixel + 1]);
                    red += u32::from(frame.bgra[pixel + 2]);
                }
            }
            rgb.extend([
                (red / samples) as u8,
                (green / samples) as u8,
                (blue / samples) as u8,
            ]);
        }
    }
    let (Ok(width), Ok(height)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err("frame too large to encode".to_owned());
    };
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY)
        .encode(&rgb, width, height, jpeg_encoder::ColorType::Rgb)
        .map_err(|error| error.to_string())?;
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

    use super::{Frame, FrameSource};

    pub(crate) struct DesktopDuplication {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging: Option<(ID3D11Texture2D, u32, u32)>,
        frame: Frame,
    }

    fn message(error: windows::core::Error) -> String {
        error.message()
    }

    impl DesktopDuplication {
        pub(crate) fn open() -> Result<Self, String> {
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
                .map_err(message)?;
                let device: ID3D11Device = device.ok_or("no Direct3D device")?;
                let context = context.ok_or("no Direct3D context")?;
                let adapter = device
                    .cast::<IDXGIDevice>()
                    .map_err(message)?
                    .GetAdapter()
                    .map_err(message)?;
                let output = adapter
                    .EnumOutputs(0)
                    .map_err(message)?
                    .cast::<IDXGIOutput1>()
                    .map_err(message)?;
                let duplication = output.DuplicateOutput(&device).map_err(message)?;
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
        unsafe fn copy(&mut self, resource: &IDXGIResource) -> Result<(), String> {
            unsafe {
                let texture = resource.cast::<ID3D11Texture2D>().map_err(message)?;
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
                            .map_err(message)?;
                        let created = created.ok_or("no staging texture")?;
                        self.staging = Some((created.clone(), width, height));
                        created
                    }
                };
                self.context.CopyResource(&staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(message)?;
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
        fn next_frame(&mut self) -> Result<&Frame, String> {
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
                    Err(error) => return Err(message(error)),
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
        fn next_frame(&mut self) -> Result<&Frame, String> {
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
}
