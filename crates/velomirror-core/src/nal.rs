use crate::CoreError;

/// Standard 4-byte Annex-B NAL unit start code.
pub const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// H.264 NAL unit types relevant to low-latency decoding and stream initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264NalType {
    NonIdrSlice,
    IdrSlice,
    Sei,
    Sps,
    Pps,
    Aud,
    Other(u8),
}

impl H264NalType {
    pub fn from_header(nal_header: u8) -> Self {
        match nal_header & 0x1F {
            1 => Self::NonIdrSlice,
            5 => Self::IdrSlice,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::Aud,
            other => Self::Other(other),
        }
    }
}

/// H.265/HEVC NAL unit types relevant to low-latency decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H265NalType {
    Vps,
    Sps,
    Pps,
    Idr,
    Other(u8),
}

impl H265NalType {
    pub fn from_header(nal_header: u8) -> Self {
        match (nal_header >> 1) & 0x3F {
            32 => Self::Vps,
            33 => Self::Sps,
            34 => Self::Pps,
            19 | 20 | 21 => Self::Idr,
            other => Self::Other(other),
        }
    }
}

/// Splits an Annex-B byte stream (`00 00 01` or `00 00 00 01`) into individual NAL unit slices
/// (without start codes).
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut start_positions = Vec::new();
    let mut i = 0;

    while i + 2 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if data[i + 2] == 0x01 {
                start_positions.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                start_positions.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut nals = Vec::with_capacity(start_positions.len());
    for idx in 0..start_positions.len() {
        let (_, payload_start) = start_positions[idx];
        let payload_end = if idx + 1 < start_positions.len() {
            start_positions[idx + 1].0
        } else {
            data.len()
        };
        if payload_start < payload_end {
            nals.push(&data[payload_start..payload_end]);
        }
    }
    nals
}

/// Checks if an Annex-B H.264 access unit contains an IDR keyframe.
pub fn h264_contains_idr(annex_b: &[u8]) -> bool {
    split_annex_b_nals(annex_b)
        .into_iter()
        .any(|nal| !nal.is_empty() && H264NalType::from_header(nal[0]) == H264NalType::IdrSlice)
}

/// Checks if an Annex-B H.264 access unit contains SPS or PPS configuration NALs.
pub fn h264_contains_config(annex_b: &[u8]) -> bool {
    split_annex_b_nals(annex_b).into_iter().any(|nal| {
        !nal.is_empty()
            && matches!(
                H264NalType::from_header(nal[0]),
                H264NalType::Sps | H264NalType::Pps
            )
    })
}

/// Parsed AVCC configuration record (`AVCDecoderConfigurationRecord`, ISO/IEC 14496-15).
///
/// Used by both Apple AirPlay Screen Mirroring (payload type 1) and iOS QuickTime USB.
#[derive(Debug, Clone)]
pub struct AvccConfig {
    pub nal_length_size: usize,
    pub annex_b_sps_pps: Vec<u8>,
}

/// Converts an `AVCDecoderConfigurationRecord` (AVCC) into Annex-B SPS + PPS NAL units
/// and extracts the NAL length field size (usually 4 bytes).
pub fn parse_avcc_config(avcc: &[u8]) -> Result<AvccConfig, CoreError> {
    if avcc.len() < 7 {
        return Err(CoreError::InvalidBitstream(
            "AVCC record shorter than 7 bytes".into(),
        ));
    }
    if avcc[0] != 1 {
        return Err(CoreError::InvalidBitstream(format!(
            "unsupported AVCC configurationVersion {}",
            avcc[0]
        )));
    }

    let nal_length_size = ((avcc[4] & 0x03) + 1) as usize;
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut cursor = 6usize;
    let mut out = Vec::with_capacity(avcc.len() + 16);

    for _ in 0..num_sps {
        if cursor + 2 > avcc.len() {
            return Err(CoreError::InvalidBitstream(
                "truncated AVCC SPS length".into(),
            ));
        }
        let sps_len = u16::from_be_bytes([avcc[cursor], avcc[cursor + 1]]) as usize;
        cursor += 2;
        if cursor + sps_len > avcc.len() {
            return Err(CoreError::InvalidBitstream(
                "truncated AVCC SPS payload".into(),
            ));
        }
        out.extend_from_slice(&ANNEX_B_START_CODE);
        out.extend_from_slice(&avcc[cursor..cursor + sps_len]);
        cursor += sps_len;
    }

    if cursor >= avcc.len() {
        return Err(CoreError::InvalidBitstream(
            "missing AVCC PPS count byte".into(),
        ));
    }
    let num_pps = avcc[cursor] as usize;
    cursor += 1;

    for _ in 0..num_pps {
        if cursor + 2 > avcc.len() {
            return Err(CoreError::InvalidBitstream(
                "truncated AVCC PPS length".into(),
            ));
        }
        let pps_len = u16::from_be_bytes([avcc[cursor], avcc[cursor + 1]]) as usize;
        cursor += 2;
        if cursor + pps_len > avcc.len() {
            return Err(CoreError::InvalidBitstream(
                "truncated AVCC PPS payload".into(),
            ));
        }
        out.extend_from_slice(&ANNEX_B_START_CODE);
        out.extend_from_slice(&avcc[cursor..cursor + pps_len]);
        cursor += pps_len;
    }

    Ok(AvccConfig {
        nal_length_size,
        annex_b_sps_pps: out,
    })
}

