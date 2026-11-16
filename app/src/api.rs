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
    check(&v)?;
    // `is_digg` is 0 once the post is liked. TikTok sometimes answers
    // "success" while silently dropping the like (new or rate-limited
    // accounts); report that instead of showing a like that is not there.
    if on && v.get("is_digg").and_then(Value::as_i64) == Some(1) {
        return Err("TikTok accepted the request but did not apply the like".into());
    }
    Ok(())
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

pub async fn follow(b: &Bridge, user: &Author, on: bool) -> Result<(), String> {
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
