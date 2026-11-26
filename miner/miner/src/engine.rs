use numen_kernel::Nonce;
use primitive_types::U256;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use crate::telemetry::{self, Reading, Sensor, TempLimit};

pub struct Candidate {
    pub nonce: Nonce,
    pub work: [u8; 32],
}

/// One slice of work handed to a backend.
pub struct Job {
    pub pre_hash: [u8; 32],
    pub threshold: [u8; 32],
    pub nonce_start: Nonce,
}

pub struct ActiveTask {
    pub pre_hash: [u8; 32],
    pub threshold: [u8; 32],
    pub extranonce: u64,
}

/// How the live link sends a hit upstream.
pub type Submit = Box<dyn Fn(&Arc<Shared>, Share) + Send + Sync>;

/// A hit on its way upstream.
pub struct Share {
    pub meter: Arc<Meter>,
    pub pre_hash: [u8; 32],
    pub nonce: Nonce,
    pub work: [u8; 32],
}

/// One sample a second for the last minute.
const SAMPLES: usize = 60;

/// Nonces one device has scanned, what the upstream made of its shares, and
/// how hot it runs.
pub struct Meter {
    pub name: String,
    pub bus: String,
    scanned: AtomicU64,
    accepted: AtomicU64,
    rejected: AtomicU64,
    candidates: AtomicU64,
    filtered: AtomicU64,
    submitted: AtomicU64,
    submit_errors: AtomicU64,
    dropped: AtomicU64,
    samples: Mutex<Samples>,
    sensor: Option<Sensor>,
    reading: Mutex<Reading>,
    hot_since: Mutex<Option<Instant>>,
    paused: AtomicBool,
    power_hold: AtomicBool,
    intensity: AtomicU64,
    last_adjust: Mutex<Instant>,
    filtered_power: Mutex<Option<f64>>,
    last_temp: Mutex<Option<(Instant, f64)>>,
    rising_fast: AtomicBool,
    reason: Mutex<&'static str>,
}

/// A ring of running counts, oldest at `next`.
struct Samples {
    ring: [(Instant, u64); SAMPLES],
    next: usize,
}

impl Meter {
    fn new(name: String, bus: String, sensor: Option<Sensor>, now: Instant) -> Self {
        Meter {
            name,
            bus,
            scanned: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            candidates: AtomicU64::new(0),
            filtered: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
            submit_errors: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            samples: Mutex::new(Samples { ring: [(now, 0); SAMPLES], next: 0 }),
            sensor,
            reading: Mutex::new(Reading::default()),
            hot_since: Mutex::new(None),
            paused: AtomicBool::new(true),
            power_hold: AtomicBool::new(true),
            intensity: AtomicU64::new(20),
            last_adjust: Mutex::new(now),
            filtered_power: Mutex::new(None),
            last_temp: Mutex::new(None),
            rising_fast: AtomicBool::new(false),
            reason: Mutex::new("STARTING"),
        }
    }

    pub fn add(&self, n: u64) {
        self.scanned.fetch_add(n, Ordering::Relaxed);
    }

    pub fn scanned(&self) -> u64 {
        self.scanned.load(Ordering::Relaxed)
    }

    pub fn candidates(&self) -> u64 { self.candidates.load(Ordering::Relaxed) }
    pub fn filtered(&self) -> u64 { self.filtered.load(Ordering::Relaxed) }
    pub fn submitted(&self) -> u64 { self.submitted.load(Ordering::Relaxed) }
    pub fn submit_errors(&self) -> u64 { self.submit_errors.load(Ordering::Relaxed) }
    pub fn dropped(&self) -> u64 { self.dropped.load(Ordering::Relaxed) }
    pub fn submit_error(&self) { self.submit_errors.fetch_add(1, Ordering::Relaxed); }

