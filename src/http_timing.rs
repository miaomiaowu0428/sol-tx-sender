//! HTTP 请求“发送部分”计时。
//!
//! 只记录请求 body **最后一帧被 hyper 取走**的时刻。请求进入 reqwest 后，
//! hyper 会主动 pull body；最后一帧被 pull 的时刻就是这一侧能掌控的“已把请求
//! 交出去”的时间点。此后等待响应头/响应体的时间不计入。
//!
//! 实现方式：用 [`reqwest::Body::wrap`] 包一层自定义的 [`http_body::Body`]，
//! 不改 TCP/TLS/HTTP 协议栈，也不影响连接池、keep-alive、重试或换 key。
//!
//! 日志格式保持与 `utils::log_time!` 一致（`[timeit] <label> cost <ms> ms`），
//! 只是打印时机从“拿到完整响应之后”提前到“最后一帧被 hyper 取走时”。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use http_body_util::Full;

/// 发送耗时打点的来源。
///
/// 两种来源都只统计“本侧已经把请求/字节交给传输层”的时间，不包含等待对端响应。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendTimingSource {
    /// HTTP 请求 body 最后一帧被 hyper 取走。
    HttpBody,
    /// QUIC 等通道：字节 + FIN 已交给传输层（见 `SendTimer::mark_sent`）。
    Transport,
}

/// 发送耗时回调：直接传原始 `Duration` 和打点来源，不做毫秒截断。
pub type SendTimingHook = Arc<dyn Fn(Duration, SendTimingSource) + Send + Sync>;

tokio::task_local! {
    static CURRENT_SEND_TIMING_HOOK: Option<SendTimingHook>;
}

/// 在本次异步任务内挂一个发送耗时回调；之后 HTTP body 被取走时会触发它。
pub async fn with_send_timing_hook<F: Future>(hook: Option<SendTimingHook>, fut: F) -> F::Output {
    CURRENT_SEND_TIMING_HOOK.scope(hook, fut).await
}

/// 取出当前任务挂着的发送耗时回调。
///
/// tokio::spawn 不会继承 task-local，平台客户端如果为了多入口扇出再 spawn
/// 子任务，需要先取出回调、在子任务里重新 with_send_timing_hook；否则
/// body 打点会静默丢失，只能退化成整个 send_tx 的兜底耗时。
pub fn current_send_timing_hook() -> Option<SendTimingHook> {
    CURRENT_SEND_TIMING_HOOK.try_with(|hook| hook.clone()).ok().flatten()
}

/// 把一次发送耗时上报给当前 task-local 回调（没有回调就是空操作）。
pub fn report_send_timing(elapsed: Duration, source: SendTimingSource) {
    let _ = CURRENT_SEND_TIMING_HOOK.try_with(|hook| {
        if let Some(hook) = hook {
            hook(elapsed, source);
        }
    });
}

/// 兼容旧调用：按 HTTP body 打点上报。
pub fn report_send_elapsed(elapsed: Duration) {
    report_send_timing(elapsed, SendTimingSource::HttpBody);
}

/// 兼容旧名字：毫秒整数会先转成 `Duration`，仅测试/旧代码用。
pub fn report_send_ms(ms: u64) {
    report_send_elapsed(Duration::from_millis(ms));
}

/// 包住单块请求 body，在最后一帧被 poll 时打印一次发送耗时。
///
/// 回调在 body 创建时就从当前 task-local 取出并**随 body 一起移动**：真正
/// poll body 的是 hyper 的连接后台任务，不是调用 `send()` 的那个 future。
/// task-local 不跨 `tokio::spawn`，如果等到 poll 时再读，HTTP 平台会全部
/// 静默退化成 fallback。
pub struct TimedBody {
    inner: Full<Bytes>,
    label: &'static str,
    start: Instant,
    hook: Option<SendTimingHook>,
    logged: bool,
}

