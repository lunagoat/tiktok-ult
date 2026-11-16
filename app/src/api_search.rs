//! Search endpoints of TikTok's public web client.
//!
//! The response shapes are the web client's and are parsed leniently: any
//! missing/renamed field degrades to an empty page, never a panic.

use serde_json::{json, Value};

use crate::api::check;
use crate::bridge::Bridge;
use crate::model::{b, n, s, Author, Item};

/// One page of search results. `items` is filled by the video searches,
/// `users` by the user search.
#[derive(Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
    /// Users together with their follower counts.
    pub users: Vec<(Author, i64)>,
    /// Next cursor/offset; empty when TikTok did not send one.
    pub cursor: String,
    /// `log_pb.impr_id`, echoed back on the next page.
    pub search_id: String,
    pub has_more: bool,
}

const WEB_SEARCH_CODE: &str = "{\"tiktok\":{\"client_params_x\":{\"search_engine\":{\"ies_mt_user_live_video_card_use_libra\":1,\"mt_search_general_user_live_card\":1}},\"search_server\":{}}}";

/// "Top" search: posts intermixed with user cards, ads and live rooms.
pub async fn top(bridge: &Bridge, keyword: &str, offset: &str, search_id: &str) -> Result<Page, String> {
    let v = bridge
        .get(
            "/api/search/general/full/",
            json!({
                "keyword": keyword,
                "offset": pos(offset),
                "search_id": search_id,
                "search_source": "normal_search",
                "from_page": "search",
                "web_search_code": WEB_SEARCH_CODE,
            }),
        )
        .await?;
    check(&v)?;
    let mut page = Page {
        cursor: s(&v, "cursor"),
        search_id: impr(&v),
        has_more: more(&v),
        ..Default::default()
    };
    for e in entries(&v, &["data", "item_list", "itemList"]) {
        // Entries are tagged (`type`) wrappers; only the ones carrying a post
        // matter here. A plain post is accepted too, in case the shape varies.
        let found = e
            .get("item")
            .or_else(|| e.get("aweme_info"))
            .and_then(Item::from_json)
            .or_else(|| Item::from_json(e));
        if let Some(item) = found {
            page.items.push(item);
        }
    }
    Ok(page)
}

/// "Videos" search: posts only.
pub async fn videos(bridge: &Bridge, keyword: &str, offset: &str, search_id: &str) -> Result<Page, String> {
    let v = bridge
        .get(
            "/api/search/item/full/",
            json!({
                "keyword": keyword,
                "offset": pos(offset),
                "search_id": search_id,
                "from_page": "search",
            }),
        )
        .await?;
    check(&v)?;
    Ok(Page {
        items: entries(&v, &["item_list", "itemList", "data"]).iter().filter_map(Item::from_json).collect(),
        cursor: s(&v, "cursor"),
        search_id: impr(&v),
        has_more: more(&v),
        ..Default::default()
    })
}

/// "Users" search.
pub async fn users(bridge: &Bridge, keyword: &str, cursor: &str, search_id: &str) -> Result<Page, String> {
    let v = bridge
        .get(
            "/api/search/user/full/",
            json!({
                "keyword": keyword,
                "cursor": pos(cursor),
                "search_id": search_id,
                "from_page": "search",
            }),
        )
        .await?;
    check(&v)?;
    let mut page = Page {
        cursor: s(&v, "cursor"),
        search_id: impr(&v),
        has_more: more(&v),
        ..Default::default()
    };
    for u in entries(&v, &["user_list", "userList", "data"]) {
        let info = u.get("user_info").or_else(|| u.get("userInfo")).unwrap_or(u);
        let author = Author::from_json(info);
        if author.id.is_empty() && author.sec_uid.is_empty() && author.unique_id.is_empty() {
            continue;
        }
        let followers = n(info, "follower_count").max(n(info, "followerCount"));
        page.users.push((author, followers));
    }
    Ok(page)
}

/// Find the first array among `keys`; object-wrapped lists are looked into.
fn entries<'a>(v: &'a Value, keys: &[&str]) -> &'a [Value] {
    for k in keys {
        match v.get(*k) {
            Some(Value::Array(a)) => return a,
            Some(Value::Object(o)) => {
                for k2 in ["item_list", "itemList", "user_list", "userList", "aweme_list", "data"] {
                    if let Some(Value::Array(a)) = o.get(k2) {
                        return a;
                    }
                }
            }
            _ => {}
        }
    }
    &[]
}

/// Offsets/cursors are opaque; TikTok accepts both numbers and strings.
fn pos(v: &str) -> Value {
    let t = v.trim();
    if t.is_empty() {
        return Value::from(0);
    }
    match t.parse::<i64>() {
        Ok(n) => Value::from(n),
        Err(_) => Value::from(t),
    }
}

fn impr(v: &Value) -> String {
    v.get("log_pb")
        .map(|l| s(l, "impr_id"))
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| s(v, "impr_id"))
}

fn more(v: &Value) -> bool {
    b(v, "has_more") || b(v, "hasMore")
}

/// Suggested queries for what has been typed so far.
pub async fn suggest(bridge: &Bridge, keyword: &str) -> Result<Vec<String>, String> {
    let v = bridge
        .get("/api/search/general/preview/", serde_json::json!({"keyword": keyword, "from_page": "search"}))
        .await?;
    crate::api::check(&v)?;
    Ok(v.get("sug_list")
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("content").and_then(serde_json::Value::as_str))
                .filter(|c| !c.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default())
}
