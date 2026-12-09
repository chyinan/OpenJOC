//! Layout probe: prints the bit spans a frame seal needs, per syncframe.
//!
//! Usage: `au_layout_probe FILE.ec3 [MAX_FRAMES]`

use openjoc_eac3::{
    DynamicRangeControl, InternalBasePolicy, decode_audio_blocks_with_policy, index_syncframes,
    parse_audio_frame, parse_bsi,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: au_layout_probe FILE.ec3 [MAX_FRAMES]")?;
    let limit: usize = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let bytes = std::fs::read(&path)?;
    let entries = index_syncframes(&bytes)?;
    println!("frames={}", entries.len());
    let dither = vec![0.5_f64; 16_384];
    for (index, entry) in entries.iter().take(limit).enumerate() {
        let frame_size = entry.header.frame_size;
        let frame = &bytes[entry.offset..entry.offset + frame_size];
        let bsi = parse_bsi(frame)?;
        if std::env::var_os("JOC_BSI_DEBUG").is_some() {
            println!("bsi {index}: {bsi:#?}");
        }
        let information = parse_audio_frame(frame)?;
        println!(
            "frame {index}: offset={} size={} bsid={} strmtyp={:?} sub={} acmod={} lfe={} dialnorm={} blocks={} chmap={:?} bsi_end={}",
            entry.offset,
            frame_size,
            bsi.bitstream_id,
            bsi.header.stream_type,
            bsi.header.substream_id,
            bsi.audio_coding_mode,
            bsi.lfe_on,
            bsi.dialnorm,
            bsi.header.audio_blocks,
            bsi.channel_map,
            information.audio_blocks_offset_bits
        );
        let blocks = decode_audio_blocks_with_policy(
            frame,
            &dither,
            InternalBasePolicy::DynamicRange(DynamicRangeControl::Line),
        )?;
        for block in &blocks {
            println!(
                "  block {}: skip={:?} skip_end={} has_skip={} mantissa_end={}",
                block.block_index,
                block.prefix.skip_field_start_offset_bits,
                block.prefix.next_offset_bits,
                block.prefix.skip_field.is_some(),
                block.mantissa_end_offset_bits
            );
        }
    }
    Ok(())
}
