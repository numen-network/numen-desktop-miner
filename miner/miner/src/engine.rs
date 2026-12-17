use numen_kernel::Nonce;
use primitive_types::U256;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use crate::telemetry::{Reading, Sensor, TempLimit};

fn thermal_percent(temp: f64, stop: f64) -> u64 {
    ((stop - temp) * 20.0).clamp(0.0, 100.0).floor() as u64
}

pub struct Candidate {
    pub nonce: Nonce,
    pub work: [u8; 32],
}

/// One slice of work handed to a backend.
pub struct Job {
    pub remote: usize,
    pub generation: u64,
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
    pub generation: u64,
    pub threshold: [u8; 32],
    pub difficulty: f64,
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
    pub primary_percent: AtomicU64,
    remote_turn: AtomicU64,
    pub bus: String,
    scanned: AtomicU64,
    stale_scanned: AtomicU64,
    kernel_timing: Mutex<(f64,u64)>,
    remote_scanned: [AtomicU64; 2],
    pub cpu_workers: AtomicU64,
    accepted: AtomicU64,
    accepted_work: Mutex<f64>,
    started: Instant,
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
    thermal_trips: AtomicU64,
    intensity: AtomicU64,
    thermal_cap: AtomicU64,
    pub live_profile: Mutex<Option<[u32; 5]>>,
    pub tune_duty: AtomicU64,
    pub tune_batch: AtomicU64,
    pub batch_capacity: AtomicU64,
    pub active_batch: AtomicU64,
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
    remote_ring: [[u64; 2]; SAMPLES],
}

impl Meter {
    fn new(name: String, bus: String, sensor: Option<Sensor>, now: Instant) -> Self {
        let primary_percent = std::env::var(format!("NUMEN_REMOTE_{}_PRIMARY", name)).ok().and_then(|s| s.parse::<u64>().ok()).filter(|v| *v <= 100).unwrap_or(50);
        Meter {
            primary_percent: AtomicU64::new(primary_percent), remote_turn: AtomicU64::new(0),
            name,
            bus,
            scanned: AtomicU64::new(0),
            stale_scanned: AtomicU64::new(0),
            kernel_timing: Mutex::new((0.0,0)),
            remote_scanned: [AtomicU64::new(0), AtomicU64::new(0)],
            cpu_workers: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
            accepted_work: Mutex::new(0.0),
            started: now,
            rejected: AtomicU64::new(0),
            candidates: AtomicU64::new(0),
            filtered: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
            submit_errors: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            samples: Mutex::new(Samples { ring: [(now, 0); SAMPLES], next: 0, remote_ring: [[0; 2]; SAMPLES] }),
            sensor,
            reading: Mutex::new(Reading::default()),
            hot_since: Mutex::new(None),
            paused: AtomicBool::new(true),
            power_hold: AtomicBool::new(true),
            thermal_trips: AtomicU64::new(0),
            intensity: AtomicU64::new(20),
            thermal_cap: AtomicU64::new(0),
            live_profile: Mutex::new(None),
            tune_duty: AtomicU64::new(0),
            tune_batch: AtomicU64::new(0),
            batch_capacity: AtomicU64::new(0),
            active_batch: AtomicU64::new(0),
            last_adjust: Mutex::new(now),
            filtered_power: Mutex::new(None),
            last_temp: Mutex::new(None),
            rising_fast: AtomicBool::new(false),
            reason: Mutex::new("STARTING"),
        }
    }

    pub fn record_kernel_ms(&self, ms: f64) { let mut t = self.kernel_timing.lock().expect("kernel timing"); t.0 += ms; t.1 += 1; }
    pub fn kernel_ms(&self) -> Option<f64> { let t = self.kernel_timing.lock().expect("kernel timing"); (t.1 > 0).then(|| t.0 / t.1 as f64) }
    pub fn add_stale(&self, n: u64) { self.stale_scanned.fetch_add(n, Ordering::Relaxed); }
    pub fn stale_scanned(&self) -> u64 { self.stale_scanned.load(Ordering::Relaxed) }
    pub fn add_remote(&self, remote: usize, n: u64) {
        self.remote_scanned[remote].fetch_add(n, Ordering::Relaxed);
        self.add(n);
    }

