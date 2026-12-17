mod api;
mod cli;
mod cpu;
mod consensus_test;
mod engine;
mod gpu;
mod rpc;
mod stratum;
mod telemetry;
mod upstream;

use clap::Parser;
use cli::{Command, Cli, GpuChoice, Rig};
use comfy_table::Table;
use engine::Shared;
use nvml_wrapper::Nvml;
use primitive_types::U256;
use std::sync::Arc;
use std::thread::JoinHandle;
use telemetry::{AmdSensors, TempLimit};
use std::time::{Duration, Instant};
use upstream::Upstream;

use crate::gpu::{Gpu, cuda_worker, hip_worker};

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    if cli.desktop_profiles { log::info!("Desktop per-GPU profiles enabled"); }
    match &cli.command {
        Some(Command::Devices) => list_devices(),
        Some(Command::Bench(rig)) => bench(rig, cli.report_interval, cli.api_port).await,
        Some(Command::Dump { device, count, out }) => {
            if let Err(e) = dump_cuda(*device, *count, out) { log::error!("{e:#}"); std::process::exit(1); }
        }
        Some(Command::SelfTest { device, count, cpu }) => {
            if let Err(e) = if *cpu { consensus_test::cpu(*count) } else { self_test(*device, *count) } { log::error!("SELF-TEST FAIL: {e:#}"); std::process::exit(1); }
        }
        None => work(&cli).await,

    }
}

fn list_devices() {
    let gpus = gpu::gpus();
    if gpus.is_empty() {
        println!("no GPUs found");
        return;
    }
    let mut table = Table::new();
    table.set_header(["Device", "Name", "Bus", "Compute", "SMs/CUs", "Memory", "Default batch"]);
    for (number, gpu) in gpus.iter().enumerate() {
        table.add_row(match gpu {
            Gpu::Cuda(device) => device.row(number),
            Gpu::Hip(device) => device.row(number),
        });
    }
    println!("{table}");
}

async fn bench(rig: &Rig, report_interval: u64, api_port: u16) {
    let limit = match rig.temp_limit() { Ok(v) => v, Err(e) => { log::error!("{e}"); return; } };
    let shared = Arc::new(Shared::new());
    shared.set_task([0; 32], U256::MAX, 0);
    tokio::spawn(api::serve(shared.clone(), api_port));
    let workers = spawn_workers(rig, &shared);

    tokio::select! {
        _ = report_loop(shared.clone(), report_interval, limit, rig) => {}
        _ = tokio::signal::ctrl_c() => log::info!("shutting down"),
    }

    shared.stop();
    for w in workers {
        let _ = w.join();
    }
}

async fn work(cli: &Cli) {
    let setup = Upstream::new(cli.url.clone(), cli.user.clone(), cli.pass.clone())
        .and_then(|upstream| Ok((upstream, cli.rig.temp_limit()?)));
    let (upstream, limit) = match setup {
        Ok(setup) => setup,
        Err(e) => {
            log::error!("{e:#}");
            std::process::exit(1);
        }
    };
    let primary = Arc::new(Shared::new());
    let secondary = Arc::new(Shared::new());
    let second = cli.second_url.clone().map(|url| Upstream::new(vec![url], cli.user.clone(), cli.pass.clone()).expect("second endpoint login"));
    let shared = if second.is_some() { Arc::new(Shared::multi(vec![primary.clone(), secondary.clone()])) } else { primary.clone() };
    let mut workers = if cli.no_gpu { Vec::new() } else { spawn_gpu_workers(&cli.rig.gpus, &shared) };
    if cli.cpu_threads > 0 {
        if !cli.cpu_os_protection { log::error!("CPU mining requires explicit --cpu-os-protection opt-in"); std::process::exit(1); }
        let max = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        if cli.cpu_offset.checked_add(cli.cpu_threads).is_none_or(|n| n > max) { log::error!("Invalid CPU allocation"); std::process::exit(1); }
        workers.extend(cpu::spawn_cpu_workers((cli.cpu_offset..cli.cpu_offset+cli.cpu_threads).map(Some).collect(), &shared));
    }
    if workers.is_empty() { log::error!("No usable mining device"); std::process::exit(1); }

    tokio::spawn(api::serve(shared.clone(), cli.api_port));

    tokio::select! {
        _ = upstream.run(&primary) => {}
        _ = async { if let Some(second) = second { second.run(&secondary).await; } else { std::future::pending::<()>().await; } } => {}
        _ = report_loop(shared.clone(), cli.report_interval, limit, &cli.rig) => {}
        _ = tokio::signal::ctrl_c() => log::info!("shutting down"),
    }

    shared.stop();
    for w in workers {
        let _ = w.join();
    }
}

