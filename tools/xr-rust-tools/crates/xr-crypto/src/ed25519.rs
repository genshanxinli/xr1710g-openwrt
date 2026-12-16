//! Pure-Rust `#![forbid(unsafe_code)]` RFC 8032 Ed25519 signing and verification.
//!
//! Field arithmetic over `p = 2^255 - 19` uses signed 64-bit 16-limb radix-2^16
//! representation (TweetNaCl style) for crystal-clear correctness, zero unsafe,
//! and zero external dependencies.

use crate::sha::sha512;

type Gf = [i64; 16];

const GF0: Gf = [0; 16];
const GF1: Gf = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

// d = -121665 / 121666 mod p
const D: Gf = [
    0x78a3, 0x1359, 0x4dca, 0x75eb, 0xd8ab, 0x4141, 0x0a4d, 0x0070,
    0xe898, 0x7779, 0x4079, 0x8cc7, 0xfe73, 0x2b6f, 0x6cee, 0x5203,
];
// 2*d mod p
const D2: Gf = [
    0xf159, 0x26b2, 0x9b94, 0xebd6, 0xb156, 0x8283, 0x149a, 0x00e0,
    0xd130, 0xeef3, 0x80f2, 0x198e, 0xfce7, 0x56df, 0xd9dc, 0x2406,
];
// Base point X
const X: Gf = [
    0xd51a, 0x8f25, 0x2d60, 0xc956, 0xa7b2, 0x9525, 0xc760, 0x692c,
    0xdc5c, 0xfdd6, 0xe231, 0xc0a4, 0x53fe, 0xcd6e, 0x36d3, 0x2169,
];
// Base point Y
const Y: Gf = [
    0x6658, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666,
    0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666,
];
// sqrt(-1) mod p
const I: Gf = [
    0xa0b0, 0x4a0e, 0x1b27, 0xc4ee, 0xe478, 0xad2f, 0x1806, 0x2f43,
    0xd7a7, 0x3dfb, 0x0099, 0x2b4d, 0xdf0b, 0x4fc1, 0x2480, 0x2b83,
];

// Group order L = 2^252 + 27742317777372353535851937790883648493
const L: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58,
    0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

fn car25519(o: &mut Gf) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

