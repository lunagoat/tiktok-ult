//! TikTok web API calls, all routed through the bridge (which signs them and
//! attaches the session).

use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::model::{Author, Item};

/// Treat TikTok's in-body status as an error when it is non-zero.
pub fn check(v: &Value) -> Result<(), String> {
    let code = v
        .get("status_code")
        .or_else(|| v.get("statusCode"))
        .and_then(|c| c.as_i64().or_else(|| c.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0);
    if code == 0 {
        return Ok(());
    }
    let msg = v
        .get("status_msg")
        .or_else(|| v.get("statusMsg"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("TikTok error {code}"));
    Err(msg)
}

/// One page of the For You feed. The server tracks position itself.
pub async fn for_you(b: &Bridge) -> Result<Vec<Item>, String> {
    let v = b
        .get(
            "/api/recommend/item_list/",
            json!({
                "count": 9, "from_page": "fyp", "itemID": "", "coverFormat": 2,
                "clientABVersions": "", "pullType": 2, "isNonPersonalized": false,
                "showAboutThisAd": true, "showAds": false, "watchLiveLastTime": "",
            }),
        )
        .await?;
    check(&v)?;
    Ok(Item::list_from(&v, "itemList"))
}

/// One page of Explore (trending). `category` 120 is "All".
pub async fn explore(b: &Bridge, category: i64) -> Result<Vec<Item>, String> {
    let v = b
        .get("/api/explore/item_list/", json!({"categoryType": category, "count": 16}))
        .await?;
    check(&v)?;
    Ok(Item::list_from(&v, "itemList"))
}

/// One page of the Following feed. Returns (items, next_cursor, has_more).
pub async fn following(b: &Bridge, cursor: &str) -> Result<(Vec<Item>, String, bool), String> {
    let v = b
        .get(
            "/api/following/item_list/",
            json!({"count": 9, "cursor": cursor, "pullType": if cursor == "0" { 1 } else { 2 }, "level": 1, "coverFormat": 2}),
        )
        .await?;
    check(&v)?;
    let next = crate::model::s(&v, "cursor");
    Ok((Item::list_from(&v, "itemList"), next, crate::model::b(&v, "hasMore")))
}

/// Fallback bare API like when a video URL is unavailable or the bridge has no aux tab.
async fn like_request(b: &Bridge, item_id: &str, on: bool) -> Result<(), String> {
    let v = b
        .post(
            "/api/commit/item/digg/",
            json!({
                "aweme_id": item_id,
                "channel_id": 0,
                "friends_upvote": false,
                "type": if on { 1 } else { 0 },
                "from_page": "video",
            }),
            Value::Null,
        )
        .await?;
    // The response's `is_digg` flag does not reliably say whether the like
    // was applied, so it is not used.
    check(&v)
}

/// Like/unlike a video. Prefers clicking TikTok's own like button on the video
/// page in a hidden tab (real input, full page telemetry and TicketGuard state)
/// and falls back to `like_request` when no URL is available or `aux` is unsupported.
pub async fn like(b: &Bridge, item_id: &str, share_url: &str, on: bool) -> Result<(), String> {
    if !share_url.is_empty() && !item_id.is_empty() {
        let r = with_ui_tab(b, "like", share_url, || like_on_page(b, item_id, on)).await;
        match r {
            Err(e) if e == "unsupported" => {}
            other => return other,
        }
    }
    like_request(b, item_id, on).await
}

/// `author_sec_uid` is the post author's secUid (the site sends it along).
/// NOTE: requests succeed, but the effect on the favourites list is unverified.
pub async fn save(b: &Bridge, item_id: &str, author_sec_uid: &str, on: bool) -> Result<(), String> {
    let v = b
        .post(
            "/api/item/collect/",
            json!({"itemId": item_id, "secUid": author_sec_uid, "action": if on { 1 } else { 2 }, "from_page": "video"}),
            Value::Null,
        )
        .await?;
    check(&v)
}

thread_local! {
    /// Hidden UI tabs ("follow", "like") handle one action at a time so
    /// Page.bringToFront and writes never interleave.
    static UI_BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct UiBusyGuard;
impl Drop for UiBusyGuard {
    fn drop(&mut self) {
        UI_BUSY.with(|x| x.set(false));
    }
}

/// Serialize a hidden-tab UI action on `tab` and always park it back on `about:blank`.
async fn with_ui_tab<F, Fut>(b: &Bridge, tab: &str, url: &str, f: F) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    while UI_BUSY.with(|x| x.get()) {
        pause(150).await;
    }
    UI_BUSY.with(|x| x.set(true));
    let _guard = UiBusyGuard;
    let r = async {
        b.aux(json!({"op": "open", "tab": tab, "url": url})).await?;
        f().await
    }
    .await;
    // Park the tab so the page does not keep running in the background.
    let _ = b.aux(json!({"op": "open", "tab": tab, "url": "about:blank"})).await;
    r
}

/// Locates TikTok's own follow button on a profile page.
const FOLLOW_BUTTON: &str = r#"(() => {
  const b = [...document.querySelectorAll('[data-e2e="follow-button"]')].find((e) => e.getBoundingClientRect().width > 30);
  if (!b) return JSON.stringify({ path: location.pathname });
  const r = b.getBoundingClientRect();
  return JSON.stringify({ path: location.pathname, text: (b.innerText || '').trim(), x: r.left + r.width / 2, y: r.top + r.height / 2 });
})()"#;

