use anyhow::{Context, Result, anyhow};
use codec::Encode;
use jsonrpsee::core::client::{ClientT, Error as RpcError, Subscription, SubscriptionClientT};
use jsonrpsee::rpc_params;
use jsonrpsee::ws_client::{PingConfig, WsClient, WsClientBuilder};
use primitive_types::{H256, U256};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;

use crate::engine::{Share, Shared, Submit, random_limb};

/// Pause between task polls over HTTP. A rig still mining the old pre-hash
/// after a block wastes its work, and DiffPool moves on every few seconds.
const POLL: Duration = Duration::from_millis(500);

/// Longest wait for an HTTP answer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// One unit of work as the node describes it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiningTask {
    pub pre_hash: H256,
    pub difficulty: U256,
    pub miner: String,
}

#[derive(Deserialize)]
struct Head {
    number: U256,
}

/// A node's mining RPC over a websocket, which pushes every new task.
pub struct Node {
    url: String,
    client: Arc<WsClient>,
    tasks: Subscription<MiningTask>,
    heads: Subscription<Head>,
    extranonce: u64,
}

impl Node {
    pub async fn open(url: &str) -> Result<Node> {
        let client = WsClientBuilder::new().enable_ws_ping(PingConfig::new()).build(url).await?;
        let tasks = subscribe(&client, "mining_subscribeTask", "mining_unsubscribeTask").await?;
        let heads = subscribe(&client, "chain_subscribeNewHeads", "chain_unsubscribeNewHeads").await?;
        Ok(Node { url: url.to_string(), client: Arc::new(client), tasks, heads, extranonce: random_limb() })
    }

    /// Mine the node's tasks until the connection drops.
    pub async fn run(mut self, shared: &Arc<Shared>) -> anyhow::Error {
        let client = self.client.clone();
        let url = &self.url;
        let local = matches!(url.as_str(), "ws://127.0.0.1:9944" | "ws://localhost:9944");
        shared.attach(submitter(move |pre_hash, seal| submit_seal(client.clone(), pre_hash, seal), local));
        let mut miner = String::new();
        let mut current = None;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut best = None;
        let mut waiting = false;
        let mut wait_started: Option<Instant> = None;
        let mut wait_total = Duration::ZERO;
        let mut wait_count = 0u64;
        loop {
            tokio::select! {
                // Polled first, so a dropped link reports its cause, not the
                // subscriptions it closed.
                biased;
                error = self.client.on_disconnect() => return lost(error),
                _ = tick.tick(), if local => {
                    match tokio::time::timeout(Duration::from_secs(2), local_task(&self.client)).await {
                        Ok(Ok((head, timestamp, task))) => {
                            if best != Some(head) { shared.clear_task(); if current.take().is_some() { self.extranonce = random_limb(); } best = Some(head); }
                            if !parent_ready(timestamp, now_ms()) {
                                shared.clear_task(); if current.take().is_some() { self.extranonce = random_limb(); }
                                if !waiting { wait_started = Some(Instant::now()); wait_count += 1; log::warn!("Solo waiting: parent timestamp {timestamp} ahead of local clock"); }
                                waiting = true;
                            } else {
                                if waiting { if let Some(start) = wait_started.take() { wait_total += start.elapsed(); } log::info!("Solo timestamp guard ready: episodes={wait_count} total_ms={}", wait_total.as_millis()); }
                                waiting = false;
                                let key = (task.pre_hash, task.difficulty, task.miner.clone());
                                if current.as_ref() != Some(&key) { hand_out(&task, &mut miner, shared, self.extranonce); current = Some(key); }
                            }
                        },
                        _ => { shared.clear_task(); if current.take().is_some() { self.extranonce = random_limb(); } if !waiting { wait_started = Some(Instant::now()); wait_count += 1; log::warn!("Solo waiting: unable to verify current task and parent timestamp"); } waiting = true; }
                    }
                },
                next = self.tasks.next() => match next {
                    None => return anyhow!("task subscription closed"),
                    Some(Ok(task)) => {
                        if local { continue; }
                        let key = (task.pre_hash, task.difficulty, task.miner.clone());
                        if current.as_ref() != Some(&key) {
                            hand_out(&task, &mut miner, shared, self.extranonce);
                            current = Some(key);
                        }
                    },
                    Some(Err(e)) => log::warn!("{url}: malformed task: {e}"),
                },
                next = self.heads.next() => match next {
                    None => return anyhow!("header subscription closed"),
                    Some(Ok(head)) => {
                        log::info!("new block #{}", head.number);
                        if local { shared.clear_task(); if current.take().is_some() { self.extranonce = random_limb(); } }
                    },
                    Some(Err(e)) => log::warn!("{url}: malformed header: {e}"),
                },
            }
        }
    }
}

const TIMESTAMP_KEY: &str = "0xf0c365c3cf59d671eb72da0e7a4113c49f1f0515f462cdcf84e0f1d6045dfcbb";
fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn parent_ready(parent: u64, now: u64) -> bool { parent <= now }
async fn local_task(client: &WsClient) -> Result<(H256, u64, MiningTask)> {
    let head: H256 = client.request("chain_getBlockHash", rpc_params![]).await?;
    let raw: String = client.request("state_getStorage", rpc_params![TIMESTAMP_KEY, head]).await?;
    let bytes = hex::decode(raw.strip_prefix("0x").ok_or_else(|| anyhow!("invalid timestamp encoding"))?)?;
    let timestamp = u64::from_le_bytes(bytes.try_into().map_err(|_| anyhow!("invalid timestamp length"))?);
    let task: MiningTask = client.request("mining_getTask", rpc_params![]).await?;
    let after: H256 = client.request("chain_getBlockHash", rpc_params![]).await?;
    if head != after { return Err(anyhow!("head changed during task read")); }
    Ok((head, timestamp, task))
}

