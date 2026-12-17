use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Serialize, Deserialize};
use std::sync::atomic::Ordering;
use axum::http::{HeaderMap, StatusCode};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use crate::cli::VERSION;
use crate::engine::Shared;
use crate::telemetry::Fan;

#[derive(Clone)]
struct Api {
    shared: Arc<Shared>,
    started: Instant,
}

#[derive(Serialize)]
struct Summary {
    version: &'static str,
    uptime: u64,
    recent_hashrate: f64,
    hashrate: f64,
    display_hashrate: f64,
    raw_hashrate: f64,
    effective_hashrate: f64,
    accepted: u64,
    rejected: u64,
    devices: Vec<Device>,
    remotes: Vec<Remote>,
}

#[derive(Serialize)]
struct Remote {
    found: u64,
    stale: u64,
    submit_errors: u64,
    unknown: u64,
    pending: u64,
    accepted: u64,
    rejected: u64,
    index: usize,
    scanned: u64,
    hashrate: f64,
    display_hashrate: f64,
}

#[derive(Serialize)]
struct Device {
    stale_scanned: u64,
    kernel_ms: Option<f64>,
    name: String,
    bus: String,
    scanned: u64,
    cpu_workers: u64,
    hashrate: f64,
    display_hashrate: f64,
    raw_hashrate: f64,
    effective_hashrate: f64,
    accepted: u64,
    rejected: u64,
    temp: Option<f64>,
    fan: Option<Fan>,
    power: Option<f64>,
    paused: bool,
    recent_hashrate: f64,
    intensity: u32,
    batch: u64,
    batch_capacity: u64,
    thermal_trips: u64,
    status: &'static str,
    candidates: u64,
    filtered: u64,
    canonical_pass_rate: Option<f64>,
    submitted: u64,
    submit_errors: u64,
    dropped: u64,
}

/// Serve `GET /summary` on 127.0.0.1 for as long as the process runs. A busy
/// port costs the API and never the mining.
pub async fn serve(shared: Arc<Shared>, port: u16) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(e) => {
            log::warn!("api on {addr}: {e}");
            return;
        }
    };
    log::info!("api on http://{addr}/summary");
    if let Err(e) = axum::serve(listener, router(shared)).await {
        log::warn!("api on {addr}: {e}");
    }
}

fn router(shared: Arc<Shared>) -> Router {
    Router::new().route("/summary", get(summary)).route("/tune", axum::routing::post(tune)).route("/ratio", axum::routing::post(ratio)).with_state(Api { shared, started: Instant::now() })
}