fn spawn_workers(rig: &Rig, shared: &Arc<Shared>) -> Vec<JoinHandle<()>> {
    let workers = spawn_gpu_workers(&rig.gpus, shared);
    if workers.is_empty() {
        log::error!("no usable GPU");
        std::process::exit(1);
    }
    workers
}

fn spawn_gpu_workers(choice: &GpuChoice, shared: &Arc<Shared>) -> Vec<JoinHandle<()>> {
    let intensity = choice.intensity;
    log::info!("Default GPU duty ceiling (per-device override allowed): {intensity}%");
    let nvml = if std::env::var_os("NUMEN_NO_NVML").is_some() { None } else { Nvml::init().ok().map(Arc::new) };
    let amd_sensors = AmdSensors::new();
    let gpus = gpu::gpus()
        .into_iter()
        .enumerate()
        .filter(|(number, _)| choice.mines_on_gpu(*number));
    let mut workers = Vec::new();
    for (position, (number, gpu)) in gpus.enumerate() {
        let lanes = choice.lanes_for(position);
        let configured = profile(number, "DUTY", intensity, 10, 100);
        let initial = configured;
        let intensity = if profile(number, "ADAPTIVE", 0, 0, 1)==1 {100} else {initial};
        log::info!("gpu{number} effective duty ceiling: {intensity}%");
        let shared = shared.clone();
        let worker = match gpu {
            Gpu::Cuda(device) => gpu::CudaBackend::new(number, &device, lanes).map(|backend| {
                let sensor = nvml.as_ref().map(|nvml| device.sensor(nvml));
                let meter = shared.meter(format!("gpu{number}"), device.bus(), sensor);
                meter.set_manual_duty(initial);
                if std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { meter.tune_duty.store(initial as u64, std::sync::atomic::Ordering::Relaxed); }
                std::thread::spawn(move || cuda_worker(shared, meter, backend, intensity))
            }),
            Gpu::Hip(device) => gpu::HipBackend::new(number, &device, lanes).map(|backend| {
                let meter = shared.meter(format!("gpu{number}"), device.bus(), device.sensor(&amd_sensors));
                meter.set_manual_duty(initial);
                if std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { meter.tune_duty.store(initial as u64, std::sync::atomic::Ordering::Relaxed); }
                std::thread::spawn(move || hip_worker(shared, meter, backend, intensity))
            }),
        };
        match worker {
            Ok(worker) => workers.push(worker),
            Err(e) => log::error!("gpu{number}: {e:#}"),
        }
    }
    workers
}

async fn report_loop(shared: Arc<Shared>, interval: u64, limit: Option<TempLimit>, rig: &Rig) {
    let every = Duration::from_secs(interval.max(1));
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    let mut thermal = tokio::time::interval(Duration::from_millis(100));
    thermal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut report = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    loop {
        tokio::select! {
            _ = sample.tick() => {
                let now = Instant::now();
                for meter in shared.meters() {
                    meter.sample(now);
                }
            }
            _ = thermal.tick() => {
                for meter in shared.meters() {
                    if meter.name == "cpu" {
                        meter.set_manual_duty(100);
                        meter.sense(Instant::now(), None, 0.0, 0.0);
                        meter.regulate_manual(100, 0);
                        continue;
                    }
                    let number = meter.name.strip_prefix("gpu").and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
                    let stop = profile(number, "TEMP", rig.temp_stop, 55, 85).clamp(55, 85);
                    let protect = profile(number, "PROTECT", stop, 55, stop);
                    let stop = protect;
                    let operating = profile(number, "OPERATING", rig.target_temp, 50, protect-5).clamp(50, protect-5);
                    let resume = operating - 3;
                    let [resume, operating, protect, stop, _floor] = meter.live_profile.lock().expect("profile lock").unwrap_or([resume, operating, protect, stop, profile(number, "MIN_DUTY", 75, 10, 100)]);
                    let power = profile(number, "POWER", rig.target_power, 0, 2000);
                    let ceiling = profile(number, "DUTY", rig.gpus.intensity, 10, 100);
                    let local_limit = limit.map(|_| TempLimit { stop: if std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { stop as f64 } else { protect as f64 }, start: resume as f64 });
                    meter.sense(Instant::now(), local_limit, operating as f64, stop as f64);
                    if meter.status() == "THERMAL SHUTDOWN" {
                        shared.stop();
                        return;
                    }
                    if profile(number, "ADAPTIVE", 0, 0, 1)==1 { let requested = meter.tune_duty.load(std::sync::atomic::Ordering::Relaxed) as u32; if std::env::var_os("NUMEN_TUNE_TOKEN").is_some() { meter.set_manual_duty(if requested == 0 { ceiling } else { requested }); } else { meter.regulate(if requested == 0 {ceiling.min(40)} else {requested}, operating, power); } } else { meter.regulate_manual(ceiling, power); }
                }
            }
            _ = report.tick() => log::info!("{}", speed_report(&shared)),
        }
    }
}

