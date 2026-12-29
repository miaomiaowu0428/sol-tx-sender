//! Titan (GBX) Solana bundle API 客户端（gRPC）。
//!
//! 文档：<https://docs.titanbuilder.xyz/solana>
//! 协议与 Jito Searcher API 的子集 wire-compatible；Titan 不需要 key / token。
//! 单笔交易用 `SendBundle` 发一个 1-tx bundle，tip 通过交易内的 system transfer
//! 打给 Titan 的 tip 账户（最低 5000 lamports）。

use crate::platform_clients::harmonic_proto::{
    bundle::Bundle,
    packet::Packet,
    searcher::{
        ConnectedLeadersRequest, GetTipAccountsRequest, SendBundleRequest, searcher_service_client::SearcherServiceClient,
    },
};
use crate::platform_clients::{PlatformName, Region, serialize_transaction_wire};
use log::{info, warn};
use rand::seq::IndexedRandom;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::transaction::VersionedTransaction;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use tonic::transport::{Channel, ClientTlsConfig};

// ── 端点 ─────────────────────────────────────────────────────────────────────

/// Titan 按地区提供的 gRPC 入口。
pub const TITAN_ENDPOINTS: &[&str] = &[
    "https://sol-ams.titanbuilder.xyz",
    "https://sol-fra.titanbuilder.xyz",
    "https://sol-lon.titanbuilder.xyz",
    "https://sol-tyo.titanbuilder.xyz",
    "https://sol-ewr.titanbuilder.xyz",
];

/// Titan tip 账户（`GetTipAccounts` 文档中的 8 个）。每笔 bundle 随机选一个，
/// 避免所有 bundle 写锁同一账户。
pub const TITAN_TIP_ACCOUNTS: &[Pubkey] = &[
    solana_sdk::pubkey!("xk95T6h7nFSRZepEf6JGdv9BCvZLER6dDGXg2KmJ1t1"),
    solana_sdk::pubkey!("AEg8jYwFpEYXaVd3jMpxPu8V1HXvSvmZr9ms8wm4ub1a"),
    solana_sdk::pubkey!("HiLntniupDE3Y18j8BtoMtE6MxQdXRfJw3xYCKfBt3t5"),
    solana_sdk::pubkey!("8bXKHaeUzcYGr8ag8WJVdg2Etiy8vw3TCcb5f3dQ4xaq"),
    solana_sdk::pubkey!("HtmPJ2k1SzFzLE6Zdu7RXqGxgDPKx2C5Hkdu189B7TXe"),
    solana_sdk::pubkey!("5yjjgHRL8q4uuWXsg3CAvBJdLQ3NUDwJK17EjHHeCorX"),
    solana_sdk::pubkey!("DDceWhu2X1x38FWGzjPXnNGnKqJwPYHqTX4Xr2gd6xbW"),
    solana_sdk::pubkey!("2bERRYFDaZfMNN4TwiFLgm5wntZ457YnmpRBrpSUw9Aj"),
];

#[derive(Clone)]
pub struct Titan {
    endpoint: String,
    channel: Arc<tokio::sync::RwLock<Option<Channel>>>,
}

impl fmt::Display for Titan {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Titan")
    }
}

impl Titan {
    /// 单笔 bundle（1 tx）的最低 tip（lamports）。
    pub const MIN_TIP_AMOUNT_TX: u64 = 5_000;

