use anyhow::{Context, Result, bail};
use cudarc::driver::sys::{self, CUdevice_attribute, CUfunction_attribute};
use cudarc::driver::{
    CudaContext, CudaEvent, CudaFunction, CudaSlice, CudaStream, DeviceRepr, LaunchConfig,
    PinnedHostSlice, PushKernelArg, result,
};
use cudarc::nvrtc::Ptx;
use include_bytes_aligned::include_bytes_aligned;
use libloading::Library;
use numen_kernel::coop::{self, Packed, SERIAL_BLOCK, Sums};
use numen_kernel::pipeline::N_FEATURES;
use numen_kernel::sculpt::Params;
use nvml_wrapper::Nvml;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fmt;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::{Candidate, Job, Meter, Shared};
use crate::telemetry::{AmdSensors, Sensor};

/// Nonces per launch per SM or CU. The draw and finish kernels run a thread
/// per nonce and wait on latency when a launch is small, while a launch at
/// this size still turns over in about 25 ms on an RTX 5070 Ti.
const NONCES_PER_UNIT: u32 = 480;

const MODERN_PTX: &str = include_str!("../ptx/modern.ptx");
const LEGACY_PTX: &str = include_str!("../ptx/legacy.ptx");

#[cfg(windows)]
const LIBRARIES: &[&str] = &["amdhip64_6.dll", "amdhip64_7.dll"];
#[cfg(not(windows))]
const LIBRARIES: &[&str] = &["libamdhip64.so.7", "libamdhip64.so.6", "libamdhip64.so.5"];

const MULTIPROCESSOR_COUNT: c_int = 63;
const PCI_BUS_ID: c_int = 67;
const PCI_DEVICE_ID: c_int = 68;
const PCI_DOMAIN_ID: c_int = 69;

const FUNC_LOCAL_SIZE_BYTES: c_int = 3;
const FUNC_NUM_REGS: c_int = 4;

macro_rules! code_objects {
    ($($gfx:literal),* $(,)?) => {
        {
            #[cfg(not(feature = "hip-multi"))]
            { [$(($gfx, include_bytes_aligned!(8, concat!("../gfx/", $gfx, ".hsaco")) as &[u8])),*] }
            #[cfg(feature = "hip-multi")]
            { [$(($gfx, include_bytes_aligned!(8, concat!("../gfx-multi/", $gfx, ".hsaco")) as &[u8])),*] }
        }
    };
}

const CODE_OBJECTS: [(&str, &[u8]); 24] = code_objects!(
    "gfx1010", "gfx1011", "gfx1012",
    "gfx1030", "gfx1031", "gfx1032", "gfx1033", "gfx1034", "gfx1035", "gfx1036",
    "gfx1100", "gfx1101", "gfx1102", "gfx1103",
    "gfx1150", "gfx1151", "gfx1152", "gfx1153",
    "gfx1200", "gfx1201",
    "gfx803", "gfx900", "gfx906", "gfx90c",
);

type Launch = unsafe extern "C" fn(
    *mut c_void,
    c_uint,
    c_uint,
    c_uint,
    c_uint,
    c_uint,
    c_uint,
    c_uint,
    *mut c_void,
    *mut *mut c_void,
    *mut *mut c_void,
) -> c_int;

pub enum Gpu {
    Cuda(CudaDevice),
    Hip(HipDevice),
}

/// Every GPU, NVIDIA first and each vendor in PCI order. Positions in this
/// list are the numbers `--devices` takes.
pub fn gpus() -> Vec<Gpu> {
    let cuda = cuda_devices().into_iter().map(Gpu::Cuda);
    let hip = hip_devices().into_iter().map(Gpu::Hip);
    cuda.chain(hip).collect()
}

/// Nonces per launch for a GPU with this many multiprocessors or compute
/// units, when `--batch` leaves it out.
fn default_lanes(units: u32) -> u32 {
    NONCES_PER_UNIT * units
}

/// PCI location as `bus:device.function`, the way nvidia-smi and lspci print it.
fn bus(pci: [i32; 3]) -> String {
    format!("{:02x}:{:02x}.0", pci[1], pci[2])
}

fn gib(bytes: usize) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

fn mib(bytes: usize) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// Device bytes a launch of `lanes` nonces keeps, with `resident` scanning
/// blocks.
fn state_bytes(lanes: u32, resident: u32) -> usize {
    lanes as usize * (size_of::<Params>() + size_of::<Sums>()) + resident as usize * coop::STREAM_BYTES
}

pub struct CudaDevice {
    ordinal: usize,
    name: String,
    compute: (i32, i32),
    sms: u32,
    memory: usize,
    pci: [i32; 3],
}

impl CudaDevice {
    pub fn default_lanes(&self) -> u32 {
        default_lanes(self.sms)
    }

    pub fn bus(&self) -> String {
        bus(self.pci)
    }

    pub fn sensor(&self, nvml: &Arc<Nvml>) -> Sensor {
        let [domain, bus, device] = self.pci;
        Sensor::Nvml { nvml: nvml.clone(), bus: format!("{domain:x}:{bus:x}:{device:x}.0") }
    }

    /// Cells for one row of the `numen-miner devices` table.
    pub fn row(&self, number: usize) -> [String; 7] {
        let (major, minor) = self.compute;
        [
            number.to_string(),
            self.name.clone(),
            bus(self.pci),
            format!("{major}.{minor}"),
            self.sms.to_string(),
            gib(self.memory),
            self.default_lanes().to_string(),
        ]
    }
}

impl fmt::Display for CudaDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor) = self.compute;
        write!(
            f,
            "{}, bus {}, compute {major}.{minor}, {} SMs, {}",
            self.name,
            bus(self.pci),
            self.sms,
            gib(self.memory)
        )
    }
}

/// Every CUDA device in PCI order, the order nvidia-smi lists them in.
fn cuda_devices() -> Vec<CudaDevice> {
    if !unsafe { sys::is_culib_present() } {
        log::info!("no NVIDIA driver, skipped");
        return Vec::new();
    }
    let count = match CudaContext::device_count() {
        Ok(count) => count,
        Err(e) => {
            log::warn!("CUDA: {e}");
            return Vec::new();
        }
    };
    let mut devices: Vec<CudaDevice> = (0..count)
        .filter_map(|ordinal| match probe_cuda(ordinal) {
            Ok(device) => Some(device),
            Err(e) => {
                log::warn!("CUDA device {ordinal}: {e}");
                None
            }
        })
        .collect();
    devices.sort_by_key(|device| device.pci);
    devices
}

fn probe_cuda(ordinal: i32) -> Result<CudaDevice, result::DriverError> {
    let dev = result::device::get(ordinal)?;
    let attribute = |attr| unsafe { result::device::get_attribute(dev, attr) };
    Ok(CudaDevice {
        ordinal: ordinal as usize,
        name: result::device::get_name(dev)?,
        compute: (
            attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR)?,
            attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR)?,
        ),
        sms: attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_MULTIPROCESSOR_COUNT)? as u32,
        memory: unsafe { result::device::total_mem(dev)? },
        pci: [
            attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_PCI_DOMAIN_ID)?,
            attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_PCI_BUS_ID)?,
            attribute(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_PCI_DEVICE_ID)?,
        ],
    })
}

