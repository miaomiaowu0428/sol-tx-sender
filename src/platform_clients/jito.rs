/// Jito sendBundle 响应结构体
#[derive(Debug, serde::Deserialize)]
struct JitoSendBundleResponse {
    pub _jsonrpc: Option<String>,
    pub result: Option<String>,
    pub error: Option<serde_json::Value>,
    pub _id: Option<u64>,
}
use std::fmt;
impl fmt::Display for Jito {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Jito")
    }
}
use base64::Engine;
use log::info;
use rand::seq::IndexedRandom;
use reqwest::Client;
use serde_json::json;
use std::sync::Arc;

use solana_sdk::signature::Signature;

use solana_sdk::{pubkey, pubkey::Pubkey};

use crate::constants::{HTTP_CLIENT, REGION};
use crate::platform_clients::{PlatformName, Region, TxExt};
use solana_sdk::transaction::VersionedTransaction;
pub const JITO_TIP_ACCOUNTS: &[Pubkey] = &[
    pubkey!("96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5"),
    pubkey!("HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe"),
    pubkey!("Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY"),
    pubkey!("ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49"),
    pubkey!("DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh"),
    pubkey!("ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt"),
    pubkey!("DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL"),
    pubkey!("3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT"),
];

pub const JITO_ENDPOINTS: &[&str] = &[
    "https://ny.mainnet.block-engine.jito.wtf", // NY
    "https://frankfurt.mainnet.block-engine.jito.wtf",
    "https://amsterdam.mainnet.block-engine.jito.wtf",
    "https://london.mainnet.block-engine.jito.wtf", // london
    "https://slc.mainnet.block-engine.jito.wtf",    //
    "https://tokyo.mainnet.block-engine.jito.wtf",
    "https://singapore.mainnet.block-engine.jito.wtf",
];

#[derive(Clone)]
pub struct Jito {
    pub endpoint: String,
    pub http_client: Arc<Client>,
    pub uuid: Option<String>,
}

impl Jito {
    pub const MIN_TIP_AMOUNT_TX: u64 = 1_000; // 单笔交易最低 tip
    pub const MIN_TIP_AMOUNT_BUNDLE: u64 = 10_000; // 批量交易最低 tip

    /// 按区域返回 Jito block-engine 接入点（纯函数，不依赖全局状态）。
    ///
    /// Jito 没有机房的区域就近回退：
    /// - `Frankfurt2` → Frankfurt
    /// - `Dublin` → London，`Limburg` / `Lithuania` → Amsterdam
    /// - `Pittsburgh` → New York，`LosAngeles` → Salt Lake City
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::NewYork | Region::Pittsburgh => JITO_ENDPOINTS[0],
            Region::Frankfurt | Region::Frankfurt2 => JITO_ENDPOINTS[1],
            Region::Amsterdam | Region::Limburg | Region::Lithuania => JITO_ENDPOINTS[2],
            Region::London | Region::Dublin => JITO_ENDPOINTS[3],
            Region::SaltLakeCity | Region::LosAngeles => JITO_ENDPOINTS[4],
            Region::Tokyo => JITO_ENDPOINTS[5],
            Region::Singapore => JITO_ENDPOINTS[6],
            Region::Unknown => JITO_ENDPOINTS[1],
        }
    }

    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    pub fn new(uuid: &str) -> Self {
        Self::init_with(uuid, *crate::constants::REGION)
    }

    pub fn init_with(uuid: impl Into<String>, region: Region) -> Self {
        Jito {
            endpoint: Self::endpoint_for(region).to_string(),
            http_client: HTTP_CLIENT.clone(),
            uuid: Some(uuid.into()),
        }
    }

    fn get_tip_address() -> Pubkey {
        *JITO_TIP_ACCOUNTS
            .choose(&mut rand::rng())
            .or_else(|| JITO_TIP_ACCOUNTS.first())
            .unwrap()
    }
}

