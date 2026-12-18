use std::fmt;
impl fmt::Display for Blockrazor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Blockrazor")
    }
}
use log::info;
use rand::seq::IndexedRandom;
use reqwest::Client;
use serde_json::json;
use std::sync::Arc;

use solana_sdk::{pubkey, pubkey::Pubkey};

use crate::constants::{HTTP_CLIENT, REGION};
use crate::platform_clients::{BuildTx, PlatformName, Region, SendTx, TxExt};
use solana_sdk::transaction::VersionedTransaction;

const BLOCKRAZOR_TIP_ACCOUNTS: &[Pubkey] = &[
    pubkey!("FjmZZrFvhnqqb9ThCuMVnENaM3JGVuGWNyCAxRJcFpg9"),
    pubkey!("6No2i3aawzHsjtThw81iq1EXPJN6rh8eSJCLaYZfKDTG"),
    pubkey!("A9cWowVAiHe9pJfKAj3TJiN9VpbzMUq6E4kEvf5mUT22"),
    pubkey!("Gywj98ophM7GmkDdaWs4isqZnDdFCW7B46TXmKfvyqSm"),
    pubkey!("68Pwb4jS7eZATjDfhmTXgRJjCiZmw1L7Huy4HNpnxJ3o"),
    pubkey!("4ABhJh5rZPjv63RBJBuyWzBK3g9gWMUQdTZP2kiW31V9"),
    pubkey!("B2M4NG5eyZp5SBQrSdtemzk5TqVuaWGQnowGaCBt8GyM"),
    pubkey!("5jA59cXMKQqZAVdtopv8q3yyw9SYfiE3vUCbt7p8MfVf"),
    pubkey!("5YktoWygr1Bp9wiS1xtMtUki1PeYuuzuCF98tqwYxf61"),
    pubkey!("295Avbam4qGShBYK7E9H5Ldew4B3WyJGmgmXfiWdeeyV"),
    pubkey!("EDi4rSy2LZgKJX74mbLTFk4mxoTgT6F7HxxzG2HBAFyK"),
    pubkey!("BnGKHAC386n4Qmv9xtpBVbRaUTKixjBe3oagkPFKtoy6"),
    pubkey!("Dd7K2Fp7AtoN8xCghKDRmyqr5U169t48Tw5fEd3wT9mq"),
    pubkey!("AP6qExwrbRgBAVaehg4b5xHENX815sMabtBzUzVB4v8S"),
];

const BLOCKRAZOR_ENDIPOINTS: &[&str] = &[
    "http://frankfurt.solana.blockrazor.xyz:443/sendTransaction", //Frankfurt
    "http://newyork.solana.blockrazor.xyz:443/sendTransaction",   // NewTork
    "http://tokyo.solana.blockrazor.xyz:443/sendTransaction",     // Tokyo
    "http://amsterdam.solana.blockrazor.xyz:443/sendTransaction", // Amsterdam
];

#[derive(Clone)]
pub struct Blockrazor {
    pub endpoint: String,
    pub region: Region,
    pub auth_token: String,
    pub http_client: Arc<Client>,
}

impl Blockrazor {
    pub const MIN_TIP_AMOUNT_TX: u64 = 0_000_100_000; // 单笔交易最低 tip

    pub fn new() -> Self {
        Self::with_client(HTTP_CLIENT.clone())
    }

    /// 按区域返回 Blockrazor 接入点（纯函数，不依赖全局状态）。
    ///
    /// Blockrazor 没有机房的区域就近回退：
    /// - `Pittsburgh` / `LosAngeles` / `SaltLakeCity` → New York
    /// - `Singapore` → Tokyo
    /// - `London` / `Dublin` / `Limburg` / `Lithuania` → Amsterdam
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::Frankfurt | Region::Frankfurt2 => BLOCKRAZOR_ENDIPOINTS[0],
            Region::NewYork | Region::Pittsburgh | Region::LosAngeles | Region::SaltLakeCity => {
                BLOCKRAZOR_ENDIPOINTS[1]
            }
            Region::Tokyo | Region::Singapore => BLOCKRAZOR_ENDIPOINTS[2],
            Region::Amsterdam
            | Region::London
            | Region::Dublin
            | Region::Limburg
            | Region::Lithuania => BLOCKRAZOR_ENDIPOINTS[3],
            Region::Unknown => BLOCKRAZOR_ENDIPOINTS[0],
        }
    }

    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    pub fn with_client(http_client: Arc<Client>) -> Self {
        let region = read_region_from_env();
        let endpoint = Self::endpoint_for(region).to_string();
        let auth_token = read_auth_token_from_env();
        Blockrazor {
            endpoint,
            region,
            auth_token,
            http_client,
        }
    }

    pub fn init_with(key: impl Into<String>, region: Region) -> Self {
        let endpoint = Self::endpoint_for(region).to_string();
        Blockrazor {
            endpoint,
            region,
            auth_token: key.into(),
            http_client: HTTP_CLIENT.clone(),
        }
    }

    pub fn get_tip_address(&self) -> Pubkey {
        *BLOCKRAZOR_TIP_ACCOUNTS
            .choose(&mut rand::rng())
            .or_else(|| BLOCKRAZOR_TIP_ACCOUNTS.first())
            .unwrap()
    }
}

// 占位函数，实际可用 std::env::var("BLOCKRAZOR_REGION")
fn read_region_from_env() -> Region {
    Region::Frankfurt
}
fn read_auth_token_from_env() -> String {
    std::env::var("BLOCKRAZOR_KEY").unwrap_or_default()
}

// 新模式实现

#[async_trait::async_trait]
impl SendTx for Blockrazor {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        {
            let start = std::time::Instant::now();
            let tx_base64 = tx.to_base64().map_err(|e| e.to_string())?;
            let body = crate::http_timing::tracked_json_body(
                "blockrazor send:",
                start,
                &json!({
                    "transaction": tx_base64,
                    "mode": "fast"
                }),
            )?;
            let res = self
                .http_client
                .post(&self.endpoint)
                .header("Content-Type", "application/json")
                .header("apikey", self.auth_token.as_str())
                .body(body)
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
            log::info!("{:?}", response);
            Ok(())
        }
    }
}

impl BuildTx for Blockrazor {
    fn get_tip_address(&self) -> Pubkey {
        self.get_tip_address()
    }
    fn platform(&self) -> PlatformName {
        PlatformName::Blockrazor
    }
    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }
    fn tip_recvs(&self) -> Vec<Pubkey> {
        BLOCKRAZOR_TIP_ACCOUNTS.to_vec()
    }

    // 使用默认实现，无需重写 build_tx
}
