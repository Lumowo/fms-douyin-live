//! Edge 语音服务的 `Sec-MS-GEC` 签名（v2 格式：`CS64-SHA256`）。
//!
//! 微软用一个改造过的 SHA256 + 自定义混淆摘要拦非 Edge 客户端，标准 sha256 算出来的值
//! 会被判 403/503。这里按官方实现逐行移植，并用固定输入做对照测试锁死行为。

const MASK: u64 = 0xFFFF_FFFF;
const WIN_EPOCH: i64 = 11_644_473_600;

const SHA256_INITIAL: [u32; 8] = [
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
];

const SHA256_STATE: [u32; 8] = [
    0xFD9FBEA2, 0x91243CE7, 0xBE499094, 0xCD2E1E0A, 0x6C006F49, 0x04BD35AB, 0xFEB0A7E4, 0x03EFFBD2,
];

const SHA256_SCHEDULE: [u32; 14] = [
    0xEB24BF9E, 0x1558691F, 0xA0C09EE2, 0x0CFA32BA, 0xA622EE8C, 0xD1DD9491, 0xC0DD25A0, 0xF9E70AB6,
    0xF0C31573, 0x7058CE4E, 0x7188E606, 0x00E5AB33, 0xD258B060, 0x72766564,
];

const SHA256_ROUND: [u32; 64] = [
    0x428A2F98, 0x71374491, 0xB5C0FBCF, 0xE9B5DBA5, 0x3956C25B, 0x59F111F1, 0x923F82A4, 0xAB1C5ED5,
    0xD807AA98, 0x12835B01, 0x243185BE, 0x550C7DC3, 0x72BE5D74, 0x80DEB1FE, 0x9BDC06A7, 0xC19BF174,
    0xE49B69C1, 0xEFBE4786, 0x0FC19DC6, 0x240CA1CC, 0x2DE92C6F, 0x4A7484AA, 0x5CB0A9DC, 0x76F988DA,
    0x983E5152, 0xA831C66D, 0xB00327C8, 0xBF597FC7, 0xC6E00BF3, 0xD5A79147, 0x06CA6351, 0x14292967,
    0x27B70A85, 0x2E1B2138, 0x4D2C6DFC, 0x53380D13, 0x650A7354, 0x766A0ABB, 0x81C2C92E, 0x92722C85,
    0xA2BFE8A1, 0xA81A664B, 0xC24B8B70, 0xC76C51A3, 0xD192E819, 0xD6990624, 0xF40E3585, 0x106AA070,
    0x19A4C116, 0x1E376C08, 0x2748774C, 0x34B0BCB5, 0x391C0CB3, 0x4ED8AA4A, 0x5B9CCA4F, 0x682E6FF3,
    0x748F82EE, 0x78A5636F, 0x84C87814, 0x8CC70208, 0x90BEFFFA, 0xA4506CEB, 0xBEF9A3F7, 0xC67178F2,
];

const SHA256_ADJUSTMENT: u32 = 0xC9DC06A7;
const SIGMA0_ADJUSTMENT: u32 = 0x059C_0B80;
const SIGMA1_ADJUSTMENT: u32 = 0x000B_92C0;

const CS64_COEFFICIENTS: [(u32, u32); 14] = [
    (0xE82E91B1, 0xB32700D0),
    (0x44DE24C6, 0x88DFF51D),
    (0x3BEB65BC, 0x29514038),
    (0xC89C5933, 0xB328CBDF),
    (0x8D1EC211, 0xD405B4D5),
    (0x314EF5D5, 0x26E55F3C),
    (0xE92491B1, 0x607801C6),
    (0xF0A5B9D5, 0x82B2C1FB),
    (0x06064CF3, 0xFA51A3DA),
    (0xDA79FA60, 0x207CC464),
    (0xBED20560, 0x3C3C74F3),
    (0x89F9C9F8, 0xD2D14B61),
    (0x35FA38C6, 0xBB04A2C1),
    (0xCB49E3C6, 0xC5626167),
];
const CS64_FACTOR: u32 = 0x82893933;
const CS64_ADJUSTMENT0: u32 = 0xF2F90B1A;
const CS64_ADJUSTMENT1: u32 = 0x0B1A_0000;

const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";

fn rol16(value: u32) -> u32 {
    value.rotate_left(16)
}

fn words_le4_even(data: &[u8]) -> Vec<u32> {
    let mut padded = data.to_vec();
    while padded.len() % 4 != 0 {
        padded.push(0);
    }
    if padded.is_empty() {
        return Vec::new();
    }
    let mut words: Vec<u32> = padded
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if words.len() % 2 != 0 {
        words.push(0);
    }
    words
}

