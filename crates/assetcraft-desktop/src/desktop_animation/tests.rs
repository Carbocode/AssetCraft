use super::*;

#[test]
fn working_set_is_independent_of_duration() {
    let timeline = |n, size| {
        let mut b = Builder::new(size, 1);
        for _ in 0..n {
            b.push_ms(25).unwrap()
        }
        b.finish(5).unwrap().unwrap()
    };
    let short = timeline(10, (800, 600));
    let long = timeline(10_000, (800, 600));
    assert_eq!(short.capacity, long.capacity);
    assert_eq!(long.capacity, 3);
    assert_eq!(timeline(10, (2300, 2300)).capacity, 1);
    assert_eq!(long.duration_ns, 250_000_000_000);
    let mut b = Builder::new((1, 1), 1);
    b.duration = i64::MAX;
    assert!(b.push_ns(1).is_err());
}
#[test]
fn long_lottie_is_random_access() {
    let cancel = Cancel::new();
    let bytes=br##"{"w":1000,"h":500,"fr":100,"ip":0,"op":2000,"layers":[{"ty":1,"ip":1,"op":2000,"sw":1000,"sh":500,"sc":"#ff0000"}]}"##;
    let clip = Animation::prepare(bytes, Format::Lottie, 1000, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(clip.timeline.timestamps_ns.len(), 1000);
    assert_eq!(clip.timeline.stored_size, (768, 384));
    let mut stream = clip.stream().unwrap();
    assert_eq!(stream.read(999, &cancel).unwrap().data()[3], 255);
    assert_eq!(stream.read(0, &cancel).unwrap().data()[3], 0);
    cancel.cancel();
    assert!(matches!(
        stream.read(1, &cancel),
        Err(ThumbError::Cancelled)
    ));
}

pub(super) fn gif(count: usize) -> Vec<u8> {
    let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    for _ in 0..count {
        gif.extend_from_slice(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0")
    }
    gif.push(0x3b);
    gif
}
#[test]
fn gif_scans_without_lzw_expansion_and_bounds_count() {
    let cancel = Cancel::new();
    let mut bytes = gif(2);
    let n = bytes.len();
    bytes[n - 4] = 0xff;
    assert!(scan::gif(&bytes, &cancel).unwrap().is_some());
    // Trailing 0x3b trailer is optional after at least one complete frame.
    assert!(scan::gif(&bytes[..n - 1], &cancel).unwrap().is_some());
    assert!(scan::gif(&bytes[..n - 2], &cancel).is_err());
    assert!(scan::gif(&gif(100_001), &cancel).is_err());
}

#[test]
fn push_ns_enforces_100_000_frame_cap() {
    let mut b = Builder::new((1, 1), 1);
    for _ in 0..100_000 {
        b.push_ns(20_000_000).unwrap();
    }
    assert!(b.push_ns(20_000_000).is_err());
}
#[test]
fn gif_aggregate_above_budget_decodes_through_last_frame() {
    let mut bytes = gif(130);
    bytes[6..10].copy_from_slice(&[0, 2, 0, 2]);
    let cancel = Cancel::new();
    let clip = Animation::prepare(&bytes, Format::Gif, 768, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(
        clip.stream()
            .unwrap()
            .read(129, &cancel)
            .unwrap()
            .dimensions(),
        (512, 512)
    );
}
