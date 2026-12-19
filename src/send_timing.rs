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

    /// 标记“发送已经交给传输层”，并输出一次 `[timeit]` 日志。
    pub fn mark_sent(&self) {
        if self.logged.swap(true, Ordering::AcqRel) {
            return;
        }
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        log::info!("[timeit] {} cost {:.3} ms", self.label, ms);
    }
}