/// A block per nonce, see `numen_kernel::coop`.
pub struct CudaBackend {
    stream: Arc<CudaStream>,
    lanes: u32,
    draw: CudaFunction,
    scan: CudaFunction,
    finish: CudaFunction,
    /// Scanning blocks the device holds at once, the scan kernel's grid.
    resident: u32,
    readback: [Readback; 2],
    /// Readback slots of the launches still in flight, oldest first.
    queued: VecDeque<usize>,
    d_dirs: CudaSlice<f32>,
    d_tris: CudaSlice<u64>,
    d_patches: CudaSlice<f32>,
    d_params: CudaSlice<u8>,
    d_sums: CudaSlice<u8>,
    /// Sample stream, one slot per resident scanning block.
    d_stream: CudaSlice<u8>,
    d_out_nonce: CudaSlice<u64>,
    d_out_work: CudaSlice<u8>,
    d_out_count: CudaSlice<u32>,
}

/// Host copies of one launch's hit, which the stream fills while the next
/// launch runs.
struct Readback {
    count: PinnedHostSlice<u32>,
    nonce: PinnedHostSlice<u64>,
    work: PinnedHostSlice<u8>,
    /// Recorded behind the copies. The pinned slices carry events of their
    /// own, but cudarc records those only when it manages several streams, so
    /// on one stream they never hold the host back.
    copied: CudaEvent,
}

impl Readback {
    fn new(ctx: &Arc<CudaContext>, lanes: u32) -> Result<Self> {
        // Every field is written by a device copy before it is read.
        unsafe {
            Ok(Readback {
                count: ctx.alloc_pinned(1)?,
                nonce: ctx.alloc_pinned(lanes as usize * 4)?,
                work: ctx.alloc_pinned(lanes as usize * 32)?,
                copied: ctx.new_event(Some(sys::CUevent_flags::CU_EVENT_BLOCKING_SYNC))?,
            })
        }
    }

    fn hit(&self) -> Result<Vec<Candidate>> {
        self.copied.synchronize()?;
        let count = self.count.as_slice()?[0] as usize;
        let nonces = self.nonce.as_slice()?;
        let works = self.work.as_slice()?;
        anyhow::ensure!(count <= nonces.len()/4 && count <= works.len()/32, "GPU output overflow");
        let mut hits = Vec::with_capacity(count);
        for i in 0..count {
            let mut hit = Candidate { nonce: [0; 4], work: [0; 32] };
            hit.nonce.copy_from_slice(&nonces[i*4..i*4+4]);
            hit.work.copy_from_slice(&works[i*32..i*32+32]);
            hits.push(hit);
        }
        Ok(hits)
    }
}

#[repr(transparent)]
struct TaskArg(coop::Task);

// A plain C struct the kernels take by value, as `.param .align 8 .b8 [96]`.
unsafe impl DeviceRepr for TaskArg {}

impl CudaBackend {
    pub fn new(number: usize, device: &CudaDevice, lanes: Option<u32>) -> Result<Self> {
        let (major, minor) = device.compute;
        if major < 3 {
            bail!("{} is compute {major}.{minor} and CUDA mining needs 3.0 or newer", device.name);
        }
        let ctx = CudaContext::new(device.ordinal).context(
            "open CUDA device. GPU mining needs an NVIDIA driver from the 470 \
             series of 2021 on",
        )?;
        let lanes = lanes.unwrap_or(device.default_lanes());
        let (blob, src) = if major >= 7 { ("modern", MODERN_PTX) } else { ("legacy", LEGACY_PTX) };
        let module = ctx.load_module(Ptx::from_src(src)).context("load PTX")?;
        let stream = ctx.default_stream();

        let scan = module.load_function("poscan_scan").context("find scan kernel")?;
        scan.set_attribute(CUfunction_attribute::CU_FUNC_ATTRIBUTE_PREFERRED_SHARED_MEMORY_CARVEOUT, 100)?;
        let resident = device.sms
            * scan.occupancy_max_active_blocks_per_multiprocessor(coop::THREADS, coop::SHARED as usize, None)?;
        log::info!(
            "gpu{number} {device}, {blob} kernel, {lanes} nonces per launch, {resident} resident blocks, \
             {} registers, {} B spilled, {} state",
            scan.num_regs()?,
            scan.get_attribute(CUfunction_attribute::CU_FUNC_ATTRIBUTE_LOCAL_SIZE_BYTES)?,
            mib(state_bytes(lanes, resident))
        );

        let Packed { dirs, tris, patches } = blank();
        Ok(CudaBackend {
            lanes,
            draw: module.load_function("poscan_draw").context("find draw kernel")?,
            finish: module.load_function("poscan_finish").context("find finish kernel")?,
            scan,
            resident,
            readback: [Readback::new(&ctx, lanes)?, Readback::new(&ctx, lanes)?],
            queued: VecDeque::new(),
            d_dirs: stream.clone_htod(&dirs).context("upload blank directions")?,
            d_tris: stream.clone_htod(&tris).context("upload blank faces")?,
            d_patches: stream.clone_htod(&patches).context("upload blank patches")?,
            d_params: stream.alloc_zeros::<u8>(lanes as usize * size_of::<Params>()).context("allocate parameters")?,
            d_sums: stream.alloc_zeros::<u8>(lanes as usize * size_of::<Sums>()).context("allocate sums")?,
            d_stream: stream
                .alloc_zeros::<u8>(resident as usize * coop::STREAM_BYTES)
                .context("allocate sample stream")?,
            d_out_nonce: stream.alloc_zeros::<u64>(lanes as usize * 4)?,
            d_out_work: stream.alloc_zeros::<u8>(lanes as usize * 32)?,
            d_out_count: stream.alloc_zeros::<u32>(1)?,
            stream,
        })
    }

    /// Queue a launch over `job` with its hit's readback behind it. The stream
    /// runs launches in order, so one queued behind another starts the moment
    /// the first ends, with no host round trip between them.
    fn enqueue(&mut self, job: &Job, active: u32) -> Result<()> {
        let slot = self.queued.back().map_or(0, |s| 1 - s);
        self.launch_active(job, active)?;
        let readback = &mut self.readback[slot];
        self.stream.memcpy_dtoh(&self.d_out_count, &mut readback.count)?;
        self.stream.memcpy_dtoh(&self.d_out_nonce, &mut readback.nonce)?;
        self.stream.memcpy_dtoh(&self.d_out_work, &mut readback.work)?;
        readback.copied.record(&self.stream)?;
        self.queued.push_back(slot);
        // Under WDDM the driver batches launches until something flushes them,
        // so a queued launch can sit on the host while the GPU drains the one
        // before it. A stream query flushes without waiting.
        let _ = unsafe { sys::cuStreamQuery(self.stream.cu_stream()) };
        Ok(())
    }

    /// Wait for the oldest queued launch and return its hit.
    fn collect(&mut self) -> Result<Vec<Candidate>> {
        let slot = self.queued.pop_front().context("no launch in flight")?;
        self.readback[slot].hit()
    }

