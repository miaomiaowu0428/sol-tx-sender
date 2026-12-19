use bytes::Bytes;
use log::info;
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{Connection, Endpoint};
use rand::seq::IndexedRandom;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::{signature::Keypair, transaction::VersionedTransaction};
use solana_tls_utils::{SkipServerVerification, new_dummy_x509_certificate};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use utils::log_time;

use crate::constants::REGION;
use crate::platform_clients::ever_stake::EVER_STAKE_TIP_ACCOUNTS;
use crate::platform_clients::{PlatformName, Region, SendTx};

const ALPN_SWQOS_TX_PROTOCOL: &[&[u8]] = &[b"solana-tpu"];

#[derive(Clone)]
pub struct EverStakeQuic {
    _endpoint: Arc<Endpoint>,
    connection: Connection,
}

//Establish a connection to Everstake SWQoS Quic Endpoint
impl EverStakeQuic {
    pub const MIN_TIP_AMOUNT_TX: u64 = 0_000_500_000; // 单笔交易最低 tip
    /// 按区域返回 Everstake QUIC 接入点（纯函数，不依赖全局状态）。
    ///
    /// Everstake QUIC 只有 FRA / NY / AMS / TYO 四个机房，其余就近回退：
    /// - `Frankfurt2` → Frankfurt
    /// - `Pittsburgh` / `LosAngeles` / `SaltLakeCity` → New York
    /// - `Singapore` → Tokyo
    /// - `London` / `Dublin` / `Limburg` / `Lithuania` → Amsterdam
    /// - `Unknown` → Frankfurt
    pub fn endpoint_for(region: Region) -> &'static str {
        match region {
            Region::Frankfurt | Region::Frankfurt2 => "64.130.57.62:11809",
            Region::NewYork | Region::Pittsburgh | Region::LosAngeles | Region::SaltLakeCity => "64.130.59.154:11809",
            Region::Amsterdam | Region::London | Region::Dublin | Region::Limburg | Region::Lithuania => "74.118.140.197:11809",
            Region::Tokyo | Region::Singapore => "208.91.107.171:11809",
            Region::Unknown => "64.130.57.62:11809",
        }
    }

    pub fn get_endpoint() -> String {
        Self::endpoint_for(*REGION).to_string()
    }

    pub async fn new() -> Result<Self, String> {
        let keypair_base58_string = std::env::var("EVER_STAKE_QUIC_KEYPAIR").unwrap_or_default();
        let keypair = Keypair::from_base58_string(&keypair_base58_string);
        let (cert, key) = new_dummy_x509_certificate(&keypair);

        let mut crypto = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(SkipServerVerification::new())
            .with_client_auth_cert(vec![cert], key)
            .map_err(|err| err.to_string())?;

        crypto.alpn_protocols = ALPN_SWQOS_TX_PROTOCOL.iter().map(|p| p.to_vec()).collect();

        let client_crypto =
            QuicClientConfig::try_from(crypto).map_err(|_| "failed to convert rustls config into quinn crypto config")?;
        let mut client_config = quinn::ClientConfig::new(Arc::new(client_crypto));
        let mut transport_config = quinn::TransportConfig::default();

        // 设置保活间隔。例如每 10 秒发送一个 PING 帧
        // 如果不设置，默认为 None（不发送保活包）
        transport_config.keep_alive_interval(Some(Duration::from_secs(10)));

        client_config.transport_config(Arc::new(transport_config)); // 将配置注入

        let mut endpoint = Endpoint::client("0.0.0.0:0".parse().map_err(|_| "fail to parse ip")?).map_err(|e| e.to_string())?;
        endpoint.set_default_client_config(client_config.clone());

        let connection = endpoint
            .connect_with(
                client_config,
                Self::get_endpoint().parse().map_err(|_| "fail to get endpoint")?,
                "everstake_swqos",
            )
            .map_err(|e| e.to_string())?
            .await
            .map_err(|e| e.to_string())?;

        Ok(Self {
            _endpoint: Arc::new(endpoint),
            connection,
        })
    }

    pub async fn init_with(keypair: &Keypair, region: Region) -> Result<Self, String> {
        let (cert, key) = new_dummy_x509_certificate(keypair);

        let mut crypto = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(SkipServerVerification::new())
            .with_client_auth_cert(vec![cert], key)
            .map_err(|err| err.to_string())?;

        crypto.alpn_protocols = ALPN_SWQOS_TX_PROTOCOL.iter().map(|p| p.to_vec()).collect();

        let client_crypto =
            QuicClientConfig::try_from(crypto).map_err(|_| "failed to convert rustls config into quinn crypto config")?;
        let mut client_config = quinn::ClientConfig::new(Arc::new(client_crypto));
        let mut transport_config = quinn::TransportConfig::default();
        transport_config.keep_alive_interval(Some(Duration::from_secs(10)));
        client_config.transport_config(Arc::new(transport_config));

        let mut endpoint = Endpoint::client("0.0.0.0:0".parse().map_err(|_| "fail to parse ip")?).map_err(|e| e.to_string())?;
        endpoint.set_default_client_config(client_config.clone());

        let quic_endpoint = Self::endpoint_for(region);

        let connection = endpoint
            .connect_with(
                client_config,
                quic_endpoint.parse().map_err(|_| "fail to get endpoint")?,
                "everstake_swqos",
            )
            .map_err(|e| e.to_string())?
            .await
            .map_err(|e| e.to_string())?;

        Ok(Self {
            _endpoint: Arc::new(endpoint),
            connection,
        })
    }

    // 核心逻辑：只管发字节，不关心内容
    pub async fn send_raw_transaction(&self, raw_tx: &[u8]) -> Result<(), String> {
        self.send_raw_transaction_bytes(Bytes::from(raw_tx.to_vec())).await
    }

    async fn send_raw_transaction_bytes(&self, raw_tx: Bytes) -> Result<(), String> {
        let mut send_stream = self.connection.open_uni().await.map_err(|e| e.to_string())?;
        // write_chunk 直接收 Bytes，避免 quinn 从 &[u8] 再拷贝一次。
        send_stream.write_chunk(raw_tx).await.map_err(|e| e.to_string())?;
        send_stream.finish().map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl SendTx for EverStakeQuic {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        log_time!("ever stake quic send: ", {
            // 直接序列化为字节发送，无需 base64
            let bytes = Bytes::from(crate::platform_clients::serialize_transaction_wire(tx)?);
            self.send_raw_transaction_bytes(bytes)
                .await
                .map_err(|e| format!("Everstake Quic send error: {}", e))
        })
    }
}

impl crate::platform_clients::BuildTx for EverStakeQuic {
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

impl fmt::Display for EverStakeQuic {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "EverStakeQuic")
    }
}
