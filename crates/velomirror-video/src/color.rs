/// Fast integer BT.709 YUV420P to tightly-packed RGBA8 conversion.
///
/// Handles arbitrary plane strides produced by hardware/OpenH264 decoders without extra copies.
pub fn yuv420p_to_rgba8(
    width: usize,
    height: usize,
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
    dst: &mut [u8],
) {
    debug_assert!(dst.len() >= width * height * 4);

    for row in 0..height {
        let y_row = &y_plane[row * y_stride..row * y_stride + width];
        let uv_row = row >> 1;
        let u_row = &u_plane[uv_row * u_stride..];
        let v_row = &v_plane[uv_row * v_stride..];
        let dst_row = &mut dst[row * width * 4..(row + 1) * width * 4];

        for col in 0..width {
            let y_val = (y_row[col] as i32 - 16).max(0) * 298;
            let u_val = u_row[col >> 1] as i32 - 128;
            let v_val = v_row[col >> 1] as i32 - 128;

            // Integer approximation of BT.709 YUV->RGB
            let r = ((y_val + 459 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let g = ((y_val - 55 * u_val - 136 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let b = ((y_val + 541 * u_val + 128) >> 8).clamp(0, 255) as u8;

            let px = col * 4;
            dst_row[px] = r;
            dst_row[px + 1] = g;
            dst_row[px + 2] = b;
            dst_row[px + 3] = 255;
        }
    }
}

/// Fast integer BT.709 NV12 (semi-planar Y + interleaved UV) to RGBA8 conversion.
pub fn nv12_to_rgba8(
    width: usize,
    height: usize,
    y_plane: &[u8],
    uv_plane: &[u8],
    y_stride: usize,
    uv_stride: usize,
    dst: &mut [u8],
) {
    debug_assert!(dst.len() >= width * height * 4);

    for row in 0..height {
        let y_row = &y_plane[row * y_stride..row * y_stride + width];
        let uv_row = &uv_plane[(row >> 1) * uv_stride..];
        let dst_row = &mut dst[row * width * 4..(row + 1) * width * 4];

        for col in 0..width {
            let y_val = (y_row[col] as i32 - 16).max(0) * 298;
            let uv_idx = (col >> 1) * 2;
            let u_val = uv_row[uv_idx] as i32 - 128;
            let v_val = uv_row[uv_idx + 1] as i32 - 128;

            let r = ((y_val + 459 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let g = ((y_val - 55 * u_val - 136 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let b = ((y_val + 541 * u_val + 128) >> 8).clamp(0, 255) as u8;

            let px = col * 4;
            dst_row[px] = r;
            dst_row[px + 1] = g;
            dst_row[px + 2] = b;
            dst_row[px + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv420p_black_and_white_conversion() {
        let mut rgba = vec![0u8; 4 * 4 * 4];
        // Pure white in limited-range YUV: Y=235, U=128, V=128
        yuv420p_to_rgba8(
            4,
            4,
            &[235u8; 16],
            &[128u8; 4],
            &[128u8; 4],
            4,
            2,
            2,
            &mut rgba,
        );
        assert!(rgba[0] >= 253 && rgba[1] >= 253 && rgba[2] >= 253 && rgba[3] == 255);

        // Pure black in limited-range YUV: Y=16, U=128, V=128
        yuv420p_to_rgba8(
            4,
            4,
            &[16u8; 16],
            &[128u8; 4],
            &[128u8; 4],
            4,
            2,
            2,
            &mut rgba,
        );
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn nv12_neutral_gray_conversion() {
        let mut rgba = vec![0u8; 2 * 2 * 4];
        nv12_to_rgba8(2, 2, &[126u8; 4], &[128, 128], 2, 2, &mut rgba);
        // R == G == B for neutral gray
        assert_eq!(rgba[0], rgba[1]);
        assert_eq!(rgba[1], rgba[2]);
        assert_eq!(rgba[3], 255);
    }
}
