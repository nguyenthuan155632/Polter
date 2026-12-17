//! Deterministic scripted exchange whose full transcript (every packet in hex, every return
//! code and callback) is pinned byte for byte: it is 117547 bytes long with CRC-32C
//! 0xE85B1F3A.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use polter_sctp::{crc32c, Sctp, SctpCallbacks, SctpConfig, SctpError};

type Log = Rc<RefCell<String>>;

struct Io {
    name: &'static str,
    log: Log,
    q: std::collections::VecDeque<Vec<u8>>,
    drop_n: u32,
    ctr: u32,
}

impl SctpCallbacks for Io {
    fn send(&mut self, packet: &[u8]) -> i32 {
        let mut l = self.log.borrow_mut();
        let _ = write!(l, "{} TX ", self.name);
        for b in packet {
            let _ = write!(l, "{b:02x}");
        }
        l.push('\n');
        self.ctr += 1;
        if self.drop_n > 0 && self.ctr.is_multiple_of(self.drop_n) {
            return packet.len() as i32;
        }
        self.q.push_back(packet.to_vec());
        packet.len() as i32
    }

    fn on_channel_open(&mut self, stream_id: u16, label: &[u8]) {
        let _ = writeln!(
            self.log.borrow_mut(),
            "{} OPEN {} {}",
            self.name,
            stream_id,
            String::from_utf8_lossy(label)
        );
    }

    fn on_channel_message(&mut self, stream_id: u16, ppid: u32, data: &[u8]) {
        let _ = writeln!(
            self.log.borrow_mut(),
            "{} MSG {} {} {} {:08x}",
            self.name,
            stream_id,
            ppid,
            data.len(),
            crc32c(data)
        );
    }
}

fn rc(r: Result<(), SctpError>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => e.code(),
    }
}

struct Ep {
    sctp: Sctp,
    io: Io,
}

fn pump(a: &mut Ep, b: &mut Ep, log: &Log, now: &mut u64, steps: i32) {
    for _ in 0..steps {
        let mut prog = false;
        while let Some(p) = a.io.q.pop_front() {
            let r = rc(b.sctp.feed_packet(&p, *now, &mut b.io));
            let _ = writeln!(log.borrow_mut(), "b rc {r}");
            prog = true;
        }
        while let Some(p) = b.io.q.pop_front() {
            let r = rc(a.sctp.feed_packet(&p, *now, &mut a.io));
            let _ = writeln!(log.borrow_mut(), "a rc {r}");
            prog = true;
        }
        if !prog {
            *now += 25;
        }
        a.sctp.tick(*now, &mut a.io);
        b.sctp.tick(*now, &mut b.io);
    }
}

