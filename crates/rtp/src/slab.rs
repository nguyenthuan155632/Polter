//! Pre-allocated single-producer single-consumer ring of packet slots (the TX slab).
//!
//! The producer (the packetizer) acquires the slot at `head`, fills it and commits it,
//! which publishes `head + 1`. The consumer (the network thread) peeks the slot at `tail`,
//! may rewrite it in place (TWCC stamp, SRTP protect), and releases it, which publishes
//! `tail + 1`. Indices are free-running `u32` counters masked into the ring. Each slot sits
//! behind its own mutex so the ring stays safe Rust; under the SPSC discipline the producer
//! and the consumer never touch the same slot at once, so the locks are never contended.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};

/// Number of slots in the ring.
pub const SLAB_SLOTS: u32 = 1024;
/// Mask mapping a free-running index to a slot.
pub const SLAB_MASK: u32 = SLAB_SLOTS - 1;
/// Bytes of packet storage per slot.
pub const SLAB_SLOT_SIZE: usize = 1500;

/// One packet slot; `data` is first and the slot is at least 4-byte aligned (for SRTP).
#[derive(Debug)]
#[repr(C, align(4))]
pub struct SlabSlot {
    /// Packet bytes.
    pub data: [u8; SLAB_SLOT_SIZE],
    /// Packet length in `data`.
    pub len: u16,
    /// RTP header length including extensions.
    pub preamble_len: u8,
    /// 0 if no TWCC extension, else the byte offset of the 2-byte big-endian TWCC sequence.
    pub transport_cc_at: u8,
    /// Monotonic milliseconds at which the packet was committed.
    pub queued_millis: u64,
}

const _: () = assert!(std::mem::align_of::<SlabSlot>() >= 4);
const _: () = assert!(std::mem::size_of::<SlabSlot>().is_multiple_of(4));
const _: () = assert!(SLAB_SLOTS.is_power_of_two());

impl Default for SlabSlot {
    fn default() -> Self {
        SlabSlot {
            data: [0; SLAB_SLOT_SIZE],
            len: 0,
            preamble_len: 0,
            transport_cc_at: 0,
            queued_millis: 0,
        }
    }
}

/// The TX ring: 1024 pre-allocated slots, a producer index, a consumer index and a drop count.
#[derive(Debug)]
pub struct Slab {
    slots: Box<[Mutex<SlabSlot>]>,
    head: AtomicU32,
    tail: AtomicU32,
    drops: AtomicU64,
}

/// Producer's handle on the acquired slot; give it back with `commit_write` or drop it to abandon.
#[derive(Debug)]
pub struct SlabWriter<'a> {
    idx: u32,
    slot: MutexGuard<'a, SlabSlot>,
}

/// Consumer's handle on the oldest committed slot; give it back with `release_read`.
#[derive(Debug)]
pub struct SlabReader<'a> {
    idx: u32,
    slot: MutexGuard<'a, SlabSlot>,
}

fn lock_slot(m: &Mutex<SlabSlot>) -> Option<MutexGuard<'_, SlabSlot>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        // Only reachable when a handle on this slot is still alive (misuse); refusing
        // avoids a self-deadlock.
        Err(TryLockError::WouldBlock) => None,
    }
}

impl Default for Slab {
    fn default() -> Self {
        Self::new()
    }
}

impl Slab {
    /// Allocates the ring with all 1024 slots, empty.
    pub fn new() -> Self {
        let slots: Vec<Mutex<SlabSlot>> = (0..SLAB_SLOTS)
            .map(|_| Mutex::new(SlabSlot::default()))
            .collect();
        Slab {
            slots: slots.into_boxed_slice(),
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            drops: AtomicU64::new(0),
        }
    }

    /// Resets the indices and the drop count (slot contents are kept).
    pub fn init(&mut self) {
        self.head = AtomicU32::new(0);
        self.tail = AtomicU32::new(0);
        self.drops = AtomicU64::new(0);
    }