fn sel25519(p: &mut Gf, q: &mut Gf, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn add(a: &Gf, b: &Gf) -> Gf {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn sub(a: &Gf, b: &Gf) -> Gf {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn mul(a: &Gf, b: &Gf) -> Gf {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = [0i64; 16];
    o.copy_from_slice(&t[..16]);
    car25519(&mut o);
    car25519(&mut o);
    o
}

fn sq(a: &Gf) -> Gf {
    mul(a, a)
}

fn inv25519(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = sq(&c);
        if a != 2 && a != 4 {
            c = mul(&c, i);
        }
    }
    c
}

fn pow2523(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=250).rev() {
        c = sq(&c);
        if a != 1 {
            c = mul(&c, i);
        }
    }
    c
}

fn pack25519(n: &Gf) -> [u8; 32] {
    let mut t = *n;
    car25519(&mut t);
    car25519(&mut t);
    car25519(&mut t);
    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        sel25519(&mut t, &mut m, 1 - b);
    }
    let mut o = [0u8; 32];
    for i in 0..16 {
        o[2 * i] = (t[i] & 0xff) as u8;
        o[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
    o
}

fn unpack25519(n: &[u8; 32]) -> Gf {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn neq25519(a: &Gf, b: &Gf) -> bool {
    pack25519(a) != pack25519(b)
}

fn par25519(a: &Gf) -> u8 {
    pack25519(a)[0] & 1
}

#[derive(Clone, Copy)]
struct Point([Gf; 4]); // (X, Y, Z, T)

fn pt_add(p: &mut Point, q: &Point) {
    let a = sub(&p.0[1], &p.0[0]);
    let t = sub(&q.0[1], &q.0[0]);
    let a = mul(&a, &t);
    let b = add(&p.0[0], &p.0[1]);
    let t = add(&q.0[0], &q.0[1]);
    let b = mul(&b, &t);
    let c = mul(&p.0[3], &q.0[3]);
    let c = mul(&c, &D2);
    let d = mul(&p.0[2], &q.0[2]);
    let d = add(&d, &d);
    let e = sub(&b, &a);
    let f = sub(&d, &c);
    let g = add(&d, &c);
    let h = add(&b, &a);
    p.0[0] = mul(&e, &f);
    p.0[1] = mul(&h, &g);
    p.0[2] = mul(&g, &f);
    p.0[3] = mul(&e, &h);
}

fn cswap(p: &mut Point, q: &mut Point, b: i64) {
    for i in 0..4 {
        sel25519(&mut p.0[i], &mut q.0[i], b);
    }
}

fn scalarmult(q: &Point, s: &[u8; 32]) -> Point {
    let mut p = Point([GF0, GF1, GF1, GF0]);
    let mut q_work = *q;
    for i in (0..256).rev() {
        let b = ((s[i >> 3] >> (i & 7)) & 1) as i64;
        cswap(&mut p, &mut q_work, b);
        pt_add(&mut q_work, &p);
        let p_copy = p;
        pt_add(&mut p, &p_copy);
        cswap(&mut p, &mut q_work, b);
    }
    p
}

fn scalarbase(s: &[u8; 32]) -> Point {
    let q = Point([X, Y, GF1, mul(&X, &Y)]);
    scalarmult(&q, s)
}

fn pack_point(p: &Point) -> [u8; 32] {
    let zi = inv25519(&p.0[2]);
    let tx = mul(&p.0[0], &zi);
    let ty = mul(&p.0[1], &zi);
    let mut r = pack25519(&ty);
    r[31] ^= par25519(&tx) << 7;
    r
}

fn unpack_neg(p: &[u8; 32]) -> Result<Point, String> {
    let y = unpack25519(p);
    let z = GF1;
    let num = sub(&sq(&y), &GF1);
    let den = add(&mul(&sq(&y), &D), &GF1);
    let den2 = sq(&den);
    let den4 = sq(&den2);
    let den6 = mul(&den4, &den2);
    let mut t = mul(&den6, &num);
    t = mul(&t, &den);
    let mut x = pow2523(&t);
    x = mul(&x, &num);
    x = mul(&x, &den);
    x = mul(&x, &den);
    x = mul(&x, &den);

    let chk = mul(&den, &sq(&x));
    if neq25519(&chk, &num) {
        x = mul(&x, &I);
    }
    let chk2 = mul(&den, &sq(&x));
    if neq25519(&chk2, &num) {
        return Err("invalid Ed25519 point encoding".to_string());
    }
    if par25519(&x) == (p[31] >> 7) {
        x = sub(&GF0, &x);
    }
    let t_coord = mul(&x, &y);
    Ok(Point([x, y, z, t_coord]))
}

fn mod_l(x: &mut [i64; 64]) -> [u8; 32] {
    for i in (32..64).rev() {
        let mut carry = 0i64;
        for j in (i - 32)..(i - 12) {
            x[j] += carry - 16 * x[i] * (L[j - (i - 32)] as i64);
            carry = (x[j] + 128) >> 8;
            x[j] -= carry << 8;
        }
        x[i - 12] += carry;
        x[i] = 0;
    }
    let mut carry = 0i64;
    for j in 0..32 {
        x[j] += carry - (x[31] >> 4) * (L[j] as i64);
        carry = x[j] >> 8;
        x[j] &= 255;
    }
    for j in 0..32 {
        x[j] -= carry * (L[j] as i64);
    }
    let mut r = [0u8; 32];
    for i in 0..32 {
        x[i + 1] += x[i] >> 8;
        r[i] = (x[i] & 255) as u8;
    }
    r
}

fn reduce(r: &[u8; 64]) -> [u8; 32] {
    let mut x = [0i64; 64];
    for i in 0..64 {
        x[i] = r[i] as i64;
    }
    mod_l(&mut x)
}

/// Derive 32-byte Ed25519 public key from a 32-byte secret seed.
pub fn public_key_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let mut h = sha512(seed);
    h[0] &= 248;
    h[31] &= 127;
    h[31] |= 64;
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&h[..32]);
    let p = scalarbase(&scalar);
    pack_point(&p)
}

/// Sign `msg` with a 32-byte Ed25519 secret seed -> 64-byte RFC 8032 signature.
pub fn sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let mut az = sha512(seed);
    az[0] &= 248;
    az[31] &= 127;
    az[31] |= 64;
    let mut a_scalar = [0u8; 32];
    a_scalar.copy_from_slice(&az[..32]);
    let pk = pack_point(&scalarbase(&a_scalar));

    let mut r_in = Vec::with_capacity(32 + msg.len());
    r_in.extend_from_slice(&az[32..64]);
    r_in.extend_from_slice(msg);
    let r = reduce(&sha512(&r_in));

    let r_pt = pack_point(&scalarbase(&r));

    let mut hram_in = Vec::with_capacity(64 + msg.len());
    hram_in.extend_from_slice(&r_pt);
    hram_in.extend_from_slice(&pk);
    hram_in.extend_from_slice(msg);
    let k = reduce(&sha512(&hram_in));

    let mut x = [0i64; 64];
    for i in 0..32 {
        x[i] = r[i] as i64;
    }
    for i in 0..32 {
        for j in 0..32 {
            x[i + j] += (k[i] as i64) * (az[j] as i64);
        }
    }
    let s = mod_l(&mut x);

    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_pt);
    sig[32..64].copy_from_slice(&s);
    sig
}

