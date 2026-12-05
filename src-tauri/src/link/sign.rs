//! 抖音 X-Bogus 签名：在嵌入式 QuickJS 中运行 webmssdk 生成 signature。

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::Result;
use md5::{Digest, Md5};
use rquickjs::{Context as JsContext, Function, Runtime};

const WEBMSSDK: &str = include_str!("../../assets/webmssdk.js");

/// 为 webmssdk 提供的最小 Node 替身；createHash 的 MD5 交给 Rust 侧 __md5。
const SHIM: &str = r#"
function __atob(input) {
  var chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=';
  var str = String(input).replace(/=+$/, '');
  var out = '', bc = 0, bs = 0;
  for (var i = 0; i < str.length; i++) {
    var c = chars.indexOf(str.charAt(i));
    if (c === -1) continue;
    bs = bc % 4 ? bs * 64 + c : c;
    if (bc++ % 4) out += String.fromCharCode(255 & (bs >> ((-2 * bc) & 6)));
  }
  return out;
}
function createHash(algo) {
  var parts = [];
  var api = {
    update: function (data, enc) { parts.push(enc === 'base64' ? __atob(String(data)) : String(data)); return api; },
    digest: function () { return __md5(parts.join('')); }
  };
  return api;
}
function Buffer(data) {
  if (typeof data === 'number') return new Uint8Array(data);
  if (data == null) return new Uint8Array(0);
  if (typeof data === 'string') { var arr = []; for (var i = 0; i < data.length; i++) arr.push(data.charCodeAt(i) & 255); return new Uint8Array(arr); }
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  return new Uint8Array(data);
}
"#;

pub fn md5_hex(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

type SignJob = (String, Sender<Result<String, String>>);

fn signer() -> &'static Sender<SignJob> {
    static TX: OnceLock<Sender<SignJob>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SignJob>();
        let _ = std::thread::Builder::new().name("dy-sign".into()).spawn(move || signer_loop(rx));
        tx
    })
}

fn signer_loop(rx: Receiver<SignJob>) {
    let Ok(runtime) = Runtime::new() else {
        drain(rx, "初始化 QuickJS 失败");
        return;
    };
    let Ok(context) = JsContext::full(&runtime) else {
        drain(rx, "创建 QuickJS 上下文失败");
        return;
    };
    if let Err(err) = context.with(|ctx| -> Result<()> {
        let md5_fn = Function::new(ctx.clone(), |s: String| md5_hex(&s))?;
        ctx.globals().set("__md5", md5_fn)?;
        ctx.eval::<(), _>(SHIM)?;
        ctx.eval::<(), _>(WEBMSSDK)?;
        Ok(())
    }) {
        drain(rx, &format!("签名环境初始化失败：{err}"));
        return;
    }
    while let Ok((input, reply)) = rx.recv() {
        let out = context.with(|ctx| -> Result<String> {
            let f: Function = ctx.globals().get("__get_sign")?;
            Ok(f.call((input,))?)
        });
        let _ = reply.send(out.map_err(|e| e.to_string()));
    }
}

fn drain(rx: Receiver<SignJob>, reason: &str) {
    while let Ok((_, reply)) = rx.recv() {
        let _ = reply.send(Err(reason.to_string()));
    }
}

/// 复用常驻签名线程；失败时退回 `"00000000"` 让连接仍可尝试。
pub fn sign_quick(x_ms_stub: &str) -> String {
    let (tx, rx) = mpsc::channel();
    if signer().send((x_ms_stub.to_string(), tx)).is_err() {
        return "00000000".to_string();
    }
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(sig)) if !sig.is_empty() => sig,
        _ => "00000000".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_known_vector() {
        assert_eq!(md5_hex("hello"), "5d41402abc4b2a76b9719d911017c592");
    }

    #[test]
    fn signature_works() {
        let stub = md5_hex("live_id=1,aid=6383,room_id=1");
        let sig = sign_quick(&stub);
        assert_ne!(sig, "00000000");
        assert!(sig.len() >= 8);
    }
}