    fn launch(&mut self, job: &Job) -> Result<()> { self.launch_active(job,self.lanes) }
    fn launch_active(&mut self, job: &Job, active: u32) -> Result<()> {
        self.stream.memset_zeros(&mut self.d_out_count)?;
        let task = TaskArg(coop::Task { pre_hash: job.pre_hash, nonce: job.nonce_start, threshold: job.threshold });
        let serial = LaunchConfig {
            grid_dim: (active.div_ceil(SERIAL_BLOCK), 1, 1),
            block_dim: (SERIAL_BLOCK, 1, 1),
            shared_mem_bytes: 0,
        };

        let mut b = self.stream.launch_builder(&self.draw);
        b.arg(&task).arg(&active).arg(&mut self.d_params);
        unsafe { b.launch(LaunchConfig { shared_mem_bytes: coop::DRAW_SHARED * SERIAL_BLOCK, ..serial }) }
            .context("launch draw kernel")?;

        let blocks = LaunchConfig {
            grid_dim: (active.min(self.resident), 1, 1),
            block_dim: (coop::THREADS, 1, 1),
            shared_mem_bytes: coop::SHARED,
        };
        let mut b = self.stream.launch_builder(&self.scan);
        b.arg(&self.d_dirs)
            .arg(&self.d_tris)
            .arg(&self.d_patches)
            .arg(&self.d_params)
            .arg(&mut self.d_sums)
            .arg(&mut self.d_stream)
            .arg(&active);
        unsafe { b.launch(blocks) }.context("launch scan kernel")?;

        let mut b = self.stream.launch_builder(&self.finish);
        b.arg(&self.d_sums)
            .arg(&task)
            .arg(&active)
            .arg(&mut self.d_out_nonce)
            .arg(&mut self.d_out_work)
            .arg(&mut self.d_out_count);
        unsafe { b.launch(serial) }.context("launch finish kernel")?;
        Ok(())
    }