    pub fn remote_scanned(&self, remote: usize) -> u64 {
        self.remote_scanned[remote].load(Ordering::Relaxed)
    }

    pub fn remote_rate(&self, remote: usize, now: Instant) -> f64 {
        let samples = self.samples.lock().expect("sample lock");
        let i = samples.next;
        self.remote_scanned(remote).saturating_sub(samples.remote_ring[i][remote]) as f64 / now.saturating_duration_since(samples.ring[i].0).as_secs_f64().max(0.001)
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
    pub(crate) fn drop_share(&self) { self.dropped.fetch_add(1, Ordering::Relaxed); }
    pub fn dropped(&self) -> u64 { self.dropped.load(Ordering::Relaxed) }
    pub fn submit_error(&self) { self.submit_errors.fetch_add(1, Ordering::Relaxed); }

    pub fn effective_rate(&self) -> f64 {
        *self.accepted_work.lock().expect("work lock") / self.started.elapsed().as_secs_f64().max(0.001)
    }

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
        samples.remote_ring[next] = [self.remote_scanned(0), self.remote_scanned(1)];
        samples.next = (next + 1) % SAMPLES;
    }

    /// Read the sensor and pause or resume the device against `limit`.
    pub fn sense(&self, now: Instant, limit: Option<TempLimit>, operating: f64, shutdown: f64) {
        let reading = self.sensor.as_ref().map(|s| s.read()).unwrap_or_default();
        *self.reading.lock().expect("reading lock") = reading;
        let Some(limit) = limit else { if self.name == "cpu" { *self.reason.lock().expect("reason lock") = "OS PROTECTION"; } self.paused.store(false, Ordering::Relaxed); self.thermal_cap.store(100, Ordering::Relaxed); return; };
        if *self.reason.lock().expect("reason lock") == "THERMAL SHUTDOWN" && std::env::var_os("NUMEN_TUNE_TOKEN").is_none() { return; }
        let Some(temp) = reading.temp.filter(|t| t.is_finite() && *t >= 0.0 && *t <= 125.0) else {
            *self.reason.lock().expect("reason lock") = "SENSOR ERROR";
            *self.hot_since.lock().expect("heat lock") = None;
            self.thermal_cap.store(0, Ordering::Relaxed);
            if !self.paused.swap(true, Ordering::Relaxed) { log::warn!("{} paused: temperature unavailable", self.name); }
            return;
        };
        let desktop = self.name.starts_with("gpu") && std::env::var_os("NUMEN_TUNE_TOKEN").is_some();
        if temp >= shutdown {
            if desktop {
                if !self.paused.swap(true, Ordering::Relaxed) { self.thermal_trips.fetch_add(1, Ordering::Relaxed); log::warn!("{} thermal pause at {temp:.0} C", self.name); }
                *self.hot_since.lock().expect("heat lock") = None;
                self.thermal_cap.store(0, Ordering::Relaxed);
                *self.reason.lock().expect("reason lock") = "COOLING DOWN";
                return;
            }
            self.paused.store(true, Ordering::Relaxed);
            self.thermal_cap.store(0, Ordering::Relaxed);
            self.thermal_trips.fetch_add(1, Ordering::Relaxed);
            *self.reason.lock().expect("reason lock") = "THERMAL SHUTDOWN";
            log::error!("{} thermal shutdown at {temp:.0} C; manual restart required", self.name);
            return;
        }
        // Desktop: duty is set manually; thermal shutdown remains independent.
        if self.name.starts_with("gpu") && std::env::var_os("NUMEN_TUNE_TOKEN").is_some() {
            if self.paused.load(Ordering::Relaxed) {
                let mut since = self.hot_since.lock().expect("heat lock");
                if temp > limit.start { *since = None; return; }
                let at = *since.get_or_insert(now);
                if *self.reason.lock().expect("reason lock") != "STARTING" && now.saturating_duration_since(at).as_secs() < 15 { return; }
                *since = None;
            }
            let was_paused = self.paused.swap(false, Ordering::Relaxed);
            self.thermal_cap.store(100, Ordering::Relaxed);
            *self.reason.lock().expect("reason lock") = if temp >= operating { "REDUCING CLOCK" } else { "READY" };
            if was_paused { log::info!("{} resumed at {temp:.0} C", self.name); }
            return;
        }
        {
            let mut previous = self.last_temp.lock().expect("temperature trend");
            if let Some((at, old)) = *previous {
                let dt = now.saturating_duration_since(at).as_secs_f64();
                if dt >= 0.25 {
                    self.rising_fast.store(temp >= operating - 2.0 && (temp - old) / dt >= 1.0, Ordering::Relaxed);
                    *previous = Some((now, temp));
                }
            } else { *previous = Some((now, temp)); }
        }
        let mut hot_since = self.hot_since.lock().expect("heat lock");
        let was_paused = self.paused.load(Ordering::Relaxed);
        let initial = *self.reason.lock().expect("reason lock") == "STARTING";
        let coordinated = self.name != "cpu" && std::env::var_os("NUMEN_TUNE_TOKEN").is_some();
        let (paused, since) = if temp >= limit.stop { (true, None) }
        else if initial && temp <= limit.start { (false, None) }
        else if was_paused {
            if temp <= limit.start {
                let since = hot_since.unwrap_or(now);
                if now.saturating_duration_since(since).as_secs() >= 15 { (false, None) } else { (true, Some(since)) }
            } else { (true, None) }
        } else { (false, None) };
        // Desktop owns normal optimization; retain independent near-trip safety.
        let previous_cap = self.thermal_cap.load(Ordering::Relaxed);
        let desired = if temp >= limit.stop - 1.0 { 35 }
            else if !coordinated && temp > operating + 3.0 { 75 }
            else if !coordinated && temp > operating && self.rising_fast.load(Ordering::Relaxed) { 50 }
            else { 100 };
        let cap = if coordinated { 100 } else if was_paused { if initial { 100 } else { 50 } }
            else if desired < previous_cap { desired }
            else { previous_cap.saturating_add(1).min(desired) };
        self.thermal_cap.store(if paused { 0 } else if self.name.starts_with("gpu") { cap.max(40) } else { cap }, Ordering::Relaxed);
        *hot_since = since;
        self.paused.store(paused, Ordering::Relaxed);
        *self.reason.lock().expect("reason lock") = if paused { "COOLING" } else if temp >= operating { "REDUCING CLOCK" } else { "READY" };
        if paused && !was_paused {
            self.thermal_trips.fetch_add(1, Ordering::Relaxed);
            log::warn!("{} paused at {temp:.0} C", self.name);
        }
        if was_paused && !paused {
            log::info!("{} resumed at {temp:.0} C", self.name);
        }
    }