fn sigma0(value: u32) -> u32 {
    (value >> 7) ^ (value << 25) ^ (value >> 18) ^ (value << 14) ^ (value >> 3)
}

fn sigma1(value: u32) -> u32 {
    (value >> 17) ^ (value << 15) ^ (value >> 19) ^ (value << 13) ^ (value >> 10)
}

fn block_constants() -> [u32; 64] {
    let mut k = SHA256_ROUND;
    k[14] = SHA256_ADJUSTMENT;
    k
}

fn rots(rot: u64) -> u64 {
    (rot >> 6) ^ (rot >> 11) ^ (rot >> 25)
}

fn rota(rot: u64) -> u64 {
    (rot >> 2) ^ (rot >> 13) ^ (rot >> 22)
}

fn sha256_rounds(state: [u32; 8], words: &[u32; 64], first_round: usize) -> [u32; 8] {
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
        state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7],
    );
    let constants = if first_round == 14 {
        block_constants()
    } else {
        SHA256_ROUND
    };
    let aligned = std::cmp::min(64, ((first_round + 7) / 8) * 8);

    let mut index = first_round;
    while index < aligned {
        let rot_e = (e as u64) * 0x1_0000_0001;
        let rot_a = (a as u64) * 0x1_0000_0001;
        let t1 = h as u64
            + rots(rot_e)
            + ((g ^ (e & (f ^ g))) as u64)
            + constants[index] as u64
            + words[index] as u64;
        let t2 = rota(rot_a) + (((a & b) | (c & (a | b))) as u64);
        let next_a = ((t1 + t2) & MASK) as u32;
        let next_d = ((d as u64 + t1) & MASK) as u32;
        let (oa, ob, oc, oe, of, og) = (a, b, c, e, f, g);
        a = next_a;
        b = oa;
        c = ob;
        d = oc;
        e = next_d;
        f = oe;
        g = of;
        h = og;
        index += 1;
    }

    while index < 64 {
        // 每 8 轮寄存器名归位一次，所以按 8 个一段展开
        let rot_e = (e as u64) * 0x1_0000_0001;
        let rot_a = (a as u64) * 0x1_0000_0001;
        let t1 = h as u64
            + rots(rot_e)
            + ((g ^ (e & (f ^ g))) as u64)
            + constants[index] as u64
            + words[index] as u64;
        d = ((d as u64 + t1) & MASK) as u32;
        h = ((t1 + rota(rot_a) + (((a & b) | (c & (a | b))) as u64)) & MASK) as u32;

        let rot_e = (d as u64) * 0x1_0000_0001;
        let rot_a = (h as u64) * 0x1_0000_0001;
        let t1 = g as u64
            + rots(rot_e)
            + ((f ^ (d & (e ^ f))) as u64)
            + constants[index + 1] as u64
            + words[index + 1] as u64;
        c = ((c as u64 + t1) & MASK) as u32;
        g = ((t1 + rota(rot_a) + (((h & a) | (b & (h | a))) as u64)) & MASK) as u32;

        let rot_e = (c as u64) * 0x1_0000_0001;
        let rot_a = (g as u64) * 0x1_0000_0001;
        let t1 = f as u64
            + rots(rot_e)
            + ((e ^ (c & (d ^ e))) as u64)
            + constants[index + 2] as u64
            + words[index + 2] as u64;
        b = ((b as u64 + t1) & MASK) as u32;
        f = ((t1 + rota(rot_a) + (((g & h) | (a & (g | h))) as u64)) & MASK) as u32;

        let rot_e = (b as u64) * 0x1_0000_0001;
        let rot_a = (f as u64) * 0x1_0000_0001;
        let t1 = e as u64
            + rots(rot_e)
            + ((d ^ (b & (c ^ d))) as u64)
            + constants[index + 3] as u64
            + words[index + 3] as u64;
        a = ((a as u64 + t1) & MASK) as u32;
        e = ((t1 + rota(rot_a) + (((f & g) | (h & (f | g))) as u64)) & MASK) as u32;

        let rot_e = (a as u64) * 0x1_0000_0001;
        let rot_a = (e as u64) * 0x1_0000_0001;
        let t1 = d as u64
            + rots(rot_e)
            + ((c ^ (a & (b ^ c))) as u64)
            + constants[index + 4] as u64
            + words[index + 4] as u64;
        h = ((h as u64 + t1) & MASK) as u32;
        d = ((t1 + rota(rot_a) + (((e & f) | (g & (e | f))) as u64)) & MASK) as u32;

        let rot_e = (h as u64) * 0x1_0000_0001;
        let rot_a = (d as u64) * 0x1_0000_0001;
        let t1 = c as u64
            + rots(rot_e)
            + ((b ^ (h & (a ^ b))) as u64)
            + constants[index + 5] as u64
            + words[index + 5] as u64;
        g = ((g as u64 + t1) & MASK) as u32;
        c = ((t1 + rota(rot_a) + (((d & e) | (f & (d | e))) as u64)) & MASK) as u32;

        let rot_e = (g as u64) * 0x1_0000_0001;
        let rot_a = (c as u64) * 0x1_0000_0001;
        let t1 = b as u64
            + rots(rot_e)
            + ((a ^ (g & (h ^ a))) as u64)
            + constants[index + 6] as u64
            + words[index + 6] as u64;
        f = ((f as u64 + t1) & MASK) as u32;
        b = ((t1 + rota(rot_a) + (((c & d) | (e & (c | d))) as u64)) & MASK) as u32;

        let rot_e = (f as u64) * 0x1_0000_0001;
        let rot_a = (b as u64) * 0x1_0000_0001;
        let t1 = a as u64
            + rots(rot_e)
            + ((h ^ (f & (g ^ h))) as u64)
            + constants[index + 7] as u64
            + words[index + 7] as u64;
        e = ((e as u64 + t1) & MASK) as u32;
        a = ((t1 + rota(rot_a) + (((b & c) | (d & (b | c))) as u64)) & MASK) as u32;

        index += 8;
    }

    [a, b, c, d, e, f, g, h]
}