    /// Offline diagnostic: no network, no artificial difficulty on mainnet.
    pub fn verify_candidate_path(&mut self, sensor: &Sensor, count: u32) -> Result<()> {
        use anyhow::ensure;
        ensure!(self.lanes == 1, "self-test requires one lane");
        let mut matched = 0;
        for i in 0..count {
            let job = Job { remote: 0, generation: 0, pre_hash: crate::consensus_test::vector(i).0, threshold: [255; 32],
                nonce_start: crate::consensus_test::vector(i).1 };
            let reading = sensor.read();
            ensure!(reading.temp.is_some_and(|t| t < 70.0), "self-test stopped: missing temperature or >=70 C");
            self.enqueue(&job,self.lanes)?;
            let hit = self.collect()?.into_iter().next().context("GPU returned no candidate at difficulty 1")?;
            ensure!(hit.nonce == job.nonce_start, "GPU returned incorrect 256-bit nonce");
            if crate::consensus_test::check(job.pre_hash, hit.nonce, hit.work)? { matched += 1; }
            // Exercise the real finish kernel's comparison at the exact GPU hash.
            let exact = Job { threshold: hit.work, ..job };
            self.enqueue(&exact,self.lanes)?;
            let again = self.collect()?.into_iter().next().context("GPU rejected its exact target")?;
            ensure!(again.nonce == exact.nonce_start && again.work == hit.work, "GPU result not repeatable");
            let negative = Job { threshold: [0; 32], ..exact };
            self.enqueue(&negative,self.lanes)?;
            ensure!(self.collect()?.is_empty() || hit.work == [0; 32], "GPU accepted impossible target");
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("CUDA exact node matches: {matched}/{count}");
        ensure!(matched == count, "CUDA consensus parity failed");
        println!("SELF-TEST PASS: {count} full nonces, {matched}/{count} exact canonical matches, positive and negative GPU target checks. No network submission.");
        Ok(())
    }

    /// Raw features of one launch's nonces from `start`, taken on the host
    /// from the scan's sums just as the finish kernel takes them.
    pub fn features(&mut self, pre_hash: &[u8; 32], start: u64) -> Result<Vec<Option<[f64; N_FEATURES]>>> {
        self.launch(&dump_job(pre_hash, start))?;
        Ok(features_from(&self.stream.clone_dtoh(&self.d_sums).context("read back sums")?))
    }
}

/// The blank as the scan kernel takes it.
fn blank() -> Packed {
    let p = coop::shared_packed();
    Packed { dirs: p.dirs.clone(), tris: p.tris.clone(), patches: p.patches.clone() }
}

/// A launch over the nonces from `start`. A dump reads the sums, so the
/// threshold never matters.
fn dump_job(pre_hash: &[u8; 32], start: u64) -> Job {
    Job { remote: 0, generation: 0, pre_hash: *pre_hash, threshold: [0; 32], nonce_start: [start, 0, 0, 0] }
}

/// Features of every nonce in a launch, from its sums as they came off the
/// device.
fn features_from(sums: &[u8]) -> Vec<Option<[f64; N_FEATURES]>> {
    sums.as_chunks::<{ size_of::<Sums>() }>()
        .0
        .iter()
        // Sums is plain floats, so any bytes make a valid one.
        .map(|bytes| unsafe { bytes.as_ptr().cast::<Sums>().read_unaligned() }.features())
        .collect()
}

/// One prefetched nonce range per GPU. The helper never launches GPU work
/// or performs CPU mining. Drop joins it even on backend errors.
struct JobPrep {
    rx: std::sync::mpsc::Receiver<Job>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    hits: u64,
    stale: u64,
    fallback: u64,
    report: Instant,
}
impl JobPrep {
    fn new(shared: Arc<Shared>, meter: Arc<Meter>, lanes: u64) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let handle = if std::env::var_os("NUMEN_SERIAL_PREP").is_some() || shared.is_multi() { None } else {
            std::thread::Builder::new().name(format!("{}-prepare", meter.name)).spawn(move || {
                let mut pending: Option<Job> = None;
                while !flag.load(Relaxed) && !shared.stopped() {
                    if meter.paused() { pending = None; std::thread::sleep(Duration::from_millis(20)); continue; }
                    if pending.as_ref().is_some_and(|j| !shared.job_current(j)) { pending = None; }
                    if pending.is_none() { pending = shared.device_job(&meter, lanes); }
                    if let Some(job) = pending.take() {
                        match tx.try_send(job) {
                            Ok(()) => {},
                            Err(std::sync::mpsc::TrySendError::Full(job)) => pending = Some(job),
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }).map_err(|e| log::warn!("GPU preparation helper unavailable: {e}")).ok()
        };
        Self { rx, stop, handle, hits: 0, stale: 0, fallback: 0, report: Instant::now() }
    }
    fn next(&mut self, shared: &Shared, meter: &Meter, lanes: u64) -> Option<Job> {
        if shared.stopped() || meter.paused() { return None; }
        if self.report.elapsed() >= Duration::from_secs(15) {
            log::info!("{} GPU preparation: prefetched={}, stale_discarded={}, inline_fallback={}, helper={}", meter.name, self.hits, self.stale, self.fallback, self.handle.is_some());
            self.report = Instant::now(); self.hits = 0; self.stale = 0; self.fallback = 0;
        }
        if let Ok(job) = self.rx.try_recv() {
            if shared.job_current(&job) { self.hits += 1; return Some(job); }
            self.stale += 1;
        }
        self.fallback += 1;
        shared.device_job(&meter, lanes)
    }
}
impl Drop for JobPrep {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() { let _ = handle.join(); }
    }
}

pub fn cuda_worker(shared: Arc<Shared>, meter: Arc<Meter>, mut backend: CudaBackend, intensity: u32) {
    let capacity = backend.lanes as u64;
    let adaptive = std::env::var(format!("NUMEN_PROFILE_{}_ADAPTIVE",meter.name)).as_deref()==Ok("1");
    let mut lanes = std::env::var(format!("NUMEN_PROFILE_{}_BATCH", meter.name)).ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(capacity).clamp((capacity/8).max(1), capacity);
    let mut adjusted = Instant::now();
    let coordinated = std::env::var_os("NUMEN_TUNE_TOKEN").is_some() && adaptive;
    meter.batch_capacity.store(capacity, std::sync::atomic::Ordering::Relaxed);
    meter.active_batch.store(lanes, std::sync::atomic::Ordering::Relaxed);
    let mut prep = if adaptive && !coordinated { None } else { Some(JobPrep::new(shared.clone(), meter.clone(), lanes)) };
    // Bounded per-device canonical replay helper. No CPU nonce scanning.
    // Backpressure preserves candidates if verification falls behind.
    let (verify_tx, verify_rx) = std::sync::mpsc::sync_channel::<(Job, Candidate)>(2);
    let verify_shared = shared.clone();
    let verify_meter = meter.clone();
    let verifier = std::thread::Builder::new()
        .name(format!("{}-canonical", meter.name))
        .spawn(move || {
            while let Ok((job, hit)) = verify_rx.recv() {
                if verify_shared.stopped() { break; }
                if !verify_shared.job_current(&job) { continue; }
                verify_shared.found(&verify_meter, &job, hit);
            }
        });
    let verifier = match verifier {
        Ok(handle) => Some(handle),
        Err(e) => { log::warn!("{} canonical helper unavailable: {e}; using inline replay", meter.name); None }
    };
    log::info!("{} canonical replay helper: {}", meter.name, verifier.is_some());
    // Opt out for an apples-to-apples comparison with v2.0.
    let pipelined = std::env::var_os("NUMEN_SERIAL_CUDA").is_none();
    // At reduced duty, allow two launches only after a short measured batch.
    // Keep the existing high-duty path and thermal pause checks.
    let mut last_batch = Duration::MAX;
    let mut jobs = VecDeque::with_capacity(2);
    let mut paired = 0u64;
    let mut report_at = Instant::now();
    let mut active = Duration::ZERO;
    let mut idle = Duration::ZERO;
    let mut batches = 0u64;
    let mut paused_time = Duration::ZERO;
    while !shared.stopped() {
        if meter.paused() { let t = Instant::now(); std::thread::sleep(Duration::from_millis(100)); paused_time += t.elapsed(); continue; }
        
        if coordinated {
            let requested = meter.tune_batch.load(std::sync::atomic::Ordering::Relaxed);
            if requested > 0 && requested != lanes {
                lanes = requested.clamp((capacity/8).max(1), capacity);
                // Recreate prefetch to avoid reusing nonce ranges reserved for a different batch.
                prep = None;
                prep = Some(JobPrep::new(shared.clone(), meter.clone(), lanes));
            }
        }
        meter.active_batch.store(lanes, std::sync::atomic::Ordering::Relaxed);
        let Some(job) = (if adaptive && !coordinated { shared.device_job(&meter, lanes) } else { prep.as_mut().unwrap().next(&shared, &meter, lanes) }) else { std::thread::sleep(Duration::from_millis(20)); continue; };
        if meter.paused() || !shared.job_current(&job) { continue; }
        let started = Instant::now();
        debug_assert!(jobs.is_empty());
        if let Err(e) = backend.enqueue(&job, lanes as u32) {
            log::error!("{}: {e:#}", meter.name); shared.stop(); break;
        }
        jobs.push_back(job);
        // Limit reduced-duty bursts to two short launches; never override duty.
        let duty = meter.intensity().min(intensity);
        if pipelined && last_batch <= Duration::from_millis(250) && (duty >= 80 || (duty >= 40 && last_batch <= Duration::from_millis(25))) && !meter.paused() && !shared.stopped() {
            if let Some(next) = (if adaptive && !coordinated { shared.device_job(&meter, lanes) } else { prep.as_mut().unwrap().next(&shared, &meter, lanes) }).filter(|j| shared.job_current(j)) {
                if let Err(e) = backend.enqueue(&next, lanes as u32) {
                    log::error!("{}: {e:#}", meter.name); shared.stop(); break;
                }
                jobs.push_back(next);
                paired += 1;
            }
        }
        let launch_count = jobs.len() as u32;
        while let Some(job) = jobs.pop_front() {
            match backend.collect() {
                Ok(hits) => { meter.add_remote(job.remote, lanes); if !shared.job_current(&job) { meter.add_stale(lanes); } batches += 1; for hit in hits {
                    if shared.stopped() || !shared.job_current(&job) { break; }
                    if verifier.is_some() {
                        if let Err(e) = verify_tx.send((Job { remote: job.remote, generation: job.generation, pre_hash: job.pre_hash, threshold: job.threshold, nonce_start: job.nonce_start }, hit)) {
                            let (job, hit) = e.0;
                            if !shared.stopped() { shared.found(&meter, &job, hit); }
                        }
                    } else { shared.found(&meter, &job, hit); }
                } }
                Err(e) => { log::error!("{}: {e:#}", meter.name); shared.stop(); break; }
            }
        }
        let elapsed = started.elapsed();
        last_batch = elapsed / launch_count.max(1);
        if adaptive && !coordinated && adjusted.elapsed() >= Duration::from_secs(30) {
            let old=lanes;
            if last_batch > Duration::from_millis(200) || meter.intensity()<50 { lanes=(lanes*3/4).max((capacity/8).max(1)); }
            else if last_batch < Duration::from_millis(80) && meter.intensity()>=75 { lanes=(lanes+ (capacity/8).max(1)).min(capacity); }
            if old!=lanes { log::info!("{} adaptive batch {} -> {}",meter.name,old,lanes); }
            adjusted=Instant::now();
        }
        active += elapsed;
        let waiting = Instant::now();
        duty_wait_live(&shared, &meter, elapsed, intensity);
        idle += waiting.elapsed();
        if report_at.elapsed() >= Duration::from_secs(15) {
            log::info!("{} CUDA timing: batches={batches}, host_active_ms={:.1}, duty_idle_ms={:.1}, mean_batch_ms={:.3}, intensity={}%, batch={lanes}, pipeline_eligible={}, paired_cycles={paired}",
                meter.name, active.as_secs_f64()*1000.0, idle.as_secs_f64()*1000.0,
                active.as_secs_f64()*1000.0 / batches.max(1) as f64, meter.intensity(), pipelined);
            if !pipelined && std::env::var_os("NUMEN_SERIAL_PREP").is_some() {
                let wall = report_at.elapsed().as_secs_f64();
                log::info!("{} Solo timing: wall_ms={:.1}, thermal_wait_ms={:.1}, host_active_ratio={:.2}%, approx_interval_scan_rate={:.1} H/s", meter.name, wall*1000.0, paused_time.as_secs_f64()*1000.0, 100.0*active.as_secs_f64()/wall.max(0.001), batches as f64*lanes as f64/wall.max(0.001));
            }
            report_at = Instant::now(); active = Duration::ZERO; idle = Duration::ZERO; paused_time = Duration::ZERO; batches = 0; paired = 0;
        }
    }
    drop(verify_tx);
    if let Some(handle) = verifier { if handle.join().is_err() { log::error!("{} canonical helper panicked", meter.name); } }
    // Drain any submitted work before releasing the shared device buffers.
    if let Err(e) = backend.stream.synchronize() { log::error!("{} CUDA drain: {e:#}", meter.name); }
}

/// The HIP runtime, bound at run time.
struct Hip {
    get_device_count: unsafe extern "C" fn(*mut c_int) -> c_int,
    set_device: unsafe extern "C" fn(c_int) -> c_int,
    device_get_name: unsafe extern "C" fn(*mut c_char, c_int, c_int) -> c_int,
    device_get_attribute: unsafe extern "C" fn(*mut c_int, c_int, c_int) -> c_int,
    device_total_mem: unsafe extern "C" fn(*mut usize, c_int) -> c_int,
    module_load_data: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> c_int,
    module_get_function: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *const c_char) -> c_int,
    func_get_attribute: unsafe extern "C" fn(*mut c_int, c_int, *mut c_void) -> c_int,
    occupancy: unsafe extern "C" fn(*mut c_int, *mut c_void, c_int, usize) -> c_int,
    malloc: unsafe extern "C" fn(*mut *mut c_void, usize) -> c_int,
    memcpy_htod: unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> c_int,
    memcpy_dtoh: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> c_int,
    memset: unsafe extern "C" fn(*mut c_void, c_int, usize) -> c_int,
    launch_kernel: Launch,
    synchronize: unsafe extern "C" fn() -> c_int,
    free: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_create: unsafe extern "C" fn(*mut *mut c_void, u32) -> c_int,
    event_record: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    event_sync: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_destroy: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_elapsed: unsafe extern "C" fn(*mut f32, *mut c_void, *mut c_void) -> c_int,
    stream_create: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    stream_sync: unsafe extern "C" fn(*mut c_void) -> c_int,
    stream_destroy: unsafe extern "C" fn(*mut c_void) -> c_int,
    host_malloc: unsafe extern "C" fn(*mut *mut c_void, usize, u32) -> c_int,
    host_free: unsafe extern "C" fn(*mut c_void) -> c_int,
    memcpy_async: unsafe extern "C" fn(*mut c_void, *const c_void, usize, c_int, *mut c_void) -> c_int,
    memset_async: unsafe extern "C" fn(*mut c_void, c_int, usize, *mut c_void) -> c_int,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    _library: Library,
}

impl Hip {
    fn load(name: &str) -> Result<Self, libloading::Error> {
        unsafe {
            let library = Library::new(name)?;
            Ok(Hip {
                get_device_count: *library.get(b"hipGetDeviceCount\0")?,
                set_device: *library.get(b"hipSetDevice\0")?,
                device_get_name: *library.get(b"hipDeviceGetName\0")?,
                device_get_attribute: *library.get(b"hipDeviceGetAttribute\0")?,
                device_total_mem: *library.get(b"hipDeviceTotalMem\0")?,
                module_load_data: *library.get(b"hipModuleLoadData\0")?,
                module_get_function: *library.get(b"hipModuleGetFunction\0")?,
                func_get_attribute: *library.get(b"hipFuncGetAttribute\0")?,
                occupancy: *library.get(b"hipModuleOccupancyMaxActiveBlocksPerMultiprocessor\0")?,
                malloc: *library.get(b"hipMalloc\0")?,
                memcpy_htod: *library.get(b"hipMemcpyHtoD\0")?,
                memcpy_dtoh: *library.get(b"hipMemcpyDtoH\0")?,
                memset: *library.get(b"hipMemset\0")?,
                launch_kernel: *library.get(b"hipModuleLaunchKernel\0")?,
                synchronize: *library.get(b"hipDeviceSynchronize\0")?,
                free: *library.get(b"hipFree\0")?,
                event_create: *library.get(b"hipEventCreateWithFlags\0")?,
                event_record: *library.get(b"hipEventRecord\0")?,
                event_sync: *library.get(b"hipEventSynchronize\0")?,
                event_destroy: *library.get(b"hipEventDestroy\0")?,
                event_elapsed: *library.get(b"hipEventElapsedTime\0")?,
                stream_create: *library.get(b"hipStreamCreate\0")?,
                stream_sync: *library.get(b"hipStreamSynchronize\0")?,
                stream_destroy: *library.get(b"hipStreamDestroy\0")?,
                host_malloc: *library.get(b"hipHostMalloc\0")?,
                host_free: *library.get(b"hipHostFree\0")?,
                memcpy_async: *library.get(b"hipMemcpyAsync\0")?,
                memset_async: *library.get(b"hipMemsetAsync\0")?,
                error_string: *library.get(b"hipGetErrorString\0")?,
                _library: library,
            })
        }
    }

