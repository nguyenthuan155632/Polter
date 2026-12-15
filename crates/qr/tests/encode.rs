//! Unit tests of the QR encoder: matrix invariants, known matrices and size limits.

use polter_qr::{encode, get_module, get_size, BUF_LEN, MAX_DATA_LEN, MAX_SIZE};

fn verify_matrix_invariants(qr: &[u8; BUF_LEN], expected_size: i32) {
    let sz = get_size(qr);
    assert_eq!(sz, expected_size);
    assert!(sz >= 21 && sz <= MAX_SIZE as i32 && (sz - 17) % 4 == 0);

    // Three 7x7 finder patterns.
    let fx = [0, sz - 7, 0];
    let fy = [0, 0, sz - 7];
    for f in 0..3 {
        for dy in 0..7 {
            for dx in 0..7 {
                let outer = dx == 0 || dx == 6 || dy == 0 || dy == 6;
                let inner = (2..=4).contains(&dx) && (2..=4).contains(&dy);
                assert_eq!(get_module(qr, fx[f] + dx, fy[f] + dy), outer || inner);
            }
        }
    }

    // Timing patterns (row 6 and column 6 between separators).
    for i in 8..sz - 8 {
        let expected = (i & 1) == 0;
        assert_eq!(get_module(qr, i, 6), expected);
        assert_eq!(get_module(qr, 6, i), expected);
    }

    // Fixed dark module at (8, sz - 8).
    assert!(get_module(qr, 8, sz - 8));

    // Out-of-bounds queries return false.
    assert!(!get_module(qr, -1, 0));
    assert!(!get_module(qr, 0, -1));
    assert!(!get_module(qr, sz, 0));
    assert!(!get_module(qr, 0, sz));
    assert!(!get_module(qr, 1000, 1000));
}

fn verify_golden_matrix(payload: &str, expected_size: i32, rows: &[&str]) {
    let mut qr = [0u8; BUF_LEN];
    assert!(encode(payload.as_bytes(), &mut qr));
    verify_matrix_invariants(&qr, expected_size);
    for y in 0..expected_size {
        let row = rows[y as usize].as_bytes();
        for x in 0..expected_size {
            let want = row[x as usize] == b'#';
            assert_eq!(get_module(&qr, x, y), want, "module ({x}, {y})");
        }
    }
}

#[test]
fn buffer_length_is_408() {
    assert_eq!(BUF_LEN, 408);
}

#[test]
fn golden_matrices() {
    verify_golden_matrix("", 21, &EMPTY_V1);
    verify_golden_matrix("https://desktop.tail1a2b3c.ts.net:7443", 29, &MAGIC_DNS_V3);
    verify_golden_matrix(
        "http://192.168.1.42:7444/?token=0123456789abcdef0123456789abcdef",
        33,
        &DIRECT_IPV4_V4,
    );
}

#[test]
fn version_capacity_boundaries() {
    // Byte-mode ECC-L maximum capacities for versions 1..10.
    let caps: [(i32, usize); 10] = [
        (1, 17),
        (2, 32),
        (3, 53),
        (4, 78),
        (5, 106),
        (6, 134),
        (7, 154),
        (8, 192),
        (9, 230),
        (10, 271),
    ];
    let payload: Vec<u8> = (0..MAX_DATA_LEN + 1)
        .map(|i| b'a' + (i % 26) as u8)
        .collect();
    let mut qr = [0u8; BUF_LEN];
    for idx in 0..10 {
        let expected_size = caps[idx].0 * 4 + 17;
        assert!(encode(&payload[..caps[idx].1], &mut qr));
        verify_matrix_invariants(&qr, expected_size);
        if idx + 1 < 10 {
            let next_size = caps[idx + 1].0 * 4 + 17;
            assert!(encode(&payload[..caps[idx].1 + 1], &mut qr));
            verify_matrix_invariants(&qr, next_size);
        }
    }
}

#[test]
fn urls_and_utf8() {
    let urls: [&[u8]; 4] = [
        b"https://desktop.tail1a2b3c.ts.net:7443",
        b"http://192.168.100.254:7444/?token=0123456789abcdef0123456789abcdef",
        b"http://[fd7a:115c:a1e0:ab12:4843:cd96:6258:b249]:7444/?token=0123456789abcdef0123456789abcdef012",
        b"https://t\xC3\xA4il-\xE4\xB8\xAD\xE6\x96\x87-\xF0\x9F\x9A\x80.ts.net:7443/?k=1",
    ];
    for u in urls {
        let mut qr = [0u8; BUF_LEN];
        assert!(encode(u, &mut qr));
        let sz = get_size(&qr);
        assert!(sz >= 21 && sz <= MAX_SIZE as i32);
        verify_matrix_invariants(&qr, sz);
    }
}

