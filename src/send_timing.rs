//! 发送部分计时器。
//!
//! 用于 QUIC 等“发送完成”由我们自己代码界定的通道：调用方在把字节和 FIN
//! 交给传输层（例如 quinn 的 `finish()`）之后调用 [`SendTimer::mark_sent`]。
//! 之后等待对端确认、读取响应或服务端处理的时间都不计入。
//!
//! `mark_sent` 是幂等的：一次发送如果经历连接重试，只有真正到达“完成入队”的
//! 那次尝试会打点一次。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::http_timing::{SendTimingSource, report_send_timing};

pub struct SendTimer {
    label: &'static str,
    start: Instant,
    logged: AtomicBool,
}

impl SendTimer {
    pub fn start(label: &'static str) -> Self {
        Self {
            label,
            start: Instant::now(),
            logged: AtomicBool::new(false),
        }
    }

    /// 标记“发送已经交给传输层”，上报发送耗时并输出一次 `[timeit]` 日志。
    pub fn mark_sent(&self) {
        if self.logged.swap(true, Ordering::AcqRel) {
            return;
        }
        let elapsed = self.start.elapsed();
        report_send_timing(elapsed, SendTimingSource::Transport);
        log::info!("[timeit] {} cost {:?}", self.label, elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_timing::{SendTimingHook, with_send_timing_hook};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn mark_sent_reports_transport_source_once() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_hook = seen.clone();
        let hook: SendTimingHook = Arc::new(move |elapsed, source| {
            seen_hook.lock().unwrap().push((elapsed, source));
        });

        let timer = SendTimer::start("test");
        with_send_timing_hook(Some(hook), async {
            timer.mark_sent();
            timer.mark_sent();
        })
        .await;

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "mark_sent 必须幂等");
        assert_eq!(seen[0].1, SendTimingSource::Transport);
    }
}
