#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ecc {
    Low,
    Medium,
}

impl Ecc {
    fn format_bits(self) -> u32 {
        match self {
            Ecc::Medium => 0b00,
            Ecc::Low => 0b01,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrCode {
    pub version: u8,
    pub ecc: Ecc,
    pub size: usize,
    modules: Vec<bool>,
}

impl QrCode {
    pub fn encode(data: &[u8]) -> Option<QrCode> {
        Self::encode_with_ecc(data, Ecc::Medium).or_else(|| Self::encode_with_ecc(data, Ecc::Low))
    }

    pub fn encode_with_ecc(data: &[u8], ecc: Ecc) -> Option<QrCode> {
        let (version, spec) = pick_version(data.len(), ecc)?;
        let codewords = build_codewords(data, version, spec)?;
        let size = (version as usize) * 4 + 17;
        let (base, is_func) = build_function_modules(version, size);
        let mut unmasked = base;
        place_data_bits(&mut unmasked, &is_func, size, &codewords);

        let mut best_mask = 0u8;
        let mut best_penalty = u32::MAX;
        let mut best_modules = Vec::new();
        for mask in 0..8u8 {
            let mut cand = unmasked.clone();
            apply_mask(&mut cand, &is_func, size, mask);
            draw_format(&mut cand, size, ecc, mask);
            if version >= 7 {
                draw_version(&mut cand, size, version);
            }
            let p = penalty(&cand, size);
            if p < best_penalty {
                best_penalty = p;
                best_mask = mask;
                best_modules = cand;
            }
        }
        let _ = best_mask;
        Some(QrCode {
            version,
            ecc,
            size,
            modules: best_modules,
        })
    }

    pub fn modules(&self) -> &[bool] {
        &self.modules
    }
}

#[derive(Clone, Copy)]
struct VersionSpec {
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl VersionSpec {
    const fn total_data(self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }
}

const SPEC_M: [VersionSpec; 20] = [
    VersionSpec {
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 16,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data: 28,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 44,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 32,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 43,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data: 27,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data: 31,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data: 38,
        g2_blocks: 2,
        g2_data: 39,
    },
    VersionSpec {
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 43,
        g2_blocks: 1,
        g2_data: 44,
    },
    VersionSpec {
        ec_per_block: 30,
        g1_blocks: 1,
        g1_data: 50,
        g2_blocks: 4,
        g2_data: 51,
    },
    VersionSpec {
        ec_per_block: 22,
        g1_blocks: 6,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    },
    VersionSpec {
        ec_per_block: 22,
        g1_blocks: 8,
        g1_data: 37,
        g2_blocks: 1,
        g2_data: 38,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 4,
        g1_data: 40,
        g2_blocks: 5,
        g2_data: 41,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 5,
        g1_data: 41,
        g2_blocks: 5,
        g2_data: 42,
    },
    VersionSpec {
        ec_per_block: 28,
        g1_blocks: 7,
        g1_data: 45,
        g2_blocks: 3,
        g2_data: 46,
    },
    VersionSpec {
        ec_per_block: 28,
        g1_blocks: 10,
        g1_data: 46,
        g2_blocks: 1,
        g2_data: 47,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 9,
        g1_data: 43,
        g2_blocks: 4,
        g2_data: 44,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 44,
        g2_blocks: 11,
        g2_data: 45,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 41,
        g2_blocks: 13,
        g2_data: 42,
    },
];

const SPEC_L: [VersionSpec; 20] = [
    VersionSpec {
        ec_per_block: 7,
        g1_blocks: 1,
        g1_data: 19,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 34,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 15,
        g1_blocks: 1,
        g1_data: 55,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 20,
        g1_blocks: 1,
        g1_data: 80,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 108,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 20,
        g1_blocks: 2,
        g1_data: 78,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 97,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 30,
        g1_blocks: 2,
        g1_data: 116,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 2,
        g2_data: 69,
    },
    VersionSpec {
        ec_per_block: 20,
        g1_blocks: 4,
        g1_data: 81,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 92,
        g2_blocks: 2,
        g2_data: 93,
    },
    VersionSpec {
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 107,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        ec_per_block: 30,
        g1_blocks: 3,
        g1_data: 115,
        g2_blocks: 1,
        g2_data: 116,
    },
    VersionSpec {
        ec_per_block: 22,
        g1_blocks: 5,
        g1_data: 87,
        g2_blocks: 1,
        g2_data: 88,
    },
    VersionSpec {
        ec_per_block: 24,
        g1_blocks: 5,
        g1_data: 98,
        g2_blocks: 1,
        g2_data: 99,
    },
    VersionSpec {
        ec_per_block: 28,
        g1_blocks: 1,
        g1_data: 107,
        g2_blocks: 5,
        g2_data: 108,
    },
    VersionSpec {
        ec_per_block: 30,
        g1_blocks: 5,
        g1_data: 120,
        g2_blocks: 1,
        g2_data: 121,
    },
    VersionSpec {
        ec_per_block: 28,
        g1_blocks: 3,
        g1_data: 113,
        g2_blocks: 4,
        g2_data: 114,
    },
    VersionSpec {
        ec_per_block: 28,
        g1_blocks: 3,
        g1_data: 107,
        g2_blocks: 5,
        g2_data: 108,
    },
];

fn pick_version(byte_len: usize, ecc: Ecc) -> Option<(u8, VersionSpec)> {
    let table = match ecc {
        Ecc::Medium => &SPEC_M,
        Ecc::Low => &SPEC_L,
    };
    for (idx, &spec) in table.iter().enumerate() {
        let version = (idx + 1) as u8;
        let count_bits = if version <= 9 { 8 } else { 16 };
        let needed_bits = 4 + count_bits + byte_len * 8;
        if needed_bits <= spec.total_data() * 8 {
            return Some((version, spec));
        }
    }
    None
}

struct BitBuf {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuf {
    fn new() -> Self {
        BitBuf {
            bytes: Vec::new(),
            bit_len: 0,
        }
    }

    fn push(&mut self, value: u32, count: usize) {
        for i in (0..count).rev() {
            let bit = ((value >> i) & 1) as u8;
            let byte_idx = self.bit_len / 8;
            let shift = 7 - (self.bit_len % 8);
            if byte_idx == self.bytes.len() {
                self.bytes.push(0);
            }
            self.bytes[byte_idx] |= bit << shift;
            self.bit_len += 1;
        }
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            r ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    r
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        *rem.last_mut().unwrap() = 0;
        for (r, &g) in rem.iter_mut().zip(gen.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn build_codewords(data: &[u8], version: u8, spec: VersionSpec) -> Option<Vec<u8>> {
    let total_data = spec.total_data();
    let count_bits = if version <= 9 { 8 } else { 16 };
    let mut bits = BitBuf::new();

    bits.push(0b0100, 4);
    bits.push(data.len() as u32, count_bits);
    for &b in data {
        bits.push(u32::from(b), 8);
    }
    let capacity_bits = total_data * 8;
    if bits.bit_len > capacity_bits {
        return None;
    }
    let term = (capacity_bits - bits.bit_len).min(4);
    bits.push(0, term);
    let rem_bits = bits.bit_len % 8;
    if rem_bits != 0 {
        bits.push(0, 8 - rem_bits);
    }
    let mut pad = 0xECu8;
    while bits.bytes.len() < total_data {
        bits.bytes.push(pad);
        pad = if pad == 0xEC { 0x11 } else { 0xEC };
    }

    let gen = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let block = &bits.bytes[offset..offset + spec.g1_data];
        offset += spec.g1_data;
        ec_blocks.push(rs_remainder(block, &gen));
        data_blocks.push(block);
    }
    for _ in 0..spec.g2_blocks {
        let block = &bits.bytes[offset..offset + spec.g2_data];
        offset += spec.g2_data;
        ec_blocks.push(rs_remainder(block, &gen));
        data_blocks.push(block);
    }

    let max_data = spec.g1_data.max(spec.g2_data);
    let mut out =
        Vec::with_capacity(total_data + (spec.g1_blocks + spec.g2_blocks) * spec.ec_per_block);
    for i in 0..max_data {
        for block in &data_blocks {
            if let Some(&b) = block.get(i) {
                out.push(b);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            out.push(ec[i]);
        }
    }
    Some(out)
}

fn alignment_centers(version: u8) -> &'static [usize] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        11 => &[6, 30, 54],
        12 => &[6, 32, 58],
        13 => &[6, 34, 62],
        14 => &[6, 26, 46, 66],
        15 => &[6, 26, 48, 70],
        16 => &[6, 26, 50, 74],
        17 => &[6, 30, 54, 78],
        18 => &[6, 30, 56, 82],
        19 => &[6, 30, 58, 86],
        20 => &[6, 34, 62, 90],
        _ => &[],
    }
}

fn set_func(
    modules: &mut [bool],
    is_func: &mut [bool],
    size: usize,
    x: usize,
    y: usize,
    dark: bool,
) {
    let idx = y * size + x;
    modules[idx] = dark;
    is_func[idx] = true;
}

fn build_function_modules(version: u8, size: usize) -> (Vec<bool>, Vec<bool>) {
    let mut modules = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    for i in 0..size {
        set_func(&mut modules, &mut is_func, size, 6, i, i % 2 == 0);
        set_func(&mut modules, &mut is_func, size, i, 6, i % 2 == 0);
    }

    let finders = [
        (3isize, 3isize),
        (size as isize - 4, 3),
        (3, size as isize - 4),
    ];
    for (cx, cy) in finders {
        for dy in -4..=4 {
            for dx in -4..=4 {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                    continue;
                }
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_func(
                    &mut modules,
                    &mut is_func,
                    size,
                    x as usize,
                    y as usize,
                    dark,
                );
            }
        }
    }

    let centers = alignment_centers(version);
    for (i, &cy) in centers.iter().enumerate() {
        for (j, &cx) in centers.iter().enumerate() {
            let corner = (i == 0 && j == 0)
                || (i == 0 && j + 1 == centers.len())
                || (i + 1 == centers.len() && j == 0);
            if corner {
                continue;
            }
            for dy in -2isize..=2 {
                for dx in -2isize..=2 {
                    let dist = dx.abs().max(dy.abs());
                    let dark = dist != 1;
                    set_func(
                        &mut modules,
                        &mut is_func,
                        size,
                        (cx as isize + dx) as usize,
                        (cy as isize + dy) as usize,
                        dark,
                    );
                }
            }
        }
    }

    for i in 0..=8 {
        if i != 6 {
            set_func(&mut modules, &mut is_func, size, i, 8, false);
            set_func(&mut modules, &mut is_func, size, 8, i, false);
        }
    }
    for i in 0..8 {
        set_func(&mut modules, &mut is_func, size, size - 1 - i, 8, false);
        set_func(&mut modules, &mut is_func, size, 8, size - 1 - i, false);
    }

    set_func(&mut modules, &mut is_func, size, 8, size - 8, true);

    if version >= 7 {
        for i in 0..18 {
            let a = size - 11 + (i % 3);
            let b = i / 3;
            set_func(&mut modules, &mut is_func, size, a, b, false);
            set_func(&mut modules, &mut is_func, size, b, a, false);
        }
    }

    (modules, is_func)
}

fn place_data_bits(modules: &mut [bool], is_func: &[bool], size: usize, codewords: &[u8]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size as isize) - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (y / 2 + x / 3) % 2 == 0,
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
        7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
        _ => false,
    }
}

fn apply_mask(modules: &mut [bool], is_func: &[bool], size: usize, mask: u8) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if !is_func[idx] && mask_bit(mask, x, y) {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn format_bits(ecc: Ecc, mask: u8) -> u32 {
    let data = (ecc.format_bits() << 3) | u32::from(mask);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    ((data << 10) | rem) ^ 0x5412
}

fn draw_format(modules: &mut [bool], size: usize, ecc: Ecc, mask: u8) {
    let bits = format_bits(ecc, mask);
    let bit = |i: u32| ((bits >> i) & 1) != 0;

    for i in 0..6 {
        modules[8 * size + i] = bit(14 - i as u32);
    }
    modules[8 * size + 7] = bit(8);
    modules[8 * size + 8] = bit(7);
    modules[7 * size + 8] = bit(6);
    for i in 0..6 {
        modules[(5 - i) * size + 8] = bit(5 - i as u32);
    }

    for i in 0..7 {
        modules[(size - 1 - i) * size + 8] = bit(14 - i as u32);
    }
    for i in 0..8 {
        modules[8 * size + (size - 8 + i)] = bit(7 - i as u32);
    }
    modules[(size - 8) * size + 8] = true;
}

fn version_bits(version: u8) -> u32 {
    let mut rem = u32::from(version);
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    (u32::from(version) << 12) | rem
}

fn draw_version(modules: &mut [bool], size: usize, version: u8) {
    let bits = version_bits(version);
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;

        modules[b * size + a] = dark;
        modules[a * size + b] = dark;
    }
}

fn penalty(modules: &[bool], size: usize) -> u32 {
    let mut score = 0u32;
    let at = |x: usize, y: usize| modules[y * size + x];

    for y in 0..size {
        let mut run_color = at(0, y);
        let mut run_len = 1u32;
        for x in 1..size {
            let c = at(x, y);
            if c == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += run_len - 2;
                }
                run_color = c;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += run_len - 2;
        }
    }
    for x in 0..size {
        let mut run_color = at(x, 0);
        let mut run_len = 1u32;
        for y in 1..size {
            let c = at(x, y);
            if c == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += run_len - 2;
                }
                run_color = c;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += run_len - 2;
        }
    }

    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = at(x, y);
            if c == at(x + 1, y) && c == at(x, y + 1) && c == at(x + 1, y + 1) {
                score += 3;
            }
        }
    }

    const P1: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const P2: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for y in 0..size {
        for x in 0..=size - 11 {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let c = at(x + k, y);
                m1 &= c == P1[k];
                m2 &= c == P2[k];
            }
            if m1 || m2 {
                score += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size - 11 {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let c = at(x, y + k);
                m1 &= c == P1[k];
                m2 &= c == P2[k];
            }
            if m1 || m2 {
                score += 40;
            }
        }
    }

    let dark = modules.iter().filter(|&&m| m).count() as i32;
    let total = (size * size) as i32;
    let k = ((dark * 20 - total * 10).abs() + total - 1) / total;
    score + (k.saturating_sub(1) as u32) * 10
}