async fn summary(State(api): State<Api>) -> Json<Summary> {
    let shared = &api.shared;
    let now = Instant::now();
    let (accepted, rejected) = shared.verdicts();
    let mut remote_rates = [0.0; 2];
    let mut display_rates = [0.0; 2];
    let mut remote_counts = [0u64; 2];
    let devices: Vec<Device> = shared
        .meters()
        .iter()
        .map(|meter| {
            let reading = meter.reading();
            let candidates = meter.candidates();
            let filtered = meter.filtered();
            let (rates, recent, counts, display) = meter.rate_snapshot(now);
            for i in 0..2 { remote_rates[i] += rates[i]; display_rates[i] += display[i]; remote_counts[i] += counts[i]; }
            let rate = rates[0] + rates[1];
            Device {
                name: meter.name.clone(),
                bus: meter.bus.clone(),
                scanned: counts[0] + counts[1],
                stale_scanned: meter.stale_scanned(),
                kernel_ms: meter.kernel_ms(),
                cpu_workers: meter.cpu_workers.load(std::sync::atomic::Ordering::Relaxed),
                hashrate: rate,
                display_hashrate: display[0] + display[1],
                raw_hashrate: rate,
                effective_hashrate: meter.effective_rate(),
                accepted: meter.accepted(),
                rejected: meter.rejected(),
                temp: reading.temp,
                fan: reading.fan,
                power: reading.power,
                paused: meter.paused(),
                recent_hashrate: recent,
                intensity: meter.intensity(),
                batch: meter.active_batch.load(Ordering::Relaxed),
                batch_capacity: meter.batch_capacity.load(Ordering::Relaxed),
                thermal_trips: meter.thermal_trips(),
                status: meter.status(),
                candidates,
                filtered,
                canonical_pass_rate: if candidates == 0 { None } else { Some(100.0 * candidates.saturating_sub(filtered) as f64 / candidates as f64) },
                submitted: meter.submitted(),
                submit_errors: meter.submit_errors(),
                dropped: meter.dropped(),
            }
        })
        .collect();
    let total = devices.iter().map(|d| d.hashrate).sum();
    Json(Summary {
        version: VERSION,
        uptime: api.started.elapsed().as_secs(),
        recent_hashrate: devices.iter().map(|d| d.recent_hashrate).sum(),
        hashrate: total,
        display_hashrate: display_rates.iter().sum(),
        raw_hashrate: total,
        effective_hashrate: devices.iter().map(|d| d.effective_hashrate).sum(),
        accepted,
        rejected,
        devices,
        remotes: (0..if shared.is_multi() { 2 } else { 1 }).map(|index| { let [found, stale, submit_errors, accepted, rejected, unknown] = shared.remote_snapshot(index); Remote {
            index, found, stale, submit_errors, accepted, rejected, unknown,
            pending: found.saturating_sub(stale + submit_errors + accepted + rejected + unknown),
            scanned: remote_counts[index],
            hashrate: remote_rates[index],
            display_hashrate: display_rates[index],
        }}).collect(),
    })
}

#[derive(Deserialize)]
struct Tune { device: String, duty: u64, batch: u64, profile: Option<[u32; 5]> }
async fn tune(State(api): State<Api>, headers: HeaderMap, Json(t): Json<Tune>) -> StatusCode {
    let Ok(token) = std::env::var("NUMEN_TUNE_TOKEN") else { return StatusCode::FORBIDDEN; };
    if token.is_empty() || headers.get("x-numen-token").and_then(|v| v.to_str().ok()) != Some(token.as_str()) { return StatusCode::FORBIDDEN; }
    for m in api.shared.meters() {
        if m.name != t.device || !m.name.starts_with("gpu") { continue; }
        let cap = m.batch_capacity.load(Ordering::Relaxed);
        if !(10..=100).contains(&t.duty) || t.duty % 5 != 0 || cap == 0 || t.batch < (cap/8).max(1) || t.batch > cap { return StatusCode::BAD_REQUEST; }
        if let Some([resume, operating, protect, stop, floor]) = t.profile {
            if !((50..=80).contains(&operating) && resume == operating-3 && protect >= operating+5 && protect == stop && stop <= 85 && (10..=100).contains(&floor) && floor % 5 == 0 && t.duty == floor as u64) { return StatusCode::BAD_REQUEST; }
            *m.live_profile.lock().expect("profile lock") = Some([resume, operating, protect, stop, floor]);
        }
        m.tune_duty.store(t.duty, Ordering::Relaxed);
        m.tune_batch.store(t.batch, Ordering::Relaxed);
        return StatusCode::NO_CONTENT;
    }
    StatusCode::NOT_FOUND
}

#[derive(Deserialize)]
struct Ratio { device: String, percent: u64 }
async fn ratio(State(api): State<Api>, headers: HeaderMap, Json(t): Json<Ratio>) -> StatusCode {
    let Ok(token) = std::env::var("NUMEN_TUNE_TOKEN") else { return StatusCode::FORBIDDEN; };
    if token.is_empty() || headers.get("x-numen-token").and_then(|v| v.to_str().ok()) != Some(token.as_str()) { return StatusCode::FORBIDDEN; }
    if t.percent > 100 || !api.shared.is_multi() { return StatusCode::BAD_REQUEST; }
    for m in api.shared.meters() { if m.name == t.device { m.primary_percent.store(t.percent, Ordering::Relaxed); return StatusCode::NO_CONTENT; } }
    StatusCode::NOT_FOUND
}
