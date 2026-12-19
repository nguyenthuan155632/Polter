//! Randomised network and source simulator driving the estimator frame by frame.

use polter_bwe::Bwe;

use super::wr_be16;

pub const SIM_FB_INTERVAL_US: i64 = 50000;
pub const SIM_MAX_PKT_BYTES: u32 = 1200;

/// xorshift64* step.
pub fn rng_next(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9e37_79b9_7f4a_7c15;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(2_685_821_657_736_338_717)
}

/// Uniform double in [0, 1).
pub fn rng_uniform(state: &mut u64) -> f64 {
    ((rng_next(state) >> 11) as f64) * (1.0 / 9_007_199_254_740_992.0)
}

/// Uniform double in [lo, hi).
pub fn rng_range(state: &mut u64, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * rng_uniform(state)
}

#[derive(Clone, Copy, Default)]
pub struct SimNet {
    pub cap_bps: f64,
    pub prop_one_way_ms: f64,
    pub queue_max_ms: f64,
    pub loss_rate: f64,
    pub blackout: bool,
    pub wifi_jitter_period_ms: f64,
    pub wifi_jitter_stall_ms: f64,
    pub demand_bps: f64,
    pub vbr_fill: f64,
    /// Competing traffic sharing the bottleneck queue, bits per second.
    pub cross_bps: f64,
}

#[derive(Clone, Copy, Default)]
pub struct SimSample {
    pub target_bps: u32,
    pub sent_bps: f64,
    pub queue_ms: f64,
    /// Padding bytes sent for bandwidth probes during the frame.
    pub padding_bytes: u32,
}

#[derive(Clone, Copy, Default)]
struct RxSlot {
    seq: u16,
    recv_us: i64,
    valid: bool,
}

#[derive(Clone)]
struct FbItem {
    deliver_us: i64,
    len: usize,
    buf: Vec<u8>,
}

pub struct Sim {
    pub rng: u64,
    pub bwe: Bwe,
    pub frame_us: i64,
    pub now_us: i64,
    /// Ask the estimator for probe padding every millisecond and send it.
    pub probing: bool,
    /// Padding bytes sent so far.
    pub padding_total: u64,
    next_seq: u16,
    byte_credit: f64,
    cross_credit: f64,

    queue_drain_us: i64,
    cur_queue_ms: f64,

    next_stall_us: i64,
    stall_start_us: i64,
    stall_ramp_us: i64,
    stall_drain_us: i64,
    stall_peak_ms: f64,

    inflight: Vec<(u16, i64)>,
    inflight_head: usize,
    inflight_tail: usize,

    rx_ring: Vec<RxSlot>,
    has_rx: bool,
    highest_rx_seq: u16,
    next_fb_seq: u16,
    last_fb_us: i64,
    fb_pkt_cnt: u8,

    fb_q: Vec<FbItem>,
    fb_q_head: usize,
    fb_q_tail: usize,
}

impl Sim {
    pub fn new(seed: u64, fps: i32) -> Self {
        let now_us = 1_000_000;
        Sim {
            rng: if seed != 0 { seed } else { 1 },
            bwe: Bwe::new(300_000, 25_000_000),
            frame_us: 1_000_000 / fps as i64,
            now_us,
            probing: false,
            padding_total: 0,
            next_seq: 0,
            byte_credit: 0.0,
            cross_credit: 0.0,
            queue_drain_us: now_us,
            cur_queue_ms: 0.0,
            next_stall_us: 0,
            stall_start_us: 0,
            stall_ramp_us: 0,
            stall_drain_us: 0,
            stall_peak_ms: 0.0,
            inflight: vec![(0, 0); 8192],
            inflight_head: 0,
            inflight_tail: 0,
            rx_ring: vec![RxSlot::default(); 4096],
            has_rx: false,
            highest_rx_seq: 0,
            next_fb_seq: 0,
            last_fb_us: now_us,
            fb_pkt_cnt: 0,
            fb_q: vec![
                FbItem {
                    deliver_us: 0,
                    len: 0,
                    buf: vec![0u8; 2048],
                };
                64
            ],
            fb_q_head: 0,
            fb_q_tail: 0,
        }
    }