    pub fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Relaxed)
    }

    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    pub fn sample(&self, now: Instant) {
        let mut samples = self.samples.lock().expect("sample lock");
        let next = samples.next;
        samples.ring[next] = (now, self.scanned());
        samples.next = (next + 1) % SAMPLES;
    }

    /// Read the sensor and pause or resume the device against `limit`.
    pub fn sense(&self, now: Instant, limit: Option<TempLimit>) {
        let reading = self.sensor.as_ref().map(|s| s.read()).unwrap_or_default();
        *self.reading.lock().expect("reading lock") = reading;
        let Some(limit) = limit else { self.paused.store(false, Ordering::Relaxed); return; };
        let Some(temp) = reading.temp.filter(|t| t.is_finite()) else {
            *self.reason.lock().expect("reason lock") = "SENSOR ERROR";
            if !self.paused.swap(true, Ordering::Relaxed) { log::warn!("{} paused: temperature unavailable", self.name); }
            return;
        };
        {
            let mut previous = self.last_temp.lock().expect("temperature trend");
            if let Some((at, old)) = *previous {
                let dt = now.saturating_duration_since(at).as_secs_f64();
                if dt >= 1.0 {
                    self.rising_fast.store(temp >= 64.0 && (temp - old) / dt >= 1.0, Ordering::Relaxed);
                    *previous = Some((now, temp));
                }
            } else { *previous = Some((now, temp)); }
        }
        let mut hot_since = self.hot_since.lock().expect("heat lock");
        let was_paused = self.paused.load(Ordering::Relaxed);
        let (paused, since) = if temp >= limit.stop { (true, None) } else { telemetry::throttle(was_paused, *hot_since, temp, limit, now) };
        *hot_since = since;
        self.paused.store(paused, Ordering::Relaxed);
        *self.reason.lock().expect("reason lock") = if paused { "COOLING" } else { "READY" };
        if paused && !was_paused {
            log::warn!("{} paused at {temp:.0} C", self.name);
        }
        if was_paused && !paused {
            log::info!("{} resumed at {temp:.0} C", self.name);
        }
    }

    pub fn regulate(&self, ceiling: u32, target_temp: u32, target_power: u32) {
        let r = self.reading();
        let old = self.intensity();
        let hold = if target_power == 0 { false } else {
            match r.power.filter(|p| p.is_finite() && *p >= 0.0) {
                None => true,
                Some(p) if self.power_hold.load(Ordering::Relaxed) => p > target_power as f64 * 0.90,
                Some(p) => p > target_power as f64,
            }
        };
        let was_hold = self.power_hold.swap(hold, Ordering::Relaxed);
        if hold && !was_hold { log::warn!("{} power hold: {:?} W", self.name, r.power); }
        if !hold && was_hold { log::info!("{} power hold released", self.name); }
        // Safety holds are evaluated on every sensor poll; duty changes are slower.
        let mut filtered = self.filtered_power.lock().expect("power filter");
        if let Some(p) = r.power.filter(|p| p.is_finite() && *p >= 0.0) {
            *filtered = Some(filtered.map_or(p, |prev| prev * 0.85 + p * 0.15));
        } else { *filtered = None; }
        let mut last = self.last_adjust.lock().expect("adjust clock");
        if last.elapsed().as_millis() < 1000 { return; }
        *last = Instant::now();
        let high = self.rising_fast.load(Ordering::Relaxed) || r.temp.is_some_and(|t| t >= target_temp as f64)
            || (target_power > 0 && filtered.is_some_and(|p| p > target_power as f64 * 0.95));
        let low = r.temp.is_some_and(|t| t <= target_temp as f64 - 3.0)
            && (target_power == 0 || filtered.is_some_and(|p| p < target_power as f64 * 0.85));
        let next = if self.paused() || high { old.saturating_sub(5).max(1) }
            else if low { old.saturating_add(3) } else { old };
        let next = next.min(ceiling).max(1);
        self.intensity.store(next as u64, Ordering::Relaxed);
    }
    pub fn intensity(&self) -> u32 { self.intensity.load(Ordering::Relaxed) as u32 }
    pub fn status(&self) -> &'static str {
        if self.paused.load(Ordering::Relaxed) { return *self.reason.lock().expect("reason lock"); }
        if self.power_hold.load(Ordering::Relaxed) {
            return if self.reading().power.is_none() { "POWER SENSOR" } else { "POWER HOLD" };
        }
        "READY"
    }
    pub fn recent_rate(&self, now: Instant) -> f64 {
        let samples = self.samples.lock().expect("sample lock");
        let (then, count) = samples.ring[(samples.next + SAMPLES - 5) % SAMPLES];
        (self.scanned() - count) as f64 / now.saturating_duration_since(then).as_secs_f64().max(0.001)
    }
    pub fn reading(&self) -> Reading {
        *self.reading.lock().expect("reading lock")
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed) || self.power_hold.load(Ordering::Relaxed)
    }

    /// Hashes per second over the last minute, or since startup in the first
    /// minute.
    pub fn rate(&self, now: Instant) -> f64 {
        let samples = self.samples.lock().expect("sample lock");
        let (then, count) = samples.ring[samples.next];
        (self.scanned() - count) as f64 / now.saturating_duration_since(then).as_secs_f64().max(0.001)
    }
}

