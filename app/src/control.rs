//! Local control socket: lets `tiktok-ult --api/--post/--page/--exec` (and
//! test scripts) send requests through the RUNNING app's bridge instead of
//! starting a second one on the same browser profile.
//!
//! One JSON line in, one JSON line out, per connection:
//!   {"kind":"get"|"post"|"page"|"exec"|"status", "path":..., "params":{..},
//!    "body":{..}, "base":"https://...", "js":"..."}
//!   -> {"ok":true,"data":...} | {"ok":false,"error":"..."}
//! The socket lives in $XDG_RUNTIME_DIR with mode 0600 (this user only).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use gtk::glib;
use serde_json::{json, Value};

use crate::bridge::Bridge;

pub fn socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("tiktok-ult.sock")
}

async fn handle(bridge: &Bridge, line: &str) -> Value {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": format!("bad request: {e}")}),
    };
    let text = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    let body = req.get("body").cloned().unwrap_or(Value::Null);
    let (path, base) = (text("path"), text("base"));
    let result = match text("kind").as_str() {
        "get" if !base.is_empty() => bridge.get_base(&base, &path, params).await,
        "get" => bridge.get(&path, params).await,
        "post" => bridge.post(&path, params, body).await,
        "page" => bridge.page_data(&path).await,
        "exec" => bridge.exec(&text("js")).await.map(Value::String),
        "netlog" => bridge.netlog(&text("match")).await.map(Value::String),
        "aux" => bridge.aux(req.get("op").cloned().unwrap_or_else(|| json!({}))).await.map(Value::String),
        // Actions exactly as the UI performs them (for end-to-end tests).
        "follow" | "like" | "save" => {
            let on = req.get("on").and_then(Value::as_bool).unwrap_or(true);
            let r = match text("kind").as_str() {
                "follow" => {
                    let user = crate::model::Author { unique_id: text("unique_id"), id: text("id"), sec_uid: text("sec_uid"), ..Default::default() };
                    crate::api::follow(bridge, &user, on).await
                }
                "like" => crate::api::like(bridge, &text("id"), &text("url"), on).await,
                _ => crate::api::save(bridge, &text("id"), &text("sec_uid"), on).await,
            };
            r.map(|()| json!("done"))
        }
        "status" => Ok(json!({"loggedIn": bridge.logged_in()})),
        other => Err(format!("unknown kind {other:?}")),
    };
    match result {
        Ok(data) => json!({"ok": true, "data": data}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// Start serving on the GTK main loop. Does nothing in test instances so a
/// parallel test run never takes the socket away from the real app.
pub fn serve(bridge: &Bridge) {
    if std::env::var_os("TTU_TEST").is_some() {
        return;
    }
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else { return };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));

    let (tx, rx) = async_channel::unbounded::<(String, async_channel::Sender<String>)>();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let Ok(clone) = stream.try_clone() else { return };
                if BufReader::new(clone).read_line(&mut line).is_err() || line.trim().is_empty() {
                    return;
                }
                let (rtx, rrx) = async_channel::bounded::<String>(1);
                if tx.send_blocking((line, rtx)).is_err() {
                    return;
                }
                if let Ok(reply) = rrx.recv_blocking() {
                    let mut stream = stream;
                    let _ = writeln!(stream, "{reply}");
                }
            });
        }
    });

    let bridge = bridge.clone();
    glib::spawn_future_local(async move {
        while let Ok((line, reply)) = rx.recv().await {
            let bridge = bridge.clone();
            glib::spawn_future_local(async move {
                let out = handle(&bridge, &line).await;
                let _ = reply.send(out.to_string()).await;
            });
        }
    });
}

/// Client side: send one request to a running app. `None` if none is running.
pub fn request(req: &Value) -> Option<Result<Value, String>> {
    let mut stream = UnixStream::connect(socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(40)));
    writeln!(stream, "{req}").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let v: Value = serde_json::from_str(&line).ok()?;
    Some(if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("request failed").to_string())
    })
}