    fn check(&self, code: c_int, call: &str) -> Result<()> {
        if code == 0 {
            return Ok(());
        }
        let message = unsafe { CStr::from_ptr((self.error_string)(code)) };
        bail!("{call}: {}", message.to_string_lossy())
    }

    fn device_count(&self) -> Result<c_int> {
        let mut count = 0;
        self.check(unsafe { (self.get_device_count)(&mut count) }, "hipGetDeviceCount")?;
        Ok(count)
    }

    fn attribute(&self, attribute: c_int, ordinal: c_int) -> Result<c_int> {
        let mut value = 0;
        self.check(
            unsafe { (self.device_get_attribute)(&mut value, attribute, ordinal) },
            "hipDeviceGetAttribute",
        )?;
        Ok(value)
    }

    fn function(&self, module: *mut c_void, name: &CStr) -> Result<*mut c_void> {
        let mut func = null_mut();
        self.check(unsafe { (self.module_get_function)(&mut func, module, name.as_ptr()) }, "hipModuleGetFunction")?;
        Ok(func)
    }

    fn function_attribute(&self, func: *mut c_void, attribute: c_int) -> Result<c_int> {
        let mut value = 0;
        self.check(unsafe { (self.func_get_attribute)(&mut value, attribute, func) }, "hipFuncGetAttribute")?;
        Ok(value)
    }

    fn alloc(&self, bytes: usize) -> Result<*mut c_void> {
        let mut ptr = null_mut();
        self.check(unsafe { (self.malloc)(&mut ptr, bytes) }, "hipMalloc")?;
        Ok(ptr)
    }

    fn upload<T: Copy>(&self, dst: *mut c_void, src: &[T]) -> Result<()> {
        let bytes = size_of_val(src);
        self.check(unsafe { (self.memcpy_htod)(dst, src.as_ptr().cast(), bytes) }, "hipMemcpyHtoD")
    }

    fn clone_htod<T: Copy>(&self, src: &[T]) -> Result<*mut c_void> {
        let dst = self.alloc(size_of_val(src))?;
        self.upload(dst, src)?;
        Ok(dst)
    }

    fn download<T: Copy>(&self, dst: &mut [T], src: *mut c_void) -> Result<()> {
        let bytes = size_of_val(dst);
        self.check(unsafe { (self.memcpy_dtoh)(dst.as_mut_ptr().cast(), src, bytes) }, "hipMemcpyDtoH")
    }

    fn launch(&self, func: *mut c_void, grid: u32, block: u32, shared: u32, stream: *mut c_void, args: &mut [*mut c_void]) -> Result<()> {
        let code = unsafe {
            (self.launch_kernel)(func, grid, 1, 1, block, 1, 1, shared, stream, args.as_mut_ptr(), null_mut())
        };
        self.check(code, "hipModuleLaunchKernel")
    }
}

/// The first HIP runtime on this machine that sees a GPU.
fn load_hip() -> Option<(Arc<Hip>, c_int)> {
    LIBRARIES.iter().find_map(|name| {
        let hip = Hip::load(name).ok()?;
        let count = hip.device_count().ok().filter(|&count| count > 0)?;
        Some((Arc::new(hip), count))
    })
}

pub struct HipDevice {
    hip: Arc<Hip>,
    ordinal: c_int,
    name: String,
    arch: Option<&'static str>,
    module: *mut c_void,
    cus: u32,
    memory: usize,
    pci: [i32; 3],
}

impl HipDevice {
    pub fn default_lanes(&self) -> u32 {
        default_lanes(self.cus)
    }

    pub fn bus(&self) -> String {
        bus(self.pci)
    }

    pub fn sensor(&self, sensors: &AmdSensors) -> Option<Sensor> {
        sensors.sensor(self.pci)
    }

