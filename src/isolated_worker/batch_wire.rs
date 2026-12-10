//! Framing of a bounded batch of independent guest requests or replies (#248).
//!
//! `DIYBAT01`, a u32 item count, then each item as a u32 length and its bytes,
//! all little-endian. Decoding accepts only an exact, complete frame.

pub(crate) const MAGIC: &[u8; 8] = b"DIYBAT01";
/// At most this many requests share one Worker process.
pub(crate) const MAX_ITEMS: usize = 256;
/// Bound of all items together, matching the single-request wire limit.
pub(crate) const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn encode(items: &[Vec<u8>]) -> Result<Vec<u8>, &'static str> {
    let total = items.iter().try_fold(0usize, |sum, item| {
        sum.checked_add(item.len())
            .filter(|n| *n <= MAX_TOTAL_BYTES)
    });
    if items.is_empty() || items.len() > MAX_ITEMS || total.is_none() {
        return Err("batch exceeds its bounds");
    }
    let mut bytes = Vec::with_capacity(12 + 4 * items.len() + total.unwrap_or(0));
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for item in items {
        bytes.extend_from_slice(&(item.len() as u32).to_le_bytes());
        bytes.extend_from_slice(item);
    }
    Ok(bytes)
}

/// Decodes a frame of exactly `expected` items (any count up to the bound
/// when `None`), each non-empty.
pub(crate) fn decode(bytes: &[u8], expected: Option<usize>) -> Result<Vec<Vec<u8>>, &'static str> {
    let invalid = "invalid batch frame";
    let rest = bytes.strip_prefix(MAGIC.as_slice()).ok_or(invalid)?;
    let (count, mut rest) = split_u32(rest).ok_or(invalid)?;
    let count = count as usize;
    if count == 0 || count > MAX_ITEMS || expected.is_some_and(|n| n != count) {
        return Err(invalid);
    }
    let mut items = Vec::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        let (length, after) = split_u32(rest).ok_or(invalid)?;
        let length = length as usize;
        total = total
            .checked_add(length)
            .filter(|n| *n <= MAX_TOTAL_BYTES)
            .ok_or(invalid)?;
        if length == 0 || after.len() < length {
            return Err(invalid);
        }
        items.push(after[..length].to_vec());
        rest = &after[length..];
    }
    if !rest.is_empty() {
        return Err(invalid);
    }
    Ok(items)
}

fn split_u32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_every_malformed_frame() {
        let items = vec![b"first".to_vec(), b"second request".to_vec()];
        let frame = encode(&items).unwrap();
        assert_eq!(decode(&frame, Some(2)).unwrap(), items);
        assert_eq!(decode(&frame, None).unwrap(), items);
        assert!(decode(&frame, Some(1)).is_err(), "item count is exact");
        for length in 0..frame.len() {
            assert!(
                decode(&frame[..length], None).is_err(),
                "truncated {length}"
            );
        }
        let mut trailing = frame.clone();
        trailing.push(0);
        assert!(decode(&trailing, None).is_err());
        let mut magic = frame.clone();
        magic[0] ^= 1;
        assert!(decode(&magic, None).is_err());
        let mut long = frame.clone();
        long[12] = 0xff;
        assert!(decode(&long, None).is_err(), "length beyond the frame");
        assert!(decode(&encode(&[b"x".to_vec()]).unwrap()[..12], None).is_err());
    }

    #[test]
    fn bounds_are_enforced_in_both_directions() {
        assert!(encode(&[]).is_err());
        assert!(encode(&vec![b"x".to_vec(); MAX_ITEMS + 1]).is_err());
        assert!(encode(&[vec![0; MAX_TOTAL_BYTES + 1]]).is_err());
        assert!(encode(&vec![b"x".to_vec(); MAX_ITEMS]).is_ok());
        let mut empty = MAGIC.to_vec();
        empty.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode(&empty, None).is_err(), "no empty batch");
        let mut zero_item = MAGIC.to_vec();
        zero_item.extend_from_slice(&1u32.to_le_bytes());
        zero_item.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode(&zero_item, None).is_err(), "no empty item");
        let mut many = MAGIC.to_vec();
        many.extend_from_slice(&((MAX_ITEMS + 1) as u32).to_le_bytes());
        assert!(decode(&many, None).is_err());
    }
}