    pub fn regulate(&self, ceiling: u32, target_temp: u32, target_power: u32) {
        let r = self.reading();
        let old = self.intensity.load(Ordering::Relaxed) as u32;
        // Soft target: regulate average power, not individual sensor spikes.
        let mut filtered = self.filtered_power.lock().expect("power filter");
        let valid = r.power.filter(|p| p.is_finite() && *p >= 0.0);
        if let Some(p) = valid {
            *filtered = Some(filtered.map_or(p, |prev| prev * 0.95 + p * 0.05));
        } else { *filtered = None; }
        // Retain a fail-closed guard for missing telemetry and large sustained overshoot.
        let hold = target_power > 0 && (valid.is_none() || filtered.is_some_and(|p| {
            p > target_power as f64 * if self.power_hold.load(Ordering::Relaxed) { 1.15 } else { 1.35 }
        }));
        let was_hold = self.power_hold.swap(hold, Ordering::Relaxed);
        if hold && !was_hold { log::warn!("{} power safety hold: {:?} W (filtered {:?})", self.name, r.power, *filtered); }
        if !hold && was_hold { log::info!("{} power hold released", self.name); }
        let mut last = self.last_adjust.lock().expect("adjust clock");
        if last.elapsed().as_millis() < 5000 { return; }
        *last = Instant::now();
        let high = target_power > 0 && filtered.is_some_and(|p| p > target_power as f64 * 1.05);
        let low = r.temp.is_some_and(|t| t < target_temp as f64 - 3.0) && !self.rising_fast.load(Ordering::Relaxed)
            && (target_power == 0 || filtered.is_some_and(|p| p < target_power as f64 * 0.95));
        let next = if self.paused() || high || self.rising_fast.load(Ordering::Relaxed) || r.temp.is_some_and(|t| t >= target_temp as f64 + 1.0) { old.saturating_sub(3).max(1) }
            else if low || (self.tune_duty.load(Ordering::Relaxed)>0 && r.temp.is_some_and(|t| t < target_temp as f64) && !high) { old.saturating_add(2) } else { old };
        let next = next.min(ceiling).max(1);
        self.intensity.store(next as u64, Ordering::Relaxed);
    }
    pub fn set_manual_duty(&self, duty: u32) {
        // Desktop fixed-duty mode has no power target; release the legacy startup hold.
        if self.name.starts_with("gpu") && std::env::var_os("NUMEN_TUNE_TOKEN").is_some() {
            self.power_hold.store(false, Ordering::Relaxed);
        }
        self.intensity.store(duty.clamp(if self.name != "cpu" && std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { 10 } else { 1 }, 100) as u64, Ordering::Relaxed);
    }
    /// Fixed duty; thermal pause remains independently enforced by sense().
    pub fn regulate_manual(&self, duty: u32, target_power: u32) {
        let reading = self.reading();
        let mut filtered = self.filtered_power.lock().expect("power filter");
        let valid = reading.power.filter(|p| p.is_finite() && *p >= 0.0);
        *filtered = valid.map(|p| filtered.map_or(p, |prev| prev * 0.95 + p * 0.05));
        let hold = target_power > 0 && (valid.is_none() || filtered.is_some_and(|p| {
            p > target_power as f64 * if self.power_hold.load(Ordering::Relaxed) { 1.15 } else { 1.35 }
        }));
        let was = self.power_hold.swap(hold, Ordering::Relaxed);
        if was != hold { log::info!("{} manual power hold: {}", self.name, hold); }
        self.intensity.store(duty.clamp(if self.name != "cpu" && std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { 10 } else { 1 }, 100) as u64, Ordering::Relaxed);
    }
    pub fn thermal_trips(&self) -> u64 { self.thermal_trips.load(Ordering::Relaxed) }
    pub fn intensity(&self) -> u32 { let duty = self.intensity.load(Ordering::Relaxed); if self.name.starts_with("gpu") && std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { return duty as u32; } let cap = self.thermal_cap.load(Ordering::Relaxed); (duty.min(cap).max(if self.name.starts_with("gpu") { if std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { 10 } else { 40 } } else { 1 })) as u32 }
    pub fn status(&self) -> &'static str {
        if self.paused.load(Ordering::Relaxed) { return *self.reason.lock().expect("reason lock"); }
        if self.power_hold.load(Ordering::Relaxed) {
            return if self.reading().power.is_none() { "POWER SENSOR" } else { "POWER HOLD" };
        }
        *self.reason.lock().expect("reason lock")
    }
    /// One coherent snapshot: total is derived from the same remote counters.
    pub fn rate_snapshot(&self, now: Instant) -> ([f64; 2], f64, [u64; 2], [f64; 2]) {
        let samples = self.samples.lock().expect("sample lock");
        let counts = [self.remote_scanned(0), self.remote_scanned(1)];
        let rates = |i: usize| {
            let seconds = now.saturating_duration_since(samples.ring[i].0).as_secs_f64().max(0.001);
            [counts[0].saturating_sub(samples.remote_ring[i][0]) as f64 / seconds,
             counts[1].saturating_sub(samples.remote_ring[i][1]) as f64 / seconds]
        };
        let recent = rates((samples.next + SAMPLES - 5) % SAMPLES);
        (rates(samples.next), recent[0] + recent[1], counts, rates((samples.next + SAMPLES - 2) % SAMPLES))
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
    remotes: Vec<Arc<Shared>>,
    remote_counts: Mutex<[u64; 6]>,
    seen_candidates: Mutex<(u64, std::collections::HashSet<Nonce>)>,
    generation: AtomicU64,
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
            remotes: Vec::new(),
            remote_counts: Mutex::new([0; 6]),
            seen_candidates: Mutex::new((0, std::collections::HashSet::new())),
            generation: AtomicU64::new(0),
            task: RwLock::new(None),
            cursor: AtomicU64::new(0),
            limbs: [random_limb(), random_limb()],
            submit: RwLock::new(None),
            meters: Mutex::new(Vec::new()),
            shutdown: AtomicBool::new(false),
        }
    }

    // found, stale, submit errors, accepted, rejected, unknown; one coherent snapshot.
    pub fn remote_snapshot(&self, index: usize) -> [u64; 6] {
        let r = if self.remotes.is_empty() { self } else { self.remotes[index].as_ref() };
        *r.remote_counts.lock().expect("remote counters")
    }
    fn count_remote(&self, index: usize) { self.remote_counts.lock().expect("remote counters")[index] += 1; }
    pub fn mark_stale(&self) { self.count_remote(1); }
    pub fn mark_submit_error(&self) { self.count_remote(2); }
    pub fn mark_unknown(&self) { self.count_remote(5); }

    pub fn clear_task(&self) {
        let mut task = self.task.write().expect("task lock");
        if task.take().is_some() { self.generation.fetch_add(1, Ordering::Relaxed); }
    }

    pub fn share_current(&self, share: &Share) -> bool {
        let task = self.task.read().expect("task lock");
        self.generation.load(Ordering::Relaxed) == share.generation && task.as_ref().is_some_and(|t|
            t.pre_hash == share.pre_hash && t.threshold == share.threshold && t.extranonce == share.nonce[3])
    }

    pub fn is_multi(&self) -> bool { !self.remotes.is_empty() }

    pub fn multi(remotes: Vec<Arc<Shared>>) -> Self {
        Self { remotes, ..Self::new() }
    }

    // Per-device weighted batch scheduling. No second GPU context is created.
    pub fn device_job(&self, meter: &Meter, count: u64) -> Option<Job> {
        if self.remotes.is_empty() { return self.next_job(count); }
        let turn = meter.remote_turn.fetch_add(1, Ordering::Relaxed) % 100;
        let percent = meter.primary_percent.load(Ordering::Relaxed);
        let preferred = if ((turn * percent) % 100) + percent >= 100 { 0 } else { 1 };
        for i in [preferred, 1-preferred] {
            if (i == 0 && percent == 0) || (i == 1 && percent == 100) { continue; }
            if let Some(mut job) = self.remotes[i].next_job(count) { job.remote = i; return Some(job); }
        }
        None
    }

    /// Mine `pre_hash` at `difficulty` with `extranonce` as the nonce's top
    /// limb.
    pub fn set_task(&self, pre_hash: [u8; 32], difficulty: U256, extranonce: u64) {
        self.set_task_versioned(pre_hash, difficulty, extranonce, false);
    }

    pub(crate) fn set_task_versioned(&self, pre_hash: [u8; 32], difficulty: U256, extranonce: u64, force: bool) -> u64 {
        let threshold = threshold(difficulty);
        let mut guard = self.task.write().expect("task lock");
        if guard.as_ref().is_none_or(|t| t.pre_hash != pre_hash || t.extranonce != extranonce) {
            self.cursor.store(0, Ordering::Relaxed);
        }
        if force || guard.as_ref().is_none_or(|t| t.pre_hash != pre_hash || t.extranonce != extranonce || t.threshold != threshold) {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        *guard = Some(ActiveTask { pre_hash, threshold, extranonce });
        self.generation.load(Ordering::Relaxed)
    }

    pub fn next_job(&self, count: u64) -> Option<Job> {
        let guard = self.task.read().expect("task lock");
        let task = guard.as_ref()?;
        let start = self.cursor.fetch_add(count, Ordering::Relaxed);
        let [a, b] = self.limbs;
        Some(Job {
            remote: 0, generation: self.generation.load(Ordering::Relaxed),
            pre_hash: task.pre_hash,
            threshold: task.threshold,
            nonce_start: [start, a, b, task.extranonce],
        })
    }

    /// Check a prefetched job against the current task, including difficulty.
    pub fn job_current(&self, job: &Job) -> bool {
        if !self.remotes.is_empty() { return self.remotes.get(job.remote).is_some_and(|r| r.job_current(job)); }
        self.generation.load(Ordering::Relaxed) == job.generation && self.task.read().expect("task lock").as_ref().is_some_and(|task|
            task.pre_hash == job.pre_hash && task.threshold == job.threshold &&
            task.extranonce == job.nonce_start[3])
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
        let mut submit = self.submit.write().expect("submit lock");
        *submit = None;
        let mut task = self.task.write().expect("task lock");
        *task = None;
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Send a hit upstream from the worker that found it. With no link up the
    /// hit is lost, as it would be stale by the time one came back.
    pub fn found(self: &Arc<Self>, meter: &Arc<Meter>, job: &Job, hit: Candidate) {
        if !self.remotes.is_empty() {
            if let Some(remote) = self.remotes.get(job.remote) { remote.found(meter, job, hit); }
            return;
        }
        if !self.job_current(job) { meter.dropped.fetch_add(1, Ordering::Relaxed); return; }
        meter.candidates.fetch_add(1, Ordering::Relaxed);
        log::debug!("{} GPU candidate nonce={:x} pre_hash=0x{}", meter.name, U256(hit.nonce), hex::encode(job.pre_hash));
        // Canonical replay of the full 256-bit nonce, not the harness's u64 subset.
        let compute = poscan::Compute { pre_hash: primitive_types::H256(job.pre_hash), nonce: U256(hit.nonce) };
        let Some(work) = compute.work().map(|h| h.0) else {
            meter.filtered.fetch_add(1, Ordering::Relaxed);
            log::warn!("{} canonical candidate replay failed", meter.name); return;
        };
        if !numen_kernel::work::meets(&work, &job.threshold) {
            meter.filtered.fetch_add(1, Ordering::Relaxed);
            log::debug!("{} canonical threshold miss; GPU work matches replay: {}", meter.name, hit.work == work); return;
        }
        let difficulty = U256::MAX.checked_div(U256::from_big_endian(&job.threshold)).map(|d| d.to_string().parse::<f64>().unwrap_or(0.0)).unwrap_or(0.0);
        if hit.work != work { log::warn!("{} backend/canonical mismatch nonce={:x} gpu={} canonical={}", meter.name, U256(hit.nonce), hex::encode(hit.work), hex::encode(work)); }
        {
            let mut seen = self.seen_candidates.lock().expect("candidate lock");
            if seen.0 > job.generation { meter.drop_share(); return; }
            if seen.0 != job.generation { seen.0 = job.generation; seen.1.clear(); }
            if !seen.1.insert(hit.nonce) { log::debug!("duplicate candidate ignored"); return; }
        }
        self.count_remote(0);
        let share = Share { generation: job.generation, threshold: job.threshold, difficulty, meter: meter.clone(), pre_hash: job.pre_hash, nonce: hit.nonce, work };
        let submit_guard = self.submit.read().expect("submit lock");
        if !self.job_current(job) { meter.drop_share(); self.mark_stale(); log::info!("{} canonical candidate stale before submit: generation={} pre_hash={}", meter.name, job.generation, hex::encode(job.pre_hash)); return; }
        match &*submit_guard {
            Some(submit) => { meter.submitted.fetch_add(1, Ordering::Relaxed); log::info!("{} canonical candidate valid; submitting seal", meter.name); submit(self, share); },
            None => { meter.drop_share(); self.mark_submit_error(); log::warn!("{} hit dropped with no upstream", meter.name); },
        }
    }

    /// Count what the upstream made of a share and log it with the running
    /// totals, plus the pool's reason when it gives one.
    pub fn verdict(&self, meter: &Meter, sent: Instant, difficulty: f64, accepted: bool, reason: Option<&str>) {
        let (counter, verdict) = if accepted {
            *meter.accepted_work.lock().expect("work lock") += difficulty;
            (&meter.accepted, "accepted")
        } else {
            (&meter.rejected, "rejected")
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.count_remote(if accepted { 3 } else { 4 });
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
pub(crate) fn threshold(difficulty: U256) -> [u8; 32] {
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
    fn thermal_curve() {
        for (t, cap) in [(74.0,100),(75.0,100),(76.0,80),(77.0,60),(78.0,40),(79.0,20),(80.0,0)] { assert_eq!(thermal_percent(t,80.0),cap); }
    }
    #[test]
    fn gpu_duty_floor_preserves_pause() {
        let m = Meter::new("gpu0".into(), "test".into(), None, Instant::now());
        m.thermal_cap.store(35, Ordering::Relaxed);
        m.regulate_manual(40, 0);
        assert_eq!(m.intensity(), 40);
        assert!(m.paused());
        m.paused.store(false, Ordering::Relaxed);
        m.thermal_cap.store(100, Ordering::Relaxed);
        m.regulate_manual(100, 0);
        assert_eq!(m.intensity(), 100);
        assert!(!m.paused());
    }
    #[test]
    fn manual_duty_preserves_thermal_pause() {
        let m = Meter::new("test".into(), "test".into(), None, Instant::now());
        m.thermal_cap.store(100, Ordering::Relaxed);
        m.regulate_manual(40, 0);
        assert_eq!(m.intensity(), 40);
        assert!(m.paused());
        m.paused.store(false, Ordering::Relaxed);
        m.regulate_manual(40, 0);
        assert!(!m.paused());
        assert_eq!(m.intensity(), 40);
        m.regulate_manual(40, 30);
        assert!(m.paused());
    }
    #[test]
    fn power_guard_hysteresis_and_missing_sensor() {
        let m = Meter::new("test".into(), "test".into(), None, Instant::now());
        m.paused.store(false, Ordering::Relaxed);
        for (power, expected) in [(Some(20.0), false), (Some(31.0), false),
            (Some(28.0), false), (Some(27.0), false), (None, true), (Some(50.0), true), (Some(50.0), true)] {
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
    shared.set_task([42; 32], U256::one(), 4);
    let job = Job { nonce_start: [1, 2, 3, 4], ..shared.next_job(1).unwrap() };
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
    assert_eq!(meter.candidates(), 1);
    assert_eq!(meter.filtered(), 0);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[cfg(test)]
#[test]
fn multi_remote_routes_and_invalidates() {
    let a = Arc::new(Shared::new());
    let b = Arc::new(Shared::new());
    a.set_task([1;32], U256::MAX, 1);
    b.set_task([2;32], U256::MAX, 2);
    let root = Shared::multi(vec![a.clone(), b.clone()]);
    let mut meter = Meter::new("test".into(), "".into(), None, Instant::now());
    meter.primary_percent.store(30, Ordering::Relaxed);
    let mut counts = [0;2];
    for _ in 0..100 {
        let job = root.device_job(&meter, 1).unwrap();
        counts[job.remote] += 1;
        assert_eq!(job.pre_hash, [job.remote as u8 + 1;32]);
        assert!(root.job_current(&job));
    }
    assert_eq!(counts, [30,70]);
    let old = b.next_job(1).unwrap();
    b.detach();
    b.set_task([2;32], U256::MAX, 2);
    assert!(!b.job_current(&old));
}

#[cfg(test)]
#[test]
fn changed_task_invalidates_queued_work() {
    let s = Shared::new();
    s.set_task([1;32], U256::one(), 7);
    let old = s.next_job(8).unwrap();
    s.set_task([1;32], U256::one(), 7);
    assert!(s.job_current(&old));
    s.set_task([2;32], U256::one(), 7);
    s.set_task([1;32], U256::one(), 7);
    assert!(!s.job_current(&old));
}
