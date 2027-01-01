//! SHA-256, HMAC, X25519 and ChaCha20-Poly1305 without allocation, in constant time where secrets are involved.
//!
//! Follows FIPS 180-4, RFC 2104, RFC 7748 and RFC 8439. The tests use the vectors of these documents.

pub type Key = [u8; 32];

/// Compares without telling through its duration where the difference is.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && core::hint::black_box(a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y))) == 0
}

// SHA-256 and HMAC

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        let state = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ];
        Self { state, block: [0; 64], len: 0 }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.block[(self.len % 64) as usize] = b;
            self.len += 1;
            if self.len % 64 == 0 {
                self.compress();
            }
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.len % 64 != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0; 32];
        for (o, s) in out.chunks_exact_mut(4).zip(self.state) {
            o.copy_from_slice(&s.to_be_bytes());
        }
        out
    }

    fn compress(&mut self) {
        let mut w = [0u32; 64];
        for (word, b) in w.iter_mut().zip(self.block.chunks_exact(4)) {
            *word = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..64 {
            let (x, y) = (w[i - 15], w[i - 2]);
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(choice).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    parts.iter().for_each(|p| hash.update(p));
    hash.finish()
}

/// HMAC-SHA-256.
pub fn hmac(key: &Key, parts: &[&[u8]]) -> [u8; 32] {
    let pad = |with: u8| {
        let mut block = [with; 64];
        block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
        let mut hash = Sha256::new();
        hash.update(&block);
        hash
    };
    let mut inner = pad(0x36);
    parts.iter().for_each(|p| inner.update(p));
    let mut outer = pad(0x5c);
    outer.update(&inner.finish());
    outer.finish()
}

// X25519

/// Element of the field modulo 2^255 - 19 in five limbs of 51 bits.
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const LIMB: u64 = (1 << 51) - 1;

impl Fe {
    const ZERO: Self = Self([0; 5]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    fn from_bytes(b: &[u8; 32]) -> Self {
        let load = |i: usize| u64::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3], b[i + 4], b[i + 5], b[i + 6], b[i + 7]]);
        Self([load(0) & LIMB, load(6) >> 3 & LIMB, load(12) >> 6 & LIMB, load(19) >> 1 & LIMB, load(24) >> 12 & LIMB])
    }

    /// Brings every limb below 2^52.
    fn carry(self) -> Self {
        let [mut a, mut b, mut c, mut d, mut e] = self.0;
        b += a >> 51;
        c += b >> 51;
        d += c >> 51;
        e += d >> 51;
        a = (a & LIMB) + 19 * (e >> 51);
        Self([a, b & LIMB, c & LIMB, d & LIMB, e & LIMB])
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut h = self.carry().carry().0;
        // 1 when the value is at least 2^255 - 19, else 0
        let q = h.iter().fold(19, |q, limb| (limb + q) >> 51);
        h[0] += 19 * q;
        for i in 0..4 {
            h[i + 1] += h[i] >> 51;
            h[i] &= LIMB;
        }
        h[4] &= LIMB;
        let words = [
            h[0] | h[1] << 51,
            h[1] >> 13 | h[2] << 38,
            h[2] >> 26 | h[3] << 25,
            h[3] >> 39 | h[4] << 12,
        ];
        let mut out = [0; 32];
        for (o, w) in out.chunks_exact_mut(8).zip(words) {
            o.copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    fn add(self, other: Self) -> Self {
        Self(core::array::from_fn(|i| self.0[i] + other.0[i]))
    }

    fn sub(self, other: Self) -> Self {
        // Adding 16 times the modulus keeps every limb positive.
        const FIRST: u64 = 16 * (LIMB - 18);
        const REST: u64 = 16 * LIMB;
        Self(core::array::from_fn(|i| self.0[i] + if i == 0 { FIRST } else { REST } - other.0[i])).carry()
    }

    fn mul(self, other: Self) -> Self {
        let m = |x: u64, y: u64| x as u128 * y as u128;
        let (a, b) = (self.0, other.0);
        let w: [u64; 5] = core::array::from_fn(|i| b[i] * 19);
        let mut t = [
            m(a[0], b[0]) + m(a[1], w[4]) + m(a[2], w[3]) + m(a[3], w[2]) + m(a[4], w[1]),
            m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], w[4]) + m(a[3], w[3]) + m(a[4], w[2]),
            m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], w[4]) + m(a[4], w[3]),
            m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], w[4]),
            m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]),
        ];
        for i in 0..4 {
            t[i + 1] += t[i] >> 51;
        }
        let mut out: [u64; 5] = core::array::from_fn(|i| t[i] as u64 & LIMB);
        out[0] += (t[4] >> 51) as u64 * 19;
        out[1] += out[0] >> 51;
        out[0] &= LIMB;
        Self(out)
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    /// Raises to the power of 2^255 - 21, whose bits are all 1 except bits 2 and 4.
    fn invert(self) -> Self {
        (0..254).rev().fold(self, |r, bit| if bit == 2 || bit == 4 { r.square() } else { r.square().mul(self) })
    }

    fn swap(a: &mut Self, b: &mut Self, yes: u64) {
        let mask = core::hint::black_box(0u64.wrapping_sub(yes));
        for (x, y) in a.0.iter_mut().zip(&mut b.0) {
            let t = mask & (*x ^ *y);
            *x ^= t;
            *y ^= t;
        }
    }
}

