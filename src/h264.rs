//! Annex B helpers.

use bytes::{Bytes, BytesMut};

const IDR: u8 = 5;
const SPS: u8 = 7;

/// NAL unit types of an access unit, in order.
fn nal_types(data: &[u8]) -> impl Iterator<Item = u8> + '_ {
    data.windows(4).filter(|w| w[..3] == [0, 0, 1]).map(|w| w[3] & 0x1f)
}

/// The access unit ready to send, and whether it is a keyframe. A keyframe
/// always carries `header` (SPS and PPS): viewers join at any keyframe, and
/// some encoders write them only once.
pub fn prepare(data: Bytes, header: &[u8]) -> (Bytes, bool) {
    let (mut idr, mut sps) = (false, false);
    for t in nal_types(&data) {
        idr |= t == IDR;
        sps |= t == SPS;
    }
    if !idr || sps || header.is_empty() {
        return (data, idr);
    }
    let mut out = BytesMut::with_capacity(header.len() + data.len());
    out.extend_from_slice(header);
    out.extend_from_slice(&data);
    (out.freeze(), true)
}

/// Picture size for a game window: at most `max_height`, same shape, even.
pub fn output_size(width: u32, height: u32, max_height: u32) -> (u32, u32) {
    let h = height.min(max_height);
    let w = (width as u64 * h as u64 / height.max(1) as u64) as u32;
    ((w & !1).max(2), (h & !1).max(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_carry_their_header() {
        let header = [0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68, 9];
        let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1, 2]);
        let (out, key) = prepare(idr, &header);
        assert!(key && out.starts_with(&header) && out.ends_with(&[0x65, 1, 2]));
        assert_eq!(prepare(out.clone(), &header), (out, true));
        let p = Bytes::from_static(&[0, 0, 1, 0x41, 1, 2]);
        assert_eq!(prepare(p.clone(), &header), (p, false));
    }

    #[test]
    fn sizes() {
        assert_eq!(output_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(output_size(1281, 721, 1080), (1280, 720));
        assert_eq!(output_size(1080, 1920, 1080), (606, 1080));
    }
}