/// Converts a length-prefixed AVCC/HVCC video frame payload into an Annex-B byte stream.
pub fn avcc_packet_to_annex_b(
    payload: &[u8],
    nal_length_size: usize,
) -> Result<Vec<u8>, CoreError> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(CoreError::InvalidBitstream(format!(
            "invalid NAL length size: {nal_length_size}"
        )));
    }

    let mut out = Vec::with_capacity(payload.len() + 16);
    let mut cursor = 0usize;

    while cursor < payload.len() {
        if cursor + nal_length_size > payload.len() {
            return Err(CoreError::InvalidBitstream(
                "truncated AVCC NAL unit length prefix".into(),
            ));
        }
        let nal_len = match nal_length_size {
            1 => payload[cursor] as usize,
            2 => u16::from_be_bytes([payload[cursor], payload[cursor + 1]]) as usize,
            4 => u32::from_be_bytes([
                payload[cursor],
                payload[cursor + 1],
                payload[cursor + 2],
                payload[cursor + 3],
            ]) as usize,
            _ => unreachable!(),
        };
        cursor += nal_length_size;

        if nal_len == 0 {
            continue;
        }
        if cursor + nal_len > payload.len() {
            return Err(CoreError::InvalidBitstream(format!(
                "AVCC NAL unit length {nal_len} exceeds remaining {} bytes",
                payload.len() - cursor
            )));
        }

        out.extend_from_slice(&ANNEX_B_START_CODE);
        out.extend_from_slice(&payload[cursor..cursor + nal_len]);
        cursor += nal_len;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_annex_b_handles_3_and_4_byte_start_codes() {
        let stream = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
            0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
        ];
        let nals = split_annex_b_nals(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(H264NalType::from_header(nals[0][0]), H264NalType::Sps);
        assert_eq!(H264NalType::from_header(nals[1][0]), H264NalType::Pps);
        assert_eq!(H264NalType::from_header(nals[2][0]), H264NalType::IdrSlice);
        assert!(h264_contains_config(&stream));
        assert!(h264_contains_idr(&stream));
    }

    #[test]
    fn parse_avcc_config_extracts_sps_and_pps() {
        let sps = [0x67u8, 0x64, 0x00, 0x28, 0xAC];
        let pps = [0x68u8, 0xEE, 0x3C, 0xB0];
        let mut avcc = vec![
            0x01, // version
            0x64, 0x00, 0x28, // profile/compat/level
            0xFF, // 4-byte NAL length prefix (0x03 + 1)
            0xE1, // 1 SPS
            0x00, sps.len() as u8,
        ];
        avcc.extend_from_slice(&sps);
        avcc.push(0x01); // 1 PPS
        avcc.extend_from_slice(&[0x00, pps.len() as u8]);
        avcc.extend_from_slice(&pps);

        let parsed = parse_avcc_config(&avcc).expect("valid AVCC");
        assert_eq!(parsed.nal_length_size, 4);
        let nals = split_annex_b_nals(&parsed.annex_b_sps_pps);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0], &sps);
        assert_eq!(nals[1], &pps);
    }

    #[test]
    fn avcc_packet_converts_to_annex_b() {
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&3u32.to_be_bytes());
        pkt.extend_from_slice(&[0x65, 0xAA, 0xBB]);
        pkt.extend_from_slice(&2u32.to_be_bytes());
        pkt.extend_from_slice(&[0x41, 0xCC]);

        let annex_b = avcc_packet_to_annex_b(&pkt, 4).expect("valid avcc packet");
        let nals = split_annex_b_nals(&annex_b);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0], &[0x65, 0xAA, 0xBB]);
        assert_eq!(nals[1], &[0x41, 0xCC]);
    }
}