pub fn x25519(secret: &Key, point: &Key) -> Key {
    let mut k = *secret;
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    let x1 = Fe::from_bytes(point);
    let (mut x2, mut z2, mut x3, mut z3) = (Fe::ONE, Fe::ZERO, x1, Fe::ONE);
    let mut swapped = 0;
    for t in (0..255).rev() {
        let bit = (k[t / 8] >> (t % 8) & 1) as u64;
        Fe::swap(&mut x2, &mut x3, swapped ^ bit);
        Fe::swap(&mut z2, &mut z3, swapped ^ bit);
        swapped = bit;
        let (a, b) = (x2.add(z2), x2.sub(z2));
        let (aa, bb) = (a.square(), b.square());
        let e = aa.sub(bb);
        let (da, cb) = (x3.sub(z3).mul(a), x3.add(z3).mul(b));
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(e.mul(Fe([121_665, 0, 0, 0, 0]))));
    }
    Fe::swap(&mut x2, &mut x3, swapped);
    Fe::swap(&mut z2, &mut z3, swapped);
    x2.mul(z2.invert()).to_bytes()
}

pub fn x25519_public(secret: &Key) -> Key {
    let mut base = [0; 32];
    base[0] = 9;
    x25519(secret, &base)
}

// ChaCha20-Poly1305

const M44: u64 = (1 << 44) - 1;
const M42: u64 = (1 << 42) - 1;

fn chacha20_block(key: &Key, nonce: &[u8; 12], counter: u32) -> [u8; 64] {
    let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    let mut start = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574, 0, 0, 0, 0, 0, 0, 0, 0, counter, 0, 0, 0];
    (0..8).for_each(|i| start[4 + i] = word(key, i));
    (0..3).for_each(|i| start[13 + i] = word(nonce, i));
    let mut s = start;
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(7);
    };
    for _ in 0..10 {
        for i in 0..4 {
            quarter(i, i + 4, i + 8, i + 12);
        }
        for i in 0..4 {
            quarter(i, (i + 1) % 4 + 4, (i + 2) % 4 + 8, (i + 3) % 4 + 12);
        }
    }
    let mut out = [0; 64];
    for (o, (a, b)) in out.chunks_exact_mut(4).zip(s.iter().zip(start)) {
        o.copy_from_slice(&a.wrapping_add(b).to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &Key, nonce: &[u8; 12], data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        let stream = chacha20_block(key, nonce, i as u32 + 1);
        chunk.iter_mut().zip(stream).for_each(|(d, s)| *d ^= s);
    }
}

