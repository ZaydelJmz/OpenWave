use crate::model::{FrameRange, Track};

fn clamp_range(track: &Track, range: FrameRange) -> FrameRange {
    let frames = track.frames();
    let start = range.0.min(frames);
    let end = range.1.min(frames).max(start);
    (start, end)
}

/// Copy the range, returning deinterleaved channels.
pub fn copy_range(track: &Track, range: FrameRange) -> Vec<Vec<f32>> {
    let (start, end) = clamp_range(track, range);
    track
        .channels
        .iter()
        .map(|ch| ch[start..end].to_vec())
        .collect()
}

/// Delete the range, returning what was removed.
pub fn cut_range(track: &mut Track, range: FrameRange) -> Vec<Vec<f32>> {
    let removed = copy_range(track, range);
    delete_range(track, range);
    removed
}

pub fn delete_range(track: &mut Track, range: FrameRange) {
    let (start, end) = clamp_range(track, range);
    if start == end {
        return;
    }
    for ch in &mut track.channels {
        ch.drain(start..end);
    }
}

/// Insert clipboard channels at `at_frame`, replacing nothing. Channel count
/// is adapted: mono clipboard pastes into every channel, extra clipboard
/// channels are folded down by taking the first channels.
pub fn paste_at(track: &mut Track, at_frame: usize, clipboard: &[Vec<f32>]) {
    if clipboard.is_empty() || clipboard.iter().all(|c| c.is_empty()) {
        return;
    }
    let at = at_frame.min(track.frames());
    for (i, ch) in track.channels.iter_mut().enumerate() {
        let src = if clipboard.len() == 1 {
            &clipboard[0]
        } else {
            &clipboard[i.min(clipboard.len() - 1)]
        };
        let tail: Vec<f32> = ch.split_off(at);
        ch.extend_from_slice(src);
        ch.extend_from_slice(&tail);
    }
}

/// Keep only the range, delete everything outside it.
pub fn trim_to_range(track: &mut Track, range: FrameRange) {
    let kept = copy_range(track, range);
    track.channels = kept;
    track.offset_frames = 0;
}

pub fn silence_range(track: &mut Track, range: FrameRange) {
    let (start, end) = clamp_range(track, range);
    for ch in &mut track.channels {
        for s in &mut ch[start..end] {
            *s = 0.0;
        }
    }
}

/// Split the track at a frame. The original keeps the left part, the
/// returned track holds the right part with a matching timeline offset.
pub fn split_at(track: &mut Track, at_frame: usize, new_id: u64) -> Track {
    let at = at_frame.min(track.frames());
    let mut right_channels = Vec::with_capacity(track.channels.len());
    for ch in &mut track.channels {
        right_channels.push(ch.split_off(at));
    }
    let mut right = Track::new(
        new_id,
        format!("{} (split)", track.name),
        right_channels,
        track.sample_rate,
    );
    right.gain_db = track.gain_db;
    right.pan = track.pan;
    right.offset_frames = track.offset_frames + at;
    right
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track::new(1, "t", vec![(0..10).map(|i| i as f32).collect()], 44_100)
    }

    #[test]
    fn cut_copy_paste_delete() {
        let mut t = track();
        let clip = cut_range(&mut t, (2, 5));
        assert_eq!(clip[0], vec![2.0, 3.0, 4.0]);
        assert_eq!(t.channels[0], vec![0.0, 1.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
        paste_at(&mut t, 2, &clip);
        assert_eq!(t.channels[0], (0..10).map(|i| i as f32).collect::<Vec<_>>());
        delete_range(&mut t, (0, 3));
        assert_eq!(t.channels[0][0], 3.0);
    }

    #[test]
    fn trim_silence_split() {
        let mut t = track();
        silence_range(&mut t, (1, 3));
        assert_eq!(t.channels[0][1], 0.0);
        let mut t = track();
        trim_to_range(&mut t, (3, 6));
        assert_eq!(t.channels[0], vec![3.0, 4.0, 5.0]);
        let mut t = track();
        let right = split_at(&mut t, 4, 2);
        assert_eq!(t.frames(), 4);
        assert_eq!(right.frames(), 6);
        assert_eq!(right.offset_frames, 4);
        assert_eq!(right.channels[0][0], 4.0);
    }
}
