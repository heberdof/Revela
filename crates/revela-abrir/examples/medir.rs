//! Opens each photo given and prints its size, orientation, time to open and value range.
//! Usage: cargo run --release --example medir -- <photo>...

fn main() {
    for arg in std::env::args().skip(1) {
        let path = std::path::Path::new(&arg);
        let name = path.extension().and_then(|e| e.to_str()).unwrap_or("?");
        let t = std::time::Instant::now();
        match revela_abrir::open(path) {
            Ok(p) => {
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                let (lo, hi) = p
                    .rgb
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
                let mean = p.rgb.iter().map(|&v| v as f64).sum::<f64>() / p.rgb.len() as f64;
                println!(
                    "{name}: {:?} {}x{} orientation {} in {ms:.0} ms, values {lo:.3}..{hi:.3}, mean {mean:.3}",
                    p.kind, p.width, p.height, p.orientation
                );
            }
            Err(revela_abrir::Error::RawNotDeveloped { reason, preview }) => {
                println!(
                    "{name}: not developed ({reason}); embedded preview: {} bytes",
                    preview.map_or(0, |p| p.len())
                )
            }
            Err(e) => println!("{name}: {e}"),
        }
    }
}
