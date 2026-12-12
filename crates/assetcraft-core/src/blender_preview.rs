//! Read the saved thumbnail at the beginning of a Blender project.

use craft::image_codecs::{ChannelLayout, Image};
use std::io::{self, BufRead, BufReader, Read};

const MAX_PREFIX: u64 = 16 << 20;
const MAX_THUMBNAIL_EDGE: u32 = 1024;
const MAGIC: &[u8] = b"BLENDER";

pub(crate) fn has_header(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

pub(crate) fn has_compressed_header(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1f, 0x8b]) || bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
}

/// Extracts an embedded scene image. `None` means the file has no saved thumbnail.
pub fn thumbnail(reader: impl Read) -> io::Result<Option<Image>> {
    let mut reader = BufReader::new(reader.take(MAX_PREFIX));
    if reader.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        read_thumbnail(flate2::bufread::MultiGzDecoder::new(reader))
    } else if reader.fill_buf()?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        read_thumbnail(
            ruzstd::decoding::StreamingDecoder::new_with_max_window_size(reader, 16 << 20)
                .map_err(io::Error::other)?,
        )
    } else {
        read_thumbnail(reader)
    }
}

fn read_thumbnail(reader: impl Read) -> io::Result<Option<Image>> {
    let mut reader = reader.take(MAX_PREFIX);
    let mut header = [0; 12];
    reader.read_exact(&mut header)?;
    if !has_header(&header) {
        return Err(invalid("Invalid Blender file header"));
    }
    let (little_endian, block_size, length_offset, length_size) = match &header[7..] {
        [pointer @ (b'_' | b'-'), endian @ (b'v' | b'V'), a, b, c]
            if [a, b, c].into_iter().all(u8::is_ascii_digit) =>
        {
            (
                *endian == b'v',
                if *pointer == b'_' { 20 } else { 24 },
                4,
                4,
            )
        }
        b"17-01" => {
            let mut tail = [0; 5];
            reader.read_exact(&mut tail)?;
            if !matches!(tail[0], b'v' | b'V') || !tail[1..].iter().all(u8::is_ascii_digit) {
                return Err(invalid("Invalid Blender file header"));
            }
            (tail[0] == b'v', 32, 16, 8)
        }
        _ => return Err(invalid("Unsupported Blender file header")),
    };
    let word = |bytes| {
        if little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let mut block = [0; 32];
    loop {
        reader.read_exact(&mut block[..block_size])?;
        let length = &block[length_offset..length_offset + length_size];
        let size = if let Ok(word_bytes) = length.try_into() {
            u64::from(word(word_bytes))
        } else if little_endian {
            u64::from_le_bytes(length.try_into().expect("eight-byte length"))
        } else {
            u64::from_be_bytes(length.try_into().expect("eight-byte length"))
        };
        match &block[..4] {
            b"REND" if size <= reader.limit() => {
                let skipped = io::copy(&mut (&mut reader).take(size), &mut io::sink())?;
                if skipped != size {
                    return Err(invalid("Truncated Blender render settings"));
                }
            }
            b"TEST" if (8..=reader.limit()).contains(&size) => {
                let mut shape = [0; 8];
                reader.read_exact(&mut shape)?;
                let width = word(shape[..4].try_into().expect("four-byte width"));
                let height = word(shape[4..].try_into().expect("four-byte height"));
                if !(1..=MAX_THUMBNAIL_EDGE).contains(&width)
                    || !(1..=MAX_THUMBNAIL_EDGE).contains(&height)
                    || 8 + u64::from(width) * u64::from(height) * 4 > size
                {
                    return Err(invalid("Invalid Blender thumbnail dimensions"));
                }
                let stride = width as usize * 4;
                let mut pixels = vec![0; stride * height as usize];
                for row in pixels.chunks_exact_mut(stride).rev() {
                    reader.read_exact(row)?;
                }
                return Image::from_u8(width, height, ChannelLayout::Rgba, pixels)
                    .map(Some)
                    .map_err(io::Error::other);
            }
            b"REND" | b"TEST" => return Err(invalid("Invalid Blender preview block size")),
            _ => return Ok(None),
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_scene_pixels_in_both_header_layouts() {
        let pixels = [0, 0, 255, 255, 255, 0, 0, 255];
        let mut legacy = b"BLENDER-v402TEST".to_vec();
        legacy.extend_from_slice(&16_u32.to_le_bytes());
        legacy.extend_from_slice(&[0; 16]);
        let mut modern = b"BLENDER17-01v0501TEST".to_vec();
        modern.extend_from_slice(&[0; 12]);
        modern.extend_from_slice(&16_u64.to_le_bytes());
        modern.extend_from_slice(&[0; 8]);

        for mut file in [legacy, modern] {
            file.extend_from_slice(&1_u32.to_le_bytes());
            file.extend_from_slice(&2_u32.to_le_bytes());
            file.extend_from_slice(&pixels);
            let image = thumbnail(file.as_slice()).unwrap().unwrap();
            assert_eq!(image.dimensions(), (1, 2));
            assert_eq!(image.to_rgba8(), [255, 0, 0, 255, 0, 0, 255, 255]);
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gzip.write_all(&file).unwrap();
            let compressed = gzip.finish().unwrap();
            let saved = thumbnail(compressed.as_slice()).unwrap().unwrap();
            assert_eq!(saved.to_rgba8(), image.to_rgba8());

            file.pop();
            assert!(thumbnail(file.as_slice()).is_err());
        }
    }
}
