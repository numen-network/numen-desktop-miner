mod api;
mod cli;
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
    match &cli.command {
        Some(Command::Devices) => list_devices(),
        Some(Command::Bench(rig)) => bench(rig, cli.report_interval, cli.api_port).await,
        Some(Command::Dump { device, count, out }) => {
            if let Err(e) = dump_cuda(*device, *count, out) { log::error!("{e:#}"); std::process::exit(1); }
        }
        Some(Command::SelfTest { device, count }) => {
            if let Err(e) = self_test(*device, *count) { log::error!("SELF-TEST FAIL: {e:#}"); std::process::exit(1); }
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
    let shared = Arc::new(Shared::new());
    let workers = spawn_workers(&cli.rig, &shared);

    tokio::spawn(api::serve(shared.clone(), cli.api_port));

    tokio::select! {
        _ = upstream.run(&shared) => {}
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
    log::info!("GPU duty cycle target: {intensity}%");
    let nvml = if std::env::var_os("NUMEN_NO_NVML").is_some() { None } else { Nvml::init().ok().map(Arc::new) };
    let amd_sensors = AmdSensors::new();
    let gpus = gpu::gpus()
        .into_iter()
        .enumerate()
        .filter(|(number, _)| choice.mines_on_gpu(*number));
    let mut workers = Vec::new();
    for (position, (number, gpu)) in gpus.enumerate() {
        let lanes = choice.lanes_for(position);
        let shared = shared.clone();
        let worker = match gpu {
            Gpu::Cuda(device) => gpu::CudaBackend::new(number, &device, lanes).map(|backend| {
                let sensor = nvml.as_ref().map(|nvml| device.sensor(nvml));
                let meter = shared.meter(format!("gpu{number}"), device.bus(), sensor);
                std::thread::spawn(move || cuda_worker(shared, meter, backend, intensity))
            }),
            Gpu::Hip(device) => gpu::HipBackend::new(number, &device, lanes).map(|backend| {
                let meter = shared.meter(format!("gpu{number}"), device.bus(), device.sensor(&amd_sensors));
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
                    meter.sense(Instant::now(), limit);
                    meter.regulate(rig.gpus.intensity, rig.target_temp, rig.target_power);
                    if meter.reading().temp.is_some_and(|t| t >= (rig.temp_stop as f64 + 5.0).min(85.0)) {
                        log::error!("Emergency stop: GPU reached safety cutoff");
                        shared.stop();
                        return;
                    }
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
            hashrate(meter.rate(now)),
            format!("{}%", meter.intensity()),
            meter.accepted().to_string(),
            meter.rejected().to_string(),
            reading.temp.map_or("n/a".into(), |temp| format!("{temp:.0} C")),
            reading.power.map_or("n/a".into(), |power| format!("{power:.0} W")),
        ]);
    }
    let (accepted, rejected) = shared.verdicts();
    format!("speed {}, accepted {accepted}, rejected {rejected}\n{table}", hashrate(shared.rate(now)))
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
    let Gpu::Cuda(device) = device else { anyhow::bail!("CUDA only"); };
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
    let Gpu::Cuda(device) = device else { anyhow::bail!("CUDA only"); };
    let nvml = Arc::new(Nvml::init().context("NVML required for self-test")?);
    let sensor = device.sensor(&nvml);
    let mut backend = gpu::CudaBackend::new(number, &device, Some(1))?;
    backend.verify_candidate_path(&sensor, count)
}
