//! Synthetic QR-scan workload: deterministic non-QR patterns (checkerboard
//! worst-case candidate pressure + smooth gradient) encoded as PNG in
//! memory. No screenshots, no prod data.
//! `cargo run --locked --release -p nedobot-qr --example bench_scan`

use std::hint::black_box;
use std::io::Cursor;
use std::time::Instant;

use image::{GrayImage, ImageFormat};

fn encode_png(image: &GrayImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .expect("synthetic PNG must encode");
    bytes.into_inner()
}

fn measure(label: &str, png: &[u8], iterations: usize) {
    let mut total_codes = 0_usize;
    let mut samples = Vec::with_capacity(7);
    for _ in 0..7 {
        let started = Instant::now();
        for _ in 0..iterations {
            let codes = nedobot_qr::scan_image(black_box(png)).expect("synthetic image must scan");
            total_codes = total_codes.saturating_add(codes.len());
        }
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    println!(
        "{label}: {} png bytes, median of 7 x {iterations} iterations: {:?}, {total_codes} codes across all samples",
        png.len(),
        samples[3],
    );
}

fn main() {
    // 1024x1024 checkerboard: maximal candidate pressure for the detector.
    let mut checker = GrayImage::new(1024, 1024);
    for (x, y, pixel) in checker.enumerate_pixels_mut() {
        let value = if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 };
        pixel.0 = [value];
    }
    measure("checkerboard-1024", &encode_png(&checker), 20);

    // Smooth gradient: cheap reject path.
    let mut gradient = GrayImage::new(1024, 1024);
    for (x, y, pixel) in gradient.enumerate_pixels_mut() {
        pixel.0 = [((x + y) % 256) as u8];
    }
    measure("gradient-1024", &encode_png(&gradient), 20);
}