#[test]
fn overflow_and_error_handling() {
    let payload = [b'x'; 512];
    let mut qr = [0u8; BUF_LEN];

    // Lengths above 271 fail cleanly and zero qr[0].
    for len in [272usize, 273, 300, 512] {
        qr.fill(0xAA);
        assert!(!encode(&payload[..len], &mut qr));
        assert_eq!(get_size(&qr), 0);
        assert!(!get_module(&qr, 0, 0));
    }

    // An empty payload encodes as Version 1.
    assert!(encode(&[], &mut qr));
    assert_eq!(get_size(&qr), 21);

    // A corrupted size header is rejected safely.
    qr.fill(0);
    qr[0] = 20;
    assert_eq!(get_size(&qr), 0);
    assert!(!get_module(&qr, 0, 0));
    qr[0] = 255;
    assert_eq!(get_size(&qr), 0);
    assert!(!get_module(&qr, 0, 0));
}

#[test]
fn failure_leaves_rest_of_buffer_untouched() {
    let payload = [b'x'; 272];
    let mut qr = [0x5Au8; BUF_LEN];
    assert!(!encode(&payload, &mut qr));
    assert_eq!(qr[0], 0);
    assert!(qr[1..].iter().all(|&b| b == 0x5A));
}

const EMPTY_V1: [&str; 21] = [
    "#######...##..#######",
    "#.....#..###..#.....#",
    "#.###.#.##..#.#.###.#",
    "#.###.#.###...#.###.#",
    "#.###.#..##...#.###.#",
    "#.....#...#.#.#.....#",
    "#######.#.#.#.#######",
    "..........#..........",
    "...##.##.#.##....##..",
    "##..#....##.###.#.#.#",
    "....#.#.#.##....#.##.",
    "###.......##.##..##.#",
    "#...#.##.#..#.#...#..",
    "........#.#..#.#.#.##",
    "#######.##.....##..#.",
    "#.....#.....#..###..#",
    "#.###.#.###.####.##.#",
    "#.###.#.#...###.###..",
    "#.###.#..#..#.....###",
    "#.....#......#..#.###",
    "#######....#.#...##..",
];

const MAGIC_DNS_V3: [&str; 29] = [
    "#######...##..#....#..#######",
    "#.....#...#...##.##.#.#.....#",
    "#.###.#.#..##..##.#...#.###.#",
    "#.###.#.#..###.###....#.###.#",
    "#.###.#.#.....#...###.#.###.#",
    "#.....#.#.####.####.#.#.....#",
    "#######.#.#.#.#.#.#.#.#######",
    "........#####.#.#.#..........",
    "#.#####...###..####.#.#####..",
    "..####.#.#...#.....#..###...#",
    "##..#.#..#.#.###.##....#.....",
    "..###.....#.##......##...#.#.",
    "#..#######.#..#.##.#.....##..",
    ".#.#.#.#.##.#.....#######...#",
    "#.#.#.#.#......#.##.#.##.##..",
    "###..#.#......###.....#.#..#.",
    "#...#.##.####..#####...#.##..",
    "#..#.#.#...#.##.#####.###.#.#",
    "#.#..##.#.#..#####..##.##.#..",
    "#.##...#.#####.##.#..#.##..#.",
    "#..####.#..#..##.#..#####.###",
    "........##......#...#...#####",
    "#######..#.##..#...##.#.###..",
    "#.....#.#..##.#.#.###...#..##",
    "#.###.#.#...#....#..#####.#..",
    "#.###.#.#.###.#.#....#...####",
    "#.###.#.#..##.##.###.#######.",
    "#.....#..##.#...#..##.#.##.#.",
    "#######.#.###....###.####.#..",
];

const DIRECT_IPV4_V4: [&str; 33] = [
    "#######..#......#.###..#..#######",
    "#.....#.##.###.####.#.#.#.#.....#",
    "#.###.#..###...#..#..##...#.###.#",
    "#.###.#.##.#.###.#....#...#.###.#",
    "#.###.#...#.#...#.###..#..#.###.#",
    "#.....#.#.#..#.####.#.....#.....#",
    "#######.#.#.#.#.#.#.#.#.#.#######",
    "............#.##.....###.........",
    "#####.#####.###.##.##.##.#.#.#.#.",
    "....##.#.#........##.#.#####...##",
    "###.#.####.##.##.....##....##....",
    "...#....####...#..#..###.#..#.#..",
    ".#.#..#..#.#.##.##.##.###..##....",
    "##.###..#.#.#.....##...##.##.#.##",
    "##.#.##.##....###...#.#.####.#.#.",
    "..#.##.##.#.#.#.#..###....###.#..",
    "..#..##...#.######..#.......#..#.",
    "####......#.......##..######.#.##",
    "..#.#####.######.#...##.##.###.#.",
    "#.#.#...#..#....#.#####.......#..",
    "..#..##.#.##...####.#.......##.#.",
    "#..###.#.#..##.....#.#######..###",
    "#.#...#.#.#..####.#.##..#....###.",
    "#......###..##.##.#.##....##..#..",
    "#.#..##.#...#.#####.#...######..#",
    "........##.........#.####...#...#",
    "#######.##.##..#..#..#.##.#.####.",
    "#.....#..#.#..###...###.#...#.#..",
    "#.###.#.#.##...####.#...######...",
    "#.###.#.###.###....#.###....#.#..",
    "#.###.#.###..######.#..#####...#.",
    "#.....#.###.##....##.#.#..###.#..",
    "#######.##..#.#####.#...#.#.#..#.",
];
