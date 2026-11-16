//! Minimal protobuf wire-format reader (enough to pick fields out of
//! TikTok's LIVE chat messages without a schema compiler).

pub enum Val<'a> {
    Num(u64),
    Bytes(&'a [u8]),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let (mut r, mut shift) = (0u64, 0u32);
    loop {
        let c = *b.get(*i)?;
        *i += 1;
        r |= ((c & 0x7f) as u64) << shift;
        if c < 0x80 {
            return Some(r);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// All top-level fields of a message. Stops quietly at malformed data.
pub fn fields(b: &[u8]) -> Vec<(u32, Val<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(key) = varint(b, &mut i) else { break };
        let field = (key >> 3) as u32;
        match key & 7 {
            0 => match varint(b, &mut i) {
                Some(v) => out.push((field, Val::Num(v))),
                None => break,
            },
            2 => {
                let Some(len) = varint(b, &mut i) else { break };
                let end = i.saturating_add(len as usize);
                if end > b.len() {
                    break;
                }
                out.push((field, Val::Bytes(&b[i..end])));
                i = end;
            }
            1 => i += 8,
            5 => i += 4,
            _ => break,
        }
    }
    out
}

/// First length-delimited field `n`, as bytes.
pub fn bytes(b: &[u8], n: u32) -> Option<&[u8]> {
    fields(b).into_iter().find_map(|(f, v)| match v {
        Val::Bytes(x) if f == n => Some(x),
        _ => None,
    })
}

/// First length-delimited field `n`, as text.
pub fn text(b: &[u8], n: u32) -> String {
    bytes(b, n).map(|x| String::from_utf8_lossy(x).into_owned()).unwrap_or_default()
}

/// First varint field `n`.
pub fn num(b: &[u8], n: u32) -> u64 {
    fields(b)
        .into_iter()
        .find_map(|(f, v)| match v {
            Val::Num(x) if f == n => Some(x),
            _ => None,
        })
        .unwrap_or(0)
}
