//! Lossless signed-24-bit distribution format for `.ojhrtf` v2 resources.
//!
//! The file header and each direction record's non-FIR bytes are copied
//! unchanged. FIR coefficients are exact `i32` values in `-2^23..2^23` after
//! multiplying by `2^23`, stored as low, middle, and high byte planes.

const FILE_MAGIC: &[u8; 8] = b"OJHRTF2\0";
const PAYLOAD_MAGIC: &[u8; 8] = b"OJRIR2\0\0";
const DISTRIBUTION_MAGIC: &[u8; 8] = b"OJ24FIR\0";
const FILE_HEADER_BYTES: usize = 56;
const PAYLOAD_HEADER_BYTES: usize = 40;
const RECORD_PREFIX_BYTES: usize = 36;
const DISTRIBUTION_VERSION: u32 = 1;
const ASSET_VERSION: u32 = 2;
const SCALE: i32 = 1 << 23;

/// Packs one `.ojhrtf` v2 asset. Coefficients that are not exact signed 24-bit
/// values produce an error and are not quantized.
pub fn pack_ojhrtf(original: &[u8]) -> Result<Vec<u8>, String> {
    let prefixes = validated_prefixes(original)?;
    let mut lows = Vec::new();
    let mut mids = Vec::new();
    let mut highs = Vec::new();
    let mut offset = FILE_HEADER_BYTES + PAYLOAD_HEADER_BYTES;
    for prefix in &prefixes {
        let tap_count = usize::try_from(le_u32(&prefix[24..28])?)
            .map_err(|_| "direction tap count does not fit this platform".to_owned())?;
        let tap_bytes = tap_count
            .checked_mul(8)
            .ok_or_else(|| "FIR byte length overflow".to_owned())?;
        offset += RECORD_PREFIX_BYTES;
        let taps = original
            .get(offset..offset + tap_bytes)
            .ok_or_else(|| "truncated FIR payload".to_owned())?;
        offset += tap_bytes;
        for chunk in taps.chunks_exact(4) {
            let sample = le_f32(chunk)?;
            let integer = exact_i24(sample)?;
            let bits = u32::from_le_bytes(integer.to_le_bytes());
            lows.push(bits as u8);
            mids.push((bits >> 8) as u8);
            highs.push((bits >> 16) as u8);
        }
    }
    if offset != original.len() {
        return Err("payload contains trailing bytes".to_owned());
    }
    let preserved_header = FILE_HEADER_BYTES + PAYLOAD_HEADER_BYTES;
    let mut preserved = Vec::with_capacity(preserved_header + prefixes.len() * RECORD_PREFIX_BYTES);
    preserved.extend_from_slice(&original[..preserved_header]);
    for prefix in &prefixes {
        preserved.extend_from_slice(prefix);
    }
    let mut packed = Vec::with_capacity(24 + preserved.len() + lows.len() * 3);
    packed.extend_from_slice(DISTRIBUTION_MAGIC);
    packed.extend_from_slice(&DISTRIBUTION_VERSION.to_le_bytes());
    packed.extend_from_slice(&u32_len(original.len())?.to_le_bytes());
    packed.extend_from_slice(&u32_len(preserved.len())?.to_le_bytes());
    packed.extend_from_slice(&u32_len(lows.len())?.to_le_bytes());
    packed.extend_from_slice(&preserved);
    packed.extend_from_slice(&lows);
    packed.extend_from_slice(&mids);
    packed.extend_from_slice(&highs);
    let restored = restore_ojhrtf(&packed)?;
    if restored != original {
        return Err("packed HRTF did not round-trip to the original bytes".to_owned());
    }
    Ok(packed)
}