/// Locates TikTok's primary in-viewport like button on a video/photo page.
const LIKE_BUTTON: &str = r#"(() => {
  const loginOpen = !!document.querySelector('#loginContainer, [data-e2e="login-modal"]')
    || location.pathname.startsWith('/login');
  const captcha = !!document.querySelector('#captcha-verify-image, [id*="captcha_container" i], .captcha_verify_container');
  const all = [...document.querySelectorAll('[data-e2e="like-icon"], [data-e2e="browse-like-icon"]')];
  const b = all.find((e) => {
    const r = e.getBoundingClientRect();
    return r.width > 10 && r.height > 10 && r.bottom > 0 && r.top < window.innerHeight;
  }) || all.find((e) => {
    const r = e.getBoundingClientRect();
    return r.width > 10 && r.height > 10;
  });
  if (!b) return JSON.stringify({ path: location.pathname, loginOpen, captcha });
  let r = b.getBoundingClientRect();
  if (r.top < 0 || r.bottom > window.innerHeight) {
    b.scrollIntoView({ block: 'center', behavior: 'instant' });
    r = b.getBoundingClientRect();
  }
  const x = r.left + r.width / 2, y = r.top + r.height / 2;
  const hit = document.elementFromPoint(x, y);
  const covered = !!(hit && !(b.contains(hit) || hit.contains(b)));
  const svg = b.querySelector('svg');
  const col = svg ? getComputedStyle(svg).color : '';
  const colorLiked = col.includes('254, 44, 85') || col.includes('fe2c55');
  return JSON.stringify({
    path: location.pathname,
    pressed: b.getAttribute('aria-pressed') || '',
    hasSvg: !!svg,
    colorLiked,
    zti: !!window._FETCH_SDK_INIT_ZTI,
    loginOpen,
    captcha,
    covered,
    x,
    y,
  });
})()"#;

#[derive(Debug, PartialEq, Eq)]
enum DiggNetState {
    Pending,
    InFlightWithLen,
    Done(Result<(), String>),
}

fn max_digg_seq(raw_json: &str) -> i64 {
    serde_json::from_str::<Vec<Value>>(raw_json)
        .map(|arr| arr.iter().map(|e| crate::model::n(e, "seq")).max().unwrap_or(0))
        .unwrap_or(0)
}

