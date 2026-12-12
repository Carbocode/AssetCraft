use assetcraft_hwvideo::{DecoderBackend, HybridVideoDecoder, probe_capabilities};
use craft::media::{CodecId, CodecParams};
use craft::video::av1::{Encoder as Av1Encoder, EncoderConfig as Av1Config, Frame as Av1Frame};
use craft::video::h264::{
    Encoder as H264Encoder, EncoderConfig as H264Config, YuvFrame as H264YuvFrame,
};
use craft::video::vp9::{EncoderConfig, Vp9Encoder};

fn encode_test_vp9_packets(width: u32, height: u32, count: usize) -> Vec<Vec<u8>> {
    let mut enc = Vp9Encoder::new(EncoderConfig {
        width,
        height,
        quality: 85,
        keyframe_interval: 10,
        ..Default::default()
    });
    let y_len = (width * height) as usize;
    let uv_len = ((width / 2) * (height / 2)) as usize;
    (0..count)
        .map(|idx| {
            let luma = 40u8.saturating_add((idx as u8).saturating_mul(30));
            let y = vec![luma; y_len];
            let u = vec![128u8; uv_len];
            let v = vec![128u8; uv_len];
            enc.encode_yuv420(&y, &u, &v)
        })
        .collect()
}

#[test]
fn hybrid_vp9_decodes_frames_with_auto_backend_and_software_fallback() {
    let caps = probe_capabilities();
    eprintln!("Detected hardware video capabilities: {caps:?}");

    let (width, height) = (128, 128);
    let packets = encode_test_vp9_packets(width, height, 4);
    let params = CodecParams::new(CodecId::Vp9).with_size(width, height);

    // 1. Auto path (hardware if available and supported, otherwise software).
    let mut auto = HybridVideoDecoder::open(&params, 1).expect("auto decoder should open");
    eprintln!("Auto VP9 backend: {}", auto.backend_label());
    let mut auto_frames = Vec::new();
    for (idx, pkt) in packets.iter().enumerate() {
        let pts = (idx as i64) * 33_333_333;
        auto_frames.extend(auto.decode(pkt, pts).expect("auto decode should succeed"));
    }
    auto_frames.extend(auto.flush().expect("auto flush should succeed"));
    assert_eq!(auto_frames.len(), packets.len());
    for (idx, frame) in auto_frames.iter().enumerate() {
        assert_eq!((frame.width(), frame.height()), (width, height));
        assert_eq!(frame.pts, Some((idx as i64) * 33_333_333));
    }

    // 2. Explicit software fallback path.
    let mut sw =
        HybridVideoDecoder::open_software(&params, 1).expect("software decoder should open");
    assert_eq!(sw.backend(), DecoderBackend::Software);
    let mut sw_frames = Vec::new();
    for (idx, pkt) in packets.iter().enumerate() {
        let pts = (idx as i64) * 33_333_333;
        sw_frames.extend(sw.decode(pkt, pts).expect("software decode should succeed"));
    }
    sw_frames.extend(sw.flush().expect("software flush should succeed"));
    assert_eq!(sw_frames.len(), packets.len());
    for (idx, frame) in sw_frames.iter().enumerate() {
        assert_eq!((frame.width(), frame.height()), (width, height));
        assert_eq!(frame.pts, Some((idx as i64) * 33_333_333));
        // Verify hardware and software paths produce matching pixel values.
        let hw_y = auto_frames[idx].planes()[0]
            .row_u8(height / 2)
            .expect("hw luma row");
        let sw_y = frame.planes()[0].row_u8(height / 2).expect("sw luma row");
        assert_eq!(hw_y.len(), sw_y.len());
        let max_diff = hw_y
            .iter()
            .zip(sw_y.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "frame {idx} luma mismatch between {} and CPU: max_diff={max_diff}",
            auto.backend_label()
        );
    }
}

