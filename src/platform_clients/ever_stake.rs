use log::info;
use rand::seq::IndexedRandom;
use reqwest::Client;
use serde_json::json;
use solana_client::nonblocking::rpc_client::RpcClient;
use std::fmt;
use std::sync::Arc;

use solana_sdk::transaction::VersionedTransaction;
use solana_sdk::{pubkey, pubkey::Pubkey};

use crate::constants::{HTTP_CLIENT, REGION};
use crate::platform_clients::{PlatformName, Region, TxExt};

pub const EVER_STAKE_TIP_ACCOUNTS: &[Pubkey] = &[
    pubkey!("J4cL8c22KNLHwheuWxK1SCYBWASWPGhEi6xvcGyf6o3S"),
    pubkey!("EzuhsszPxRUHBwGPXtKoqCB58EiTJ1QiYA2XrhbUEFbr"),
    pubkey!("7wsUm2VDopGDFyXkyhmgUh9V15QkEvnyqbgUPcagLcw2"),
    pubkey!("Cy3WAM9NdjFG3kXCxXmD17WmtJMBKVpoBXabkSm88Xdt"),
    pubkey!("BEEya88mme6JJ4rgshBR23eiDHmygUii9opUHE3qxnqK"),
    pubkey!("Gq21dPAGVuuZucqBQeCkfbbqoEowL1t88igZekJ93CRu"),
    pubkey!("79HFWkNoPhotXuFYi1ksuK5hE7AUnKasafP6c71hS9sM"),
    pubkey!("Cp4pCm5JjDaZ4gXB8eSjNJvQ8eg7uK6awgjveofrSATz"),
    pubkey!("DMHQ51qK2wChtDEUED54cqzbSLMLGvTygQCv5uLTUmZP"),
    pubkey!("GDnz7cAA7hKEFmDyrk6mz3drybHWc3Gn14y9LCsvvtjE"),
];

pub const EVER_STAKE_ENDPOINTS: &[&str] = &[
    "http://main-swqos.everstake.one",
    "http://fra-swqos.everstake.one", // San Fransisco
    "http://ny-swqos.everstake.one",  // Tokyo
    "http://tyo-swqos.everstake.one", // NewYork
    "http://ams-swqos.everstake.one", // Amsterdam
];

#[derive(Clone)]
pub struct EverStake {
    /// 保留给外部兼容；HTTP 发送走下面的 `http_client`（与其它平台共用连接池）。
    pub json_rpc_client: Arc<RpcClient>,
    pub endpoint: String,
    pub http_client: Arc<Client>,
}

impl EverStake {
    pub const MIN_TIP_AMOUNT_TX: u64 = 0_000_500_000; // 单笔交易最低 tip

    /// 按区域返回 Everstake SWQoS 接入点（纯函数，不依赖全局状态）。
    ///
    /// Everstake 没有机房的区域就近回退：
    /// - `Frankfurt2` → Frankfurt
    /// - `Pittsburgh` / `LosAngeles` / `SaltLakeCity` → New York
    /// - `Singapore` → Tokyo
    /// - `London` / `Dublin` / `Limburg` / `Lithuania` → Amsterdam
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::Frankfurt | Region::Frankfurt2 => EVER_STAKE_ENDPOINTS[1],
            Region::NewYork | Region::Pittsburgh | Region::LosAngeles | Region::SaltLakeCity => {
                EVER_STAKE_ENDPOINTS[2]
            }
            Region::Tokyo | Region::Singapore => EVER_STAKE_ENDPOINTS[3],
            Region::Amsterdam | Region::London | Region::Dublin | Region::Limburg | Region::Lithuania => {
                EVER_STAKE_ENDPOINTS[4]
            }
            Region::Unknown => EVER_STAKE_ENDPOINTS[1],
        }
    }

    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    /// 显式构造：指定地区，不读取任何环境变量。
    pub fn from_region(region: Region) -> Self {
        let endpoint = Self::endpoint_for(region).to_string();
        EverStake {
            json_rpc_client: Arc::new(RpcClient::new(endpoint.clone())),
            endpoint,
            http_client: HTTP_CLIENT.clone(),
        }
    }

    pub fn new() -> Self {
        Self::from_region(*REGION)
    }

    pub fn init_with(rpc_url: impl Into<String>) -> Self {
        let endpoint = rpc_url.into();
        EverStake {
            json_rpc_client: Arc::new(RpcClient::new(endpoint.clone())),
            endpoint,
            http_client: HTTP_CLIENT.clone(),
        }
    }
}

#[async_trait::async_trait]
impl crate::platform_clients::SendTx for EverStake {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        let start = std::time::Instant::now();
        let tx_base64 = tx.to_base64().map_err(|e| e.to_string())?;
        let body = crate::http_timing::tracked_json_body(
            "ever stake rpc send: ",
            start,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "sendTransaction",
                "params": [
                    tx_base64,
                    {
                        "encoding": "base64",
                        "preflightCommitment": "finalized",
                    }
                ],
            }),
        )?;
        let res = self
            .http_client
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("Everstake send error: {}", e))?;

        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("Everstake send error: HTTP {status}: {text}"));
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("Everstake response parse error: {e}, raw: {text}"))?;
        if let Some(err) = parsed.get("error") {
            return Err(format!("Everstake send error: {}", err));
        }
        Ok(())
    }
}

impl crate::platform_clients::BuildTx for EverStake {
    fn platform(&self) -> PlatformName {
        PlatformName::EverStake
    }
    fn get_tip_address(&self) -> Pubkey {
        *EVER_STAKE_TIP_ACCOUNTS
            .choose(&mut rand::rng())
            .or_else(|| EVER_STAKE_TIP_ACCOUNTS.first())
            .unwrap()
    }

    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }
    fn tip_recvs(&self) -> Vec<Pubkey> {
        EVER_STAKE_TIP_ACCOUNTS.to_vec()
    }
}

impl fmt::Display for EverStake {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "EverStake")
    }
}