    /// Cells for one row of the `numen-miner devices` table.
    pub fn row(&self, number: usize) -> [String; 7] {
        [
            number.to_string(),
            self.name.clone(),
            bus(self.pci),
            self.arch.unwrap_or("unsupported").to_string(),
            self.cus.to_string(),
            gib(self.memory),
            self.default_lanes().to_string(),
        ]
    }
}

impl fmt::Display for HipDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, bus {}, {}, {} CUs, {}",
            self.name,
            bus(self.pci),
            self.arch.unwrap_or("unsupported"),
            self.cus,
            gib(self.memory)
        )
    }
}

/// Every AMD GPU the HIP runtime sees, in PCI order.
fn hip_devices() -> Vec<HipDevice> {
    let Some((hip, count)) = load_hip() else {
        log::info!("no HIP runtime sees a GPU, skipped");
        return Vec::new();
    };
    let mut devices: Vec<HipDevice> = (0..count)
        .filter_map(|ordinal| match probe_hip(&hip, ordinal) {
            Ok(device) => Some(device),
            Err(e) => {
                log::warn!("HIP device {ordinal}: {e:#}");
                None
            }
        })
        .collect();
    devices.sort_by_key(|device| device.pci);
    devices
}

/// Reads the device and loads the one embedded code object built for its
/// architecture. The runtime refuses every other one.
fn probe_hip(hip: &Arc<Hip>, ordinal: c_int) -> Result<HipDevice> {
    let mut name = [0 as c_char; 256];
    hip.check(
        unsafe { (hip.device_get_name)(name.as_mut_ptr(), name.len() as c_int, ordinal) },
        "hipDeviceGetName",
    )?;
    let mut memory = 0;
    hip.check(unsafe { (hip.device_total_mem)(&mut memory, ordinal) }, "hipDeviceTotalMem")?;
    hip.check(unsafe { (hip.set_device)(ordinal) }, "hipSetDevice")?;
    let loaded = CODE_OBJECTS.iter().find_map(|&(arch, image)| {
        let mut module = null_mut();
        let code = unsafe { (hip.module_load_data)(&mut module, image.as_ptr().cast()) };
        (code == 0).then_some((arch, module))
    });
    Ok(HipDevice {
        hip: hip.clone(),
        ordinal,
        name: unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned(),
        arch: loaded.map(|(arch, _)| arch),
        module: loaded.map_or(null_mut(), |(_, module)| module),
        cus: hip.attribute(MULTIPROCESSOR_COUNT, ordinal)? as u32,
        memory,
        pci: [
            hip.attribute(PCI_DOMAIN_ID, ordinal)?,
            hip.attribute(PCI_BUS_ID, ordinal)?,
            hip.attribute(PCI_DEVICE_ID, ordinal)?,
        ],
    })
}

/// A block per nonce, the kernels `CudaBackend` runs built for AMD.
struct HipQueue { hip: Arc<Hip>, stream: *mut c_void }
impl HipQueue {
    fn new(hip: Arc<Hip>) -> Result<Self> {
        let mut q = Self { hip, stream: null_mut() };
        q.hip.check(unsafe { (q.hip.stream_create)(&mut q.stream) }, "hipStreamCreate")?;
        Ok(q)
    }
}
impl Drop for HipQueue {
    fn drop(&mut self) { unsafe {
        if !self.stream.is_null() { (self.hip.stream_sync)(self.stream); (self.hip.stream_destroy)(self.stream); }
    } }
}
// Two independent task/result slots; scratch is shared on one ordered stream.
// The second batch cannot overwrite the first batch's pinned results.
struct HipSlot {
    task: *mut c_void, nonce: *mut c_void, work: *mut c_void, count: *mut c_void,
    event: *mut c_void, timing_start: *mut c_void, timing_end: *mut c_void, host: *mut c_void, hip: Arc<Hip>,
}
impl Drop for HipSlot {
    fn drop(&mut self) { unsafe {
        for e in [self.event,self.timing_start,self.timing_end] { if !e.is_null() { (self.hip.event_destroy)(e); } }
        for p in [self.task,self.nonce,self.work,self.count] { if !p.is_null() { (self.hip.free)(p); } }
        if !self.host.is_null() { (self.hip.host_free)(self.host); }
    } }
}
impl HipSlot {
    fn new(hip: Arc<Hip>, capacity: usize) -> Result<Self> {
        let mut s = Self { hip, task:null_mut(), nonce:null_mut(), work:null_mut(), count:null_mut(), event:null_mut(), timing_start:null_mut(), timing_end:null_mut(), host:null_mut() };
        s.task=s.hip.alloc(size_of::<coop::Task>())?;
        s.nonce=s.hip.alloc(capacity*32)?; s.work=s.hip.alloc(capacity*32)?; s.count=s.hip.alloc(4)?;
        s.hip.check(unsafe {(s.hip.host_malloc)(&mut s.host, size_of::<coop::Task>()+8+capacity*64,0)}, "hipHostMalloc results")?;
        s.hip.check(unsafe {(s.hip.event_create)(&mut s.event,2)}, "hipEventCreateWithFlags")?;
        s.hip.check(unsafe {(s.hip.event_create)(&mut s.timing_start,0)}, "hip timing start")?;
        s.hip.check(unsafe {(s.hip.event_create)(&mut s.timing_end,0)}, "hip timing end")?;
        Ok(s)
    }
    fn host_count(&self)->*mut c_void { unsafe { self.host.cast::<u8>().add(size_of::<coop::Task>()).cast() } }
    fn host_nonce(&self)->*mut c_void { unsafe { self.host_count().cast::<u8>().add(8).cast() } }
    fn host_work(&self,capacity:usize)->*mut c_void { unsafe { self.host_nonce().cast::<u8>().add(capacity*32).cast() } }
}
pub struct HipBackend {
    queue: HipQueue,
    slots: [HipSlot; 2],
    hip: Arc<Hip>,
    ordinal: c_int,
    lanes: u32,
    draw: *mut c_void,
    scan: *mut c_void,
    finish: *mut c_void,
    /// Scanning blocks the device holds at once, the scan kernel's grid.
    resident: u32,
    /// The launch's task. Rust hands a struct argument to an AMD kernel by
    /// pointer, so the task rides in device memory rather than in the launch.
    d_dirs: *mut c_void,
    d_tris: *mut c_void,
    d_patches: *mut c_void,
    d_params: *mut c_void,
    d_sums: *mut c_void,
    d_stream: *mut c_void,
}

// HIP handles and device pointers belong to the process, not to the thread
// that created them.
unsafe impl Send for HipBackend {}

