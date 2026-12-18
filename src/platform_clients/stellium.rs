use std::fmt;
impl fmt::Display for Stellium {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Stellium")
    }
}
use log::info;
use rand::seq::IndexedRandom;
use reqwest::Client;
use serde_json::json;
use std::sync::Arc;

use solana_sdk::{pubkey, pubkey::Pubkey};

use crate::constants::{HTTP_CLIENT, REGION};
use crate::platform_clients::{PlatformName, Region, TxExt};
use solana_sdk::transaction::VersionedTransaction;

// Stellium tip 地址
pub const STELLIUM_TIP_ACCOUNTS: &[Pubkey] = &[
    pubkey!("ste11JV3MLMM7x7EJUM2sXcJC1H7F4jBLnP9a9PG8PH"),
    pubkey!("ste11MWPjXCRfQryCshzi86SGhuXjF4Lv6xMXD2AoSt"),
    pubkey!("ste11p5x8tJ53H1NbNQsRBg1YNRd4GcVpxtDw8PBpmb"),
    pubkey!("ste11p7e2KLYou5bwtt35H7BM6uMdo4pvioGjJXKFcN"),
    pubkey!("ste11TMV68LMi1BguM4RQujtbNCZvf1sjsASpqgAvSX"),
];

// Stellium API 端点 - 支持多个区域
pub const STELLIUM_ENDPOINTS: &[&str] = &[
    "http://ewr1.flashrpc.com", // New York (EWR)
    "http://fra1.flashrpc.com", // Frankfurt
    "http://ams1.flashrpc.com", // Amsterdam
    "http://lhr1.flashrpc.com", // london
    "http://tyo1.flashrpc.com", // tokio
];

#[derive(Clone)]
pub struct Stellium {
    pub endpoint: String,
    pub api_key: String,
    pub http_client: Arc<Client>,
}

impl Stellium {
    pub const MIN_TIP_AMOUNT_TX: u64 = 1_000_000; // Stellium 单笔交易最低 tip

    /// 按区域返回 Stellium 接入点（纯函数，不依赖全局状态）。
    ///
    /// Stellium 没有机房的区域就近回退：
    /// - `Frankfurt2` → Frankfurt
    /// - `Dublin` → London，`Limburg` / `Lithuania` → Amsterdam
    /// - `Pittsburgh` / `LosAngeles` / `SaltLakeCity` → New York
    /// - `Singapore` → Tokyo
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::NewYork | Region::Pittsburgh | Region::LosAngeles | Region::SaltLakeCity => {
                STELLIUM_ENDPOINTS[0]
            }
            Region::Frankfurt | Region::Frankfurt2 => STELLIUM_ENDPOINTS[1],
            Region::Amsterdam | Region::Limburg | Region::Lithuania => STELLIUM_ENDPOINTS[2],
            Region::London | Region::Dublin => STELLIUM_ENDPOINTS[3],
            Region::Tokyo | Region::Singapore => STELLIUM_ENDPOINTS[4],
            Region::Unknown => STELLIUM_ENDPOINTS[1],
        }
    }

    /// 兼容旧调用：保留原函数名。
    pub fn get_endpoint_for_region(region: Region) -> String {
        Self::endpoint_for(region).to_string()
    }

    /// 获取当前区域的端点（用于 keep-alive）
    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    pub fn new() -> Self {
        let endpoint = Self::get_endpoint();

        // 从环境变量获取 API key
        let api_key = std::env::var("STELLIUM_API_KEY").unwrap_or_default();
        let http_client = HTTP_CLIENT.clone();

        Stellium {
            endpoint,
            api_key,
            http_client,
        }
    }

    /// 显式构造：调用方负责提供 key 和 region，不读取任何环境变量。
    pub fn init_with(key: impl Into<String>, region: Region) -> Self {
        Stellium {
            endpoint: Self::endpoint_for(region).to_string(),
            api_key: key.into(),
            http_client: HTTP_CLIENT.clone(),
        }
    }
}

#[async_trait::async_trait]
impl crate::platform_clients::SendTx for Stellium {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        {
            let start = std::time::Instant::now();
            let tx_base64 = tx.to_base64().map_err(|e| e.to_string())?;
            // URL 格式：https://STELLIUM_ENDPOINT/$APIKEY
            let url = format!("{}/{}", self.endpoint, self.api_key);

            // 生成唯一的请求 ID（使用时间戳）
            let request_id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .to_string();

            let body = crate::http_timing::tracked_json_body(
                "stellium send: ",
                start,
                &json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "method": "sendTransaction",
                    "params": [
                        tx_base64,
                        { "encoding": "base64" }
                    ]
                }),
            )?;
            let res = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await;

            let response = match res {
                Ok(resp) => match resp.text().await {
                    Ok(text) => text,
                    Err(e) => return Err(format!("response text error: {}", e)),
                },
                Err(e) => {
                    log::error!("Stellium send error: {:?}", e);
                    return Err(format!("send error: {}", e));
                }
            };

            info!("Stellium response: {}", response);

            // 解析响应
            let parsed_response: serde_json::Value =
                serde_json::from_str(&response).map_err(|e| format!("Failed to parse response: {}", e))?;

            // 检查是否有错误
            if let Some(error) = parsed_response.get("error") {
                let error_code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                let error_message = error.get("message").and_then(|m| m.as_str()).unwrap_or("Unknown error");
                return Err(format!("Stellium error (code {}): {}", error_code, error_message));
            }

            // 检查是否有结果
            if let Some(signature) = parsed_response.get("result").and_then(|r| r.as_str()) {
                info!("Stellium transaction signature: {}", signature);
                Ok(())
            } else {
                Err("Invalid response format from Stellium".to_string())
            }
        }
    }
}

impl crate::platform_clients::BuildTx for Stellium {
    fn get_tip_address(&self) -> Pubkey {
        *STELLIUM_TIP_ACCOUNTS
            .choose(&mut rand::rng())
            .or_else(|| STELLIUM_TIP_ACCOUNTS.first())
            .unwrap()
    }

    fn platform(&self) -> PlatformName {
        PlatformName::Stellium
    }

    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }

    fn tip_recvs(&self) -> Vec<Pubkey> {
        STELLIUM_TIP_ACCOUNTS.to_vec()
    }

    /// tip 封顶：**平台最低 tip 的 1.1 倍**。
    ///
    /// 策略组反馈 Stellium 不需要多给 tip —— 把 dispatcher 传下来的高价 tip
    /// 砍到只比平台门槛高 10%。enforcement 在 `build_v0_tx` / `build_v1_tx` 里，
    /// 所以单发、bundle、V0、V1 全路径自动生效（同 HeliusSwqos 的 200k 封顶）。
    fn max_tip_amount(&self) -> Option<u64> {
        // 1.1 倍用整数算，避免浮点：min * 11 / 10
        Some(Self::MIN_TIP_AMOUNT_TX / 10 * 11)
    }

    // 使用默认实现，无需重写 build_tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform_clients::BuildTx;

    /// tip 封顶 = 平台最低 tip 的 1.1 倍。
    #[test]
    fn test_max_tip_is_1_1x_min() {
        let c = Stellium::init_with("key", Region::Frankfurt);
        let cap = c.max_tip_amount().expect("Stellium 必须设 tip 封顶");
        assert_eq!(cap, 1_100_000);
        assert_eq!(cap, Stellium::MIN_TIP_AMOUNT_TX / 10 * 11);
        // 封顶必须 ≥ 最低 tip，否则连平台门槛都付不起
        assert!(cap >= c.get_min_tip_amount());
    }
}
