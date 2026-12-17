use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand};

use crate::telemetry::TempLimit;
use crate::upstream::Endpoint;

pub const VERSION: &str = concat!("2.0.0 (upstream ", env!("CARGO_PKG_VERSION"), "; ", env!("VERGEN_GIT_SHA"), ")");

#[derive(Parser)]
#[command(
    name = "numen-miner",
    about = "Numen Windows Solo and Pool GPU miner - zero developer fee",
    version = VERSION,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct Cli {
    #[arg(long)]
    pub desktop_profiles: bool,
    /// Independent second endpoint (not failover).
    #[arg(long)]
    pub second_url: Option<Endpoint>,
    #[arg(long)]
    pub no_gpu: bool,
    #[arg(long, default_value_t = 0)]
    pub cpu_threads: usize,
    #[arg(long, default_value_t = 0)]
    pub cpu_offset: usize,
    #[arg(long)]
    pub cpu_os_protection: bool,
    #[command(subcommand)]
    pub command: Option<Command>,

    /// URLs to mine through, tried in order for failover. `ws` and `wss` reach
    /// a node, `http` a pool serving the node's RPC such as DiffPool, and
    /// `stratum+tcp` and `stratum+ssl` a stratum pool. Repeat the flag or
    /// separate them with commas.
    #[arg(long, short = 'o', env = "NUMEN_MINER_URL", value_delimiter = ',', required = true)]
    pub url: Vec<Endpoint>,

    /// Stratum login, your wallet address and a worker name as
    /// `WALLET.WORKER`.
    #[arg(long, short = 'u', env = "NUMEN_MINER_USER", value_name = "WALLET.WORKER")]
    pub user: Option<String>,

    /// Stratum password. rplant reads `start=N` here as the starting
    /// difficulty.
    #[arg(long, short = 'p', env = "NUMEN_MINER_PASS", default_value = "x")]
    pub pass: String,

    #[command(flatten)]
    pub rig: Rig,

    /// Seconds between speed reports.
    #[arg(long, short = 'i', env = "NUMEN_MINER_REPORT_INTERVAL", default_value_t = 5)]
    pub report_interval: u64,

    /// Port for the read-only `GET /summary` API on 127.0.0.1.
    #[arg(long, env = "NUMEN_MINER_API_PORT", default_value_t = 4068)]
    pub api_port: u16,

}

/// Device flags for mining and `bench`. They aren't global, since `devices`
/// takes none.
#[derive(Args)]
pub struct Rig {
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u32).range(55..=85))]
    pub temp_stop: u32,
    #[arg(long, default_value_t = 70)]
    pub temp_start: u32,
    #[arg(long, default_value_t = 75)]
    pub target_temp: u32,
    /// Soft power target in watts; zero disables power feedback.
    #[arg(long, default_value_t = 30)]
    pub target_power: u32,
    #[command(flatten)]
    pub gpus: GpuChoice,
}

impl Rig {
    pub fn temp_limit(&self) -> Result<Option<TempLimit>> {
        ensure!(self.temp_start < self.temp_stop && (50..=80).contains(&self.target_temp) && self.target_temp + 5 <= self.temp_stop, "invalid temperature settings");
        Ok(Some(TempLimit { stop: self.temp_stop as f64, start: self.temp_start as f64 }))
    }
}

#[derive(Args)]
pub struct GpuChoice {
    /// Maximum adaptive GPU duty cycle (not a watt limit).
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(85..=100))]
    pub intensity: u32,

    /// GPUs to mine on, comma separated, by the numbers `numen-miner devices`
    /// prints. Leave it out to mine on every GPU.
    #[arg(long, short = 'd', env = "NUMEN_MINER_DEVICES", value_delimiter = ',')]
    pub devices: Option<Vec<usize>>,

    /// Nonces per launch for each mining GPU in order, comma separated. GPUs
    /// past the end of the list take the last value. Default: 480 nonces per SM or CU.
    #[arg(
        long,
        short = 'b',
        env = "NUMEN_MINER_BATCH",
        value_delimiter = ',',
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub batch: Vec<u32>,
}

impl GpuChoice {
    pub fn mines_on_gpu(&self, number: usize) -> bool {
        self.devices.as_ref().is_none_or(|devices| devices.contains(&number))
    }

    /// Nonces per launch for the mining GPU at `position`, or `None` to size
    /// it by its multiprocessor count.
    pub fn lanes_for(&self, position: usize) -> Option<u32> {
        self.batch.get(position).or(self.batch.last()).copied()
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Benchmark with temperature protection.
    Bench(Rig),
    /// Export CUDA features for canonical retention testing (bounded batches).
    Dump {
        #[arg(long, default_value_t = 0)]
        device: usize,
        #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u32).range(1..=4096))]
        count: u32,
        #[arg(long)]
        out: std::path::PathBuf,
    },
    /// Offline CPU/CUDA/HIP strict node consensus parity diagnostic.
    SelfTest {
        #[arg(long)]
        cpu: bool,
        #[arg(long, default_value_t = 0)]
        device: usize,
        #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..=10000))]
        count: u32,
    },
    /// List GPUs.
    Devices,
}
