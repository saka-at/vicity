//! CPU model of the plane shader, using the draw's actual filter constants.
use super::{D3D12_VIEWPORT, interface_filter};

const UHD: [u32; 2] = [3840, 2160];

fn viewport(w: u32, h: u32) -> D3D12_VIEWPORT {
    D3D12_VIEWPORT { Width: w as f32, Height: h as f32, ..Default::default() }
}

#[test]
fn selects_filter_for_actual_viewport() {
    assert_eq!(interface_filter(UHD, &viewport(3840, 2160)), [0; 5]);
    assert_eq!(interface_filter(UHD, &viewport(5120, 2880)), [0; 5]);
    assert_eq!(interface_filter(UHD, &viewport(1920, 1080)), [0; 5]);
    let mut vp = viewport(2560, 1440);
    assert_eq!(interface_filter(UHD, &vp)[0], 1);
    vp.TopLeftX = 0.25;
    assert_eq!(interface_filter(UHD, &vp)[0], 2);
    let mixed = interface_filter(UHD, &viewport(1920, 2880));
    assert_eq!(mixed[0], 2);
    assert_eq!(f32::from_bits(mixed[3]), 2.0);
    assert_eq!(f32::from_bits(mixed[4]), 1.0);
}

// Coordinates in texels, with the first centre at 0.5. Expand each
// hardware tap into texel weights for comparison with exact coverage.
type Weights = Vec<(usize, f64)>;

fn taps(params: [u32; 5], axis: usize, p: usize, ratio: f64, quantize: bool) -> Weights {
    let mut weights = Vec::new();
    let mut linear = |at: f64, weight: f64| {
        let i = (at - 0.5).floor();
        let mut f = at - 0.5 - i;
        if quantize {
            // Model a sampler with eight fractional bits, not a GPU measurement.
            f = (f * 256.0).round() / 256.0;
        }
        for (index, fraction) in [(i, 1.0 - f), (i + 1.0, f)] {
            if fraction > 0.0 {
                weights.push(((index as usize).min(UHD[axis] as usize - 1), weight * fraction));
            }
        }
    };
    let center = (p as f64 + 0.5) * ratio;
    match params[0] {
        0 => linear(center, 1.0),
        1 => {
            let shift = f32::from_bits(params[1 + axis]) as f64 * UHD[axis] as f64;
            linear(center + if p % 2 == 0 { shift } else { -shift }, 1.0);
        }
        2 => {
            let span = f32::from_bits(params[3 + axis]) as f64;
            let start = center - span * 0.5;
            let lo = start - start.floor();
            let hi = lo + span;
            let mut i = 0.0;
            while i < hi {
                let a = (hi - i).clamp(0.0, 1.0) - (lo - i).clamp(0.0, 1.0);
                let b = (hi - i - 1.0).clamp(0.0, 1.0);
                linear(start.floor() + i + 0.5 + b / (a + b), (a + b) / span);
                i += 2.0;
            }
        }
        _ => unreachable!(),
    }
    weights
}

// Independent reference: intersect each source pixel with the output box.
fn area(p: usize, ratio: f64) -> Weights {
    let left = p as f64 * ratio;
    let right = (p + 1) as f64 * ratio;
    (left.floor() as usize..right.ceil() as usize)
        .map(|i| (i, (right.min(i as f64 + 1.0) - left.max(i as f64)) / ratio))
        .collect()
}

#[test]
fn normalized_offsets_match_coverage_and_keep_a_centered_bar_centered() {
    for (w, h) in [(3840, 2160), (2560, 1440), (1920, 1080), (1664, 936), (1280, 720)] {
        let params = interface_filter(UHD, &viewport(w, h));
        for (axis, n) in [w as usize, h as usize].into_iter().enumerate() {
            let size = UHD[axis] as usize;
            let ratio = size as f64 / n as f64;
            let mut mass = 0.0;
            let mut moment = 0.0;
            for p in 0..n {
                let ws = taps(params, axis, p, ratio, false);
                assert!((ws.iter().map(|t| t.1).sum::<f64>() - 1.0).abs() < 1e-10);
                for (i, expected) in area(p, ratio) {
                    let got: f64 = ws.iter().filter(|t| t.0 == i).map(|t| t.1).sum();
                    assert!((got - expected).abs() < 1e-6);
                }
                for (i, weight) in ws {
                    if (size / 2 - 2..size / 2 + 2).contains(&i) {
                        mass += weight;
                        moment += weight * (p as f64 + 0.5);
                    }
                }
            }
            assert!((moment / mass - n as f64 * 0.5).abs() < 1e-6);
        }
    }
}

#[test]
fn synthetic_4k_interface() {
    // White premultiplied RGBA (all four components equal). One-pixel
    // rules, translucent diagonals and small H/E strokes at varying phases.
    let mut src = Vec::with_capacity(3840 * 2160);
    for y in 0..2160 {
        for x in 0..3840 {
            let (u, v) = (x % 17, y % 13);
            let glyph = (2..=8).contains(&v) && (matches!(u, 2 | 6 | 9)
                || (v == 5 && (3..6).contains(&u))
                || (matches!(v, 2 | 5 | 8) && (10..14).contains(&u)));
            src.push(if glyph || x % 41 == 0 || y % 37 == 0 {
                1.0
            } else if (x + y) % 29 == 0 {
                0.5
            } else {
                0.0
            });
        }
    }
    let sample = |xs: &Weights, ys: &Weights| {
        let mut value = 0.0;
        for &(y, wy) in ys {
            for &(x, wx) in xs {
                value += src[y * 3840 + x] * wx * wy;
            }
        }
        value
    };
    for (w, h) in [(2560, 1440), (1920, 1080), (1664, 936), (1280, 720)] {
        let params = interface_filter(UHD, &viewport(w, h));
        let kernels = |axis: usize, n: u32| {
            let r = UHD[axis] as f64 / n as f64;
            (0..n as usize)
                .map(|p| (taps([0; 5], axis, p, r, true), taps(params, axis, p, r, true), area(p, r)))
                .collect::<Vec<_>>()
        };
        let xs = kernels(0, w);
        let mut error = [0.0; 2];
        for y in kernels(1, h) {
            for x in &xs {
                let reference = sample(&x.2, &y.2);
                error[0] += (sample(&x.0, &y.0) - reference).abs();
                error[1] += (sample(&x.1, &y.1) - reference).abs();
            }
        }
        let [old, new] = error.map(|e| e / (w * h) as f64);
        println!("{w}x{h} MAE vs area: single {old:.9}, filtered {new:.9}");
        if w == 1920 {
            assert_eq!([old, new], [0.0; 2]);
        } else {
            assert!(new < 0.001 && new < old * 0.02);
        }
    }
}