impl HipBackend {
    pub fn new(number: usize, device: &HipDevice, lanes: Option<u32>) -> Result<Self> {
        if device.arch.is_none() {
            bail!("{} has no embedded kernel for its architecture", device.name);
        }
        let hip = device.hip.clone();
        hip.check(unsafe { (hip.set_device)(device.ordinal) }, "hipSetDevice")?;
        let lanes = lanes.unwrap_or(device.default_lanes());
        let scan = hip.function(device.module, c"poscan_scan")?;
        let mut per_unit = 0;
        hip.check(
            unsafe { (hip.occupancy)(&mut per_unit, scan, coop::THREADS as c_int, coop::SHARED as usize) },
            "hipModuleOccupancyMaxActiveBlocksPerMultiprocessor",
        )?;
        // HIP counts an RDNA workgroup processor as one multiprocessor but
        // sizes the occupancy for one of its two compute units. Twice what it
        // reports is then the true count, or on a runtime that counts every
        // unit, a second full round that costs nothing.
        let rdna = device.arch.is_some_and(|arch| arch.starts_with("gfx1"));
        let resident = device.cus * per_unit as u32 * if rdna { 2 } else { 1 };
        if resident == 0 {
            bail!("{} cannot hold a scanning block", device.name);
        }
        log::info!(
            "gpu{number} {device}, {lanes} nonces per launch, {resident} resident blocks, {} registers, \
             {} B scratch, {} state",
            hip.function_attribute(scan, FUNC_NUM_REGS)?,
            hip.function_attribute(scan, FUNC_LOCAL_SIZE_BYTES)?,
            mib(state_bytes(lanes, resident))
        );

        let Packed { dirs, tris, patches } = blank();
        let alloc = |bytes: usize, what: &str| hip.alloc(bytes).with_context(|| format!("allocate {what}"));
        Ok(HipBackend {
            queue: HipQueue::new(hip.clone())?,
            slots: [HipSlot::new(hip.clone(), lanes as usize)?, HipSlot::new(hip.clone(), lanes as usize)?],
            ordinal: device.ordinal,
            lanes,
            draw: hip.function(device.module, c"poscan_draw")?,
            finish: hip.function(device.module, c"poscan_finish")?,
            scan,
            resident,
            d_dirs: hip.clone_htod(&dirs).context("upload blank directions")?,
            d_tris: hip.clone_htod(&tris).context("upload blank faces")?,
            d_patches: hip.clone_htod(&patches).context("upload blank patches")?,
            d_params: alloc(lanes as usize * size_of::<Params>(), "parameters")?,
            d_sums: alloc(lanes as usize * size_of::<Sums>(), "sums")?,
            d_stream: alloc(resident as usize * coop::STREAM_BYTES, "sample stream")?,
            hip,
        })
    }

    /// Run a launch over `job` to completion.
    fn enqueue(&self, job: &Job, index: usize) -> Result<()> { self.enqueue_active(job,index,self.lanes) }
    fn enqueue_active(&self, job: &Job, index: usize, active: u32) -> Result<()> {
        let hip = &self.hip;
        let slot = &self.slots[index];
        hip.check(unsafe { (hip.set_device)(self.ordinal) }, "hipSetDevice")?;
        let task = coop::Task { pre_hash: job.pre_hash, nonce: job.nonce_start, threshold: job.threshold };
        unsafe { slot.host.cast::<coop::Task>().write(task); }
        hip.check(unsafe { (hip.memcpy_async)(slot.task, slot.host, size_of::<coop::Task>(), 1, self.queue.stream) }, "hipMemcpyAsync task")?;
        hip.check(unsafe { (hip.memset_async)(slot.count, 0, 4, self.queue.stream) }, "hipMemsetAsync")?;

        hip.check(unsafe {(hip.event_record)(slot.timing_start,self.queue.stream)}, "hip timing start")?;
        let serial = active.div_ceil(SERIAL_BLOCK);
        hip.launch(
            self.draw,
            serial,
            SERIAL_BLOCK,
            coop::DRAW_SHARED * SERIAL_BLOCK,
            self.queue.stream,
            &mut [arg(&slot.task), arg(&active), arg(&self.d_params)],
        )?;
        hip.launch(
            self.scan,
            active.min(self.resident),
            coop::THREADS,
            coop::SHARED,
            self.queue.stream,
            &mut [
                arg(&self.d_dirs),
                arg(&self.d_tris),
                arg(&self.d_patches),
                arg(&self.d_params),
                arg(&self.d_sums),
                arg(&self.d_stream),
                arg(&active),
            ],
        )?;
        hip.launch(
            self.finish,
            serial,
            SERIAL_BLOCK,
            0,
            self.queue.stream,
            &mut [
                arg(&self.d_sums),
                arg(&slot.task),
                arg(&active),
                arg(&slot.nonce),
                arg(&slot.work),
                arg(&slot.count),
            ],
        )?;
        hip.check(unsafe {(hip.event_record)(slot.timing_end,self.queue.stream)}, "hip timing end")?;
        let capacity = self.lanes as usize;
        for (dst, src, bytes) in [(slot.host_count(), slot.count, 4), (slot.host_nonce(), slot.nonce, capacity*32), (slot.host_work(capacity), slot.work, capacity*32)] {
            hip.check(unsafe {(hip.memcpy_async)(dst,src,bytes,2,self.queue.stream)}, "hipMemcpyAsync results")?;
        }
        hip.check(unsafe {(hip.event_record)(slot.event,self.queue.stream)}, "hipEventRecord")
    }

    fn collect(&self, index: usize) -> Result<Vec<Candidate>> {
        let slot = &self.slots[index];
        self.hip.check(unsafe {(self.hip.event_sync)(slot.event)}, "hipEventSynchronize")?;
        let count = unsafe { slot.host_count().cast::<u32>().read_unaligned() };
        if count > self.lanes { bail!("HIP invalid candidate count: {count}"); }
        let count = if cfg!(feature="hip-multi") { count } else { count.min(1) } as usize;
        Ok((0..count).map(|i| unsafe { Candidate {
            nonce: slot.host_nonce().cast::<[u64;4]>().add(i).read_unaligned(),
            work: slot.host_work(self.lanes as usize).cast::<[u8;32]>().add(i).read_unaligned(),
        }}).collect())
    }
    fn kernel_ms(&self, index: usize) -> Option<f64> {
        let slot = &self.slots[index]; let mut ms = 0f32;
        let rc = unsafe {(self.hip.event_elapsed)(&mut ms,slot.timing_start,slot.timing_end)};
        (rc == 0 && ms.is_finite() && ms >= 0.0).then_some(ms as f64)
    }
    fn search(&self, job: &Job) -> Result<Vec<Candidate>> {
        self.enqueue(job,0)?; self.collect(0)
    }

