//! Comment sheet for a post.

use std::rc::Rc;

use crate::ctx::Ctx;
use crate::model::Item;

/// Open the comment sheet for `item`. `on_count` is called with the live
/// total whenever it becomes known or changes (e.g. after posting).
pub fn open(ctx: &Rc<Ctx>, item: &Item, on_count: impl Fn(i64) + 'static) {
    let _ = (item, on_count);
    ctx.toast("Comments are not implemented yet");
}