fn digg_netlog_state(raw_json: &str, min_seq: i64, item_id: &str) -> DiggNetState {
    let Ok(entries) = serde_json::from_str::<Vec<Value>>(raw_json) else {
        return DiggNetState::Pending;
    };
    let Some(entry) = entries
        .iter()
        .rev()
        .find(|e| crate::model::n(e, "seq") > min_seq && crate::model::s(e, "url").contains(item_id))
    else {
        return DiggNetState::Pending;
    };
    let status = crate::model::n(entry, "status");
    if status == 0 {
        return DiggNetState::Pending;
    }
    if status >= 400 {
        return DiggNetState::Done(Err(format!("/api/commit/item/digg/: HTTP {status}")));
    }
    let orcas = crate::model::s(entry, "orcas");
    let len = entry.get("len").and_then(Value::as_i64);
    if orcas == "1" || len == Some(0) {
        return DiggNetState::Done(Err("/api/commit/item/digg/: empty response (HTTP 200)".into()));
    }
    let resp = crate::model::s(entry, "resp");
    if resp.is_empty() {
        return DiggNetState::InFlightWithLen;
    }
    match serde_json::from_str::<Value>(&resp) {
        Ok(v) => DiggNetState::Done(check(&v)),
        Err(_) => DiggNetState::Done(Err("/api/commit/item/digg/: unexpected response".into())),
    }
}

async fn like_on_page(b: &Bridge, item_id: &str, on: bool) -> Result<(), String> {
    let tab = "like";
    let want_segment = format!("/{item_id}");
    let mut clicked = false;
    let mut clicked_step = 0u32;
    let mut seen_button_ticks = 0u32;
    let mut netlog_supported = true;
    let mut pre_seq = 0i64;
    let mut waiting_body_ticks = 0u32;

    for step in 0..55u32 {
        pause(300).await;
        let out = b.aux(json!({"op": "exec", "tab": tab, "js": LIKE_BUTTON})).await?;
        let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        if crate::model::b(&v, "captcha") {
            return Err("TikTok requested verification; open the TikTok window to complete it".into());
        }
        if crate::model::b(&v, "loginOpen") {
            return Err("Please log in to TikTok again".into());
        }
        let path = crate::model::s(&v, "path");
        if !path.contains(&want_segment) {
            if step >= 25 {
                return Err("TikTok opened an unexpected page".into());
            }
            continue;
        }
        let pressed = crate::model::s(&v, "pressed");
        let has_svg = crate::model::b(&v, "hasSvg");
        let liked = match pressed.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ if has_svg && seen_button_ticks >= 4 => Some(crate::model::b(&v, "colorLiked")),
            _ => None,
        };
        if v.get("x").is_some() {
            seen_button_ticks += 1;
        }

        if !clicked {
            let Some(cur) = liked else { continue };
            if cur == on {
                return Ok(());
            }
            // Wait up to ~3.6s after the button renders for TicketGuard (ZTI) to start.
            let zti = crate::model::b(&v, "zti");
            if !zti && seen_button_ticks < 12 {
                continue;
            }
            if crate::model::b(&v, "covered") {
                if seen_button_ticks < 18 {
                    continue;
                }
                return Err("TikTok's page obstructed the like button".into());
            }
            if let (Some(x), Some(y)) = (v.get("x").and_then(Value::as_f64), v.get("y").and_then(Value::as_f64)) {
                if let Ok(raw) = b.netlog("commit/item/digg").await {
                    netlog_supported = true;
                    pre_seq = max_digg_seq(&raw);
                } else {
                    netlog_supported = false;
                }
                b.aux(json!({"op": "click", "tab": tab, "x": x, "y": y})).await?;
                clicked = true;
                clicked_step = step;
            }
            continue;
        }

        let elapsed = step - clicked_step;
        if netlog_supported {
            if let Ok(raw) = b.netlog("commit/item/digg").await {
                match digg_netlog_state(&raw, pre_seq, item_id) {
                    DiggNetState::Done(res) => return res,
                    DiggNetState::InFlightWithLen => {
                        waiting_body_ticks += 1;
                        if waiting_body_ticks >= 5 && elapsed >= 12 {
                            return if liked == Some(on) {
                                Ok(())
                            } else {
                                Err("TikTok did not keep the like".into())
                            };
                        }
                        continue;
                    }
                    DiggNetState::Pending => {}
                }
            }
            if elapsed >= 18 {
                return Err("TikTok's like button did not respond".into());
            }
        } else if elapsed >= 12 {
            // TikTok reverts optimistic likes after 3.0s if the write fails.
            return if liked == Some(on) {
                Ok(())
            } else {
                Err("TikTok did not keep the like".into())
            };
        }
    }
    Err("TikTok's like button did not respond".into())
}