/// Restores the original `.ojhrtf` bytes from a packed distribution payload.
pub fn restore_ojhrtf(packed: &[u8]) -> Result<Vec<u8>, String> {
    if packed.len() < 24 || &packed[..8] != DISTRIBUTION_MAGIC {
        return Err("bad HRTF distribution magic".to_owned());
    }
    let version = le_u32(&packed[8..12])?;
    let original_len = usize::try_from(le_u32(&packed[12..16])?)
        .map_err(|_| "original HRTF length does not fit this platform".to_owned())?;
    let preserved_len = usize::try_from(le_u32(&packed[16..20])?)
        .map_err(|_| "preserved HRTF length does not fit this platform".to_owned())?;
    let coefficient_count = usize::try_from(le_u32(&packed[20..24])?)
        .map_err(|_| "coefficient count does not fit this platform".to_owned())?;
    if version != DISTRIBUTION_VERSION {
        return Err(format!("unsupported HRTF distribution version {version}"));
    }
    let preserved_header = FILE_HEADER_BYTES + PAYLOAD_HEADER_BYTES;
    if preserved_len < preserved_header
        || (preserved_len - preserved_header) % RECORD_PREFIX_BYTES != 0
    {
        return Err("preserved HRTF bytes are not a header plus direction prefixes".to_owned());
    }
    let preserved_end = 24 + preserved_len;
    let planes_end = preserved_end
        .checked_add(
            coefficient_count
                .checked_mul(3)
                .ok_or_else(|| "coefficient plane overflow".to_owned())?,
        )
        .ok_or_else(|| "packed HRTF length overflow".to_owned())?;
    if packed.len() != planes_end {
        return Err("packed HRTF length does not match its header".to_owned());
    }
    let preserved = &packed[24..preserved_end];
    let lows = &packed[preserved_end..preserved_end + coefficient_count];
    let mids = &packed[preserved_end + coefficient_count..preserved_end + coefficient_count * 2];
    let highs = &packed[preserved_end + coefficient_count * 2..];
    let mut restored = Vec::with_capacity(original_len);
    restored.extend_from_slice(&preserved[..preserved_header]);
    let mut prefix_at = preserved_header;
    let mut coefficient = 0usize;
    while prefix_at < preserved.len() {
        let prefix = &preserved[prefix_at..prefix_at + RECORD_PREFIX_BYTES];
        let tap_count = usize::try_from(le_u32(&prefix[24..28])?)
            .map_err(|_| "direction tap count does not fit this platform".to_owned())?;
        let pair_count = tap_count
            .checked_mul(2)
            .ok_or_else(|| "FIR coefficient count overflow".to_owned())?;
        restored.extend_from_slice(prefix);
        for _ in 0..pair_count {
            if coefficient >= coefficient_count {
                return Err(
                    "direction prefixes require more coefficients than the planes hold".to_owned(),
                );
            }
            restored.extend_from_slice(
                &i24_to_f32(lows[coefficient], mids[coefficient], highs[coefficient]).to_le_bytes(),
            );
            coefficient += 1;
        }
        prefix_at += RECORD_PREFIX_BYTES;
    }
    if coefficient != coefficient_count || restored.len() != original_len {
        return Err("restored HRTF size does not match the packed header".to_owned());
    }
    Ok(restored)
}

/// Reads the `.ojhrtf` v2 header, payload checksum, and encoding codes.
fn validated_prefixes(original: &[u8]) -> Result<Vec<[u8; RECORD_PREFIX_BYTES]>, String> {
    if original.len() < FILE_HEADER_BYTES + PAYLOAD_HEADER_BYTES {
        return Err("truncated .ojhrtf header".to_owned());
    }
    if &original[..8] != FILE_MAGIC {
        return Err("bad .ojhrtf magic".to_owned());
    }
    let version = le_u32(&original[8..12])?;
    if version != ASSET_VERSION {
        return Err(format!("unsupported .ojhrtf version {version}"));
    }
    let payload_len = le_u64(&original[16..24])?;
    if payload_len != (original.len() - FILE_HEADER_BYTES) as u64 {
        return Err("payload length does not match the .ojhrtf header".to_owned());
    }
    let payload = &original[FILE_HEADER_BYTES..];
    if sha256(payload) != original[24..FILE_HEADER_BYTES] {
        return Err("payload checksum does not match the .ojhrtf header".to_owned());
    }
    if &payload[..8] != PAYLOAD_MAGIC {
        return Err("bad packed-payload magic".to_owned());
    }
    let direction_count = usize::try_from(le_u32(&payload[12..16])?)
        .map_err(|_| "direction count does not fit this platform".to_owned())?;
    let max_taps = le_u32(&payload[16..20])?;
    let coordinate_code = le_u32(&payload[20..24])?;
    let ear_order_code = le_u32(&payload[24..28])?;
    let direction_code = le_u32(&payload[28..32])?;
    let tap_code = le_u32(&payload[32..36])?;
    let delay_code = le_u32(&payload[36..40])?;
    if coordinate_code != 1
        || ear_order_code != 1
        || direction_code != 1
        || tap_code != 1
        || delay_code != 1
    {
        return Err(
            "unsupported .ojhrtf coordinate, ear, direction, tap, or delay code; refusing to quantize"
                .to_owned(),
        );
    }
    if direction_count == 0 || max_taps == 0 {
        return Err("empty .ojhrtf direction table".to_owned());
    }
    let mut prefixes = Vec::with_capacity(direction_count);
    let mut offset = PAYLOAD_HEADER_BYTES;
    let mut observed_max = 0u32;
    for _ in 0..direction_count {
        let prefix_bytes = payload
            .get(offset..offset + RECORD_PREFIX_BYTES)
            .ok_or_else(|| "truncated direction prefix".to_owned())?;
        let mut prefix = [0u8; RECORD_PREFIX_BYTES];
        prefix.copy_from_slice(prefix_bytes);
        let tap_count = le_u32(&prefix[24..28])?;
        if tap_count == 0 || tap_count > max_taps {
            return Err("direction tap count is outside the payload header".to_owned());
        }
        observed_max = observed_max.max(tap_count);
        offset = offset
            .checked_add(RECORD_PREFIX_BYTES)
            .and_then(|next| next.checked_add((tap_count as usize).checked_mul(8)?))
            .ok_or_else(|| "direction record length overflow".to_owned())?;
        prefixes.push(prefix);
    }
    if observed_max != max_taps || offset != payload.len() {
        return Err("direction table does not match the payload header".to_owned());
    }
    Ok(prefixes)
}