fn raw(vtag: u32, chunk: &[u8]) -> Vec<u8> {
    let mut out = vec![0x13, 0x88, 0x13, 0x88];
    out.extend_from_slice(&vtag.to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(chunk);
    let crc = crc32c(&out);
    out[8..12].copy_from_slice(&crc.to_le_bytes());
    out
}

#[test]
fn transcript_known_answer() {
    let log: Log = Rc::new(RefCell::new(String::new()));
    let mut g: u8 = 0;
    let mut rng = |out: &mut [u8]| {
        for b in out.iter_mut() {
            *b = g.wrapping_mul(7).wrapping_add(3);
            g = g.wrapping_add(1);
        }
        true
    };
    let mk = |name, log: &Log| Io {
        name,
        log: Rc::clone(log),
        q: Default::default(),
        drop_n: 0,
        ctr: 0,
    };
    let c1 = SctpConfig {
        near_port: 5000,
        far_port: 5000,
        is_initiator: true,
    };
    let c2 = SctpConfig::default();
    let c3 = SctpConfig {
        near_port: 5001,
        far_port: 5002,
        is_initiator: true,
    };
    let mut cli = Ep {
        sctp: Sctp::create(&c1, &mut rng).unwrap(),
        io: mk("cli", &log),
    };
    let mut srv = Ep {
        sctp: Sctp::create(&c2, &mut rng).unwrap(),
        io: mk("srv", &log),
    };
    let mut lone = Ep {
        sctp: Sctp::create(&c3, &mut rng).unwrap(),
        io: mk("lone", &log),
    };

    let mut now = 1000u64;
    lone.sctp.start(now, &mut lone.io);
    for _ in 0..12 {
        now += 150;
        lone.sctp.tick(now, &mut lone.io);
    }

    now = 1000;
    cli.sctp.start(now, &mut cli.io);
    let init = cli.io.q.pop_front().unwrap();
    let r = rc(srv.sctp.feed_packet(&init, now, &mut srv.io));
    let _ = writeln!(log.borrow_mut(), "b rc {r}");
    let srv_vtag = u32::from_be_bytes(srv.io.q[0][16..20].try_into().unwrap());
    pump(&mut cli, &mut srv, &log, &mut now, 10);

    let open = [
        3u8, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, b'i', b'n', b'p', b'u', b't',
    ];
    let r = rc(cli.sctp.submit_message(0, 50, &open, now, &mut cli.io));
    let _ = writeln!(log.borrow_mut(), "send {r}");
    pump(&mut cli, &mut srv, &log, &mut now, 10);
    let mopen = [
        3u8, 0x81, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, b'm', b'o', b'u', b's', b'e',
    ];
    let r = rc(cli.sctp.submit_message(2, 50, &mopen, now, &mut cli.io));
    let _ = writeln!(log.borrow_mut(), "send {r}");
    pump(&mut cli, &mut srv, &log, &mut now, 10);

    let big: Vec<u8> = (0..30000u32)
        .map(|i| (i.wrapping_mul(13).wrapping_add(5)) as u8)
        .collect();
    let enq = |log: &Log, r| {
        let _ = writeln!(log.borrow_mut(), "enq {}", rc(r));
    };
    enq(&log, srv.sctp.enqueue_text(b"hello"));
    enq(&log, cli.sctp.enqueue_text(&big[..3000]));
    enq(&log, srv.sctp.enqueue_text(b""));
    let r = rc(cli.sctp.submit_message(3, 53, &[], now, &mut cli.io));
    let _ = writeln!(log.borrow_mut(), "send {r}");
    pump(&mut cli, &mut srv, &log, &mut now, 10);

    srv.io.drop_n = 5;
    cli.io.drop_n = 4;
    enq(&log, srv.sctp.enqueue_text(&big));
    enq(&log, srv.sctp.enqueue_text(b"S"));
    enq(&log, cli.sctp.enqueue_text(&big[7..9007]));
    pump(&mut cli, &mut srv, &log, &mut now, 150);
    srv.io.drop_n = 0;
    cli.io.drop_n = 0;
    pump(&mut cli, &mut srv, &log, &mut now, 20);

    let mut hb = [0x55u8; 16];
    hb[..4].copy_from_slice(&[4, 0, 0, 14]);
    let r = rc(srv.sctp.feed_packet(&raw(srv_vtag, &hb), now, &mut srv.io));
    let _ = writeln!(log.borrow_mut(), "hb {r}");
    let sd = [7u8, 0, 0, 8, 0, 0, 0, 0];
    let r = rc(srv.sctp.feed_packet(&raw(srv_vtag, &sd), now, &mut srv.io));
    let _ = writeln!(log.borrow_mut(), "sd {r}");
    let _ = writeln!(
        log.borrow_mut(),
        "est {} {}",
        srv.sctp.is_established() as i32,
        srv.sctp.is_dc_open() as i32
    );
    let ab = [6u8, 0, 0, 4, 7, 0, 0, 4];
    let r = rc(cli.sctp.feed_packet(&raw(0, &ab), now, &mut cli.io));
    let _ = writeln!(log.borrow_mut(), "ab {r}");
    let _ = writeln!(
        log.borrow_mut(),
        "est {} {}",
        cli.sctp.is_established() as i32,
        cli.sctp.is_dc_open() as i32
    );

    let t = log.borrow();
    assert_eq!(t.len(), 117_547);
    assert_eq!(crc32c(t.as_bytes()), 0xE85B_1F3A);
}