async fn pause(ms: u64) {
    gtk::glib::timeout_future(std::time::Duration::from_millis(ms)).await;
}

/// Follow/unfollow by pressing TikTok's own button on the profile page in a
/// hidden tab, with real input. TikTok answers "success" to a follow sent as
/// a bare API request but does not apply it; its own button is honoured.
async fn follow_on_page(b: &Bridge, unique_id: &str, on: bool) -> Result<(), String> {
    let tab = "follow";
    let want_path = format!("/@{}", unique_id.to_lowercase());
    let mut clicks = 0;
    let mut since_click = 0u32;
    for _ in 0..50 {
        pause(300).await;
        let out = b.aux(json!({"op": "exec", "tab": tab, "js": FOLLOW_BUTTON})).await?;
        let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        // Only ever act on the profile we asked for.
        if !crate::model::s(&v, "path").to_lowercase().starts_with(&want_path) {
            continue;
        }
        let text = crate::model::s(&v, "text").to_lowercase();
        if text.is_empty() {
            continue;
        }
        let followed = matches!(text.as_str(), "following" | "friends" | "requested");
        if followed == on {
            return Ok(());
        }
        since_click += 1;
        if clicks == 0 || (clicks == 1 && since_click > 16) {
            let (x, y) = (v.get("x").and_then(Value::as_f64), v.get("y").and_then(Value::as_f64));
            if let (Some(x), Some(y)) = (x, y) {
                b.aux(json!({"op": "click", "tab": tab, "x": x, "y": y})).await?;
                clicks += 1;
                since_click = 0;
            }
        }
    }
    Err("TikTok's follow button did not respond".into())
}

pub async fn follow(b: &Bridge, user: &Author, on: bool) -> Result<(), String> {
    if !user.unique_id.is_empty() {
        let url = format!("https://www.tiktok.com/@{}", user.unique_id);
        let r = with_ui_tab(b, "follow", &url, || follow_on_page(b, &user.unique_id, on)).await;
        match r {
            // Bridges without a second tab fall back to the plain request.
            Err(e) if e == "unsupported" => {}
            other => return other,
        }
    }
    follow_request(b, user, on).await
}

async fn follow_request(b: &Bridge, user: &Author, on: bool) -> Result<(), String> {
    let v = b
        .post(
            "/api/commit/follow/user/",
            json!({
                "user_id": user.id, "sec_user_id": user.sec_uid,
                "type": if on { 1 } else { 0 },
                "action_type": if on { 1 } else { 0 },
                "from": 18, "from_pre": 0, "channel_id": 0, "fromWeb": 1,
            }),
            Value::Null,
        )
        .await?;
    check(&v)
}

// Confirmed in TikTok's 2135 / 7280 web chunks: mutation helper 908353
// sends these parameters in the POST query (not a JSON body).
pub async fn add_to_collection(b: &Bridge, collection_id: &str, item_id: &str) -> Result<(), String> {
    if collection_id.is_empty() || item_id.is_empty() { return Err("Missing collection or video ID".into()); }
    let v = b.post("/api/collection/modify_items/", json!({
        "collectionId": collection_id, "commitIds": item_id,
    }), Value::Null).await?;
    check_collection_write(&v)
}

pub async fn create_collection(b: &Bridge, name: &str, private: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 30 {
        return Err("Use a collection name of 1–30 characters".into());
    }
    let v = b.post("/api/collection/create/", json!({
        "collectionName": name, "collectionStatus": if private { 1 } else { 3 },
    }), Value::Null).await?;
    check_collection_write(&v)?;
    let id = crate::model::s(&v, "collectionIdString");
    if id.is_empty() {
        return Err("TikTok did not return the created collection ID. Refresh collections before retrying.".into());
    }
    Ok(id)
}

