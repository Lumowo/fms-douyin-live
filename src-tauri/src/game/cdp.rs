//! CDP 常驻连接：连到游戏 Electron 页面的调试端口，按请求 id 匹配 JSON-RPC 响应。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type Reply = oneshot::Sender<Result<Value, String>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const CALL_TIMEOUT: Duration = Duration::from_secs(8);
const LIST_TIMEOUT: Duration = Duration::from_secs(5);

struct Session {
    seq: AtomicU64,
    pending: StdMutex<HashMap<u64, Reply>>,
    sink: Mutex<SplitSink<Ws, Message>>,
    alive: AtomicBool,
}

impl Session {
    fn fail_all(&self, reason: &str) {
        self.alive.store(false, Ordering::SeqCst);
        let waiting: Vec<Reply> = self.pending.lock().unwrap().drain().map(|(_, tx)| tx).collect();
        for tx in waiting {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        self.request_timeout(method, params, CALL_TIMEOUT).await
    }

    async fn request_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("CDP 连接已断开".to_string());
        }
        let id = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let body = json!({ "id": id, "method": method, "params": params }).to_string();
        if let Err(err) = self.sink.lock().await.send(Message::Text(body.into())).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("CDP 发送失败：{err}"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => Err("CDP 连接已断开".to_string()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("CDP 调用超时（{} 秒）", timeout.as_secs()))
            }
        }
    }

    /// 在页面里执行表达式，取 `returnByValue` 后的结果
    async fn evaluate(&self, expression: &str) -> Result<Value, String> {
        self.evaluate_timeout(expression, CALL_TIMEOUT).await
    }

    async fn evaluate_timeout(&self, expression: &str, timeout: Duration) -> Result<Value, String> {
        let reply = self
            .request_timeout(
                "Runtime.evaluate",
                json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
                timeout,
            )
            .await?;
        if let Some(details) = reply.get("exceptionDetails").filter(|v| !v.is_null()) {
            let reason = details
                .pointer("/exception/description")
                .and_then(|v| v.as_str())
                .or_else(|| details.get("text").and_then(|v| v.as_str()))
                .unwrap_or("页面脚本异常");
            return Err(reason.to_string());
        }
        Ok(reply.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

async fn pump(session: Arc<Session>, mut stream: futures_util::stream::SplitStream<Ws>) {
    while let Some(frame) = stream.next().await {
        let text = match frame {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => continue,
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(id) = value.get("id").and_then(|v| v.as_u64()) else { continue };
        let Some(tx) = session.pending.lock().unwrap().remove(&id) else { continue };
        if let Some(error) = value.get("error").filter(|v| !v.is_null()) {
            let msg = error.get("message").and_then(|v| v.as_str()).unwrap_or("CDP 调用失败");
            let _ = tx.send(Err(msg.to_string()));
        } else {
            let _ = tx.send(Ok(value.get("result").cloned().unwrap_or(Value::Null)));
        }
    }
    session.fail_all("CDP 连接已断开");
}

pub struct CdpBridge {
    port: u16,
    session: RwLock<Option<Arc<Session>>>,
}

impl CdpBridge {
    pub fn new(port: u16) -> Self {
        Self { port, session: RwLock::new(None) }
    }

    pub async fn is_connected(&self) -> bool {
        match self.session.read().await.as_ref() {
            Some(s) => s.alive.load(Ordering::SeqCst),
            None => false,
        }
    }

    /// 连接调试端口：找 page target → 连 WebSocket → 校验 window.host
    pub async fn connect(&self) -> Result<(), String> {
        let url = format!("http://127.0.0.1:{}/json/list", self.port);
        let targets: Value = reqwest::Client::builder()
            .timeout(LIST_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("请求调试端口失败：{e}"))?
            .error_for_status()
            .map_err(|e| format!("调试端口返回错误：{e}"))?
            .json()
            .await
            .map_err(|e| format!("解析 /json/list 失败：{e}"))?;

        let ws_url = targets
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|t| {
                        t.get("type").and_then(|v| v.as_str()) == Some("page")
                            && t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()).is_some()
                    })
                    .and_then(|t| t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()))
            })
            .map(|s| s.to_string())
            .ok_or_else(|| "没有找到游戏页面 target".to_string())?;

        let (stream, _) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(&ws_url))
            .await
            .map_err(|_| "CDP 连接超时".to_string())?
            .map_err(|e| format!("CDP 连接失败：{e}"))?;
        let (sink, reader) = stream.split();
        let session = Arc::new(Session {
            seq: AtomicU64::new(0),
            pending: StdMutex::new(HashMap::new()),
            sink: Mutex::new(sink),
            alive: AtomicBool::new(true),
        });
        tokio::spawn(pump(session.clone(), reader));
        *self.session.write().await = Some(session.clone());

        session.request("Runtime.enable", json!({})).await?;
        if session.evaluate("!!window.host").await? != Value::Bool(true) {
            self.disconnect().await;
            return Err("游戏中未找到 window.host".to_string());
        }
        Ok(())
    }

    pub async fn disconnect(&self) {
        if let Some(session) = self.session.write().await.take() {
            session.alive.store(false, Ordering::SeqCst);
            let mut sink = session.sink.lock().await;
            let _ = sink.close().await;
            drop(sink);
            session.fail_all("CDP 连接已断开");
        }
    }

    pub async fn eval(&self, expression: &str) -> Result<Value, String> {
        self.eval_timeout(expression, CALL_TIMEOUT).await
    }

    /// 执行表达式并允许自定义超时（加载存档等耗时操作需要更长等待）。
    pub async fn eval_timeout(&self, expression: &str, timeout: Duration) -> Result<Value, String> {
        let session = self
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "尚未连接游戏".to_string())?;
        session.evaluate_timeout(expression, timeout).await
    }
}