#[test]
fn hybrid_h264_decodes_frames_with_auto_backend_and_software_fallback() {
    let (width, height) = (128u32, 128u32);
    let mut enc = H264Encoder::new(H264Config::new(width, height, 30, 1))
        .expect("H.264 encoder should initialize");
    let (sps, pps) = enc.sps_pps();
    let mut extradata = Vec::new();
    extradata.extend_from_slice(&[0, 0, 0, 1]);
    extradata.extend_from_slice(&sps);
    extradata.extend_from_slice(&[0, 0, 0, 1]);
    extradata.extend_from_slice(&pps);
    let params = CodecParams::new(CodecId::H264)
        .with_size(width, height)
        .with_extradata(extradata);

    let y_len = (width * height) as usize;
    let uv_len = ((width / 2) * (height / 2)) as usize;
    let mut packets = Vec::new();
    for idx in 0..4 {
        let luma = 48u8.saturating_add((idx as u8).saturating_mul(28));
        let y = vec![luma; y_len];
        let u = vec![128u8; uv_len];
        let v = vec![128u8; uv_len];
        let frame = H264YuvFrame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: width as usize,
            uv_stride: (width / 2) as usize,
        };
        let pts = (idx as i64) * 33_333_333;
        packets.extend(
            enc.encode(&frame, pts)
                .expect("H.264 encode should succeed"),
        );
    }
    packets.extend(enc.flush());
    assert!(!packets.is_empty());

    let mut auto = HybridVideoDecoder::open(&params, 1).expect("auto H.264 decoder should open");
    eprintln!("Auto H.264 backend: {}", auto.backend_label());
    let mut auto_frames = Vec::new();
    for pkt in &packets {
        auto_frames.extend(
            auto.decode(&pkt.data, pkt.pts)
                .expect("auto H.264 decode should succeed"),
        );
    }
    auto_frames.extend(auto.flush().expect("auto H.264 flush should succeed"));

    let mut sw =
        HybridVideoDecoder::open_software(&params, 1).expect("software H.264 decoder should open");
    assert_eq!(sw.backend(), DecoderBackend::Software);
    let mut sw_frames = Vec::new();
    for pkt in &packets {
        sw_frames.extend(
            sw.decode(&pkt.data, pkt.pts)
                .expect("software H.264 decode should succeed"),
        );
    }
    sw_frames.extend(sw.flush().expect("software H.264 flush should succeed"));

    assert_eq!(auto_frames.len(), sw_frames.len());
    assert_eq!(auto_frames.len(), 4);
    for (idx, (hw_f, sw_f)) in auto_frames.iter().zip(sw_frames.iter()).enumerate() {
        assert_eq!((hw_f.width(), hw_f.height()), (width, height));
        assert_eq!(hw_f.pts, sw_f.pts);
        let hw_y: Vec<u16> = hw_f.planes()[0]
            .row_u8(height / 2)
            .map(|r| r.iter().copied().map(u16::from).collect())
            .or_else(|| hw_f.planes()[0].row_u16(height / 2).map(|r| r.to_vec()))
            .expect("hw luma row");
        let sw_y: Vec<u16> = sw_f.planes()[0]
            .row_u8(height / 2)
            .map(|r| r.iter().copied().map(u16::from).collect())
            .or_else(|| sw_f.planes()[0].row_u16(height / 2).map(|r| r.to_vec()))
            .expect("sw luma row");
        let max_diff = hw_y
            .iter()
            .zip(sw_y.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "H.264 frame {idx} luma mismatch between {} and CPU: max_diff={max_diff}",
            auto.backend_label()
        );
    }
}