    fn wifi_jitter_delay_ms(&mut self, net: &SimNet, t_us: i64) -> f64 {
        if net.wifi_jitter_period_ms <= 0.0 || net.wifi_jitter_stall_ms <= 0.0 {
            self.next_stall_us = 0;
            return 0.0;
        }
        if self.next_stall_us == 0 {
            let scale = 0.7 + 0.6 * rng_uniform(&mut self.rng);
            self.next_stall_us = t_us + (net.wifi_jitter_period_ms * 1000.0 * scale) as i64;
        }
        if t_us >= self.next_stall_us {
            self.stall_start_us = t_us;
            self.stall_ramp_us = 180_000;
            self.stall_drain_us = 60000;
            self.stall_peak_ms =
                net.wifi_jitter_stall_ms * (0.85 + 0.30 * rng_uniform(&mut self.rng));
            let scale = 0.7 + 0.6 * rng_uniform(&mut self.rng);
            self.next_stall_us = t_us + (net.wifi_jitter_period_ms * 1000.0 * scale) as i64;
            if self.next_stall_us < t_us + self.stall_ramp_us + self.stall_drain_us + 100_000 {
                self.next_stall_us = t_us + self.stall_ramp_us + self.stall_drain_us + 100_000;
            }
        }
        if self.stall_start_us > 0 && t_us >= self.stall_start_us {
            let mut dt = t_us - self.stall_start_us;
            if dt < self.stall_ramp_us {
                return self.stall_peak_ms * ((dt as f64) / (self.stall_ramp_us as f64));
            }
            dt -= self.stall_ramp_us;
            if dt < self.stall_drain_us {
                return self.stall_peak_ms * (1.0 - (dt as f64) / (self.stall_drain_us as f64));
            }
        }
        0.0
    }

    pub fn step_frame(&mut self, net: &SimNet) -> SimSample {
        self.now_us += self.frame_us;

        // 1. Deliver arrived TWCC feedback.
        while self.fb_q_head != self.fb_q_tail {
            let item = &self.fb_q[self.fb_q_head];
            if item.deliver_us > self.now_us {
                break;
            }
            let _ = self
                .bwe
                .on_twcc_feedback(&item.buf[..item.len], item.deliver_us);
            self.fb_q_head = (self.fb_q_head + 1) & 63;
        }

        // 2. Encoder demand model.
        let fill = if net.vbr_fill > 0.0 {
            net.vbr_fill
        } else {
            0.75
        };
        let enc_cap_bps = 0.80 * (self.bwe.allowed_bps as f64) * fill;
        let mut send_bps = if net.demand_bps < enc_cap_bps {
            net.demand_bps
        } else {
            enc_cap_bps
        };
        if send_bps < 50000.0 && net.demand_bps > 0.0 {
            send_bps = if net.demand_bps < 50000.0 {
                net.demand_bps
            } else {
                50000.0
            };
        }

        self.byte_credit += send_bps * ((self.frame_us as f64) / 1e6) / 8.0;
        let mut frame_bytes = self.byte_credit as u32;
        if frame_bytes >= 200 {
            self.byte_credit -= frame_bytes as f64;
        } else {
            frame_bytes = 0;
        }

        // 3. Packetize and transmit through the bottleneck, jitter and loss.
        let npkts = (frame_bytes + SIM_MAX_PKT_BYTES - 1) / SIM_MAX_PKT_BYTES;
        let cap_bps = if net.cap_bps > 10000.0 {
            net.cap_bps
        } else {
            10000.0
        };
        let qmax_us = if net.queue_max_ms > 10.0 {
            net.queue_max_ms * 1000.0
        } else {
            1_500_000.0
        };
        let pace_span_us = if self.frame_us < 4000 {
            self.frame_us
        } else {
            4000
        };

        if net.cross_bps > 0.0 {
            self.cross_credit += net.cross_bps * ((self.frame_us as f64) / 1e6) / 8.0;
            let cross_bytes = self.cross_credit as u32;
            self.cross_credit -= cross_bytes as f64;
            if self.queue_drain_us < self.now_us {
                self.queue_drain_us = self.now_us;
            }
            if ((self.queue_drain_us - self.now_us) as f64) < qmax_us && !net.blackout {
                self.queue_drain_us += (((cross_bytes as f64) * 8.0 * 1e6) / cap_bps) as i64;
            }
        }

        let mut last_send_us = self.now_us;
        for k in 0..npkts {
            let sz: u16 = if frame_bytes > SIM_MAX_PKT_BYTES {
                SIM_MAX_PKT_BYTES as u16
            } else {
                frame_bytes as u16
            };
            frame_bytes -= sz as u32;

            let pace_us = if npkts > 1 {
                (k as i64) * pace_span_us / (npkts as i64)
            } else {
                0
            };
            let send_us = self.now_us + pace_us;
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);

            self.bwe.on_packet_sent(seq, send_us, sz, false);
            last_send_us = send_us;
            self.transmit(net, seq, send_us, sz, cap_bps, qmax_us);
        }

