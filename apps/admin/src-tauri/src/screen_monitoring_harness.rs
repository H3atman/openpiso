// Test-harness feature only, never shipped: panics are harness failures.
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! A test Admin for Screen Monitoring (ADR-0094): the real `:3210` client API
//! and the real `:8080` Screen Monitoring routes on two loopback ports,
//! sharing one hub, with `pc-01`, `pc-02` and `pc-03` bound to
//! [`ScreenMonitoringFixture::MACS`] (`pc-04` stays unbound) and a live Owner
//! Session. Tests act only through HTTP and WebSockets.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::Router;

use crate::{
    account_login_throttle::AccountLoginThrottle,
    auth::{AccountTokens, OwnerTokens},
    diagnostic_request::DiagnosticRequestRegistry,
    events::EventHub,
    guard_poll::GuardRegistry,
    screen_monitoring::{self, ScreenFeeds},
    server::router_with_throttle,
    sessions::SessionStore,
    test_utils,
};

pub struct ScreenMonitoringFixture {
    /// Base URL of the client/device API (`:3210` in production).
    pub api_url: String,
    /// Base URL of the owner server (`:8080` in production); also the exact
    /// `Origin` the Web Admin sends.
    pub owner_url: String,
    /// `Cookie` header value carrying the Owner Session.
    pub owner_cookie: String,
    pub csrf: String,
    /// How far the Owner Session clock runs ahead of real time.
    owner_clock_ahead: Arc<Mutex<Duration>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) events: EventHub,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) pool: sqlx::SqlitePool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) feeds: ScreenFeeds,
    servers: [tokio::task::JoinHandle<()>; 2],
}

impl Drop for ScreenMonitoringFixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

impl ScreenMonitoringFixture {
    /// The bound MAC of `pc-01`, the PC the stand-in Client speaks for.
    pub const MAC: &'static str = Self::MACS[0];

    /// The bound MACs of `pc-01`, `pc-02` and `pc-03`.
    pub const MACS: [&'static str; 3] = [
        "02:00:00:00:55:01",
        "02:00:00:00:55:02",
        "02:00:00:00:55:03",
    ];

    /// A heartbeat as `pc-01` from a Client that supports Screen Monitoring,
    /// returning the response body.
    pub async fn heartbeat(&self) -> serde_json::Value {
        self.heartbeat_as(Self::MAC, true).await
    }

    /// A heartbeat as the PC bound to `mac`. `supported: false` is an older
    /// Client that does not report Screen Monitoring support.
    pub async fn heartbeat_as(&self, mac: &str, supported: bool) -> serde_json::Value {
        let mut body = serde_json::json!({ "hostname": "stand-in", "client_version": "0.0.0" });
        if supported {
            body["screen_monitoring_supported"] = true.into();
        }
        let response = reqwest::Client::new()
            .post(format!("{}/api/identity/heartbeat", self.api_url))
            .header("X-OpenPiso-Mac", mac)
            .json(&body)
            .send()
            .await
            .expect("heartbeat should complete");
        assert!(
            response.status().is_success(),
            "heartbeat: {}",
            response.status()
        );
        response.json().await.expect("heartbeat should be JSON")
    }

    /// Flip the Settings switch the way the Web Admin does.
    pub async fn set_enabled(&self, enabled: bool) -> reqwest::Response {
        reqwest::Client::new()
            .put(format!("{}/web-admin/screen-monitoring", self.owner_url))
            .header("Cookie", &self.owner_cookie)
            .header("Origin", &self.owner_url)
            .header("X-CSRF-Token", &self.csrf)
            .json(&serde_json::json!({ "enabled": enabled }))
            .send()
            .await
            .expect("switch request should complete")
    }

    /// `GET /web-admin/screens`, the Screens page's tile list.
    pub async fn tiles(&self) -> reqwest::Response {
        reqwest::Client::new()
            .get(format!("{}/web-admin/screens", self.owner_url))
            .header("Cookie", &self.owner_cookie)
            .send()
            .await
            .expect("tiles request should complete")
    }

    /// Move the Owner Session clock forward, as if `by` passed with no human
    /// input.
    pub fn advance_owner_clock(&self, by: Duration) {
        *self.owner_clock_ahead.lock().unwrap() += by;
    }

    /// The viewer socket URL, `ws://` form.
    pub fn feed_url(&self) -> String {
        format!("{}/web-admin/screens/feed", self.owner_url).replacen("http://", "ws://", 1)
    }

    /// The capture socket URL, `ws://` form.
    pub fn capture_url(&self) -> String {
        format!("{}/api/screen/capture", self.api_url).replacen("http://", "ws://", 1)
    }
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("harness listener should bind");
    let address = listener.local_addr().expect("listener address");
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("harness server should run");
    });
    (format!("http://{address}"), server)
}

/// Start a fresh test Admin. Screen Monitoring is off, as on a fresh database.
pub async fn spawn_screen_monitoring_fixture() -> ScreenMonitoringFixture {
    let pool = test_utils::mem_test_pool().await;
    for (pc_id, mac) in ["pc-01", "pc-02", "pc-03"]
        .into_iter()
        .zip(ScreenMonitoringFixture::MACS)
    {
        sqlx::query("UPDATE pcs SET mac_address = ? WHERE id = ?")
            .bind(mac)
            .bind(pc_id)
            .execute(&pool)
            .await
            .expect("PC should bind");
    }
    let feeds = ScreenFeeds::load(&pool).await.expect("switch should load");
    let events = EventHub::without_ui();
    let api = router_with_throttle(
        pool.clone(),
        events.clone(),
        AccountTokens::default(),
        SessionStore::default(),
        AccountLoginThrottle::default(),
        GuardRegistry::new(),
        crate::forwarded_log::test_forwarded_log(),
        DiagnosticRequestRegistry::new(),
        crate::pending_pc::PendingPcRegistry::new(),
        feeds.clone(),
    );
    let owner_clock_ahead = Arc::new(Mutex::new(Duration::ZERO));
    let ahead = owner_clock_ahead.clone();
    let owner_tokens =
        OwnerTokens::with_clock(Arc::new(move || Instant::now() + *ahead.lock().unwrap()));
    let grant = owner_tokens.issue().await;
    let owner = screen_monitoring::owner_router(pool.clone(), owner_tokens, feeds.clone());
    let (api_url, api_server) = serve(api).await;
    let (owner_url, owner_server) = serve(owner).await;
    ScreenMonitoringFixture {
        api_url,
        owner_url,
        owner_cookie: format!("op_owner={}", grant.token),
        csrf: grant.csrf,
        owner_clock_ahead,
        events,
        pool,
        feeds,
        servers: [api_server, owner_server],
    }
}