fn exact_i24(sample: f32) -> Result<i32, String> {
    if !sample.is_finite() {
        return Err("non-finite FIR coefficient".to_owned());
    }
    let scaled = f64::from(sample) * f64::from(SCALE);
    if scaled.fract() != 0.0 {
        return Err(format!(
            "FIR coefficient {sample:?} is not an exact signed 24-bit fixed-point value"
        ));
    }
    let integer = scaled as i64;
    if integer < -i64::from(SCALE) || integer > i64::from(SCALE) - 1 {
        return Err(format!(
            "FIR coefficient {sample:?} is outside the signed 24-bit range"
        ));
    }
    let integer = i32::try_from(integer)
        .map_err(|_| format!("FIR coefficient {sample:?} does not fit in i32"))?;
    if i24_to_f32_value(integer).to_bits() != sample.to_bits() {
        return Err(format!(
            "FIR coefficient {sample:?} does not round-trip through signed 24-bit storage"
        ));
    }
    Ok(integer)
}

fn i24_to_f32(low: u8, mid: u8, high: u8) -> f32 {
    let mut integer = i32::from(low) | (i32::from(mid) << 8) | (i32::from(high) << 16);
    if integer & 0x0080_0000 != 0 {
        integer |= !0x00FF_FFFF;
    }
    i24_to_f32_value(integer)
}

fn i24_to_f32_value(integer: i32) -> f32 {
    (integer as f32) / (SCALE as f32)
}

fn le_u32(bytes: &[u8]) -> Result<u32, String> {
    let array: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "expected a 4-byte little-endian field".to_owned())?;
    Ok(u32::from_le_bytes(array))
}

fn le_u64(bytes: &[u8]) -> Result<u64, String> {
    let array: [u8; 8] = bytes
        .try_into()
        .map_err(|_| "expected an 8-byte little-endian field".to_owned())?;
    Ok(u64::from_le_bytes(array))
}

fn le_f32(bytes: &[u8]) -> Result<f32, String> {
    let array: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "expected a 4-byte little-endian field".to_owned())?;
    Ok(f32::from_le_bytes(array))
}

fn u32_len(len: usize) -> Result<u32, String> {
    u32::try_from(len).map_err(|_| "packed HRTF field does not fit in u32".to_owned())
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_representable_coefficient_is_rejected() {
        let mut asset = synthetic_asset(&[0.1]);
        // The synthetic builder uses exact values. Overwrite the only tap.
        let tap_at = FILE_HEADER_BYTES + PAYLOAD_HEADER_BYTES + RECORD_PREFIX_BYTES;
        asset[tap_at..tap_at + 4].copy_from_slice(&0.1f32.to_le_bytes());
        fix_checksum(&mut asset);
        let error = pack_ojhrtf(&asset).expect_err("0.1 is not exact i24");
        assert!(error.contains("not an exact signed 24-bit"), "{error}");
    }

    #[test]
    fn exact_coefficients_round_trip_including_sign() {
        let samples = [0.0f32, 0.5, -0.5, 1.0 / 8_388_608.0, -1.0];
        let asset = synthetic_asset(&samples);
        let packed = pack_ojhrtf(&asset).unwrap();
        assert_eq!(restore_ojhrtf(&packed).unwrap(), asset);
    }

    fn synthetic_asset(samples: &[f32]) -> Vec<u8> {
        let tap_count = samples.len() as u32;
        let mut payload = Vec::new();
        payload.extend_from_slice(PAYLOAD_MAGIC);
        payload.extend_from_slice(&48_000u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&tap_count.to_le_bytes());
        for code in [1u32; 5] {
            payload.extend_from_slice(&code.to_le_bytes());
        }
        for component in [1.0f64, 0.0, 0.0] {
            payload.extend_from_slice(&component.to_le_bytes());
        }
        payload.extend_from_slice(&tap_count.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        for sample in samples {
            payload.extend_from_slice(&sample.to_le_bytes());
            payload.extend_from_slice(&sample.to_le_bytes());
        }
        let mut asset = Vec::new();
        asset.extend_from_slice(FILE_MAGIC);
        asset.extend_from_slice(&ASSET_VERSION.to_le_bytes());
        asset.extend_from_slice(&1u32.to_le_bytes());
        asset.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        asset.extend_from_slice(&[0u8; 32]);
        asset.extend_from_slice(&payload);
        fix_checksum(&mut asset);
        asset
    }

    fn fix_checksum(asset: &mut [u8]) {
        let digest = sha256(&asset[FILE_HEADER_BYTES..]);
        asset[24..FILE_HEADER_BYTES].copy_from_slice(&digest);
    }
}
