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

pub async fn like(b: &Bridge, item_id: &str, on: bool) -> Result<(), String> {
    let v = b
        .post(
            "/api/commit/item/digg/",
            json!({"aweme_id": item_id, "type": if on { 1 } else { 0 }, "from_page": "video"}),
            Value::Null,
        )
        .await?;
    // The response's `is_digg` flag does not reliably say whether the like
    // was applied, so it is not used.
    check(&v)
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
    /// The hidden "follow" tab handles one action at a time.
    static UI_BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Locates TikTok's own follow button on a profile page.
const FOLLOW_BUTTON: &str = r#"(() => {
  const b = [...document.querySelectorAll('[data-e2e="follow-button"]')].find((e) => e.getBoundingClientRect().width > 30);
  if (!b) return JSON.stringify({ path: location.pathname });
  const r = b.getBoundingClientRect();
  return JSON.stringify({ path: location.pathname, text: (b.innerText || '').trim(), x: r.left + r.width / 2, y: r.top + r.height / 2 });
})()"#;

async fn pause(ms: u64) {
    gtk::glib::timeout_future(std::time::Duration::from_millis(ms)).await;
}

/// Follow/unfollow by pressing TikTok's own button on the profile page in a
/// hidden tab, with real input. TikTok answers "success" to a follow sent as
/// a bare API request but does not apply it; its own button is honoured.
async fn follow_on_page(b: &Bridge, unique_id: &str, on: bool) -> Result<(), String> {
    let tab = "follow";
    b.aux(json!({"op": "open", "tab": tab, "url": format!("https://www.tiktok.com/@{unique_id}")})).await?;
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
        while UI_BUSY.with(|x| x.get()) {
            pause(150).await;
        }
        UI_BUSY.with(|x| x.set(true));
        let r = follow_on_page(b, &user.unique_id, on).await;
        // Park the tab so the profile page does not keep running.
        let _ = b.aux(json!({"op": "open", "tab": "follow", "url": "about:blank"})).await;
        UI_BUSY.with(|x| x.set(false));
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
