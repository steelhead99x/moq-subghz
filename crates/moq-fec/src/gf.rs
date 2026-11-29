//! GF(256) with the polynomial 0x11D, log/exp tables built at compile time.

const fn build() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
        i += 1;
    }
    let mut j = 255;
    while j < 512 {
        exp[j] = exp[j - 255];
        j += 1;
    }
    (exp, log)
}
static T: ([u8; 512], [u8; 256]) = build();

#[inline]
pub fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        T.0[usize::from(T.1[usize::from(a)]) + usize::from(T.1[usize::from(b)])]
    }
}

/// Multiplicative inverse; `inv(0)` is 0 (never used on a nonzero pivot path).
#[inline]
pub fn inv(a: u8) -> u8 {
    if a == 0 {
        0
    } else {
        T.0[255 - usize::from(T.1[usize::from(a)])]
    }
}

/// `dst ^= c * src`.
pub fn mul_acc(dst: &mut [u8], src: &[u8], c: u8) {
    if c == 0 {
        return;
    }
    if c == 1 {
        for (d, s) in dst.iter_mut().zip(src) {
            *d ^= *s;
        }
        return;
    }
    let lc = usize::from(T.1[usize::from(c)]);
    for (d, s) in dst.iter_mut().zip(src) {
        if *s != 0 {
            *d ^= T.0[usize::from(T.1[usize::from(*s)]) + lc];
        }
    }
}

/// `dst = c * dst`.
pub fn scale(dst: &mut [u8], c: u8) {
    for d in dst.iter_mut() {
        *d = mul(*d, c);
    }
}