fn poly1305(key: &[u8], aad: &[u8], data: &[u8]) -> [u8; 16] {
    let word = |b: &[u8], i: usize| {
        u64::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3], b[i + 4], b[i + 5], b[i + 6], b[i + 7]])
    };
    let split = |t0: u64, t1: u64| [t0 & M44, (t0 >> 44 | t1 << 20) & M44, t1 >> 24 & M42];
    let [r0, r1, r2] = split(word(key, 0) & 0x0fff_fffc_0fff_ffff, word(key, 8) & 0x0fff_fffc_0fff_fffc);
    let (s1, s2) = (r1 * 20, r2 * 20);
    let mut h = [0u64; 3];
    let mut block = |b: &[u8]| {
        let mut padded = [0; 16];
        padded[..b.len()].copy_from_slice(b);
        let t = split(word(&padded, 0), word(&padded, 8));
        let m = |x: u64, y: u64| x as u128 * y as u128;
        let (h0, h1, h2) = (h[0] + t[0], h[1] + t[1], h[2] + (t[2] | 1 << 40));
        let d0 = m(h0, r0) + m(h1, s2) + m(h2, s1);
        let d1 = m(h0, r1) + m(h1, r0) + m(h2, s2) + (d0 >> 44);
        let d2 = m(h0, r2) + m(h1, r1) + m(h2, r0) + (d1 >> 44);
        let low = (d0 as u64 & M44) + (d2 >> 42) as u64 * 5;
        h = [low & M44, (d1 as u64 & M44) + (low >> 44), d2 as u64 & M42];
    };
    aad.chunks(16).for_each(&mut block);
    data.chunks(16).for_each(&mut block);
    let mut lengths = [0; 16];
    lengths[..8].copy_from_slice(&(aad.len() as u64).to_le_bytes());
    lengths[8..].copy_from_slice(&(data.len() as u64).to_le_bytes());
    block(&lengths);

    let [mut h0, mut h1, mut h2] = h;
    for _ in 0..2 {
        h2 += h1 >> 44;
        h1 &= M44;
        h0 += (h2 >> 42) * 5;
        h2 &= M42;
        h1 += h0 >> 44;
        h0 &= M44;
    }
    // Subtract the modulus when the value is not smaller.
    let g0 = h0 + 5;
    let g1 = h1 + (g0 >> 44);
    let g2 = (h2 + (g1 >> 44)).wrapping_sub(1 << 42);
    let keep = 0u64.wrapping_sub(g2 >> 63);
    h0 = h0 & keep | g0 & M44 & !keep;
    h1 = h1 & keep | g1 & M44 & !keep;
    h2 = h2 & keep | g2 & !keep;
    let value = (h0 as u128).wrapping_add((h1 as u128) << 44).wrapping_add((h2 as u128) << 88);
    let pad = word(key, 16) as u128 | (word(key, 24) as u128) << 64;
    value.wrapping_add(pad).to_le_bytes()
}

pub const TAG_SIZE: usize = 16;

/// Encrypts `data` in place and returns the tag that protects it and `aad`. A nonce must never repeat for a key.
pub fn seal(key: &Key, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; TAG_SIZE] {
    chacha20_xor(key, nonce, data);
    poly1305(&chacha20_block(key, nonce, 0)[..32], aad, data)
}

/// Decrypts `data` in place. Leaves it as it is when the tag does not match.
#[must_use]
pub fn open(key: &Key, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
    let ok = same(&poly1305(&chacha20_block(key, nonce, 0)[..32], aad, data), tag);
    if ok {
        chacha20_xor(key, nonce, data);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        let bytes: Vec<u8> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect();
        bytes.try_into().unwrap()
    }

    #[test]
    fn hashes_match_the_standards() {
        let abc = hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256(&[b"a", b"bc"]), abc);
        let long = hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        assert_eq!(sha256(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]), long);
        let mac = hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // HMAC fills a shorter key up with zeros.
        let mut key = [0; 32];
        key[..4].copy_from_slice(b"Jefe");
        assert_eq!(hmac(&key, &[b"what do ya want ", b"for nothing?"]), mac);
    }

    #[test]
    fn x25519_matches_rfc_7748() {
        let scalar = hex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
        let point = hex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
        let product = hex("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
        assert_eq!(x25519(&scalar, &point), product);

        let alice = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let bob = hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519_public(&alice), hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
        assert_eq!(x25519(&alice, &x25519_public(&bob)), shared);
        assert_eq!(x25519(&bob, &x25519_public(&alice)), shared);

        let (mut k, mut u) = ([0; 32], [0; 32]);
        (k[0], u[0]) = (9, 9);
        for _ in 0..1000 {
            (k, u) = (x25519(&k, &u), k);
        }
        assert_eq!(k, hex("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51"));
    }

    #[test]
    fn aead_matches_rfc_8439() {
        let key: Key = core::array::from_fn(|i| 0x80 + i as u8);
        let nonce = hex("070000004041424344454647");
        let aad: [u8; 12] = hex("50515253c0c1c2c3c4c5c6c7");
        let text = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let mut data = text.to_vec();
        let tag = seal(&key, &nonce, &aad, &mut data);
        assert_eq!(data[..16], hex::<16>("d31a8d34648e60db7b86afbc53ef7ec2"));
        assert_eq!(tag, hex("1ae10b594f09e26a7e902ecbd0600691"));

        let sealed = data.clone();
        for i in 0..sealed.len() {
            data[i] ^= 1;
            assert!(!open(&key, &nonce, &aad, &mut data, &tag));
            data[i] ^= 1;
        }
        assert!(!open(&key, &nonce, &aad[1..], &mut data, &tag));
        assert_eq!(data, sealed);
        assert!(open(&key, &nonce, &aad, &mut data, &tag));
        assert_eq!(data, text);
    }
}
