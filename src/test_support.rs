//! 离线测试用的 fake 发送平台。
//!
//! 通过 Cargo feature `test-support` 启用。`FakePlatform` 使用 sol-tx-sender 默认的
//! V1 build 逻辑构造并签名真实交易，但 `send_tx` 不连网；测试可以挂回调模拟
//! “交易上链”事件，并推进/注入的时间，从而完整走通业务 → sendapi → sender 三层。

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signer};
use solana_sdk::transaction::VersionedTransaction;
use solana_sdk::pubkey;

use crate::platform_clients::{BuildV1Tx, BuildTx, PlatformName, SendTx};

/// 构造/发送时推进时钟或执行测试钩子的回调。
pub type FakeHook<T> = Arc<dyn Fn(T) + Send + Sync>;

/// 完全离线的 fake 平台：真实 build（调用默认 V1 构建器），假 send。
#[derive(Clone)]
pub struct FakePlatform {
    pub name: String,
    pub tip_address: Pubkey,
    pub min_tip: u64,
    /// 每次 build 时推进外部时钟的毫秒数（在默认 build 的 get_tip_address 内触发一次）。
    pub build_delay_ms: u64,
    /// 每次 send_tx 时推进外部时钟的毫秒数。
    pub send_delay_ms: u64,
    /// 推进时钟的回调（测试传 ManualClock::advance）。
    pub advance: Option<FakeHook<u64>>,
    /// `send_tx` 被调用时回调（参数是实际发送的 tx）。
    pub on_send: Option<FakeHook<VersionedTransaction>>,
    /// 若为 true，send_tx 会像 HTTP 平台一样通过 `report_send_ms` 上报发送耗时。
    pub report_send_timing: bool,
    /// Some(err) 时 send_tx 直接返回错误（模拟发送失败）；仍会推进时钟并执行 on_send。
    pub send_error: Option<String>,
    /// build 时对 get_tip_address 只推进一次（防止个别路径重复调用）。
    advanced_for_build: Arc<AtomicBool>,
}

impl FakePlatform {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            tip_address: pubkey!("FLaShB3iXXTWE1vu9wQsChUKq3HFtpMAhb8kAh1pf1wi"),
            min_tip: 1,
            build_delay_ms: 0,
            send_delay_ms: 0,
            advance: None,
            on_send: None,
            report_send_timing: false,
            send_error: None,
            advanced_for_build: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_build_delay_ms(mut self, ms: u64) -> Self {
        self.build_delay_ms = ms;
        self
    }

    pub fn with_send_delay_ms(mut self, ms: u64) -> Self {
        self.send_delay_ms = ms;
        self
    }

    pub fn with_advance(mut self, f: impl Fn(u64) + Send + Sync + 'static) -> Self {
        self.advance = Some(Arc::new(f));
        self
    }

    pub fn with_on_send(mut self, f: impl Fn(VersionedTransaction) + Send + Sync + 'static) -> Self {
        self.on_send = Some(Arc::new(f));
        self
    }

    pub fn with_report_send_timing(mut self, yes: bool) -> Self {
        self.report_send_timing = yes;
        self
    }

    pub fn with_send_error(mut self, err: impl Into<String>) -> Self {
        self.send_error = Some(err.into());
        self
    }

    fn advance_ms(&self, ms: u64) {
        if ms == 0 {
            return;
        }
        if let Some(advance) = &self.advance {
            advance(ms);
        }
    }
}

impl fmt::Display for FakePlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl BuildTx for FakePlatform {
    fn get_tip_address(&self) -> Pubkey {
        if !self.advanced_for_build.swap(true, Ordering::SeqCst) {
            self.advance_ms(self.build_delay_ms);
        }
        self.tip_address
    }

    fn get_min_tip_amount(&self) -> u64 {
        self.min_tip
    }

    fn platform(&self) -> PlatformName {
        PlatformName::FlashBlock
    }

    fn tip_recvs(&self) -> Vec<Pubkey> {
        vec![self.tip_address]
    }
}

impl BuildV1Tx for FakePlatform {}

#[async_trait]
impl SendTx for FakePlatform {
    async fn send_tx(&self, tx: &VersionedTransaction) -> Result<(), String> {
        // 每次发送前允许下一次 build 再次推进 build 时钟。
        self.advanced_for_build.store(false, Ordering::SeqCst);
        self.advance_ms(self.send_delay_ms);
        if self.report_send_timing {
            crate::http_timing::report_send_ms(self.send_delay_ms);
        }
        if let Some(on_send) = &self.on_send {
            on_send(tx.clone());
        }
        if let Some(err) = &self.send_error {
            Err(err.clone())
        } else {
            Ok(())
        }
    }
}

/// 给测试用的一个默认 Keypair（避免各测试重复写）。
pub fn dummy_payer() -> Arc<Keypair> {
    Arc::new(Keypair::new())
}

/// 构造一个最小的 System::Transfer 指令（用于让交易有真实指令内容）。
pub fn noop_instruction(payer: &Pubkey) -> Instruction {
    solana_system_interface::instruction::transfer(payer, payer, 0)
}

#[allow(dead_code)]
fn _assert_signer(_: &dyn Signer) {}