    fn slot(&self, idx: u32) -> &Mutex<SlabSlot> {
        &self.slots[(idx & SLAB_MASK) as usize]
    }

    /// Acquires the next free slot for writing; `None` and one more drop when the ring is full.
    pub fn acquire_write(&self) -> Option<SlabWriter<'_>> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= SLAB_SLOTS {
            self.drops.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let slot = lock_slot(self.slot(head))?;
        Some(SlabWriter { idx: head, slot })
    }

    /// Publishes the written slot with its length, header length, TWCC offset and enqueue time.
    pub fn commit_write_ex(
        &self,
        writer: SlabWriter<'_>,
        len: u16,
        preamble_len: u8,
        transport_cc_at: u8,
        queued_millis: u64,
    ) {
        let SlabWriter { idx, mut slot } = writer;
        slot.len = len;
        slot.preamble_len = preamble_len;
        slot.transport_cc_at = transport_cc_at;
        slot.queued_millis = queued_millis;
        drop(slot);
        self.head.store(idx.wrapping_add(1), Ordering::Release);
    }

    /// Publishes the written slot with header length and TWCC offset 0.
    pub fn commit_write(&self, writer: SlabWriter<'_>, len: u16, queued_millis: u64) {
        self.commit_write_ex(writer, len, 0, 0, queued_millis);
    }

    /// Returns the oldest committed slot without removing it, or `None` when empty.
    pub fn peek_slot(&self) -> Option<SlabReader<'_>> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let slot = lock_slot(self.slot(tail))?;
        Some(SlabReader { idx: tail, slot })
    }

    /// Same as `peek_slot`; read the packet through `SlabReader::data`, `len` and `queued_millis`.
    pub fn peek_read(&self) -> Option<SlabReader<'_>> {
        self.peek_slot()
    }

    /// Frees the peeked slot for the producer.
    pub fn release_read(&self, reader: SlabReader<'_>) {
        let SlabReader { idx, slot } = reader;
        drop(slot);
        self.tail.store(idx.wrapping_add(1), Ordering::Release);
    }

    /// Packets dropped so far (ring full, plus what `add_drops` counted).
    pub fn drops(&self) -> u64 {
        self.drops.load(Ordering::Relaxed)
    }

    /// Adds `n` to the drop count (the consumer counts the packets it discards).
    pub fn add_drops(&self, n: u64) {
        self.drops.fetch_add(n, Ordering::Relaxed);
    }
}

impl SlabWriter<'_> {
    /// Free-running index of the slot.
    pub fn idx(&self) -> u32 {
        self.idx
    }

    /// The slot's packet storage.
    pub fn data_mut(&mut self) -> &mut [u8; SLAB_SLOT_SIZE] {
        &mut self.slot.data
    }
}

impl SlabReader<'_> {
    /// Free-running index of the slot.
    pub fn idx(&self) -> u32 {
        self.idx
    }

    /// Packet length as committed (or as rewritten by the consumer).
    pub fn len(&self) -> u16 {
        self.slot.len
    }

    /// Whether the committed packet is empty.
    pub fn is_empty(&self) -> bool {
        self.slot.len == 0
    }

    /// Monotonic milliseconds at which the packet was committed.
    pub fn queued_millis(&self) -> u64 {
        self.slot.queued_millis
    }

    /// The packet bytes, `len` long (capped at the slot size).
    pub fn data(&self) -> &[u8] {
        let n = (self.slot.len as usize).min(SLAB_SLOT_SIZE);
        &self.slot.data[..n]
    }

    /// The whole slot, for in-place rewriting by the consumer.
    pub fn slot(&self) -> &SlabSlot {
        &self.slot
    }

    /// The whole slot, mutable, for in-place rewriting by the consumer.
    pub fn slot_mut(&mut self) -> &mut SlabSlot {
        &mut self.slot
    }
}
