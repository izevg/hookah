// Copyright 2026 Example Transport
// SPDX-License-Identifier: MIT

//! Decode the framing header before accepting a payload.

/// Returns a frame length once the two header bytes have arrived.
pub fn payload_len(header: &[u8]) -> Option<usize> {
    let [high, low, ..] = header else {
        return None;
    };
    // All versions encode the length in network byte order, even on little-endian hosts.
    Some(usize::from(u16::from_be_bytes([*high, *low])))
}

pub fn complete(payload: &[u8], expected: usize) -> bool {
    payload.len() >= expected
}
