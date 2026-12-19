//! Record of sent packets, indexed by transport-wide sequence number, and the set of sequence
//! numbers feedback has already accounted for.

use crate::{COUNTED_MASK, COUNTED_SPAN, LOG_MASK, LOG_SLOTS};

/// One slot of the sent-packet ring.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SentRecord {
    /// Transport-wide sequence number stored in this slot.
    pub seqno: u16,
    /// Packet size in bytes.
    pub wire_bytes: u16,
    /// Slot holds a sent packet.
    pub valid: bool,
    /// Packet was a retransmission.
    pub is_repair: bool,
    /// Packet was probe padding (kept out of the delivered and loss figures).
    pub is_padding: bool,
    /// Feedback status: 0 = unreported, 1 = reported lost, 2 = reported received.
    pub reported: u8,
    /// Send time in microseconds.
    pub sent_micros: i64,
}

/// Sent packets awaiting feedback.
#[derive(Debug, Clone, PartialEq)]
pub struct SendLog {
    /// Sent packets indexed by `seqno & LOG_MASK` (length `LOG_SLOTS`).
    pub slots: Box<[SentRecord]>,
    /// Bitmap of sequence numbers already counted by feedback (`COUNTED_SPAN` bits).
    pub counted: Box<[u64]>,
    /// Highest sequence number sent.
    pub newest_seqno: u16,
    /// `newest_seqno` is set.
    pub any_sent: bool,
}

impl Default for SendLog {
    fn default() -> Self {
        SendLog {
            slots: vec![SentRecord::default(); LOG_SLOTS as usize].into_boxed_slice(),
            counted: vec![0u64; (COUNTED_SPAN / 64) as usize].into_boxed_slice(),
            newest_seqno: 0,
            any_sent: false,
        }
    }
}

/// Word index and bit of `seqno` in the counted bitmap.
fn bit_of(seqno: u16) -> (usize, u64) {
    let bit = (seqno as u32 & COUNTED_MASK) as usize;
    (bit >> 6, 1u64 << (bit & 63))
}

impl SendLog {
    /// Ring index of `seqno`.
    pub(crate) fn slot_of(seqno: u16) -> usize {
        (seqno as u32 & LOG_MASK) as usize
    }

    /// Stores a freshly sent packet, replacing whatever shared its slot.
    pub(crate) fn record(&mut self, sent: SentRecord) {
        self.slots[Self::slot_of(sent.seqno)] = sent;
        self.clear_counted(sent.seqno);
        if !self.any_sent || (sent.seqno.wrapping_sub(self.newest_seqno) as i16) > 0 {
            self.any_sent = true;
            self.newest_seqno = sent.seqno;
        }
    }

    /// True when `seqno` is no newer than the newest sent packet and still within the span
    /// the counted bitmap covers.
    pub(crate) fn within_reach(&self, seqno: u16) -> bool {
        let age = self.newest_seqno.wrapping_sub(seqno);
        (age as i16) >= 0 && (age as u32) < COUNTED_SPAN
    }

    pub(crate) fn is_counted(&self, seqno: u16) -> bool {
        let (word, bit) = bit_of(seqno);
        self.counted[word] & bit != 0
    }

    pub(crate) fn mark_counted(&mut self, seqno: u16) {
        let (word, bit) = bit_of(seqno);
        self.counted[word] |= bit;
    }

    fn clear_counted(&mut self, seqno: u16) {
        let (word, bit) = bit_of(seqno);
        self.counted[word] &= !bit;
    }
}
