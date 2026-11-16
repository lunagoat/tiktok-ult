//! Comment endpoints, signed by the web bridge.

use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::model::{b, n, s, Comment};

pub struct Page {
    pub comments: Vec<Comment>,
    pub cursor: String,
    pub has_more: bool,
    pub total: Option<i64>,
}

fn page(v: &Value) -> Result<Page, String> {
    crate::api::check(v)?;
    Ok(Page {
        comments: v
            .get("comments")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Comment::from_json).collect())
            .unwrap_or_default(),
        cursor: s(v, "cursor"),
        has_more: b(v, "has_more") || n(v, "has_more") != 0,
        total: v
            .get("total")
            .filter(|x| !x.is_null())
            .map(|_| n(v, "total").max(0)),
    })
}

pub async fn list(bridge: &Bridge, item: &str, cursor: &str) -> Result<Page, String> {
    let v = bridge
        .get(
            "/api/comment/list/",
            json!({
                "aweme_id": item, "count": 20, "cursor": cursor, "current_region": "US",
                "enter_from": "tiktok_web", "is_non_personalized": false, "fromWeb": 1,
            }),
        )
        .await?;
    page(&v)
}

pub async fn replies(
    bridge: &Bridge,
    item: &str,
    parent: &str,
    cursor: &str,
) -> Result<Page, String> {
    let v = bridge
        .get(
            "/api/comment/list/reply/",
            json!({
                "item_id": item, "comment_id": parent, "count": 10, "cursor": cursor,
            }),
        )
        .await?;
    page(&v)
}

pub async fn publish(
    bridge: &Bridge,
    item: &str,
    text: &str,
    parent: Option<&str>,
) -> Result<Comment, String> {
    let mut params =
        json!({"aweme_id": item, "text": text, "text_extra": "[]", "reply_to_reply_id": "0"});
    if let Some(id) = parent {
        params["reply_id"] = json!(id);
    }
    let v = bridge
        .post("/api/comment/publish/", params, Value::Null)
        .await?;
    crate::api::check(&v)?;
    v.get("comment")
        .and_then(Comment::from_json)
        .ok_or_else(|| "TikTok did not return the posted comment".into())
}

pub async fn like(bridge: &Bridge, item: &str, comment: &str, liked: bool) -> Result<(), String> {
    let v = bridge
        .post(
            "/api/comment/digg/",
            json!({
                "aweme_id": item, "cid": comment, "digg_type": if liked { 1 } else { 2 },
            }),
            Value::Null,
        )
        .await?;
    crate::api::check(&v)
}
