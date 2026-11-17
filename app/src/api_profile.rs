//! Profile API calls: user detail and post lists (videos, liked, favourites).

use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::model::{Author, Item, UserStats};

/// Fetch creator profile header info from page hydration JSON.
pub async fn profile_header(bridge: &Bridge, unique_id: &str) -> Result<(Author, UserStats), String> {
    let clean = unique_id.trim_start_matches('@');
    if clean.is_empty() {
        return Err("invalid username".into());
    }
    let path = format!("/@{clean}");
    let v = bridge.page_data(&path).await?;
    let ud = v
        .get("webapp.user-detail")
        .ok_or_else(|| format!("{path}: missing user-detail"))?;
    crate::api::check(ud)?;

    let user_info = ud
        .get("userInfo")
        .filter(|x| x.is_object())
        .ok_or_else(|| "User not found".to_string())?;

    let user_val = user_info
        .get("user")
        .filter(|x| x.is_object())
        .ok_or_else(|| "User not found".to_string())?;

    let author = Author::from_json(user_val);

    let null = Value::Null;
    let st = user_info
        .get("statsV2")
        .filter(|x| x.is_object())
        .or_else(|| user_info.get("stats"))
        .unwrap_or(&null);
    let stats = UserStats::from_json(st);

    Ok((author, stats))
}

/// Fetch the logged-in user's Author info from /foryou page context.
pub async fn own_user(bridge: &Bridge) -> Result<Author, String> {
    let v = bridge.page_data("/foryou").await?;
    let ac = v
        .get("webapp.app-context")
        .ok_or_else(|| "missing app-context".to_string())?;
    let user = ac
        .get("user")
        .filter(|x| x.is_object())
        .ok_or_else(|| "not logged in".to_string())?;
    Ok(Author::from_json(user))
}

/// One page of a user's posted videos. Returns (items, next_cursor, has_more).
pub async fn user_videos(
    bridge: &Bridge,
    sec_uid: &str,
    cursor: &str,
) -> Result<(Vec<Item>, String, bool), String> {
    if sec_uid.is_empty() {
        return Err("missing secUid".into());
    }
    let cursor_val: Value = match cursor.parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(cursor),
    };
    let v = bridge
        .get(
            "/api/post/item_list/",
            json!({
                "secUid": sec_uid,
                "count": 35,
                "cursor": cursor_val,
                "coverFormat": 2,
                "post_item_list_request_type": 0,
                "needPinnedItemIds": true,
            }),
        )
        .await?;
    crate::api::check(&v)?;
    let items = Item::list_from(&v, "itemList");
    let next = crate::model::s(&v, "cursor");
    let has_more = crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more");
    Ok((items, next, has_more))
}

/// One page of a user's liked videos. Returns (items, next_cursor, has_more).
pub async fn user_liked(
    bridge: &Bridge,
    sec_uid: &str,
    cursor: &str,
) -> Result<(Vec<Item>, String, bool), String> {
    if sec_uid.is_empty() {
        return Err("missing secUid".into());
    }
    let cursor_val: Value = match cursor.parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(cursor),
    };
    let v = bridge
        .get(
            "/api/favorite/item_list/",
            json!({
                "secUid": sec_uid,
                "count": 30,
                "cursor": cursor_val,
                "coverFormat": 2,
            }),
        )
        .await?;
    crate::api::check(&v)?;
    let items = Item::list_from(&v, "itemList");
    let next = crate::model::s(&v, "cursor");
    let has_more = crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more");
    Ok((items, next, has_more))
}

/// One page of the user's favourite videos (own profile only). Returns (items, next_cursor, has_more).
pub async fn user_favourites(
    bridge: &Bridge,
    sec_uid: &str,
    cursor: &str,
) -> Result<(Vec<Item>, String, bool), String> {
    if sec_uid.is_empty() {
        return Err("missing secUid".into());
    }
    let cursor_val: Value = match cursor.parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(cursor),
    };
    let v = bridge
        .get(
            "/api/user/collect/item_list/",
            json!({
                "secUid": sec_uid,
                "count": 30,
                "cursor": cursor_val,
                "coverFormat": 2,
            }),
        )
        .await?;
    crate::api::check(&v)?;
    let items = Item::list_from(&v, "itemList");
    let next = crate::model::s(&v, "cursor");
    let has_more = crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more");
    Ok((items, next, has_more))
}

/// The site's own collection list uses publicOnly=false for the signed-in user.
pub async fn collections(bridge: &Bridge) -> Result<Vec<crate::model::Collection>, String> {
    let user = own_user(bridge).await?;
    if user.sec_uid.is_empty() { return Err("Missing signed-in user ID".into()); }
    let mut cursor = String::from("0");
    let mut result: Vec<crate::model::Collection> = Vec::new();
    loop {
        let v = bridge.get("/api/user/collection_list/", json!({
            "secUid": user.sec_uid, "count": 30, "cursor": cursor,
            "publicOnly": false, "appId": 1988,
        })).await?;
        crate::api::check(&v)?;
        let list = v.get("collectionList").and_then(Value::as_array)
            .ok_or_else(|| "TikTok returned no collection list".to_string())?;
        for value in list {
            let collection = crate::model::Collection::from_json(value);
            if !collection.id.is_empty() && !result.iter().any(|c| c.id == collection.id) {
                result.push(collection);
            }
        }
        let next = crate::model::s(&v, "cursor");
        if !(crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more")) { break; }
        if next.is_empty() || next == cursor || list.is_empty() {
            return Err("TikTok returned an incomplete collection list; try again".into());
        }
        cursor = next;
    }
    Ok(result)
}

pub async fn collection_items(
    bridge: &Bridge, id: &str, cursor: &str,
) -> Result<(Vec<Item>, String, bool), String> {
    if id.is_empty() { return Err("Missing collection ID".into()); }
    let v = bridge.get("/api/collection/item_list/", json!({
        "collectionId": id, "count": 30, "cursor": cursor, "coverFormat": 2, "sourceType": 113,
    })).await?;
    crate::api::check(&v)?;
    if !v.get("itemList").is_some_and(Value::is_array) {
        return Err("TikTok returned no collection videos".into());
    }
    let mut items = Item::list_from(&v, "itemList");
    for item in &mut items {
        item.collection_id = id.to_string();
        item.saved = true;
    }
    Ok((
        items,
        crate::model::s(&v, "cursor"),
        crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more"),
    ))
}

/// TikTok web chunk 72184 uses this endpoint and the shared cursor list helper.
pub async fn user_reposts(
    bridge: &Bridge, sec_uid: &str, cursor: &str,
) -> Result<(Vec<Item>, String, bool), String> {
    if sec_uid.is_empty() { return Err("Missing secUid".into()); }
    let v = bridge.get("/api/repost/item_list/", json!({
        "secUid": sec_uid, "count": 30, "cursor": cursor, "coverFormat": 2,
    })).await?;
    crate::api::check(&v)?;
    if !v.get("itemList").is_some_and(Value::is_array) {
        return Err("Reposts are unavailable or private".into());
    }
    Ok((
        Item::list_from(&v, "itemList"),
        crate::model::s(&v, "cursor"),
        crate::model::b(&v, "hasMore") || crate::model::b(&v, "has_more"),
    ))
}