impl TimedBody {
    /// 不带发送计时回调（测试/兼容）。
    pub fn new(label: &'static str, start: Instant, bytes: impl Into<Bytes>) -> Self {
        Self::new_with_hook(label, start, bytes, None)
    }

    /// 创建 body，并把发送计时回调固定在 body 上。
    pub fn new_with_hook(label: &'static str, start: Instant, bytes: impl Into<Bytes>, hook: Option<SendTimingHook>) -> Self {
        Self {
            inner: Full::new(bytes.into()),
            label,
            start,
            hook,
            logged: false,
        }
    }

    fn log_once(&mut self) {
        if self.logged {
            return;
        }
        self.logged = true;
        let elapsed = self.start.elapsed();
        if let Some(hook) = &self.hook {
            hook(elapsed, SendTimingSource::HttpBody);
        }
        log::info!("[timeit] {} cost {:?}", self.label, elapsed);
    }
}

impl Body for TimedBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_frame(cx);

        match &poll {
            // Full 的最后一帧返回后 is_end_stream() 即变为 true。
            Poll::Ready(Some(Ok(_))) if this.inner.is_end_stream() => this.log_once(),
            // 兜底：如果 hyper 以 None 的方式结束 body，也在此时打点。
            Poll::Ready(None) => this.log_once(),
            _ => {}
        }

        poll
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// 用 [`TimedBody`] 包装原始字节，交给 reqwest 作为请求 body。
///
/// 必须在 `with_send_timing_hook` 的 future 内创建 body，才能捕获到回调；
/// 之后 hyper 在哪个后台任务 poll body 都不影响打点。
pub fn tracked_body(label: &'static str, start: Instant, bytes: impl Into<Bytes>) -> reqwest::Body {
    let hook = current_send_timing_hook();
    reqwest::Body::wrap(TimedBody::new_with_hook(label, start, bytes, hook))
}

/// 序列化为 JSON 后用 [`TimedBody`] 包装，交给 reqwest 作为请求 body。
///
/// 序列化在计时范围内；序列化失败返回可直接用 `?` 转成 `String` 的错误。
pub fn tracked_json_body<T: serde::Serialize>(label: &'static str, start: Instant, value: &T) -> Result<reqwest::Body, String> {
    let bytes = serde_json::to_vec(value).map_err(|e| format!("serialize request body for {label}: {e}"))?;
    Ok(tracked_body(label, start, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[test]
    fn size_hint_and_end_stream_are_preserved() {
        let body = TimedBody::new("test", Instant::now(), b"hello".to_vec());
        assert!(!body.is_end_stream());
        assert_eq!(body.size_hint().exact(), Some(5));
    }

    /// 真实 reqwest 请求：hyper 在后台连接任务里 poll body，回调仍必须触发。
    #[tokio::test]
    async fn hook_fires_for_real_reqwest_request() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let fired = Arc::new(AtomicBool::new(false));
        let fired_hook = fired.clone();
        let hook: SendTimingHook = Arc::new(move |_, _| fired_hook.store(true, Ordering::SeqCst));
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/");

        let text = with_send_timing_hook(Some(hook), async move {
            let body = tracked_body("test reqwest send", Instant::now(), b"hello".to_vec());
            client.post(url).body(body).send().await.unwrap().text().await.unwrap()
        })
        .await;

        assert_eq!(text, "ok");
        assert!(fired.load(Ordering::SeqCst), "真实 HTTP 请求的 body 打点必须触发");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn logs_when_last_frame_is_taken() {
        let mut body = TimedBody::new("test", Instant::now(), b"hello".to_vec());
        let frame = body.frame().await.expect("frame").expect("ok frame");
        assert_eq!(frame.into_data().unwrap(), &b"hello"[..]);
        assert!(body.is_end_stream());
        assert!(body.logged, "最后一帧被取走后应已打点");

        // 后续再 poll 不应重复打点。
        assert!(body.frame().await.is_none());
        assert!(body.logged);
    }
}
