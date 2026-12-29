//! Streaming pure-Rust FIPS 180-4 SHA-256 hasher with O(1) memory footprint.

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming pure-Rust FIPS 180-4 SHA-256 hasher with O(1) memory footprint.
pub(super) struct Sha256Hasher {
    state: [u32; 8],
    pending: [u8; 64],
    pending_len: usize,
    total_bytes: u64,
}

impl Sha256Hasher {
    pub(super) fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            pending: [0u8; 64],
            pending_len: 0,
            total_bytes: 0,
        }
    }

    pub(super) fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.pending_len != 0 {
            let need = 64 - self.pending_len;
            let Some((prefix, remaining)) = data.split_at_checked(need) else {
                let end = self.pending_len + data.len();
                self.pending[self.pending_len..end].copy_from_slice(data);
                self.pending_len = end;
                return;
            };
            self.pending[self.pending_len..].copy_from_slice(prefix);
            compress(&mut self.state, &self.pending, &SHA256_K);
            self.pending_len = 0;
            data = remaining;
        }
        let (blocks, remainder) = data.as_chunks::<64>();
        for block in blocks {
            compress(&mut self.state, block, &SHA256_K);
        }
        if !remainder.is_empty() {
            self.pending[..remainder.len()].copy_from_slice(remainder);
            self.pending_len = remainder.len();
        }
    }

    pub(super) fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        let mut tail = [0u8; 128];
        tail[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
        tail[self.pending_len] = 0x80;
        let total_tail = if self.pending_len < 56 { 64 } else { 128 };
        tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
        let (tail_blocks, _) = tail[..total_tail].as_chunks::<64>();
        for block in tail_blocks {
            compress(&mut self.state, block, &SHA256_K);
        }
        let mut out = [0u8; 32];
        let (out_words, _) = out.as_chunks_mut::<4>();
        for (chunk, word) in out_words.iter_mut().zip(self.state) {
            *chunk = word.to_be_bytes();
        }
        out
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 digest over `data`.
pub(super) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

fn compress(state: &mut [u32; 8], block: &[u8; 64], k: &[u32; 64]) {
    let mut w = [0u32; 64];
    let (words, _) = block.as_chunks::<4>();
    for (slot, chunk) in w[..16].iter_mut().zip(words) {
        *slot = u32::from_be_bytes(*chunk);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = g ^ (e & (f ^ g));
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(k[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = b ^ ((a ^ b) & (b ^ c));
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    for (slot, delta) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *slot = slot.wrapping_add(delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: [u8; 32]) -> String {
        let mut out = String::with_capacity(64);
        for byte in bytes {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn sha256_matches_fips_180_4_test_vectors() {
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn streaming_sha256_matches_chunked_updates() {
        let payload = b"0123456789abcdef".repeat(17);
        let mut hasher = Sha256Hasher::new();
        hasher.update(&payload[..13]);
        hasher.update(&payload[13..90]);
        hasher.update(&payload[90..]);

        assert_eq!(hasher.finalize(), sha256(&payload));
    }

    #[test]
    fn streaming_sha256_matches_known_vector_across_short_updates() {
        let mut hasher = Sha256Hasher::new();

        hasher.update(b"ab");
        hasher.update(b"");
        hasher.update(b"c");

        assert_eq!(
            hex(hasher.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
