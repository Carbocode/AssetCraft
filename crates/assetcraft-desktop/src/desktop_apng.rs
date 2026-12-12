use crate::desktop_animation::{
    AnimationTimeline, Builder, check, limits,
    scan::{be, invalid, take},
};
use crate::desktop_documents::failed;
use craft::{browse::thumbs::ThumbError, host::queue::Cancel};
use image::{AnimationDecoder, codecs::png::PngDecoder};
use std::{io::Cursor, sync::Arc};

pub(crate) fn frames(bytes: Arc<[u8]>) -> Result<image::Frames<'static>, ThumbError> {
    // The PNG decoder skips IDAT when the first fcTL follows the default image.
    Ok(PngDecoder::with_limits(Cursor::new(bytes), limits())
        .map_err(failed)?
        .apng()
        .map_err(failed)?
        .into_frames())
}

pub(crate) fn scan(
    mut bytes: &[u8],
    cancel: &Cancel,
) -> Result<Option<AnimationTimeline>, ThumbError> {
    if take(&mut bytes, 8)? != b"\x89PNG\r\n\x1a\n" {
        return Err(invalid());
    }
    let mut header = None;
    let mut timeline = None;
    let mut count = 0;
    let mut sequence = 0u32;
    let mut idat = false;
    let mut pending = false;
    loop {
        check(cancel)?;
        let h = take(&mut bytes, 8)?;
        let b = take(&mut bytes, be(h) as usize)?;
        take(&mut bytes, 4)?;
        match &h[4..] {
            b"IHDR" if b.len() == 13 && header.is_none() => {
                header = Some(((be(b), be(&b[4..])), b[8]))
            }
            b"acTL" if b.len() == 8 && timeline.is_none() && !idat => {
                let (size, depth) = header.ok_or_else(invalid)?;
                if depth == 16 {
                    return Err(failed("16-bit animated PNG playback is unsupported"));
                }
                count = be(b) as usize;
                let mut t = Builder::new(size, 1);
                t.loops = be(&b[4..]);
                timeline = Some(t);
            }
            b"fcTL" if b.len() == 26 && !pending => {
                let t = timeline.as_mut().ok_or_else(invalid)?;
                let w = be(&b[4..]);
                let height = be(&b[8..]);
                if be(b) != sequence
                    || w == 0
                    || height == 0
                    || be(&b[12..]).checked_add(w).is_none_or(|x| x > t.size.0)
                    || be(&b[16..])
                        .checked_add(height)
                        .is_none_or(|y| y > t.size.1)
                    || (!idat && (w, height) != t.size)
                    || b[24] > 2
                    || b[25] > 1
                {
                    return Err(invalid());
                }
                sequence += 1;
                let num = u64::from(u16::from_be_bytes([b[20], b[21]]));
                let den = u64::from(u16::from_be_bytes([b[22], b[23]]));
                t.push_ns((num * 1_000_000_000 / if den == 0 { 100 } else { den }) as i64)?;
                pending = true;
            }
            b"IDAT" => {
                if timeline.is_none() {
                    return Ok(None);
                }
                idat = true;
                pending = false;
            }
            b"fdAT" if idat && b.len() >= 4 && be(b) == sequence => {
                sequence += 1;
                pending = false;
            }
            b"IEND" if idat && !pending && b.is_empty() => break,
            b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" | b"IEND" => return Err(invalid()),
            _ => {}
        }
    }
    let t = timeline.ok_or_else(invalid)?;
    if t.starts.len() != count {
        return Err(invalid());
    }
    // Keep the existing 32 bytes per pixel allowance for PNG compositing.
    t.finish(8)
}

#[cfg(test)]
pub(crate) fn fixture(count: u32, poster: bool, depth: u8) -> Vec<u8> {
    use std::io::Write;
    fn chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(name);
        out.extend(body);
        let mut crc = flate2::Crc::new();
        crc.update(name);
        crc.update(body);
        out.extend(crc.sum().to_be_bytes());
    }
    fn pixel(red: u8, depth: u8) -> Vec<u8> {
        let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zip.write_all(&[0]).unwrap();
        for v in [red, 0, 0, 255] {
            zip.write_all(&vec![v; usize::from(depth / 8)]).unwrap()
        }
        zip.finish().unwrap()
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(
        &mut out,
        b"IHDR",
        &[0, 0, 0, 1, 0, 0, 0, 1, depth, 6, 0, 0, 0],
    );
    chunk(
        &mut out,
        b"acTL",
        &[count.to_be_bytes(), 2u32.to_be_bytes()].concat(),
    );
    if poster {
        chunk(&mut out, b"IDAT", &pixel(99, depth));
    }
    let mut seq = 0u32;
    for i in 0..count {
        let mut control = seq.to_be_bytes().to_vec();
        control.extend([
            0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0,
        ]);
        chunk(&mut out, b"fcTL", &control);
        seq += 1;
        let data = pixel(i as u8, depth);
        if i == 0 && !poster {
            chunk(&mut out, b"IDAT", &data)
        } else {
            let mut body = seq.to_be_bytes().to_vec();
            body.extend(data);
            chunk(&mut out, b"fdAT", &body);
            seq += 1;
        }
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn both_default_image_layouts_stream_past_500() {
    use crate::desktop_animation::Animation;
    use assetcraft::Format;
    let cancel = Cancel::new();
    for poster in [false, true] {
        let bytes = fixture(502, poster, 8);
        let clip = Animation::prepare(&bytes, Format::Png, 768, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(clip.timeline.timestamps_ns.len(), 502);
        assert_eq!(clip.timeline.loop_count, 2);
        assert_eq!(clip.timeline.timestamps_ns[1], 50_000_000);
        let mut stream = clip.stream().unwrap();
        assert_eq!(stream.read(0, &cancel).unwrap().data()[0], 0);
        assert_eq!(stream.read(501, &cancel).unwrap().data()[0], 245);
        assert!(scan(&bytes[..bytes.len() - 14], &cancel).is_err());
    }
}
