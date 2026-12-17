//! Gathers capture PCM, which arrives in buffers of any length, into whole 20 ms packets.

use super::{CHANNELS, PACKET_SAMPLES};

/// Gathers interleaved stereo PCM until a whole packet is pending.
pub(crate) struct PcmFramer {
    pending: Vec<i16>,
}

impl PcmFramer {
    pub(crate) fn new() -> Self {
        Self {
            pending: Vec::with_capacity(PACKET_SAMPLES),
        }
    }

    /// Appends PCM and calls `on_full` with each complete packet. A trailing sample without its
    /// stereo partner is ignored.
    pub(crate) fn push(&mut self, interleaved: &[i16], mut on_full: impl FnMut(&[i16])) {
        let whole = interleaved.len() / CHANNELS * CHANNELS;
        let mut rest = &interleaved[..whole];
        while !rest.is_empty() {
            let room = PACKET_SAMPLES - self.pending.len();
            let (head, tail) = rest.split_at(room.min(rest.len()));
            self.pending.extend_from_slice(head);
            rest = tail;
            if self.pending.len() == PACKET_SAMPLES {
                on_full(&self.pending);
                self.pending.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uneven_buffers_become_whole_packets() {
        let mut f = PcmFramer::new();
        let mut got: Vec<Vec<i16>> = Vec::new();
        let input: Vec<i16> = (0..(PACKET_SAMPLES * 3 + 10) as i32)
            .map(|v| v as i16)
            .collect();
        for chunk in input.chunks(441 * 2) {
            f.push(chunk, |p| got.push(p.to_vec()));
        }
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|p| p.len() == PACKET_SAMPLES));
        // Order is kept across buffer edges.
        let flat: Vec<i16> = got.concat();
        assert_eq!(flat[..], input[..PACKET_SAMPLES * 3]);
        // The 10 left over complete with the next buffer.
        f.push(&vec![0; PACKET_SAMPLES - 10], |p| got.push(p.to_vec()));
        assert_eq!(got.len(), 4);
        assert_eq!(got[3][..10], input[PACKET_SAMPLES * 3..]);
    }

    #[test]
    fn a_trailing_half_frame_is_dropped() {
        let mut f = PcmFramer::new();
        let mut n = 0;
        f.push(&vec![1; PACKET_SAMPLES + 1], |_| n += 1);
        assert_eq!(n, 1);
        // The odd sample was not kept: one more whole packet is needed for the next output.
        f.push(&vec![1; PACKET_SAMPLES - 1], |_| n += 1);
        assert_eq!(n, 1);
        f.push(&[1], |_| n += 1);
        assert_eq!(n, 1);
    }
}
