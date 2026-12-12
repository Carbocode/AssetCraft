use assetcraft::Format;
use assetcraft::text_preview::{MAX_BYTES, TextPreview};
use std::{fs, path::Path};

#[test]
fn text_detection_preserves_specialized_formats_and_rejects_binary() {
    for (name, bytes, expected) in [
        (
            "notes.TXT",
            b"true to the original\n".as_slice(),
            Some(Format::Text),
        ),
        ("notes.TXT", b"", Some(Format::Text)),
        ("README", b"A reference note\n", Some(Format::Text)),
        ("data.json", br#"{"title":"Reference"}"#, Some(Format::Text)),
        (
            "asset.json",
            br#"{"layers":[],"fr":12,"ip":0,"op":24,"w":10,"h":10}"#,
            Some(Format::Lottie),
        ),
        (
            "graphic.xml",
            br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
            Some(Format::Svg),
        ),
        ("binary.txt", b"visible\0binary", None),
    ] {
        assert_eq!(Format::detect(Path::new(name), bytes), expected, "{name}");
    }
}

#[test]
fn preview_decodes_unicode_and_stops_at_a_character_boundary() {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("notes.txt");
    let sample = "Città — note 🗒\r\n\tsecond line";
    for (bom, encode) in [
        ([0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
        ([0xfe, 0xff], u16::to_be_bytes as fn(u16) -> [u8; 2]),
    ] {
        let bytes: Vec<_> = bom
            .into_iter()
            .chain(sample.encode_utf16().flat_map(encode))
            .collect();
        fs::write(&path, &bytes).unwrap();
        assert_eq!(Format::detect(&path, &bytes), Some(Format::Text));
        let preview = TextPreview::open(&path).unwrap();
        assert_eq!(preview.text, sample);
        assert!(!preview.truncated);
    }
    let mut bytes = vec![b'a'; MAX_BYTES - 1];
    bytes.extend_from_slice("éclair".as_bytes());
    fs::write(&path, &bytes).unwrap();
    let preview = TextPreview::open(&path).unwrap();
    assert!(preview.truncated);
    assert_eq!(preview.text.as_bytes(), &bytes[..MAX_BYTES - 1]);

    fs::write(&path, b"binary\x01data").unwrap();
    assert_eq!(
        TextPreview::open(&path).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
}
