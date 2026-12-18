use qrcode::{Color, QrCode};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

pub fn render_qr_image(payload: &str, target_px: u32) -> Image {
    let Ok(code) = QrCode::new(payload.as_bytes()) else {
        return Image::default();
    };
    let modules = code.width() as u32;
    let quiet = 4u32;
    let total_modules = modules + quiet * 2;
    let scale = (target_px / total_modules).max(2);
    let size = total_modules * scale;

    let mut rgba = vec![255u8; (size * size * 4) as usize];

    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx as usize, my as usize)] == Color::Dark {
                let px0 = (mx + quiet) * scale;
                let py0 = (my + quiet) * scale;
                for dy in 0..scale {
                    for dx in 0..scale {
                        let idx = (((py0 + dy) * size + (px0 + dx)) * 4) as usize;
                        rgba[idx] = 11;
                        rgba[idx + 1] = 13;
                        rgba[idx + 2] = 18;
                        rgba[idx + 3] = 255;
                    }
                }
            }
        }
    }

    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, size, size);
    Image::from_rgba8(buf)
}