#[test]
fn hybrid_av1_decodes_frames_with_auto_backend_and_software_fallback() {
    let (width, height) = (128u32, 128u32);
    let mut enc =
        Av1Encoder::new(Av1Config::new(width, height, 30, 1)).expect("AV1 encoder should init");
    let params = CodecParams::new(CodecId::Av1).with_size(width, height);

    let y_len = (width * height) as usize;
    let uv_len = ((width / 2) * (height / 2)) as usize;
    let mut packets = Vec::new();
    for idx in 0..3 {
        let luma = 50u16.saturating_add((idx as u16).saturating_mul(32));
        let y = vec![luma; y_len];
        let u = vec![128u16; uv_len];
        let v = vec![128u16; uv_len];
        let frame = Av1Frame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: width as usize,
            uv_stride: (width / 2) as usize,
        };
        let pkt = enc.encode(&frame).expect("AV1 encode should succeed");
        packets.push((pkt.data, (idx as i64) * 33_333_333));
    }

    let mut auto = HybridVideoDecoder::open(&params, 1).expect("auto AV1 decoder should open");
    eprintln!("Auto AV1 backend: {}", auto.backend_label());
    let mut auto_frames = Vec::new();
    for (data, pts) in &packets {
        auto_frames.extend(
            auto.decode(data, *pts)
                .expect("auto AV1 decode should succeed"),
        );
    }
    auto_frames.extend(auto.flush().expect("auto AV1 flush should succeed"));

    let mut sw =
        HybridVideoDecoder::open_software(&params, 1).expect("software AV1 decoder should open");
    assert_eq!(sw.backend(), DecoderBackend::Software);
    let mut sw_frames = Vec::new();
    for (data, pts) in &packets {
        sw_frames.extend(
            sw.decode(data, *pts)
                .expect("software AV1 decode should succeed"),
        );
    }
    sw_frames.extend(sw.flush().expect("software AV1 flush should succeed"));

    assert_eq!(auto_frames.len(), sw_frames.len());
    assert_eq!(auto_frames.len(), 3);
    for (idx, (hw_f, sw_f)) in auto_frames.iter().zip(sw_frames.iter()).enumerate() {
        assert_eq!((hw_f.width(), hw_f.height()), (width, height));
        assert_eq!(hw_f.pts, sw_f.pts);
        let hw_y: Vec<u16> = hw_f.planes()[0]
            .row_u8(height / 2)
            .map(|r| r.iter().copied().map(u16::from).collect())
            .or_else(|| hw_f.planes()[0].row_u16(height / 2).map(|r| r.to_vec()))
            .expect("hw luma row");
        let sw_y: Vec<u16> = sw_f.planes()[0]
            .row_u8(height / 2)
            .map(|r| r.iter().copied().map(u16::from).collect())
            .or_else(|| sw_f.planes()[0].row_u16(height / 2).map(|r| r.to_vec()))
            .expect("sw luma row");
        let max_diff = hw_y
            .iter()
            .zip(sw_y.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "AV1 frame {idx} luma mismatch between {} and CPU: max_diff={max_diff}",
            auto.backend_label()
        );
    }
}

#[test]
fn queued_vp9_pictures_retain_pixels_and_packet_timestamps_after_decoder_drop() {
    let params = CodecParams::new(CodecId::Vp9).with_size(128, 128);
    let mut decoder = HybridVideoDecoder::open(&params, 1).unwrap();
    let packets = encode_test_vp9_packets(128, 128, 6);
    let mut pictures = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        pictures.extend(
            decoder
                .decode_playback(packet, index as i64 * 17_000_003)
                .unwrap(),
        );
    }
    pictures.extend(decoder.flush_playback().unwrap());
    drop(decoder);
    assert_eq!(pictures.len(), packets.len());
    for (index, picture) in pictures.into_iter().enumerate() {
        let pts = Some(index as i64 * 17_000_003);
        assert_eq!(picture.pts(), pts);
        let frame = picture.into_planar().unwrap();
        assert_eq!(frame.pts, pts);
        let luma = frame.planes()[0].row_u8(64).unwrap()[64];
        assert!(luma.abs_diff(40 + index as u8 * 30) <= 3);
    }
}