#[cfg(test)]
mod timestamp_tests {
    use super::*;
    #[test] fn parent_guard() { assert!(parent_ready(1000, 1000)); assert!(parent_ready(999, 1000)); assert!(!parent_ready(1001, 1000)); }
}

/// Why a node link dropped. The client wraps every cause in a call for a
/// restart, which the upstream makes on its own.
fn lost(error: RpcError) -> anyhow::Error {
    match error {
        RpcError::RestartNeeded(cause) => anyhow!("connection lost: {cause}"),
        error => anyhow!(error).context("connection lost"),
    }
}

async fn subscribe<T: DeserializeOwned>(client: &WsClient, method: &str, unsubscribe: &str) -> Result<Subscription<T>> {
    client.subscribe(method, rpc_params![], unsubscribe).await.with_context(|| method.to_string())
}

async fn submit_seal(client: Arc<WsClient>, pre_hash: H256, seal: String) -> Result<bool> {
    client.request("mining_submitSeal", rpc_params![pre_hash, seal]).await.context("mining_submitSeal")
}

/// The node's mining RPC over HTTP, polled. DiffPool serves it this way, with
/// the wallet and worker in the path.
#[derive(Clone)]
pub struct Http {
    url: String,
    client: reqwest::Client,
    extranonce: u64,
}

impl Http {
    pub async fn open(url: &str) -> Result<Http> {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build()?;
        let http = Http { url: url.to_string(), client, extranonce: random_limb() };
        http.task().await?;
        Ok(http)
    }

    /// Mine the polled tasks until a poll fails.
    pub async fn run(self, shared: &Arc<Shared>) -> anyhow::Error {
        let http = self.clone();
        shared.attach(submitter(move |pre_hash, seal| {
            let http = http.clone();
            async move { http.call("mining_submitSeal", json!([pre_hash, seal])).await }
        }, false));
        self.poll(shared).await
    }

    async fn poll(&self, shared: &Shared) -> anyhow::Error {
        let mut miner = String::new();
        let mut current = None;
        loop {
            let task = match self.task().await {
                Ok(task) => task,
                Err(e) => return e,
            };
            // Most polls return the task the last one did.
            if current != Some((task.pre_hash, task.difficulty)) {
                current = Some((task.pre_hash, task.difficulty));
                hand_out(&task, &mut miner, shared, self.extranonce);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn task(&self) -> Result<MiningTask> {
        self.call("mining_getTask", json!([])).await
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let reply: Reply<T> = async {
            let response = self.client.post(&self.url).json(&request).send().await?;
            response.error_for_status()?.json().await
        }
        .await
        .with_context(|| method.to_string())?;
        reply.result.with_context(|| format!("{method}: {}", reply.error.unwrap_or_default()))
    }
}

/// A JSON-RPC answer, which holds a result or an error.
#[derive(Deserialize)]
struct Reply<T> {
    result: Option<T>,
    error: Option<Value>,
}

/// Hand a task to the miners, naming the reward address when it changes.
fn hand_out(task: &MiningTask, miner: &mut String, shared: &Shared, extranonce: u64) {
    if task.miner != *miner {
        log::info!("rewards go to {}", task.miner);
        miner.clone_from(&task.miner);
    }
    log::debug!("new task {}, difficulty {}", task.pre_hash, task.difficulty);
    shared.set_task(task.pre_hash.0, task.difficulty, extranonce);
}

/// Submit each seal through `request` on the link's runtime and count the
/// node's verdict. Workers are plain threads, so they hand the call over.
fn submitter<F, R>(request: F, check_current: bool) -> Submit
where
    F: Fn(H256, String) -> R + Send + Sync + 'static,
    R: Future<Output = Result<bool>> + Send + 'static,
{
    let runtime = Handle::current();
    let request = Arc::new(request);
    Box::new(move |shared, share| {
        // SCALE lays out a tuple exactly like the chain's Seal struct.
        let seal = (U256(share.nonce), H256(share.work)).encode();
        let request = request.clone();
        let shared = shared.clone();
        runtime.spawn(async move {
            if check_current && !shared.share_current(&share) {
                shared.mark_stale(); share.meter.drop_share();
                log::info!("Solo candidate skipped: task changed before RPC submission; generation={} pre_hash={} nonce={:x}", share.generation, hex::encode(share.pre_hash), U256(share.nonce));
                return;
            }
            let reply = request(H256(share.pre_hash), format!("0x{}", hex::encode(seal)));
            verdict(shared, share, reply).await;
        });
    })
}

async fn verdict(shared: Arc<Shared>, share: Share, reply: impl Future<Output = Result<bool>>) {
    let sent = Instant::now();
    match reply.await {
        Ok(accepted) => {
            if !accepted { log::warn!("Mining RPC returned false: pre_hash=0x{} nonce={:x}; node did not provide a rejection reason", hex::encode(share.pre_hash), U256(share.nonce)); }
            log::info!("Solo candidate result: generation={} pre_hash={} nonce={:x} accepted={accepted}", share.generation, hex::encode(share.pre_hash), U256(share.nonce));
            shared.verdict(&share.meter, sent, share.difficulty, accepted, None)
        },
        Err(e) => { shared.mark_submit_error(); share.meter.submit_error(); log::warn!("{} submit failed: generation={} pre_hash={} nonce={:x}: {e:#}", share.meter.name, share.generation, hex::encode(share.pre_hash), U256(share.nonce)); },
    }
}