    pub fn verify_candidate_path(&self, sensor: &Sensor, count: u32) -> Result<()> {
        use anyhow::ensure;
        ensure!(self.lanes == 1 && count > 0, "self-test requires one lane and positive count");
        let mut matched = 0;
        for i in 0..count {
            ensure!(sensor.read().temp.is_some_and(|t| t < 70.0), "self-test stopped: missing temperature or >=70 C");
            let job = Job { remote: 0, generation: 0, pre_hash: crate::consensus_test::vector(i).0, threshold: [255; 32], nonce_start: crate::consensus_test::vector(i).1 };
            let hit = self.search(&job)?.into_iter().next().context("HIP returned no candidate")?;
            ensure!(hit.nonce == job.nonce_start, "incorrect HIP nonce");
            if crate::consensus_test::check(job.pre_hash, hit.nonce, hit.work)? { matched += 1; }
            let exact = Job { threshold: hit.work, ..job };
            let again = self.search(&exact)?.into_iter().next().context("HIP rejected exact target")?;
            ensure!(again.nonce == exact.nonce_start && again.work == hit.work, "HIP result not repeatable");
            let negative = Job { threshold: [0; 32], ..exact };
            ensure!(self.search(&negative)?.is_empty() || hit.work == [0; 32], "HIP accepted impossible target");
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("HIP exact node matches: {matched}/{count}");
        ensure!(matched == count, "HIP consensus parity failed");
        println!("SELF-TEST PASS: HIP {matched}/{count} canonical matches; no network submission");
        Ok(())
    }

    /// Raw features of one launch's nonces from `start`, as
    /// `CudaBackend::features` takes them.
    pub fn features(&self, pre_hash: &[u8; 32], start: u64) -> Result<Vec<Option<[f64; N_FEATURES]>>> {
        self.search(&dump_job(pre_hash, start))?;
        let mut sums = vec![0u8; self.lanes as usize * size_of::<Sums>()];
        self.hip.download(&mut sums, self.d_sums)?;
        Ok(features_from(&sums))
    }
}

impl Drop for HipBackend {
    fn drop(&mut self) { unsafe {
        (self.hip.set_device)(self.ordinal);
        (self.hip.stream_sync)(self.queue.stream);
        for p in [self.d_dirs,self.d_tris,self.d_patches,self.d_params,self.d_sums,self.d_stream] { (self.hip.free)(p); }
    } }
}

/// One kernel argument as HIP takes it, a pointer to the value.
fn arg<T>(value: &T) -> *mut c_void {
    (value as *const T).cast_mut().cast()
}

pub fn hip_worker(shared: Arc<Shared>, meter: Arc<Meter>, backend: HipBackend, intensity: u32) {
    let capacity = backend.lanes as u64;
    let adaptive = std::env::var(format!("NUMEN_PROFILE_{}_ADAPTIVE",meter.name)).as_deref()==Ok("1");
    let mut lanes = std::env::var(format!("NUMEN_PROFILE_{}_BATCH", meter.name)).ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(capacity).clamp((capacity/8).max(1), capacity);
    let mut adjusted = Instant::now();
    let coordinated = std::env::var_os("NUMEN_TUNE_TOKEN").is_some() && adaptive;
    meter.batch_capacity.store(capacity, std::sync::atomic::Ordering::Relaxed);
    meter.active_batch.store(lanes, std::sync::atomic::Ordering::Relaxed);
    log::info!("{} HIP multi-candidate: {}", meter.name, cfg!(feature = "hip-multi"));
    let mut prep = if adaptive && !coordinated { None } else { Some(JobPrep::new(shared.clone(), meter.clone(), lanes)) };
    let (tx, rx) = std::sync::mpsc::sync_channel::<(Job, Candidate)>(2);
    let verify_shared = shared.clone();
    let verify_meter = meter.clone();
    let verifier = std::thread::Builder::new().name(format!("{}-hip-canonical", meter.name)).spawn(move || {
        while let Ok((job, hit)) = rx.recv() {
            if verify_shared.stopped() { break; }
                if !verify_shared.job_current(&job) { continue; }
            verify_shared.found(&verify_meter, &job, hit);
        }
    }).ok();
    let mut batches = 0u64;
    let mut active = Duration::ZERO;
    let mut report = Instant::now();
    let mut paired = 0u64;
    let mut last_batch = Duration::MAX;
    let pipelined = std::env::var_os("NUMEN_SERIAL_HIP").is_none();
    'mining: while !shared.stopped() {
        if meter.paused() { std::thread::sleep(Duration::from_millis(100)); continue; }
        
        if coordinated {
            let requested = meter.tune_batch.load(std::sync::atomic::Ordering::Relaxed);
            if requested > 0 && requested != lanes {
                lanes = requested.clamp((capacity/8).max(1), capacity);
                // Recreate prefetch to avoid reusing nonce ranges reserved for a different batch.
                prep = None;
                prep = Some(JobPrep::new(shared.clone(), meter.clone(), lanes));
            }
        }
        meter.active_batch.store(lanes, std::sync::atomic::Ordering::Relaxed);
        let Some(job) = (if adaptive && !coordinated { shared.device_job(&meter, lanes) } else { prep.as_mut().unwrap().next(&shared, &meter, lanes) }) else { std::thread::sleep(Duration::from_millis(20)); continue; };
        if meter.paused() || !shared.job_current(&job) { continue; }
        let started = Instant::now();
        if let Err(e) = backend.enqueue_active(&job,0,lanes as u32) { log::error!("{}: {e:#}",meter.name); shared.stop(); break; }
        let mut jobs = vec![job];
        let duty = meter.intensity().min(intensity);
        if pipelined && last_batch <= Duration::from_millis(250) && (duty >= 80 || (duty >= 40 && last_batch <= Duration::from_millis(25))) && !meter.paused() && !shared.stopped() {
            if let Some(next) = (if adaptive && !coordinated { shared.device_job(&meter, lanes) } else { prep.as_mut().unwrap().next(&shared,&meter,lanes) }).filter(|j| shared.job_current(j)) {
                if let Err(e) = backend.enqueue_active(&next,1,lanes as u32) { log::error!("{}: {e:#}",meter.name); shared.stop(); break; }
                jobs.push(next); paired += 1;
            }
        }
        let launch_count = jobs.len() as u32;
        for (index,job) in jobs.into_iter().enumerate() {
            let hits = match backend.collect(index) { Ok(h)=>h, Err(e)=>{log::error!("{}: {e:#}",meter.name); shared.stop(); break 'mining;} };
            if let Some(ms) = backend.kernel_ms(index) { meter.record_kernel_ms(ms); }
            meter.add_remote(job.remote,lanes); if !shared.job_current(&job) { meter.add_stale(lanes); } batches += 1;
            for candidate in hits {
                if shared.stopped() || !shared.job_current(&job) { break; }
                if verifier.is_some() {
                    let copy = Job { remote:job.remote,generation:job.generation,pre_hash:job.pre_hash,threshold:job.threshold,nonce_start:job.nonce_start };
                    if let Err(e)=tx.send((copy,candidate)) { let (j,h)=e.0; if !shared.stopped() { shared.found(&meter,&j,h); } }
                } else { shared.found(&meter,&job,candidate); }
            }
        }
        let elapsed=started.elapsed(); last_batch=elapsed/launch_count;
        if adaptive && !coordinated && adjusted.elapsed() >= Duration::from_secs(30) {
            let old=lanes;
            if last_batch > Duration::from_millis(200) || meter.intensity()<50 { lanes=(lanes*3/4).max((capacity/8).max(1)); }
            else if last_batch < Duration::from_millis(80) && meter.intensity()>=75 { lanes=(lanes+ (capacity/8).max(1)).min(capacity); }
            if old!=lanes { log::info!("{} adaptive batch {} -> {}",meter.name,old,lanes); }
            adjusted=Instant::now();
        } active+=elapsed;
        duty_wait_live(&shared,&meter,elapsed,intensity);
        if report.elapsed() >= Duration::from_secs(15) {
            log::info!("{} HIP timing: batches={batches}, mean_batch_ms={:.3}, batch={lanes}, paired_cycles={paired}",meter.name,active.as_secs_f64()*1000.0/batches.max(1) as f64);
            batches=0; paired=0; active=Duration::ZERO; report=Instant::now();
        }
    }
    drop(tx);
    if let Some(handle) = verifier { if handle.join().is_err() { log::error!("{} HIP canonical helper panicked", meter.name); } }
}

fn idle_time(active: Duration, intensity: u32) -> Duration {
    active.mul_f64((100 - intensity) as f64 / intensity as f64)
}
// Re-evaluate duty during idle instead of sleeping against a stale low setting.
fn duty_wait_live(shared: &Shared, meter: &Meter, active: Duration, ceiling: u32) {
    let start = Instant::now();
    while !shared.stopped() && !meter.paused() {
        let target = idle_time(active, meter.intensity().min(ceiling).max(1));
        let remaining = target.saturating_sub(start.elapsed());
        if remaining.is_zero() { break; }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}
fn duty_wait(shared: &Shared, active: Duration, intensity: u32) {
    let until = Instant::now() + idle_time(active, intensity);
    while !shared.stopped() {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() { break; }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}
#[cfg(test)]
mod duty_tests {
    use super::*;
    #[test] fn duty_ratios() {
        let active = Duration::from_millis(10);
        assert_eq!(idle_time(active, 25), Duration::from_millis(30));
        assert_eq!(idle_time(active, 50), active);
        assert_eq!(idle_time(active, 100), Duration::ZERO);
    }
}
