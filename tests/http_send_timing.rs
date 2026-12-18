//! HTTP 发送部分计时的回归测试。
//!
//! - 本地 mock server 测试验证：`[timeit]` 在响应被延迟发出**之前**就已经打点，
//!   即计时不再包含等待响应的部分。
//! - 真实 FlashBlock 测试（默认 ignored，需要 FLASHBLOCK_KEY / JSON_RPC_URL）：
//!   用随机 signer 构造一笔 0.00001 SOL tip 的交易，低 tip 不会上链，但能收到服务端响应。

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use log::{LevelFilter, Log, Metadata, Record};

static LOGS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

struct CaptureLogger;

impl Log for CaptureLogger {
    fn enabled(&self, _metadata: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        let msg = record.args().to_string();
        if msg.contains("[timeit]") {
            LOGS.lock().unwrap().push((msg, Instant::now()));
        }
    }

    fn flush(&self) {}
}

static CAPTURE_LOGGER: CaptureLogger = CaptureLogger;

fn init_capture_logger() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = log::set_logger(&CAPTURE_LOGGER);
        log::set_max_level(LevelFilter::Info);
    });
}

async fn mock_server(delay: Duration) -> (std::net::SocketAddr, tokio::task::JoinHandle<(Instant, Vec<u8>)>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();

        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        let header_end = loop {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "client closed before sending headers");
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
        let content_length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
            .unwrap_or(0);
        while data.len() < header_end + content_length {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "client closed before sending body");
            data.extend_from_slice(&buf[..n]);
        }

        // 故意延迟响应，验证计时在等待响应之前就结束。
        tokio::time::sleep(delay).await;
        let response_sent_at = Instant::now();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
        (response_sent_at, data)
    });
    (addr, handle)
}

#[tokio::test]
async fn send_timing_fires_before_delayed_response() {
    init_capture_logger();

    let delay = Duration::from_millis(300);
    let (addr, server) = mock_server(delay).await;

    let start = Instant::now();
    let body = sol_tx_send::http_timing::tracked_json_body(
        "local send timing regression",
        start,
        &serde_json::json!({"hello": "world"}),
    )
    .unwrap();
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/submit"))
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "ok");
    let total = start.elapsed();

    let (response_sent_at, request_bytes) = server.await.unwrap();
    let request_text = String::from_utf8_lossy(&request_bytes);
    assert!(request_text.contains(r#"{"hello":"world"}"#), "server 应收到完整 body");
    assert!(
        request_text.to_ascii_lowercase().contains("content-length: 17"),
        "wrapped body 必须保留 exact size_hint，保持 Content-Length 行为不变: {}",
        request_text.lines().take(10).collect::<Vec<_>>().join(" | ")
    );

    let (msg, logged_at) = {
        let logs = LOGS.lock().unwrap();
        logs.iter()
            .find(|(msg, _)| msg.contains("local send timing regression"))
            .cloned()
            .expect("应打出 [timeit] 日志")
    };
    assert!(msg.contains("[timeit] local send timing regression cost"), "日志格式应保持兼容: {msg}");

    // 关键断言：计时在响应发出前 ~delay 就已经打点，说明“等待响应”没有被算进去。
    assert!(
        response_sent_at.duration_since(logged_at) >= delay.saturating_sub(Duration::from_millis(50)),
        "打点发生得太晚: logged_at={logged_at:?}, response_sent_at={response_sent_at:?}, msg={msg}"
    );
    // 整次 send().await 仍包含等待响应的 300ms，用来反证上面的提前打点是真实生效的。
    assert!(total >= delay, "整体请求耗时应包含响应延迟");
}

#[tokio::test]
#[ignore = "需要 FLASHBLOCK_KEY / JSON_RPC_URL，且会向真实 FlashBlock 发一笔 0.00001 SOL tip 的交易"]
async fn flashblock_real_send_timing() {
    init_capture_logger();

    let key = std::env::var("FLASHBLOCK_KEY").expect("需要设置 FLASHBLOCK_KEY(可来自 pumpswap-snipe 的 env)");
    let rpc_url = std::env::var("JSON_RPC_URL").expect("需要设置 JSON_RPC_URL 来获取 recent blockhash");

    let rpc = solana_client::nonblocking::rpc_client::RpcClient::new(rpc_url);
    let blockhash = rpc.get_latest_blockhash().await.expect("获取 recent blockhash 失败");

    use solana_sdk::signature::{Keypair, Signer};
    use solana_sdk::transaction::{Transaction, VersionedTransaction};

    let payer = Keypair::new();
    let tip_account = sol_tx_send::platform_clients::flash_block::FLASH_BLOCK_TIP_ACCOUNTS[0];
    // 0.00001 SOL = 10_000 lamports：低于 FlashBlock 最低 tip，不会上链，但服务端会回响应。
    let tip_lamports = 10_000;
    let ix = solana_system_interface::instruction::transfer(&payer.pubkey(), &tip_account, tip_lamports);
    let tx = Transaction::new_signed_with_payer(&[ix], Some(&payer.pubkey()), &[&payer], blockhash);
    let tx = VersionedTransaction::from(tx);

    let client = sol_tx_send::platform_clients::flash_block::FlashBlock::init_with(
        key,
        sol_tx_send::platform_clients::Region::Frankfurt,
    );
    let start = Instant::now();
    let result = sol_tx_send::platform_clients::SendTx::send_tx(&client, &tx).await;
    let total = start.elapsed();
    println!("flashblock result: {result:?}, total={total:?}");

    // 只要不是连接/读响应层面的网络错误，就算“收到了响应”；tip 过低被拒也算正常响应。
    if let Err(e) = &result {
        assert!(!e.contains("flashblock send error"), "请求未发出/连接失败: {e}");
        assert!(!e.contains("flashblock response text error"), "没读到响应: {e}");
    }

    let (msg, logged_at) = {
        let logs = LOGS.lock().unwrap();
        logs.iter()
            .find(|(msg, _)| msg.contains("[timeit] flash block send:"))
            .cloned()
            .expect("真实请求应打出 flash block send 的 [timeit] 日志")
    };
    println!("{msg}, total={total:?}, since_log={:?}", logged_at.duration_since(start));
    assert!(logged_at.duration_since(start) <= total, "打点不应晚于整体结束");
}
