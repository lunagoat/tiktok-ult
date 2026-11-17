//! Lenient views over TikTok's web JSON. Everything is extracted by hand from
//! `serde_json::Value` so that a missing/renamed/null field never drops an item.

use serde_json::Value;

pub fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn n(v: &Value, k: &str) -> i64 {
    match v.get(k) {
        Some(Value::Number(x)) => x.as_i64().unwrap_or_else(|| x.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(x)) => x.parse().unwrap_or(0),
        Some(Value::Bool(b)) => *b as i64,
        _ => 0,
    }
}

pub fn b(v: &Value, k: &str) -> bool {
    match v.get(k) {
        Some(Value::Bool(x)) => *x,
        Some(Value::Number(x)) => x.as_i64().unwrap_or_else(|| x.as_f64().unwrap_or(0.0) as i64) != 0,
        Some(Value::String(x)) => matches!(x.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

fn first_url(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Array(a) => a.iter().find_map(|x| x.as_str().map(String::from)).unwrap_or_default(),
        Value::Object(_) => {
            for k in ["urlList", "UrlList", "url_list"] {
                if let Some(u) = v.get(k) {
                    let r = first_url(u);
                    if !r.is_empty() {
                        return r;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Author {
    pub id: String,
    pub unique_id: String,
    pub nickname: String,
    pub sec_uid: String,
    pub avatar: String,
    pub avatar_large: String,
    pub signature: String,
    pub verified: bool,
    pub private: bool,
    /// 0 none, 1 following, 2 mutual (web "relation" field).
    pub relation: i64,
    pub room_id: String,
}

impl Author {
    pub fn from_json(v: &Value) -> Author {
        let avatar = [s(v, "avatarThumb"), s(v, "avatarMedium"), s(v, "avatarLarger")]
            .into_iter()
            .find(|x| !x.is_empty())
            .unwrap_or_else(|| v.get("avatar_thumb").map(first_url).unwrap_or_default());
        let avatar_large = [s(v, "avatarLarger"), s(v, "avatarMedium")]
            .into_iter()
            .find(|x| !x.is_empty())
            .unwrap_or_else(|| avatar.clone());
        Author {
            id: [s(v, "id"), s(v, "uid"), s(v, "userId")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default(),
            unique_id: [s(v, "uniqueId"), s(v, "unique_id")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default(),
            nickname: s(v, "nickname"),
            sec_uid: [s(v, "secUid"), s(v, "sec_uid")].into_iter().find(|x| !x.is_empty()).unwrap_or_default(),
            avatar,
            avatar_large,
            signature: s(v, "signature"),
            verified: b(v, "verified"),
            private: b(v, "privateAccount"),
            relation: n(v, "relation"),
            room_id: [s(v, "roomId"), s(v, "roomID"), s(v, "room_id")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub likes: i64,
    pub comments: i64,
    pub shares: i64,
    pub saves: i64,
    pub plays: i64,
}

#[derive(Clone, Debug, Default)]
pub struct UserStats {
    pub followers: i64,
    pub following: i64,
    pub hearts: i64,
    pub videos: i64,
}

impl UserStats {
    pub fn from_json(v: &Value) -> UserStats {
        UserStats {
            followers: n(v, "followerCount"),
            following: n(v, "followingCount"),
            hearts: n(v, "heartCount").max(n(v, "heart")),
            videos: n(v, "videoCount"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Music {
    pub id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub play_url: String,
}

#[derive(Clone, Debug, Default)]
pub struct Variant {
    pub urls: Vec<String>,
    pub codec: String,
    pub width: i64,
    pub height: i64,
    pub bitrate: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Video {
    pub width: i64,
    pub height: i64,
    /// Seconds.
    pub duration: i64,
    pub cover: String,
    pub play_addr: String,
    pub download_addr: String,
    pub variants: Vec<Variant>,
}

impl Video {
    /// Candidate URLs, best first. `max_height == 0` means no limit.
    /// H.264 is preferred at equal resolution: it decodes everywhere and
    /// seeks/loops fastest.
    pub fn play_urls(&self, max_height: i64) -> Vec<String> {
        let mut vs: Vec<&Variant> = self.variants.iter().filter(|v| !v.urls.is_empty()).collect();
        let res = |v: &Variant| v.width.min(v.height);
        if max_height > 0 && vs.iter().any(|v| res(v) <= max_height) {
            vs.retain(|v| res(v) <= max_height);
        }
        vs.sort_by(|a, b| {
            res(b)
                .cmp(&res(a))
                .then((b.codec == "h264").cmp(&(a.codec == "h264")))
                .then(b.bitrate.cmp(&a.bitrate))
        });
        let mut out: Vec<String> = Vec::new();
        for v in vs {
            for u in &v.urls {
                if !out.contains(u) {
                    out.push(u.clone());
                }
            }
        }
        if !self.play_addr.is_empty() && !out.contains(&self.play_addr) {
            out.push(self.play_addr.clone());
        }
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct Photo {
    pub url: String,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub id: String,
    pub desc: String,
    pub create_time: i64,
    pub author: Author,
    pub stats: Stats,
    pub music: Music,
    pub video: Video,
    /// Non-empty for photo slideshow posts.
    pub photos: Vec<Photo>,
    pub liked: bool,
    pub saved: bool,
    pub reposted: bool,
    /// TikTok web determines own repost state by matching repostList.secUid.
    pub repost_user_sec_uids: Vec<String>,
    /// Collection this video was opened from; used when moving it.
    pub collection_id: String,
    pub is_ad: bool,
    /// Set for LIVE entries surfaced in feeds.
    pub live_room_id: String,
}

impl Item {
    pub fn is_photo(&self) -> bool {
        !self.photos.is_empty()
    }

    pub fn share_url(&self) -> String {
        let kind = if self.is_photo() { "photo" } else { "video" };
        format!("https://www.tiktok.com/@{}/{}/{}", self.author.unique_id, kind, self.id)
    }

    pub fn from_json(v: &Value) -> Option<Item> {
        let id = [s(v, "id"), s(v, "awemeId"), s(v, "aweme_id"), s(v, "itemId")]
            .into_iter()
            .find(|x| !x.is_empty())
            .unwrap_or_default();
        if id.is_empty() {
            return None;
        }
        let null = Value::Null;
        let author = v.get("author").map(Author::from_json).unwrap_or_default();
        let st = v.get("statsV2").filter(|x| x.is_object()).or(v.get("stats")).unwrap_or(&null);
        let stats = Stats {
            likes: n(st, "diggCount"),
            comments: n(st, "commentCount"),
            shares: n(st, "shareCount"),
            saves: n(st, "collectCount"),
            plays: n(st, "playCount"),
        };
        let m = v.get("music").unwrap_or(&null);
        let music = Music {
            id: s(m, "id"),
            title: s(m, "title"),
            author: s(m, "authorName"),
            cover: [s(m, "coverMedium"), s(m, "coverThumb"), s(m, "coverLarge")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default(),
            play_url: s(m, "playUrl"),
        };
        let vv = v.get("video").unwrap_or(&null);
        let mut variants = Vec::new();
        if let Some(arr) = vv.get("bitrateInfo").and_then(Value::as_array) {
            for bi in arr {
                let pa = bi.get("PlayAddr").unwrap_or(&null);
                let urls: Vec<String> = pa
                    .get("UrlList")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|u| u.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                variants.push(Variant {
                    urls,
                    codec: s(bi, "CodecType"),
                    width: n(pa, "Width"),
                    height: n(pa, "Height"),
                    bitrate: n(bi, "Bitrate"),
                });
            }
        }
        let video = Video {
            width: n(vv, "width"),
            height: n(vv, "height"),
            duration: n(vv, "duration"),
            cover: [s(vv, "cover"), s(vv, "originCover"), s(vv, "dynamicCover")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_default(),
            play_addr: s(vv, "playAddr"),
            download_addr: s(vv, "downloadAddr"),
            variants,
        };
        let mut photos = Vec::new();
        if let Some(imgs) = v.get("imagePost").and_then(|p| p.get("images")).and_then(Value::as_array) {
            for im in imgs {
                let url = im.get("imageURL").map(first_url).unwrap_or_default();
                if !url.is_empty() {
                    photos.push(Photo { url, width: n(im, "imageWidth"), height: n(im, "imageHeight") });
                }
            }
        }
        let live_room_id = v
            .get("liveRoomInfo")
            .map(|l| [s(l, "roomID"), s(l, "roomId"), s(l, "id")].into_iter().find(|x| !x.is_empty()).unwrap_or_default())
            .unwrap_or_default();
        Some(Item {
            id,
            desc: s(v, "desc"),
            create_time: n(v, "createTime"),
            author,
            stats,
            music,
            video,
            photos,
            liked: b(v, "digged"),
            saved: b(v, "collected"),
            reposted: b(v, "reposted"),
            repost_user_sec_uids: v.get("repostList").and_then(Value::as_array)
                .map(|users| users.iter().map(|u| s(u, "secUid")).filter(|s| !s.is_empty()).collect())
                .unwrap_or_default(),
            collection_id: s(v, "collectionId"),
            is_ad: b(v, "isAd"),
            live_room_id,
        })
    }

    pub fn list_from(v: &Value, key: &str) -> Vec<Item> {
        v.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Item::from_json).collect())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Comment {
    pub id: String,
    pub text: String,
    pub user: Author,
    pub likes: i64,
    pub liked: bool,
    pub replies: i64,
    pub create_time: i64,
}

impl Comment {
    pub fn from_json(v: &Value) -> Option<Comment> {
        let id = s(v, "cid");
        if id.is_empty() {
            return None;
        }
        Some(Comment {
            id,
            text: s(v, "text"),
            user: v.get("user").map(Author::from_json).unwrap_or_default(),
            likes: n(v, "digg_count"),
            liked: n(v, "user_digged") != 0,
            replies: n(v, "reply_comment_total"),
            create_time: n(v, "create_time"),
        })
    }
}

/// 12345 -> "12.3K", 2_500_000 -> "2.5M".
pub fn compact(nm: i64) -> String {
    let f = nm as f64;
    let fmt = |x: f64, suffix: &str| {
        if x >= 100.0 {
            format!("{:.0}{suffix}", x)
        } else {
            let t = format!("{:.1}", x);
            format!("{}{suffix}", t.trim_end_matches('0').trim_end_matches('.'))
        }
    };
    if nm < 0 {
        "0".into()
    } else if nm < 10_000 {
        nm.to_string()
    } else if nm < 1_000_000 {
        fmt(f / 1e3, "K")
    } else if nm < 1_000_000_000 {
        fmt(f / 1e6, "M")
    } else {
        fmt(f / 1e9, "B")
    }
}

/// "5m", "3h", "2d", "4w", or a date for older posts.
pub fn ago(unix: i64, now: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let d = (now - unix).max(0);
    if d < 60 {
        "now".into()
    } else if d < 3600 {
        format!("{}m", d / 60)
    } else if d < 86_400 {
        format!("{}h", d / 3600)
    } else if d < 7 * 86_400 {
        format!("{}d", d / 86_400)
    } else if d < 365 * 86_400 {
        format!("{}w", d / (7 * 86_400))
    } else {
        format!("{}y", d / (365 * 86_400))
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A saved-video collection (IDs remain strings to preserve 64-bit precision).
#[derive(Clone, Debug, Default)]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub cover: String,
    pub count: i64,
}

impl Collection {
    pub fn from_json(v: &Value) -> Self {
        Self {
            id: s(v, "collectionId"),
            name: s(v, "name"),
            cover: v.get("cover").map(first_url).unwrap_or_default(),
            count: n(v, "total"),
        }
    }
}