fn expand_schedule(words: &mut Vec<u32>, first_word: usize) {
    for index in first_word..64 {
        let x = words[index - 2];
        let y = words[index - 15];
        let s1 = sigma1(x);
        let s0 = sigma0(y);
        let value = (s1 as u64 + words[index - 7] as u64 + s0 as u64 + words[index - 16] as u64)
            & MASK;
        words.push(value as u32);
    }
}

fn sha256_init(data: &[u8]) -> [u32; 8] {
    let mut words: Vec<u32> = vec![0; 14];
    words.push(u32::from_be_bytes([0, data[0], data[1], data[2]]));
    words.push(u32::from_be_bytes([data[3], data[4], data[5], data[6]]));

    for index in 16..30 {
        let mut value = SHA256_SCHEDULE[index - 16] as u64;
        if index - 2 >= 14 {
            let base = sigma1(words[index - 2]);
            value += if index == 16 {
                (base ^ SIGMA1_ADJUSTMENT) as u64
            } else {
                base as u64
            };
        }
        if index - 7 >= 14 {
            value += words[index - 7] as u64;
        }
        if index - 15 >= 14 {
            let base = sigma0(words[index - 15]);
            value += if index == 29 {
                (base ^ SIGMA0_ADJUSTMENT) as u64
            } else {
                base as u64
            };
        }
        words.push((value & MASK) as u32);
    }

    let tail = sigma1(words[28]) as u64
        + words[23] as u64
        + sigma0(words[15]) as u64
        + words[14] as u64
        + SHA256_ADJUSTMENT as u64
        - SHA256_ROUND[14] as u64;
    words.push((tail & MASK) as u32);

    let mut all = words;
    expand_schedule(&mut all, 31);
    let mut block = [0u32; 64];
    block.copy_from_slice(&all[..64]);
    let working = sha256_rounds(SHA256_STATE, &block, 14);
    let mut out = [0u32; 8];
    for i in 0..8 {
        out[i] = (SHA256_INITIAL[i] as u64 + working[i] as u64 & MASK) as u32;
    }
    out
}

fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let length = 57 + data.len();
    let mut padded = data[7..].to_vec();
    padded.push(0x80);
    let zeros = (55usize.wrapping_sub(length)) % 64;
    padded.extend(std::iter::repeat(0).take(zeros));
    padded.extend_from_slice(&((length as u64) * 8).to_be_bytes());

    let mut state = sha256_init(&data[..7]);
    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 64];
        for i in 0..16 {
            words[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let mut vec = words[..16].to_vec();
        expand_schedule(&mut vec, 16);
        for i in 0..64 {
            words[i] = vec[i];
        }
        let working = sha256_rounds(state, &words, 0);
        for i in 0..8 {
            state[i] = ((state[i] as u64 + working[i] as u64) & MASK) as u32;
        }
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&state[i].to_be_bytes());
    }
    out
}

