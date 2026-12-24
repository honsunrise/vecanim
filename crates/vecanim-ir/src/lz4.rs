//! Zero-dependency, 100% safe `#![no_std]` LZ4 raw-block compressor and decompressor.
//!
//! Used by `VA01 v5` GOP blocks when [`crate::BlockCompression::Lz4`] is declared in the header.
//! Both desktop/Wasm and embedded targets share this exact implementation with zero `unsafe`.

#[cfg(feature = "alloc")]
use alloc::vec;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::types::IrError;

/// Decompresses a standard LZ4 raw block from `src` into `dst`, returning the exact number of
/// bytes written. Returns [`IrError::ScratchTooSmall`] if `dst` cannot hold the output and
/// [`IrError::InvalidCompressedBlock`] if `src` is malformed.
pub fn decompress_block(src: &[u8], dst: &mut [u8]) -> Result<usize, IrError> {
    let mut sp = 0usize;
    let mut dp = 0usize;
    let slen = src.len();
    let dlen = dst.len();

    while sp < slen {
        let token = src[sp];
        sp += 1;

        // 1. Literal length
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if sp >= slen {
                    return Err(IrError::InvalidCompressedBlock);
                }
                let b = src[sp];
                sp += 1;
                lit_len = lit_len
                    .checked_add(b as usize)
                    .ok_or(IrError::InvalidCompressedBlock)?;
                if b != 255 {
                    break;
                }
            }
        }
        if sp.checked_add(lit_len).is_none_or(|e| e > slen) {
            return Err(IrError::InvalidCompressedBlock);
        }
        if dp.checked_add(lit_len).is_none_or(|e| e > dlen) {
            return Err(IrError::ScratchTooSmall);
        }
        dst[dp..dp + lit_len].copy_from_slice(&src[sp..sp + lit_len]);
        sp += lit_len;
        dp += lit_len;

        // End of block: last sequence has literals only and must have 0 match length nibble.
        if sp == slen {
            if (token & 0x0F) != 0 {
                return Err(IrError::InvalidCompressedBlock);
            }
            break;
        }

        // 2. Match offset (16-bit LE, strictly positive)
        if sp + 2 > slen {
            return Err(IrError::InvalidCompressedBlock);
        }
        let offset = u16::from_le_bytes([src[sp], src[sp + 1]]) as usize;
        sp += 2;
        if offset == 0 || offset > dp {
            return Err(IrError::InvalidCompressedBlock);
        }

        // 3. Match length (min 4)
        let mut match_len = ((token & 0x0F) as usize) + 4;
        if (token & 0x0F) == 15 {
            loop {
                if sp >= slen {
                    return Err(IrError::InvalidCompressedBlock);
                }
                let b = src[sp];
                sp += 1;
                match_len = match_len
                    .checked_add(b as usize)
                    .ok_or(IrError::InvalidCompressedBlock)?;
                if b != 255 {
                    break;
                }
            }
        }
        if dp.checked_add(match_len).is_none_or(|e| e > dlen) {
            return Err(IrError::ScratchTooSmall);
        }

        let match_start = dp - offset;
        if offset >= match_len {
            dst.copy_within(match_start..match_start + match_len, dp);
            dp += match_len;
        } else {
            // Overlapping RLE copy (standard LZ4 pattern when offset < match_len).
            for i in 0..match_len {
                dst[dp + i] = dst[match_start + i];
            }
            dp += match_len;
        }
    }

    Ok(dp)
}

/// Compresses `src` into a standard LZ4 raw block using a 16K-entry hash table.
#[cfg(feature = "alloc")]
pub fn compress_block(src: &[u8]) -> Vec<u8> {
    const HASH_BITS: usize = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    const MIN_MATCH: usize = 4;
    const MAX_DIST: usize = 65_535;
    const MFLIMIT: usize = 12;
    const LAST_LITERALS: usize = 5;

    let n = src.len();
    let mut out = Vec::with_capacity(n + (n / 255) + 16);
    if n == 0 {
        out.push(0x00);
        return out;
    }

    let hash4 = |p: usize| -> usize {
        let v = u32::from_le_bytes([src[p], src[p + 1], src[p + 2], src[p + 3]]);
        ((v.wrapping_mul(2_654_435_761)) >> (32 - HASH_BITS)) as usize
    };

    let mut table = vec![u32::MAX; HASH_SIZE];
    let mut anchor = 0usize;
    let mut ip = 0usize;
    let limit = n.saturating_sub(MFLIMIT);
    let match_limit = n.saturating_sub(LAST_LITERALS);

    while ip < limit {
        let h = hash4(ip);
        let prev = table[h];
        table[h] = ip as u32;

        if prev == u32::MAX {
            ip += 1;
            continue;
        }
        let ref_pos = prev as usize;
        let dist = ip - ref_pos;
        if dist == 0 || dist > MAX_DIST || src[ref_pos..ref_pos + MIN_MATCH] != src[ip..ip + MIN_MATCH] {
            ip += 1;
            continue;
        }

        // Extend match forward.
        let mut mlen = MIN_MATCH;
        while ip + mlen < match_limit && src[ref_pos + mlen] == src[ip + mlen] {
            mlen += 1;
        }

        let lit_len = ip - anchor;
        let lit_tok = lit_len.min(15) as u8;
        let match_tok = (mlen - MIN_MATCH).min(15) as u8;
        out.push((lit_tok << 4) | match_tok);

        if lit_len >= 15 {
            let mut rem = lit_len - 15;
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }
        out.extend_from_slice(&src[anchor..ip]);

        out.extend_from_slice(&(dist as u16).to_le_bytes());

        if mlen - MIN_MATCH >= 15 {
            let mut rem = mlen - MIN_MATCH - 15;
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }

        ip += mlen;
        anchor = ip;
        if ip < limit && ip >= 2 {
            let prev_ip = ip - 2;
            table[hash4(prev_ip)] = prev_ip as u32;
        }
    }

    // Emit final literals sequence.
    let lit_len = n - anchor;
    let lit_tok = lit_len.min(15) as u8;
    out.push(lit_tok << 4);
    if lit_len >= 15 {
        let mut rem = lit_len - 15;
        while rem >= 255 {
            out.push(255);
            rem -= 255;
        }
        out.push(rem as u8);
    }
    out.extend_from_slice(&src[anchor..n]);
    out
}