        let mut padding_bytes = 0u32;
        if self.probing {
            let ticks = self.frame_us / 1000;
            for k in 0..ticks {
                let mut send_us = self.now_us + k * 1000;
                if send_us < last_send_us {
                    send_us = last_send_us;
                }
                loop {
                    let due = self.bwe.padding_due(send_us);
                    if due == 0 {
                        break;
                    }
                    let sz: u16 = if due > SIM_MAX_PKT_BYTES {
                        SIM_MAX_PKT_BYTES as u16
                    } else {
                        due as u16
                    };
                    let seq = self.next_seq;
                    self.next_seq = self.next_seq.wrapping_add(1);
                    self.bwe.on_padding_sent(seq, send_us, sz);
                    padding_bytes += sz as u32;
                    last_send_us = send_us;
                    self.transmit(net, seq, send_us, sz, cap_bps, qmax_us);
                }
            }
            self.padding_total += padding_bytes as u64;
        }

        self.cur_queue_ms = if self.queue_drain_us > self.now_us {
            ((self.queue_drain_us - self.now_us) as f64) / 1000.0
        } else {
            0.0
        };

        // 4. Deliver arrivals to the receiver and emit TWCC feedback when due.
        while self.inflight_head != self.inflight_tail {
            let (seq, recv_us) = self.inflight[self.inflight_head];
            if recv_us > self.now_us {
                break;
            }
            self.inflight_head = (self.inflight_head + 1) & 8191;

            let slot = &mut self.rx_ring[(seq & 4095) as usize];
            slot.seq = seq;
            slot.recv_us = recv_us;
            slot.valid = true;
            if !self.has_rx {
                self.has_rx = true;
                self.highest_rx_seq = seq;
                self.next_fb_seq = seq;
            } else if (seq.wrapping_sub(self.highest_rx_seq) as i16) > 0 {
                self.highest_rx_seq = seq;
            }
        }

        if self.has_rx
            && (self.now_us - self.last_fb_us >= SIM_FB_INTERVAL_US)
            && (self.highest_rx_seq.wrapping_sub(self.next_fb_seq) as i16) >= 0
        {
            let mut span = self
                .highest_rx_seq
                .wrapping_sub(self.next_fb_seq)
                .wrapping_add(1);
            if span > 400 {
                self.next_fb_seq = self.highest_rx_seq.wrapping_sub(399);
                span = 400;
            }
            let next_tail = (self.fb_q_tail + 1) & 63;
            if next_tail != self.fb_q_head {
                let item = &mut self.fb_q[self.fb_q_tail];
                let len = build_twcc_packet(
                    &self.rx_ring,
                    &mut self.fb_pkt_cnt,
                    self.next_fb_seq,
                    span,
                    &mut item.buf,
                );
                if len > 0 {
                    item.len = len;
                    item.deliver_us = self.now_us + (net.prop_one_way_ms * 1000.0) as i64;
                    self.fb_q_tail = next_tail;
                }
            }
            self.next_fb_seq = self.highest_rx_seq.wrapping_add(1);
            self.last_fb_us = self.now_us;
        }

