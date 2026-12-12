use super::*;
pub(crate) fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], ThumbError> {
    input.split_off(..n).ok_or_else(invalid)
}
pub(crate) fn invalid() -> ThumbError {
    failed("Invalid or incomplete animation")
}
pub(crate) fn be(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn u24(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], 0])
}
fn chunk<'a>(input: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8]), ThumbError> {
    let h = take(input, 8)?;
    let n = le_size(&h[4..]);
    let body = take(input, n)?;
    take(input, n & 1)?;
    Ok((&h[..4], body))
}
fn check_frame(mut frame: &[u8], size: (u32, u32)) -> Result<u32, ThumbError> {
    if !frame.len().is_multiple_of(2) {
        return Err(invalid());
    }
    let h = take(&mut frame, 16)?;
    let (w, hgt) = (u24(&h[6..]) + 1, u24(&h[9..]) + 1);
    if u24(h) * 2 + w > size.0 || u24(&h[3..]) * 2 + hgt > size.1 {
        return Err(invalid());
    }
    // image-webp 0.2.4 trusts the VP8 dimensions after ALPH when indexing the canvas.
    let (id, _) = chunk(&mut frame)?;
    if id == b"ALPH" {
        let (kind, p) = chunk(&mut frame)?;
        if kind != b"VP8 "
            || p.len() < 10
            || p[0] & 1 != 0
            || p[3..6] != [0x9d, 1, 0x2a]
            || u32::from(le(&p[6..]) & 0x3fff) != w
            || u32::from(le(&p[8..]) & 0x3fff) != hgt
        {
            return Err(invalid());
        }
    } else if id != b"VP8 " && id != b"VP8L" {
        return Err(invalid());
    }
    Ok(u24(&h[12..]))
}
pub(super) fn webp(bytes: &[u8], cancel: &Cancel) -> Result<Option<AnimationTimeline>, ThumbError> {
    if bytes.get(12..16) != Some(b"VP8X") || bytes.get(20).is_none_or(|v| v & 2 == 0) {
        return Ok(None);
    }
    let (w, h, o) = craft::image_codecs::webp_probe::header(bytes).map_err(failed)?;
    let mut input = bytes;
    let riff = take(&mut input, 12)?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WEBP" || le_size(&riff[4..8]) != bytes.len() - 8 {
        return Err(invalid());
    }
    let mut t = Builder::new((w, h), o);
    while !input.is_empty() {
        check(cancel)?;
        let (id, b) = chunk(&mut input)?;
        match id {
            b"ANIM" if b.len() == 6 => t.loops = u32::from(le(&b[4..])),
            b"ANMF" => {
                let delay = check_frame(b, (w, h))?;
                t.push_ms(delay)?
            }
            _ => {}
        }
    }
    // Decoder canvas, subframe, alpha/scratch, output and presentation.
    t.finish(5)
}
fn le_size(b: &[u8]) -> usize {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize
}
fn table(input: &mut &[u8], flags: u8) -> Result<(), ThumbError> {
    if flags & 128 != 0 {
        take(input, 6usize << (flags & 7))?;
    }
    Ok(())
}
pub(super) fn gif(bytes: &[u8], cancel: &Cancel) -> Result<Option<AnimationTimeline>, ThumbError> {
    let mut input = bytes;
    let h = take(&mut input, 13)?;
    if !matches!(&h[..6], b"GIF87a" | b"GIF89a") {
        return Err(invalid());
    }
    let size = (u32::from(le(&h[6..])), u32::from(le(&h[8..])));
    let mut t = Builder::new(size, 1);
    t.loops = 1;
    table(&mut input, h[10])?;
    let mut delay = 0;
    loop {
        check(cancel)?;
        if input.is_empty() && !t.starts.is_empty() {
            break;
        }
        match take(&mut input, 1)?[0] {
            0x3b => break,
            0x21 => {
                let kind = take(&mut input, 1)?[0];
                if kind == 0xf9 {
                    let g = take(&mut input, 6)?;
                    if g[0] != 4 || g[5] != 0 {
                        return Err(invalid());
                    }
                    delay = u32::from(le(&g[2..])) * 10;
                    continue;
                }
                if kind == 0xff
                    && (input.starts_with(b"\x0bNETSCAPE2.0\x03\x01")
                        || input.starts_with(b"\x0bANIMEXTS1.0\x03\x01"))
                {
                    let extension = take(&mut input, 16)?;
                    let n = u32::from(le(&extension[14..]));
                    t.loops = if n == 0 { 0 } else { n + 1 };
                }
            }
            0x2c => {
                let d = take(&mut input, 9)?;
                let w = u32::from(le(&d[4..]));
                let h = u32::from(le(&d[6..]));
                if w == 0
                    || h == 0
                    || u32::from(le(d)) + w > size.0
                    || u32::from(le(&d[2..])) + h > size.1
                {
                    return Err(invalid());
                }
                if t.starts.is_empty() {
                    let canvas = u64::from(size.0) * u64::from(size.1) * 4;
                    craft::image_codecs::Limits::check_plausible(
                        (u64::from(w) * u64::from(h) * 4).max(canvas.saturating_sub(1 << 28)),
                        bytes.len(),
                        1 << 14,
                    )
                    .map_err(failed)?;
                }
                table(&mut input, d[8])?;
                take(&mut input, 1)?;
                t.push_ms(std::mem::take(&mut delay))?;
            }
            _ => return Err(invalid()),
        }
        loop {
            let n = take(&mut input, 1)?[0];
            if n == 0 {
                break;
            }
            take(&mut input, usize::from(n))?;
            check(cancel)?;
        }
    }
    // Disposal canvas, subframe, composited output and presentation.
    t.finish(4)
}

#[test]
fn webp_alpha_requires_matching_keyframe_and_even_size() {
    let mut frame = vec![0; 16];
    frame.extend_from_slice(b"ALPH\x02\0\0\0\0\0VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x01\0\x01\0");
    assert!(check_frame(&frame, (1, 1)).is_ok());
    for i in [34, 37, 40, 42] {
        let mut bad = frame.clone();
        bad[i] ^= 1;
        assert!(check_frame(&bad, (1, 1)).is_err());
    }
    frame.push(0);
    assert!(check_frame(&frame, (1, 1)).is_err());
}