pub struct Shared {
    task: RwLock<Option<ActiveTask>>,
    /// The low nonce limb handed out next. Claimed under the task's read lock
    /// and reset under its write lock, so no job pairs a task with nonces
    /// counted for another.
    cursor: AtomicU64,
    /// Nonce limbs 1 and 2, drawn once per process.
    limbs: [u64; 2],
    submit: RwLock<Option<Submit>>,
    meters: Mutex<Vec<Arc<Meter>>>,
    shutdown: AtomicBool,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            task: RwLock::new(None),
            cursor: AtomicU64::new(0),
            limbs: [random_limb(), random_limb()],
            submit: RwLock::new(None),
            meters: Mutex::new(Vec::new()),
            shutdown: AtomicBool::new(false),
        }
    }

    /// Mine `pre_hash` at `difficulty` with `extranonce` as the nonce's top
    /// limb.
    pub fn set_task(&self, pre_hash: [u8; 32], difficulty: U256, extranonce: u64) {
        let threshold = threshold(difficulty);
        let mut guard = self.task.write().expect("task lock");
        if guard.as_ref().is_none_or(|t| t.pre_hash != pre_hash) {
            self.cursor.store(0, Ordering::Relaxed);
        }
        *guard = Some(ActiveTask { pre_hash, threshold, extranonce });
    }

    pub fn next_job(&self, count: u64) -> Option<Job> {
        let guard = self.task.read().expect("task lock");
        let task = guard.as_ref()?;
        let start = self.cursor.fetch_add(count, Ordering::Relaxed);
        let [a, b] = self.limbs;
        Some(Job {
            pre_hash: task.pre_hash,
            threshold: task.threshold,
            nonce_start: [start, a, b, task.extranonce],
        })
    }

    pub fn meter(&self, name: String, bus: String, sensor: Option<Sensor>) -> Arc<Meter> {
        let meter = Arc::new(Meter::new(name, bus, sensor, Instant::now()));
        self.meters.lock().expect("meter lock").push(meter.clone());
        meter
    }

    pub fn meters(&self) -> Vec<Arc<Meter>> {
        self.meters.lock().expect("meter lock").clone()
    }

    /// Hashes per second across every device.
    pub fn rate(&self, now: Instant) -> f64 {
        self.meters().iter().map(|meter| meter.rate(now)).sum()
    }

    /// Shares the upstream accepted and rejected, over every device.
    pub fn verdicts(&self) -> (u64, u64) {
        self.meters().iter().fold((0, 0), |(a, r), m| (a + m.accepted(), r + m.rejected()))
    }

    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// Route hits to a link until it drops.
    pub fn attach(&self, submit: Submit) {
        *self.submit.write().expect("submit lock") = Some(submit);
    }

    /// Drop the link and its task, since no hit on that task can reach the
    /// upstream any more. The devices idle until the next link sets a task.
    pub fn detach(&self) {
        *self.submit.write().expect("submit lock") = None;
        *self.task.write().expect("task lock") = None;
    }

    /// Send a hit upstream from the worker that found it. With no link up the
    /// hit is lost, as it would be stale by the time one came back.
    pub fn found(self: &Arc<Self>, meter: &Arc<Meter>, job: &Job, hit: Candidate) {
        meter.candidates.fetch_add(1, Ordering::Relaxed);
        log::info!("{} GPU candidate nonce={:x} pre_hash=0x{}", meter.name, U256(hit.nonce), hex::encode(job.pre_hash));
        // Canonical replay of the full 256-bit nonce, not the harness's u64 subset.
        let compute = poscan::Compute { pre_hash: primitive_types::H256(job.pre_hash), nonce: U256(hit.nonce) };
        let Some(work) = compute.work().map(|h| h.0) else {
            meter.filtered.fetch_add(1, Ordering::Relaxed);
            log::warn!("{} canonical candidate replay failed", meter.name); return;
        };
        if !numen_kernel::work::meets(&work, &job.threshold) {
            meter.filtered.fetch_add(1, Ordering::Relaxed);
            log::info!("{} GPU candidate filtered by canonical replay", meter.name); return;
        }
        let share = Share { meter: meter.clone(), pre_hash: job.pre_hash, nonce: hit.nonce, work };
        match &*self.submit.read().expect("submit lock") {
            Some(submit) => { meter.submitted.fetch_add(1, Ordering::Relaxed); log::info!("{} canonical candidate valid; submitting seal", meter.name); submit(self, share); },
            None => { meter.dropped.fetch_add(1, Ordering::Relaxed); log::warn!("{} hit dropped with no upstream", meter.name); },
        }
    }

    /// Count what the upstream made of a share and log it with the running
    /// totals, plus the pool's reason when it gives one.
    pub fn verdict(&self, meter: &Meter, sent: Instant, accepted: bool, reason: Option<&str>) {
        let (counter, verdict) = if accepted {
            (&meter.accepted, "accepted")
        } else {
            (&meter.rejected, "rejected")
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let (a, r) = self.verdicts();
        let reason = reason.map(|reason| format!(", {reason}")).unwrap_or_default();
        log::info!("{} {verdict} ({a}/{r}) {} ms{reason}", meter.name, sent.elapsed().as_millis());
    }
}

