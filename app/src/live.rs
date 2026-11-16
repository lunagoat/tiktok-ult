//! LIVE streams.

use std::rc::Rc;

use crate::ctx::Ctx;

/// Push the LIVE feed page.
pub fn open(ctx: &Rc<Ctx>) {
    ctx.toast("LIVE is not implemented yet");
}

/// Push a LIVE room page for the given room id.
pub fn open_room(ctx: &Rc<Ctx>, room_id: &str) {
    let _ = room_id;
    ctx.toast("LIVE is not implemented yet");
}