        if !net.blackout {
            self.bwe
                .on_rtt(2.0 * net.prop_one_way_ms + self.cur_queue_ms, self.now_us);
        }
        SimSample {
            target_bps: self.bwe.allowed_bps,
            sent_bps: self.bwe.outgoing_bps,
            queue_ms: self.cur_queue_ms,
            padding_bytes,
        }
    }

    /// Sends one packet through the bottleneck queue, loss and jitter.
    fn transmit(
        &mut self,
        net: &SimNet,
        seq: u16,
        send_us: i64,
        sz: u16,
        cap_bps: f64,
        qmax_us: f64,
    ) {
        if self.queue_drain_us < send_us {
            self.queue_drain_us = send_us;
        }
        let q_wait_us = self.queue_drain_us - send_us;
        let mut ser_us = (((sz as f64) * 8.0 * 1e6) / cap_bps) as i64;
        if ser_us < 1 {
            ser_us = 1;
        }

        if net.blackout || ((q_wait_us + ser_us) as f64) > qmax_us {
            self.rx_ring[(seq & 4095) as usize].valid = false;
            return;
        }
        self.queue_drain_us += ser_us;

        if net.loss_rate > 0.0 && rng_uniform(&mut self.rng) < net.loss_rate {
            self.rx_ring[(seq & 4095) as usize].valid = false;
            return;
        }

        let jitter_ms = self.wifi_jitter_delay_ms(net, self.queue_drain_us);
        let recv_us = self.queue_drain_us + ((net.prop_one_way_ms + jitter_ms) * 1000.0) as i64;
        let next_inf = (self.inflight_tail + 1) & 8191;
        if next_inf != self.inflight_head {
            self.inflight[self.inflight_tail] = (seq, recv_us);
            self.inflight_tail = next_inf;
        }
    }
}

