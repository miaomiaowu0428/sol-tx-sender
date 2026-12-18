use base64::Engine;
use log::info;
use rand::seq::IndexedRandom;
use reqwest::Client;
use serde_json::json;
use std::env;
use std::sync::Arc;

use solana_sdk::signature::Signature;

use solana_sdk::{pubkey, pubkey::Pubkey};

use crate::constants::{HTTP_CLIENT, REGION};
use crate::platform_clients::{PlatformName, Region, SendTx, TxExt};
use solana_sdk::transaction::VersionedTransaction;
pub const FLASH_BLOCK_TIP_ACCOUNTS: &[Pubkey] = &[
    pubkey!("FLaShB3iXXTWE1vu9wQsChUKq3HFtpMAhb8kAh1pf1wi"),
    pubkey!("FLashhsorBmM9dLpuq6qATawcpqk1Y2aqaZfkd48iT3W"),
    pubkey!("FLaSHJNm5dWYzEgnHJWWJP5ccu128Mu61NJLxUf7mUXU"),
    pubkey!("FLaSHR4Vv7sttd6TyDF4yR1bJyAxRwWKbohDytEMu3wL"),
    pubkey!("FLASHRzANfcAKDuQ3RXv9hbkBy4WVEKDzoAgxJ56DiE4"),
    pubkey!("FLasHstqx11M8W56zrSEqkCyhMCCpr6ze6Mjdvqope5s"),
    pubkey!("FLAShWTjcweNT4NSotpjpxAkwxUr2we3eXQGhpTVzRwy"),
    pubkey!("FLasHXTqrbNvpWFB6grN47HGZfK6pze9HLNTgbukfPSk"),
    pubkey!("FLAshyAyBcKb39KPxSzXcepiS8iDYUhDGwJcJDPX4g2B"),
    pubkey!("FLAsHZTRcf3Dy1APaz6j74ebdMC6Xx4g6i9YxjyrDybR"),
];

// 美国纽约: http://ny.flashblock.trade
// 美国盐湖城: http://slc.flashblock.trade
// 荷兰阿姆斯特丹: http://ams.flashblock.trade
// 德国法兰克福: http://fra.flashblock.trade
// 新加坡: http://singapore.flashblock.trade
// 英国伦敦：http://london.flashblock.trade
pub const FLASH_BLOCK_ENDPOINTS: &[&str] = &[
    "http://ny.flashblock.trade",
    "http://slc.flashblock.trade",
    "http://ams.flashblock.trade",
    "http://fra.flashblock.trade",
    "http://singapore.flashblock.trade",
    "http://london.flashblock.trade",
];

#[derive(Clone)]
pub struct FlashBlock {
    pub endpoint: String,
    pub http_client: Arc<Client>,
    pub auth_token: String,
}

/// FlashBlock REST `/api/v2/submit-batch` 的响应。
///
/// 文档示例（HTTP 200）：
/// ```json
/// {"success":true,"code":200,"message":"...","data":{"signatures":["..."]}}
/// ```
/// 鉴权失败时同样是 HTTP 200，但 body 是
/// `{"code":403,"message":"PermissionDenied ","success":false}`，
/// 所以**不能只看 HTTP 状态码**。
#[derive(Debug, serde::Deserialize)]
struct FlashBlockSubmitBatchResponse {
    success: Option<bool>,
    code: Option<i64>,
    message: Option<String>,
    data: Option<FlashBlockSubmitBatchData>,
}

#[derive(Debug, serde::Deserialize)]
struct FlashBlockSubmitBatchData {
    #[serde(default)]
    signatures: Vec<String>,
}

/// 解析 `/api/v2/submit-batch` 响应；`http_status` 只作为辅助，真正判成功靠 `success`。
fn parse_submit_batch_response(http_status: u16, body: &str) -> Result<Vec<String>, String> {
    let parsed: FlashBlockSubmitBatchResponse =
        serde_json::from_str(body).map_err(|e| format!("flashblock response parse error: {e}, raw: {body}"))?;

    if (200..300).contains(&http_status) && parsed.success == Some(true) {
        return Ok(parsed.data.map(|data| data.signatures).unwrap_or_default());
    }

    let code = parsed.code.map(|code| code.to_string()).unwrap_or_else(|| "-".to_string());
    let message = parsed.message.unwrap_or_else(|| body.to_string());
    Err(format!(
        "flashblock submit failed (http {http_status}, code {code}): {message}"
    ))
}
use std::fmt;
impl fmt::Display for FlashBlock {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "FlashBlock<{}>", self.endpoint)
    }
}

impl FlashBlock {
    pub const MIN_TIP_AMOUNT_TX: u64 = 0_000_100_000; // 单笔交易最低 tip

