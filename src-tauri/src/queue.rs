//! 串行命令队列：游戏写入动作一次只执行一个，避免游戏内「请等待当前操作完成」。

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

pub type BoxFuture = Pin<Box<dyn Future<Output = Value> + Send>>;
type Job = Box<dyn FnOnce() -> BoxFuture + Send>;

struct Shared {
    limit: usize,
    pending: AtomicUsize,
    tx: mpsc::UnboundedSender<Job>,
}

#[derive(Clone)]
pub struct SerialQueue {
    shared: Arc<Shared>,
}

impl SerialQueue {
    pub fn new(limit: usize) -> Self {
        let (tx, rx) = mpsc::unbounded_channel::<Job>();
        let shared = Arc::new(Shared {
            limit,
            pending: AtomicUsize::new(0),
            tx,
        });
        tauri::async_runtime::spawn(worker(rx, shared.clone()));
        Self { shared }
    }

    pub fn pending(&self) -> usize {
        self.shared.pending.load(Ordering::SeqCst)
    }

    /// 立即入队（保证调用顺序即执行顺序），返回等待结果的 future。
    pub fn push<F, Fut>(&self, task: F) -> BoxFuture
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Value> + Send + 'static,
    {
        if self.shared.pending.load(Ordering::SeqCst) >= self.shared.limit {
            return Box::pin(std::future::ready(
                json!({ "ok": false, "error": "命令队列已满，本次礼物未执行" }),
            ));
        }
        self.shared.pending.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move || {
            Box::pin(async move {
                let value = task().await;
                let _ = tx.send(value.clone());
                value
            })
        });
        if self.shared.tx.send(job).is_err() {
            self.shared.pending.fetch_sub(1, Ordering::SeqCst);
            return Box::pin(std::future::ready(
                json!({ "ok": false, "error": "命令队列已中断" }),
            ));
        }
        Box::pin(async move {
            rx.await.unwrap_or_else(|_| json!({ "ok": false, "error": "命令队列已中断" }))
        })
    }
}

async fn worker(mut rx: mpsc::UnboundedReceiver<Job>, shared: Arc<Shared>) {
    while let Some(job) = rx.recv().await {
        let _ = job().await;
        shared.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn executes_in_order_without_overlap() {
        let queue = SerialQueue::new(10);
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let q = queue.clone();
            let running = running.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(q.push(move || {
                let running = running.clone();
                let peak = peak.clone();
                async move {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    running.fetch_sub(1, Ordering::SeqCst);
                    json!({ "ok": true })
                }
            })));
        }
        for handle in handles {
            assert_eq!(handle.await.unwrap()["ok"], true);
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }
}