fn build_twcc_packet(
    rx_ring: &[RxSlot],
    fb_pkt_cnt: &mut u8,
    base_seq: u16,
    mut count: u16,
    out: &mut [u8],
) -> usize {
    let out_cap = out.len();
    if count == 0 || out_cap < 24 {
        return 0;
    }
    if count > 512 {
        count = 512;
    }

    let mut first_recv_us: i64 = -1;
    for i in 0..count {
        let seq = base_seq.wrapping_add(i);
        let sl = &rx_ring[(seq & 4095) as usize];
        if sl.valid && sl.seq == seq {
            first_recv_us = sl.recv_us;
            break;
        }
    }
    if first_recv_us < 0 {
        return 0;
    }

    let ref_64ms = first_recv_us / 64000;
    let mut cur_us = ref_64ms * 64000;
    let mut syms = [0u8; 512];
    let mut deltas = [0i16; 512];
    let mut delta_bytes = 0usize;

    for i in 0..count as usize {
        let seq = base_seq.wrapping_add(i as u16);
        let sl = &rx_ring[(seq & 4095) as usize];
        if sl.valid && sl.seq == seq {
            let mut d250 = (sl.recv_us - cur_us) / 250;
            if (0..=255).contains(&d250) {
                syms[i] = 1;
                deltas[i] = d250 as i16;
                delta_bytes += 1;
            } else {
                d250 = d250.clamp(-32768, 32767);
                syms[i] = 2;
                deltas[i] = d250 as i16;
                delta_bytes += 2;
            }
            cur_us += deltas[i] as i64 * 250;
        } else {
            syms[i] = 0;
            deltas[i] = 0;
        }
    }

    let num_chunks = (count as usize).div_ceil(7);
    let total_len = 20 + num_chunks * 2 + delta_bytes;
    if total_len > out_cap {
        return 0;
    }

    out[..20].fill(0);
    out[0] = (2u8 << 6) | 15;
    out[1] = 205;
    wr_be16(&mut out[2..], (total_len.div_ceil(4) - 1) as u16);
    wr_be16(&mut out[12..], base_seq);
    wr_be16(&mut out[14..], count);
    let ref24 = (ref_64ms & 0xFF_FFFF) as u32;
    out[16] = ((ref24 >> 16) & 0xFF) as u8;
    out[17] = ((ref24 >> 8) & 0xFF) as u8;
    out[18] = (ref24 & 0xFF) as u8;
    out[19] = *fb_pkt_cnt;
    *fb_pkt_cnt = fb_pkt_cnt.wrapping_add(1);

    let mut off = 20usize;
    for c in 0..num_chunks {
        let mut chunk: u16 = 0xC000;
        for k in 0..7usize {
            let idx = c * 7 + k;
            let sym = if idx < count as usize { syms[idx] } else { 0 };
            chunk |= (sym as u16) << (12 - 2 * k);
        }
        wr_be16(&mut out[off..], chunk);
        off += 2;
    }
    for i in 0..count as usize {
        if syms[i] == 1 {
            out[off] = deltas[i] as u8;
            off += 1;
        } else if syms[i] == 2 {
            wr_be16(&mut out[off..], deltas[i] as u16);
            off += 2;
        }
    }
    off
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NetRegime {
    Clean = 0,
    WifiJitter,
    WifiBurstJitter,
    NarrowBottleneck,
    BufferbloatLoss,
    TunnelBlackout,
    HighRttMildLoss,
}

pub const NET_COUNT: u64 = 7;

impl NetRegime {
    fn from_index(i: u64) -> Self {
        match i {
            0 => NetRegime::Clean,
            1 => NetRegime::WifiJitter,
            2 => NetRegime::WifiBurstJitter,
            3 => NetRegime::NarrowBottleneck,
            4 => NetRegime::BufferbloatLoss,
            5 => NetRegime::TunnelBlackout,
            _ => NetRegime::HighRttMildLoss,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            NetRegime::Clean => "CLEAN",
            NetRegime::WifiJitter => "WIFI_JITTER",
            NetRegime::WifiBurstJitter => "WIFI_BURST_JITTER",
            NetRegime::NarrowBottleneck => "NARROW_BOTTLENECK",
            NetRegime::BufferbloatLoss => "BUFFERBLOAT_LOSS",
            NetRegime::TunnelBlackout => "TUNNEL_BLACKOUT",
            NetRegime::HighRttMildLoss => "HIGH_RTT_MILD_LOSS",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SrcRegime {
    DeepIdle,
    SemiIdle4k,
    Active4k,
}

impl SrcRegime {
    pub fn name(self) -> &'static str {
        match self {
            SrcRegime::DeepIdle => "DEEP_IDLE",
            SrcRegime::SemiIdle4k => "SEMI_IDLE_4K",
            SrcRegime::Active4k => "ACTIVE_4K",
        }
    }
}

/// Picks the next network regime; returns it and its duration in seconds.
pub fn pick_net_regime(rng: &mut u64, prev: NetRegime, net: &mut SimNet) -> (NetRegime, f64) {
    let u = rng_uniform(rng);
    let r = if prev == NetRegime::TunnelBlackout
        || prev == NetRegime::BufferbloatLoss
        || prev == NetRegime::NarrowBottleneck
    {
        if u < 0.55 {
            NetRegime::Clean
        } else {
            NetRegime::from_index(rng_next(rng) % NET_COUNT)
        }
    } else if u < 0.28 {
        NetRegime::Clean
    } else if u < 0.44 {
        NetRegime::WifiJitter
    } else if u < 0.54 {
        NetRegime::WifiBurstJitter
    } else if u < 0.70 {
        NetRegime::NarrowBottleneck
    } else if u < 0.82 {
        NetRegime::BufferbloatLoss
    } else if u < 0.91 {
        NetRegime::TunnelBlackout
    } else {
        NetRegime::HighRttMildLoss
    };

    net.blackout = false;
    net.loss_rate = 0.0;
    net.wifi_jitter_period_ms = 0.0;
    net.wifi_jitter_stall_ms = 0.0;
    net.queue_max_ms = 1500.0;

    let dur;
    match r {
        NetRegime::Clean => {
            net.cap_bps = rng_range(rng, 15e6, 25e6);
            net.prop_one_way_ms = rng_range(rng, 5.0, 40.0);
            dur = rng_range(rng, 8.0, 14.0);
        }
        NetRegime::WifiJitter => {
            net.cap_bps = rng_range(rng, 18e6, 25e6);
            net.prop_one_way_ms = rng_range(rng, 8.0, 30.0);
            net.wifi_jitter_period_ms = rng_range(rng, 1800.0, 2800.0);
            net.wifi_jitter_stall_ms = rng_range(rng, 60.0, 120.0);
            dur = rng_range(rng, 8.0, 14.0);
        }
        NetRegime::WifiBurstJitter => {
            net.cap_bps = rng_range(rng, 18e6, 25e6);
            net.prop_one_way_ms = rng_range(rng, 8.0, 25.0);
            net.wifi_jitter_period_ms = rng_range(rng, 550.0, 850.0);
            net.wifi_jitter_stall_ms = rng_range(rng, 70.0, 120.0);
            dur = rng_range(rng, 6.0, 12.0);
        }
        NetRegime::NarrowBottleneck => {
            net.cap_bps = rng_range(rng, 0.8e6, 2.2e6);
            net.prop_one_way_ms = rng_range(rng, 10.0, 50.0);
            net.queue_max_ms = 2500.0;
            dur = rng_range(rng, 8.0, 14.0);
        }
        NetRegime::BufferbloatLoss => {
            net.cap_bps = rng_range(rng, 8e6, 20e6);
            net.prop_one_way_ms = rng_range(rng, 15.0, 50.0);
            net.loss_rate = rng_range(rng, 0.16, 0.28);
            net.queue_max_ms = 1500.0;
            dur = rng_range(rng, 5.0, 8.0);
        }
        NetRegime::TunnelBlackout => {
            net.cap_bps = 20e6;
            net.prop_one_way_ms = 20.0;
            net.blackout = true;
            dur = rng_range(rng, 1.5, 3.5);
        }
        NetRegime::HighRttMildLoss => {
            net.cap_bps = rng_range(rng, 15e6, 25e6);
            net.prop_one_way_ms = rng_range(rng, 65.0, 100.0);
            net.loss_rate = rng_range(rng, 0.005, 0.015);
            dur = rng_range(rng, 8.0, 14.0);
        }
    }
    (r, dur)
}

/// Picks the next source regime; returns it and its duration in seconds.
pub fn pick_src_regime(rng: &mut u64, net: &mut SimNet) -> (SrcRegime, f64) {
    let u = rng_uniform(rng);
    let sr = if u < 0.22 {
        SrcRegime::DeepIdle
    } else if u < 0.48 {
        SrcRegime::SemiIdle4k
    } else {
        SrcRegime::Active4k
    };
    let dur;
    match sr {
        SrcRegime::DeepIdle => {
            net.demand_bps = rng_range(rng, 120e3, 350e3);
            net.vbr_fill = 0.75;
            dur = rng_range(rng, 6.0, 12.0);
        }
        SrcRegime::SemiIdle4k => {
            net.demand_bps = rng_range(rng, 1.2e6, 2.45e6);
            net.vbr_fill = 0.75;
            dur = rng_range(rng, 6.0, 12.0);
        }
        SrcRegime::Active4k => {
            net.demand_bps = rng_range(rng, 14e6, 22e6);
            net.vbr_fill = rng_range(rng, 0.45, 0.80);
            dur = rng_range(rng, 8.0, 14.0);
        }
    }
    (sr, dur)
}

/// Frames per second for a trajectory seed.
pub fn fps_for_seed(seed: u64) -> i32 {
    const FPS_CHOICES: [i32; 3] = [30, 60, 120];
    FPS_CHOICES[(seed % 3) as usize]
}

/// Initial regime-picker RNG state for a trajectory seed.
pub fn traj_rng(seed: u64) -> u64 {
    seed.wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407)
}

/// Network and source state at the start of every trajectory.
pub fn initial_net() -> SimNet {
    SimNet {
        cap_bps: 22e6,
        prop_one_way_ms: 15.0,
        queue_max_ms: 1500.0,
        demand_bps: 18e6,
        vbr_fill: 0.75,
        ..SimNet::default()
    }
}