#[async_trait::async_trait]
impl crate::platform_clients::SendTx for Jito {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        {
            let start = std::time::Instant::now();
            let tx_base64 = tx.to_base64().map_err(|e| e.to_string())?;
            let request_body = match serde_json::to_string(&json!({
                "id": 1,
                "jsonrpc": "2.0",
                "method": "sendBundle",
                "params": [
                    [tx_base64],
                    { "encoding": "base64" }
                ]
            })) {
                Ok(body) => body,
                Err(e) => return Err(format!("serde_json error: {}", e)),
            };
            let url = {
                if let Some(uuid) = &self.uuid {
                    format!("{}/api/v1/bundles?uuid={}", self.endpoint, uuid)
                } else {
                    format!("{}/api/v1/bundles", self.endpoint)
                }
            };
            let res = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(crate::http_timing::tracked_body("jito send:", start, request_body))
                .send()
                .await;
            let response = match res {
                Ok(resp) => match resp.text().await {
                    Ok(text) => text,
                    Err(e) => return Err(format!("response text error: {}", e)),
                },
                Err(e) => {
                    log::error!("send error: {:?}", e);
                    return Err(format!("send error: {}", e));
                }
            };
            log::info!("jito response: {:?}", response);
            Ok(())
        }
    }
}

#[async_trait::async_trait]
impl crate::platform_clients::SendBundle for Jito {
    async fn send_bundle(&self, txs: &[VersionedTransaction]) -> Result<Vec<Signature>, String> {
        {
            let start = std::time::Instant::now();
            // 将所有交易序列化并 base64 编码
            let mut encoded_txs = Vec::with_capacity(txs.len());
            let mut sigs: Vec<Signature> = Vec::with_capacity(txs.len());
            for tx in txs {
                let encode_tx = match crate::platform_clients::serialize_transaction_wire_base64(tx) {
                    Ok(s) => s,
                    Err(e) => return Err(format!("wire serialize error: {e}")),
                };
                encoded_txs.push(encode_tx);
                sigs.push(tx.sig());
            }
            let request_body = match serde_json::to_string(&json!({
                "id": 1,
                "jsonrpc": "2.0",
                "method": "sendBundle",
                "params": [
                    encoded_txs,
                    { "encoding": "base64" }
                ]
            })) {
                Ok(body) => body,
                Err(e) => return Err(format!("serde_json error: {}", e)),
            };
            let url = format!("{}/api/v1/bundles", self.endpoint);
            let res = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(crate::http_timing::tracked_body("jito bundle send: ", start, request_body))
                .send()
                .await;
            let response = match res {
                Ok(resp) => match resp.text().await {
                    Ok(text) => text,
                    Err(e) => return Err(format!("response text error: {}", e)),
                },
                Err(e) => {
                    log::error!("send error: {:?}", e);
                    return Err(format!("send error: {}", e));
                }
            };
            log::info!("jito raw response: {:?}", response);
            // 尝试用结构体解析响应
            match serde_json::from_str::<JitoSendBundleResponse>(&response) {
                Ok(resp_obj) => {
                    if let Some(result) = resp_obj.result {
                        log::info!("jito bundle id: {}", result);
                        Ok(sigs)
                    } else if let Some(err) = resp_obj.error {
                        Err(format!("jito error: {}", err))
                    } else {
                        Err(format!("jito unknown response: {}", response))
                    }
                }
                Err(e) => Err(format!("jito response parse error: {}, raw: {}", e, response)),
            }
        }
    }
}

impl crate::platform_clients::BuildTx for Jito {
    fn get_tip_address(&self) -> Pubkey {
        Self::get_tip_address()
    }
    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }
    fn platform(&self) -> PlatformName {
        PlatformName::Jito
    }

    fn tip_recvs(&self) -> Vec<Pubkey> {
        JITO_TIP_ACCOUNTS.to_vec()
    }

    // 使用默认实现，无需重写 build_tx
}

#[async_trait::async_trait]
impl crate::platform_clients::BundleSender for Jito {
    fn tip_address(&self) -> Pubkey {
        Self::get_tip_address()
    }

    fn max_tx_size(&self) -> usize {
        // V1 交易上限 4096 字节（SIMD-0296）。V0 交易实际不会超过此值。
        4096
    }

    async fn send_bundle(&self, txs: &[VersionedTransaction]) -> Result<Vec<Signature>, String> {
        <Self as crate::platform_clients::SendBundle>::send_bundle(self, txs).await
    }
}