fn cs64_digest(data: &[u8], digest: &[u8; 32]) -> (u32, u32) {
    let mut key_a = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) | 1;
    let mut key_b = u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]]) | 1;
    key_a |= 0;
    key_b |= 0;

    let factors = [
        key_a.wrapping_mul(CS64_FACTOR),
        key_b.wrapping_mul(CS64_FACTOR),
    ];

    let mut terms: Vec<u32> = CS64_COEFFICIENTS
        .iter()
        .enumerate()
        .map(|(index, (coefficient, _))| coefficient.wrapping_mul(factors[index % 2]))
        .collect();
    let mut offsets: Vec<u32> = CS64_COEFFICIENTS.iter().map(|(_, offset)| *offset).collect();

    let mut prefixed = Vec::with_capacity(data.len() + 1);
    prefixed.push(0u8);
    prefixed.extend_from_slice(data);
    for (index, word) in words_le4_even(&prefixed).into_iter().enumerate() {
        let key = if index % 2 == 0 { key_a } else { key_b };
        let mut term = word.wrapping_mul(key);
        let mut offset = rol16(word).wrapping_mul(if index % 2 == 0 {
            0xEF0569FB
        } else {
            0xC31713DB
        });
        if index == 0 {
            term = term.wrapping_add(CS64_ADJUSTMENT0.wrapping_mul(factors[0]));
            offset = offset.wrapping_add(CS64_ADJUSTMENT1);
        }
        terms.push(term);
        offsets.push(offset);
    }

    let (mut swap_acc, mut swap_last, mut state, mut acc) = (0u32, 0u32, 0u32, 0u32);
    let mut index = 0;
    while index < terms.len() {
        let (x, y) = (terms[index], terms[index + 1]);

        let t = rol16(offsets[index].wrapping_add(x));
        let q = t.wrapping_mul(0x76F50F34);
        swap_acc = swap_acc.wrapping_add(rol16(q).wrapping_mul(0xC3EFEA97).wrapping_add(q));

        let t = rol16(offsets[index + 1].wrapping_add(y));
        let q = t.wrapping_mul(0x1881CE3C);
        swap_last = rol16(q).wrapping_mul(0x35BD1EC9).wrapping_add(q);
        swap_acc = swap_acc.wrapping_add(swap_last);

        state = state.wrapping_mul(key_a).wrapping_add(x);
        state = rol16(state).wrapping_mul(0xCF98B111);
        state = rol16(state).wrapping_mul(0x87085B9F);
        state = rol16(state).wrapping_mul(0x12CEB96D);
        state = rol16(state).wrapping_mul(0x257E1D83);
        acc = acc.wrapping_add(state);

        let mut t = state.wrapping_mul(key_b).wrapping_add(y);
        t = rol16(t).wrapping_mul(0xA27416F5);
        t = rol16(t).wrapping_mul(0xD38396FF);
        state = rol16(rol16(t).wrapping_mul(0x7C932B89)).wrapping_mul(0xBFA49F69);
        acc = acc.wrapping_add(state);

        index += 2;
    }

    (swap_last ^ state, swap_acc ^ acc)
}

fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// v2 签名：`<CS64 16 位>-<SHA256 64 位>`。
pub fn token_for(unix_seconds: i64) -> String {
    let mut ticks = unix_seconds + WIN_EPOCH;
    ticks -= ticks.rem_euclid(300);
    let material = format!("{}{}", (ticks as u64) * 10_000_000, TRUSTED_CLIENT_TOKEN);
    let bytes = material.as_bytes();
    let digest = sha256_digest(bytes);
    let (a, b) = cs64_digest(bytes, &digest);
    let mut cs = Vec::with_capacity(8);
    cs.extend_from_slice(&a.to_le_bytes());
    cs.extend_from_slice(&b.to_le_bytes());
    format!("{}-{}", hex_upper(&cs), hex_upper(&digest))
}

/// 当前时刻的签名。
pub fn token_now() -> String {
    token_for(chrono::Utc::now().timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_official_vectors() {
        // 这两组值取自 edge-tts 7.4.2 的 generate_sec_ms_gec_v2
        assert_eq!(
            token_for(1_700_000_000),
            "2CD23A2CA0B2595A-F3C846C370E05F9CC83ACC5F995C5F5D87A4D0F14CE8936A0F902E64099E38A2"
        );
        assert_eq!(
            token_for(1_764_892_800),
            "F8CA5259CB94B623-E11BA700E3FE349234FFF9B57F23FB498E0EEBF21F9986674EB6AD393BD30103"
        );
    }

    #[test]
    fn token_shape() {
        let t = token_now();
        let parts: Vec<&str> = t.split('-').collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].len(), 16);
        assert_eq!(parts[1].len(), 64);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    }
}