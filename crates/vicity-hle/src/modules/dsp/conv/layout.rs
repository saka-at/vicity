//! Lab-only IR layout probe. Only the activation snapshot touches the title thread.

use std::hash::{DefaultHasher, Hasher};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};

use super::{BLOCK, Convolver, N};

const RESPONSES: usize = 16;
const PARTITIONS: usize = 256;

struct Snapshot {
    count: usize,
    bins: Vec<f32>,
}

static QUEUE: OnceLock<SyncSender<Snapshot>> = OnceLock::new();
static DONE: AtomicBool = AtomicBool::new(false);
static OVERFLOW: AtomicBool = AtomicBool::new(false);

pub(crate) fn start() -> bool {
    let (tx, rx) = mpsc::sync_channel(2 * RESPONSES);
    if let Err(error) = std::thread::Builder::new()
        .name("vicity DSP layout".into())
        .spawn(move || measure(rx))
    {
        tracing::warn!("DSP_LAYOUT worker failed: {error}");
        return false;
    }
    let _ = QUEUE.set(tx);
    true
}

pub(crate) fn capture(c: &Convolver) {
    if DONE.load(Ordering::Relaxed) {
        return;
    }
    // Already trimmed by Convolver::new. Never retain a title pointer or
    // wait for the analyzer to catch up with a burst of activations.
    let snapshot = Snapshot {
        count: c.partitions,
        bins: c.ir[..c.partitions.min(PARTITIONS) * N].to_vec(),
    };
    if let Err(TrySendError::Full(_)) = QUEUE.get().unwrap().try_send(snapshot) {
        OVERFLOW.store(true, Ordering::Relaxed);
    }
}

fn measure(rx: mpsc::Receiver<Snapshot>) {
    let mut seen = Vec::with_capacity(RESPONSES);
    let mut scratch = Convolver::new(&[0.0; N]).unwrap();
    for Snapshot { count, bins } in rx {
        if OVERFLOW.swap(false, Ordering::Relaxed) {
            tracing::warn!("DSP_LAYOUT queue full, activation skipped");
        }
        // For long IRs the identity covers the total length and captured prefix.
        let mut hash = DefaultHasher::new();
        hash.write_usize(count);
        for value in &bins {
            hash.write_u32(value.to_bits());
        }
        let id = hash.finish();
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        for (part, spectrum) in bins.chunks_exact(N).enumerate() {
            let ([first, second], peak) = analyze(&mut scratch, spectrum);
            tracing::info!(
                "DSP_LAYOUT ir={id:016x} part={part} count={count} input=spectrum \
                 e0={first:.8e} e1={second:.8e} peak={peak}"
            );
        }
        if seen.len() == RESPONSES {
            DONE.store(true, Ordering::Relaxed);
            break;
        }
    }
}

fn analyze(c: &mut Convolver, spectrum: &[f32]) -> ([f64; 2], usize) {
    // A unit impulse has X[k] = 1. Use process itself for the bin packing,
    // conjugate mirror, zero Nyquist and inverse sign. Its scratch buffer
    // retains BOTH halves before output selection and the 2/N gain.
    // With only one partition the input ring is overwritten on every call.
    c.ir.copy_from_slice(spectrum);
    let mut impulse = [0.0; BLOCK];
    impulse[0] = 1.0;
    c.process(&impulse, [1.0; 2], &mut [0.0; BLOCK]);
    let mut energy = [0.0; 2];
    let mut peak = 0;
    for (i, &(real, _)) in c.work.iter().enumerate() {
        let x = f64::from(real) * (2.0 / N as f64);
        energy[i / BLOCK] += x * x;
        if real.abs() > c.work[peak].0.abs() {
            peak = i;
        }
    }
    (energy, peak)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analytic_delays_land_in_the_correct_halves() {
        // Independent of the engine's forward FFT. A half-amplitude delayed
        // delta becomes unit amplitude under 2/N, less the missing Nyquist bin.
        let mut scratch = Convolver::new(&[0.0; N]).unwrap();
        for delay in [37, BLOCK - 1, BLOCK, BLOCK + 173] {
            let mut bins = Vec::with_capacity(N);
            for k in 0..BLOCK {
                let angle = -std::f64::consts::TAU * (delay * k) as f64 / N as f64;
                bins.extend([0.5 * angle.cos() as f32, 0.5 * angle.sin() as f32]);
            }
            let (energy, peak) = analyze(&mut scratch, &bins);
            assert_eq!(peak, delay);
            let half = delay / BLOCK;
            assert!(energy[half] > 0.999);
            assert!(energy[1 - half] < 0.0003);
            assert!((energy.iter().sum::<f64>() - (1.0 - 1.0 / N as f64)).abs() < 1e-6);
        }
    }

    #[test]
    fn engine_forward_transform_preserves_both_energies() {
        // Adjacent equal taps cancel Nyquist exactly.
        let mut taps = vec![(0.0, 0.0); N];
        taps[13..15].fill((0.25, 0.0));
        taps[BLOCK + 91..BLOCK + 93].fill((0.5, 0.0));
        super::super::fft().run(&mut taps, false);
        let bins: Vec<_> = taps[..BLOCK].iter().flat_map(|&(r, i)| [r, i]).collect();
        let mut scratch = Convolver::new(&[0.0; N]).unwrap();
        let ([first, second], peak) = analyze(&mut scratch, &bins);
        assert!((first - 0.5).abs() < 1e-6);
        assert!((second - 2.0).abs() < 1e-6);
        assert!((BLOCK + 91..BLOCK + 93).contains(&peak));
    }
}