    /// 按区域返回 FlashBlock 接入点（纯函数，不依赖全局状态）。
    ///
    /// FlashBlock 没有机房的区域就近回退：
    /// - `Frankfurt2` → Frankfurt
    /// - `Pittsburgh` → New York，`LosAngeles` → Salt Lake City
    /// - `Dublin` → London，`Limburg` / `Lithuania` → Amsterdam
    /// - `Tokyo` → Singapore（旧实现会跨洲回退到 New York）
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::NewYork | Region::Pittsburgh => FLASH_BLOCK_ENDPOINTS[0],
            Region::SaltLakeCity | Region::LosAngeles => FLASH_BLOCK_ENDPOINTS[1],
            Region::Amsterdam | Region::Limburg | Region::Lithuania => FLASH_BLOCK_ENDPOINTS[2],
            Region::Frankfurt | Region::Frankfurt2 => FLASH_BLOCK_ENDPOINTS[3],
            Region::Singapore | Region::Tokyo => FLASH_BLOCK_ENDPOINTS[4],
            Region::London | Region::Dublin => FLASH_BLOCK_ENDPOINTS[5],
            Region::Unknown => FLASH_BLOCK_ENDPOINTS[3],
        }
    }

    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    pub fn new() -> Self {
        let endpoint = Self::get_endpoint();
        let http_client = HTTP_CLIENT.clone();
        let auth_token = env::var("FLASHBLOCK_KEY").unwrap_or_default();
        FlashBlock {
            endpoint,
            http_client,
            auth_token,
        }
    }

    /// 显式构造：调用方负责提供 key 和 region，不读取任何环境变量。
    pub fn init_with(key: impl Into<String>, region: Region) -> Self {
        let endpoint = Self::endpoint_for(region).to_string();
        FlashBlock {
            endpoint,
            http_client: HTTP_CLIENT.clone(),
            auth_token: key.into(),
        }
    }

    fn get_tip_address() -> Pubkey {
        *FLASH_BLOCK_TIP_ACCOUNTS
            .choose(&mut rand::rng())
            .or_else(|| FLASH_BLOCK_TIP_ACCOUNTS.first())
            .unwrap()
    }
}

impl FlashBlock {
    /// 调 FlashBlock REST `/api/v2/submit-batch`，返回服务端确认的签名列表。
    async fn submit_batch(&self, encoded_txs: &[String]) -> Result<Vec<String>, String> {
        let start = std::time::Instant::now();
        let url = format!("{}/api/v2/submit-batch", self.endpoint);
        let body = crate::http_timing::tracked_json_body(
            "flash block send:",
            start,
            &json!({ "transactions": encoded_txs }),
        )?;
        let res = self
            .http_client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", &self.auth_token)
            .body(body)
            .send()
            .await
            .map_err(|e| format!("flashblock send error: {}", e))?;

        let status = res.status();
        let body = res
            .text()
            .await
            .map_err(|e| format!("flashblock response text error: {}", e))?;
        log::debug!("flashblock raw response ({}): {}", status, body);
        parse_submit_batch_response(status.as_u16(), &body)
    }
}

#[async_trait::async_trait]
impl SendTx for FlashBlock {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        {
            let tx_base64 = tx.to_base64().map_err(|e| e.to_string())?;
            let signatures = self.submit_batch(&[tx_base64]).await?;
            log::info!("[FlashBlock] submitted: {:?}", signatures);
            Ok(())
        }
    }
}

#[async_trait::async_trait]
impl crate::platform_clients::SendBundle for FlashBlock {
    async fn send_bundle(&self, txs: &[VersionedTransaction]) -> Result<Vec<Signature>, String> {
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

        let signatures = self.submit_batch(&encoded_txs).await?;
        if signatures.len() != sigs.len() {
            log::warn!(
                "[FlashBlock] submitted {} txs but service returned {} signatures",
                sigs.len(),
                signatures.len()
            );
        }
        Ok(sigs)
    }
}

impl crate::platform_clients::BuildTx for FlashBlock {
    fn get_tip_address(&self) -> Pubkey {
        Self::get_tip_address()
    }
    fn platform(&self) -> PlatformName {
        PlatformName::FlashBlock
    }
    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }
    fn tip_recvs(&self) -> Vec<Pubkey> {
        FLASH_BLOCK_TIP_ACCOUNTS.to_vec()
    }
    // 使用默认实现，无需重写 build_tx
}

#[async_trait::async_trait]
impl crate::platform_clients::BundleSender for FlashBlock {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documented_success_response() {
        let body = r#"{"success":true,"code":200,"message":"The transaction was submitted successfully, but the status of the transaction is pending.","data":{"signatures":["5XHA7ofPAf3FaLUAY3kT52c"]}}"#;
        let sigs = parse_submit_batch_response(200, body).expect("success response");
        assert_eq!(sigs, vec!["5XHA7ofPAf3FaLUAY3kT52c"]);
    }

    #[test]
    fn accepts_success_without_data_for_single_tx() {
        let body = r#"{"success":true,"code":200,"message":"ok"}"#;
        assert!(parse_submit_batch_response(200, body).unwrap().is_empty());
    }

    #[test]
    fn rejects_permission_denied_even_with_http_200() {
        let body = r#"{"code":403,"message":"PermissionDenied ","success":false}"#;
        let err = parse_submit_batch_response(200, body).unwrap_err();
        assert!(err.contains("http 200"), "{err}");
        assert!(err.contains("code 403"), "{err}");
        assert!(err.contains("PermissionDenied"), "{err}");
    }
}