/// Verify a 64-byte RFC 8032 Ed25519 signature against `pk` and `msg`.
pub fn verify(pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> Result<(), String> {
    // Reject non-canonical S >= L (RFC 8032 §5.1.7)
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig[32..64]);
    if !is_canonical_scalar(&s_bytes) {
        return Err("non-canonical signature scalar S >= L".to_string());
    }

    let neg_a = unpack_neg(pk)?;

    let mut hram_in = Vec::with_capacity(64 + msg.len());
    hram_in.extend_from_slice(&sig[..32]);
    hram_in.extend_from_slice(pk);
    hram_in.extend_from_slice(msg);
    let h = reduce(&sha512(&hram_in));

    let mut p = scalarmult(&neg_a, &h);
    let q = scalarbase(&s_bytes);
    pt_add(&mut p, &q);
    let check_r = pack_point(&p);

    if check_r == sig[..32] {
        Ok(())
    } else {
        Err("Ed25519 signature verification failed".to_string())
    }
}

fn is_canonical_scalar(s: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if s[i] < L[i] {
            return true;
        }
        if s[i] > L[i] {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{from_hex, to_hex};

    #[test]
    fn rfc8032_test_vector_1_empty_msg() {
        let seed: [u8; 32] = from_hex(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let expected_pk = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let expected_sig = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";

        let pk = public_key_from_seed(&seed);
        assert_eq!(to_hex(&pk), expected_pk);

        let sig = sign(&seed, b"");
        assert_eq!(to_hex(&sig), expected_sig);
        assert!(verify(&pk, b"", &sig).is_ok());

        // Tampered message must fail
        assert!(verify(&pk, b"x", &sig).is_err());
    }

    #[test]
    fn rfc8032_test_vector_2_one_byte_msg() {
        let seed: [u8; 32] = from_hex(
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let expected_pk = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
        let expected_sig = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";

        let pk = public_key_from_seed(&seed);
        assert_eq!(to_hex(&pk), expected_pk);
        let sig = sign(&seed, &[0x72]);
        assert_eq!(to_hex(&sig), expected_sig);
        assert!(verify(&pk, &[0x72], &sig).is_ok());
    }
}
