use super::*;
pub(super) fn timeline(clip: &PreparedLottie) -> Result<Option<AnimationTimeline>, ThumbError> {
    let mut t = Builder::new(clip.size, 1);
    for i in 1..=clip.count {
        let end = (i as i64)
            .checked_mul(clip.duration_ns)
            .ok_or_else(scan::invalid)?
            / clip.count as i64;
        t.push_ns(end - t.duration)?;
    }
    // Up to 16 compositions and 24 nested shape groups can each hold a
    // pixmap, plus the root, clip mask, conversion and presentation buffers.
    t.finish(16 + 24 + 4)
}