    /// 按地区选 Titan 入口；没有机房的地区就近回退。
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::Amsterdam => "https://sol-ams.titanbuilder.xyz",
            Region::Frankfurt | Region::Frankfurt2 | Region::Limburg | Region::Lithuania => "https://sol-fra.titanbuilder.xyz",
            Region::London | Region::Dublin => "https://sol-lon.titanbuilder.xyz",
            Region::Tokyo | Region::Singapore => "https://sol-tyo.titanbuilder.xyz",
            Region::NewYork | Region::Pittsburgh | Region::SaltLakeCity | Region::LosAngeles => {
                "https://sol-ewr.titanbuilder.xyz"
            }
            Region::Unknown => "https://sol-fra.titanbuilder.xyz",
        }
    }

    pub fn init_with(region: Region) -> Self {
        Self::with_endpoint(Self::endpoint_for(region))
    }

    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            channel: Arc::new(tokio::sync::RwLock::new(None)),
        }
    }

    /// 复用一个 gRPC 连接；失败时下次请求会重试建连。
    async fn channel(&self) -> Result<Channel, String> {
        if let Some(ch) = self.channel.read().await.clone() {
            return Ok(ch);
        }
        let mut guard = self.channel.write().await;
        if let Some(ch) = guard.clone() {
            return Ok(ch);
        }
        let ep = Channel::from_shared(self.endpoint.clone())
            .map_err(|e| format!("invalid Titan endpoint {}: {e}", self.endpoint))?
            .tls_config(ClientTlsConfig::new().with_enabled_roots())
            .map_err(|e| format!("Titan TLS config failed: {e}"))?;
        let ch = ep
            .connect()
            .await
            .map_err(|e| format!("connect Titan {} failed: {e}", self.endpoint))?;
        *guard = Some(ch.clone());
        Ok(ch)
    }

    /// 拉取当前接入 GBX 的 leader 及其 upcoming slots。
    ///
    /// 返回 `(validator pubkey, slots)`；key 解析失败的条目会被跳过并告警。
    pub async fn get_connected_leaders(&self) -> Result<Vec<(Pubkey, Vec<u64>)>, String> {
        let channel = self.channel().await?;
        let mut client = SearcherServiceClient::new(channel);
        let resp = client
            .get_connected_leaders(ConnectedLeadersRequest {})
            .await
            .map_err(|e| format!("Titan GetConnectedLeaders failed: {e}"))?
            .into_inner();
        let mut out = Vec::with_capacity(resp.connected_validators.len());
        for (validator, slots) in resp.connected_validators {
            match Pubkey::from_str(validator.trim()) {
                Ok(pk) => out.push((pk, slots.slots)),
                Err(e) => warn!("[Titan] ignore invalid connected leader {validator}: {e}"),
            }
        }
        Ok(out)
    }

    /// `GetTipAccounts`（在线查询 tip 账户；本地已内置 `TITAN_TIP_ACCOUNTS`）。
    pub async fn get_tip_accounts(&self) -> Result<Vec<Pubkey>, String> {
        let channel = self.channel().await?;
        let mut client = SearcherServiceClient::new(channel);
        let resp = client
            .get_tip_accounts(GetTipAccountsRequest {})
            .await
            .map_err(|e| format!("Titan GetTipAccounts failed: {e}"))?
            .into_inner();
        let mut out = Vec::with_capacity(resp.accounts.len());
        for a in resp.accounts {
            match Pubkey::from_str(a.trim()) {
                Ok(pk) => out.push(pk),
                Err(e) => warn!("[Titan] ignore invalid tip account {a}: {e}"),
            }
        }
        Ok(out)
    }

    fn random_tip() -> Pubkey {
        *TITAN_TIP_ACCOUNTS.choose(&mut rand::rng()).unwrap_or(&TITAN_TIP_ACCOUNTS[0])
    }

    async fn send_bundle_packet(&self, tx_bytes: Vec<u8>) -> Result<String, String> {
        let channel = self.channel().await?;
        let mut client = SearcherServiceClient::new(channel);
        let req = SendBundleRequest {
            bundle: Some(Bundle {
                packets: vec![Packet {
                    data: tx_bytes,
                    meta: None,
                }],
                ..Default::default()
            }),
        };
        let resp = client
            .send_bundle(req)
            .await
            .map_err(|e| format!("Titan SendBundle failed: {e}"))?
            .into_inner();
        Ok(resp.uuid)
    }
}
#[async_trait::async_trait]
impl crate::platform_clients::SendTx for Titan {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        let data = serialize_transaction_wire(tx)?;
        let uuid = self.send_bundle_packet(data).await?;
        info!("[Titan] sendBundle ok uuid={uuid}");
        Ok(())
    }
}

impl crate::platform_clients::BuildTx for Titan {
    fn get_tip_address(&self) -> Pubkey {
        Self::random_tip()
    }
    fn get_min_tip_amount(&self) -> u64 {
        Self::MIN_TIP_AMOUNT_TX
    }
    fn platform(&self) -> PlatformName {
        PlatformName::Titan
    }
    fn tip_recvs(&self) -> Vec<Pubkey> {
        TITAN_TIP_ACCOUNTS.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_mapping_covers_regions() {
        assert_eq!(Titan::endpoint_for(Region::Amsterdam), TITAN_ENDPOINTS[0]);
        assert_eq!(Titan::endpoint_for(Region::Frankfurt), TITAN_ENDPOINTS[1]);
        assert_eq!(Titan::endpoint_for(Region::London), TITAN_ENDPOINTS[2]);
        assert_eq!(Titan::endpoint_for(Region::Tokyo), TITAN_ENDPOINTS[3]);
        assert_eq!(Titan::endpoint_for(Region::NewYork), TITAN_ENDPOINTS[4]);
        assert_eq!(Titan::endpoint_for(Region::Unknown), TITAN_ENDPOINTS[1]);
    }

    #[test]
    fn tip_accounts_parse_and_are_unique() {
        let set: std::collections::HashSet<_> = TITAN_TIP_ACCOUNTS.iter().collect();
        assert_eq!(set.len(), TITAN_TIP_ACCOUNTS.len());
    }
}