/// Largest work value that still clears `difficulty`.
///
/// The chain asks whether `work * difficulty` overflows 256 bits, which is
/// the same question as `work <= U256::MAX / difficulty`. Dividing once per
/// task turns the inner loop test into a byte comparison.
fn threshold(difficulty: U256) -> [u8; 32] {
    U256::MAX.checked_div(difficulty).unwrap_or(U256::MAX).to_big_endian()
}

/// Rigs mining through one node receive the same pre hash, so each scans
/// under random limbs of its own.
pub fn random_limb() -> u64 {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes).expect("OS random source");
    u64::from_le_bytes(bytes)
}

#[cfg(test)]
mod power_control_tests {
    use super::*;
    #[test]
    fn power_guard_hysteresis_and_missing_sensor() {
        let m = Meter::new("test".into(), "test".into(), None, Instant::now());
        m.paused.store(false, Ordering::Relaxed);
        for (power, expected) in [(Some(20.0), false), (Some(31.0), true),
            (Some(28.0), true), (Some(27.0), false), (None, true)] {
            *m.reading.lock().unwrap() = Reading { temp: Some(60.0), power, fan: None };
            m.regulate(25, 65, 30);
            assert_eq!(m.paused(), expected);
            assert!((1..=25).contains(&m.intensity()));
        }
        m.regulate(25, 65, 0);
        assert!(!m.paused());
    }
}

#[cfg(test)]
#[test]
fn candidate_routing_full_nonce() {
    let shared = Arc::new(Shared::new());
    let meter = shared.meter("test".into(), "test".into(), None);
    let job = Job { pre_hash: [42; 32], threshold: [255; 32], nonce_start: [1, 2, 3, 4] };
    let canonical = poscan::Compute { pre_hash: primitive_types::H256(job.pre_hash), nonce: U256(job.nonce_start) }.work().unwrap().0;
    let expected = canonical;
    let calls = Arc::new(AtomicU64::new(0));
    let observed = calls.clone();
    shared.attach(Box::new(move |_, share| {
        assert_eq!(share.nonce, [1, 2, 3, 4]);
        assert_eq!(share.pre_hash, [42; 32]);
        assert_eq!(share.work, expected);
        observed.fetch_add(1, Ordering::Relaxed);
    }));
    shared.found(&meter, &job, Candidate { nonce: job.nonce_start, work: canonical });
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(meter.submitted(), 1);
    let impossible = Job { threshold: [0; 32], ..job };
    assert_ne!(canonical, [0; 32]);
    shared.found(&meter, &impossible, Candidate { nonce: impossible.nonce_start, work: [0; 32] });
    assert_eq!(meter.candidates(), 2);
    assert_eq!(meter.filtered(), 1);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