fn speed_report(shared: &Shared) -> String {
    let now = Instant::now();
    let mut table = Table::new();
    table.set_header(["Device", "Speed", "Duty", "Accepted", "Rejected", "Temp", "Power"]);
    for meter in shared.meters() {
        let reading = meter.reading();
        table.add_row([
            meter.name.clone(),
            hashrate(meter.rate_snapshot(now).3.iter().sum()),
            format!("{}%", meter.intensity()),
            meter.accepted().to_string(),
            meter.rejected().to_string(),
            reading.temp.map_or("n/a".into(), |temp| format!("{temp:.0} C")),
            reading.power.map_or("n/a".into(), |power| format!("{power:.0} W")),
        ]);
    }
    let (accepted, rejected) = shared.verdicts();
    format!("speed {}, accepted {accepted}, rejected {rejected}\n{table}", hashrate(shared.meters().iter().map(|m| m.rate_snapshot(now).3.iter().sum::<f64>()).sum()))
}

fn hashrate(rate: f64) -> String {
    let (rate, unit) = match rate {
        r if r < 1e4 => (r, "H/s"),
        r if r < 1e7 => (r / 1e3, "KH/s"),
        r if r < 1e10 => (r / 1e6, "MH/s"),
        r => (r / 1e9, "GH/s"),
    };
    format!("{rate:.2} {unit}")
}

fn dump_cuda(number: usize, count: u32, path: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use std::io::Write;
    let device = gpu::gpus().into_iter().nth(number).context("GPU not found")?;
    let device = match device {
        Gpu::Cuda(device) => device,
        Gpu::Hip(device) => {
            let sensors = AmdSensors::new();
            let sensor = device.sensor(&sensors).context("AMD temperature sensor required for self-test")?;
            return gpu::HipBackend::new(number, &device, Some(1))?.verify_candidate_path(&sensor, count);
        }
    };
    let nvml = Arc::new(Nvml::init().context("NVML required for dump")?);
    let sensor = device.sensor(&nvml);
    let pre_hash = [0x2a; 32];
    let mut text = Vec::new();
    writeln!(text, "pre_hash {}", hex::encode(pre_hash))?;
    let mut backend = gpu::CudaBackend::new(number, &device, Some(1))?;
    for n in 0..count {
        let reading = sensor.read();
        ensure!(reading.temp.is_some_and(|t| t < 70.0) && reading.power.is_some_and(|p| p <= 30.0), "dump stopped: sensor missing or temperature/power limit reached");
        let rows = backend.features(&pre_hash, n as u64)?;
        ensure!(rows.len() == 1, "unexpected feature count");
        write!(text, "{n}")?;
        match rows[0] {
            Some(features) => { for f in features { write!(text, " {f:.17e}")?; } }
            None => write!(text, " -")?,
        }
        writeln!(text)?;
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(path, text)?;
    Ok(())
}

fn self_test(number: usize, count: u32) -> anyhow::Result<()> {
    use anyhow::Context;
    let device = gpu::gpus().into_iter().nth(number).context("GPU not found")?;
    let device = match device {
        Gpu::Cuda(device) => device,
        Gpu::Hip(device) => {
            let sensors = AmdSensors::new();
            let sensor = device.sensor(&sensors).context("AMD temperature sensor required for self-test")?;
            return gpu::HipBackend::new(number, &device, Some(1))?.verify_candidate_path(&sensor, count);
        }
    };
    let nvml = Arc::new(Nvml::init().context("NVML required for self-test")?);
    let sensor = device.sensor(&nvml);
    let mut backend = gpu::CudaBackend::new(number, &device, Some(1))?;
    backend.verify_candidate_path(&sensor, count)
}

fn profile(number: usize, key: &str, default: u32, min: u32, max: u32) -> u32 {
    std::env::var(format!("NUMEN_PROFILE_gpu{number}_{key}")).ok().and_then(|v| v.parse::<u32>().ok()).filter(|v| *v >= min && *v <= max).unwrap_or(default)
}