fn check_collection_write(v: &Value) -> Result<(), String> {
    let status = v.get("statusCode").or_else(|| v.get("status_code"));
    if status.and_then(|s| s.as_i64().or_else(|| s.as_str().and_then(|s| s.parse().ok()))).is_none() {
        return Err("TikTok did not confirm the collection change".into());
    }
    check(v)
}

/// Move a video opened from an existing collection using the site's exact casing.
pub async fn move_to_collection(b: &Bridge, from: &str, target: &str, item_id: &str) -> Result<(), String> {
    if from.is_empty() { return add_to_collection(b, target, item_id).await; }
    if target.is_empty() || item_id.is_empty() { return Err("Missing collection or video ID".into()); }
    if from == target { return Ok(()); }
    let v = b.post("/api/collection/move_items/", json!({
        "itemIDs": item_id, "fromCollectionID": from, "targetCollectionID": target,
    }), Value::Null).await?;
    check_collection_write(&v)
}

/// Confirmed in TikTok's atom.init.2f5c7840 web bundle: item_id is a POST
/// query parameter; no request body. Never exercised by automated/live tests.
pub async fn repost(b: &Bridge, item_id: &str, on: bool) -> Result<(), String> {
    if item_id.is_empty() { return Err("Missing video ID".into()); }
    let path = if on { "/tiktok/v1/upvote/publish" } else { "/tiktok/v1/upvote/delete" };
    let v = b.post(path, json!({"item_id": item_id}), Value::Null).await?;
    if v.get("status_code").or_else(|| v.get("statusCode"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).is_none() {
        return Err("TikTok did not confirm the repost change".into());
    }
    check(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_digg_seq_reads_highest_sequence() {
        assert_eq!(max_digg_seq("[]"), 0);
        assert_eq!(max_digg_seq("not json"), 0);
        let raw = r#"[{"seq": 4}, {"seq": 12}, {"seq": 9}]"#;
        assert_eq!(max_digg_seq(raw), 12);
    }

    #[test]
    fn digg_netlog_ignores_older_and_unrelated_entries() {
        let raw = r#"[
            {"seq": 5, "url": "https://www.tiktok.com/api/commit/item/digg/?aweme_id=123", "status": 200, "len": 0, "orcas": "1"},
            {"seq": 8, "url": "https://www.tiktok.com/api/commit/item/digg/?aweme_id=999", "status": 200, "len": 40, "resp": "{\"status_code\":0}"}
        ]"#;
        assert_eq!(digg_netlog_state(raw, 5, "123"), DiggNetState::Pending);
    }

    #[test]
    fn digg_netlog_detects_orcas_empty_http_200() {
        let raw = r#"[
            {"seq": 6, "url": "https://www.tiktok.com/api/commit/item/digg/?aweme_id=123&type=1", "status": 200, "len": 0, "orcas": "1", "resp": null}
        ]"#;
        assert_eq!(
            digg_netlog_state(raw, 5, "123"),
            DiggNetState::Done(Err("/api/commit/item/digg/: empty response (HTTP 200)".into()))
        );
    }

    #[test]
    fn digg_netlog_surfaces_status_code_errors_and_success() {
        let ok = r#"[{"seq": 7, "url": "https://www.tiktok.com/api/commit/item/digg/?aweme_id=123", "status": 200, "len": 25, "resp": "{\"status_code\":0,\"is_digg\":0}"}]"#;
        assert_eq!(digg_netlog_state(ok, 5, "123"), DiggNetState::Done(Ok(())));

        let err = r#"[{"seq": 8, "url": "https://www.tiktok.com/api/commit/item/digg/?aweme_id=123", "status": 200, "len": 60, "resp": "{\"status_code\":10000,\"status_msg\":\"Rate limited\"}"}]"#;
        assert_eq!(
            digg_netlog_state(err, 5, "123"),
            DiggNetState::Done(Err("Rate limited".into()))
        );
    }
}
