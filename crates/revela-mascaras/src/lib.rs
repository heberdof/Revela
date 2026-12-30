//! Automatic masks, computed on your computer, with no network.
//!
//! Slow and blocking (from a tenth of a second to a few seconds, the first time above all): call it on a worker
//! thread, never on the window's.

mod edge;
mod memory;
mod person;
mod resize;
mod sky;
mod subject;
#[cfg(test)]
mod tests;

pub use person::Person;
pub use sky::Sky;
pub use subject::Subject;

use burn::tensor::wgpu::{WgpuBackend, WgpuInitError, WgpuSetup, wgpu};
use burn::tensor::{Device, DeviceKind, Tensor, TensorData};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

#[derive(Debug)]
pub enum Error {
    /// A file of the network that is missing, unreadable, or not the one this version was made for.
    File(PathBuf, String),
    /// The size said is not the size of the pixels given, or is empty.
    Picture,
    /// No GPU with the needed features (Vulkan on Linux).
    NoGpu(String),
    /// The card has only this many bytes free, too few for the network.
    LittleMemory(u64),
    Gpu(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::File(path, e) => write!(f, "{}: {e}", path.display()),
            Error::Picture => write!(f, "the picture's size does not match its pixels"),
            Error::NoGpu(e) => write!(f, "no usable GPU: {e}"),
            Error::LittleMemory(free) => write!(f, "too little memory free on the card: {} MiB", free >> 20),
            Error::Gpu(e) => write!(f, "GPU error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The card the masks are computed on, by a device of their own, made on first use and kept until the
/// program ends or the device is lost. Not the renderer's: burn chooses its shaders by what the card can do, so it needs a
/// device made with all of the card's features, and it answers that device's errors itself.
fn gpu() -> Result<Device, Error> {
    let mut gpu = GPU.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((device, _, true)) = &*gpu {
        return Ok(device.clone());
    }
    // with none of the renderer's made or closed meanwhile
    let _alone = revela_render::alone();
    if let Some((device, setup, works)) = &mut *gpu {
        // burn makes a card's device once: the next one is made here, as it makes its own, and given to it
        let made = setup.adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: setup.device.features(),
            required_limits: setup.device.limits(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            // SAFETY: the same burn asks for.
            experimental_features: unsafe { wgpu::ExperimentalFeatures::enabled() },
            ..Default::default()
        });
        // outside a browser it is ready at once
        let mut now = std::task::Context::from_waker(std::task::Waker::noop());
        let std::task::Poll::Ready(made) = std::pin::pin!(made).poll(&mut now) else {
            return Err(Error::Gpu("no new device".into()));
        };
        let (new, queue) = made.map_err(|e| Error::Gpu(e.to_string()))?;
        let new = WgpuSetup {
            device: new,
            queue,
            ..setup.clone()
        };
        *device = Device::wgpu_options()
            .setup(new.clone())
            .init()
            .map_err(|e| Error::Gpu(e.to_string()))?;
        (*setup, *works) = (new, true);
        return Ok(device.clone());
    }
    // Vulkan only, as the renderer
    let (device, setup) = card_first(
        |kind| {
            Device::wgpu_options()
                .graphics_api(WgpuBackend::Vulkan)
                .device_kind(kind)
                .init_with_setup()
        },
        |e| matches!(e, WgpuInitError::AdapterUnavailable { .. }),
    )
    .map_err(|e| Error::NoGpu(e.to_string()))?;
    #[cfg(test)]
    revela_render::test_end::leave_before_the_driver();
    Ok(gpu.insert((device, setup, true)).0.clone())
}

/// Opens the machine's card, and the processor's Vulkan only where there is no card. A card that is there and does not
/// open is an error, not a reason to take the processor.
fn card_first<T, E>(
    mut open: impl FnMut(DeviceKind) -> Result<T, E>,
    absent: impl Fn(&E) -> bool,
) -> Result<T, E> {
    for kind in [
        DeviceKind::DiscreteGpu(0),
        DeviceKind::IntegratedGpu(0),
        DeviceKind::VirtualGpu(0),
    ] {
        match open(kind) {
            Err(e) if absent(&e) => {}
            opened => return opened,
        }
    }
    // burn has no name for a card of any other kind: its own choice, which has the processor last
    open(DeviceKind::DefaultDevice)
}

/// The last is false once the device is lost.
static GPU: Mutex<Option<(Device, WgpuSetup, bool)>> = Mutex::new(None);

/// The bytes free on the card [`gpu`] gives; `None` where its driver does not tell.
fn free_memory() -> Option<u64> {
    GPU.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|(_, setup, _)| memory::free(&setup.adapter))
}

/// The card a network is on, its last field: once the network's numbers are let go, their memory goes back to the
/// card, instead of waiting for the next work there. A device that was lost (a driver out of memory, or started over)
/// never works again: it is let go here, and the next network gets another.
struct Card(Device);

impl Drop for Card {
    fn drop(&mut self) {
        let two = guarded(|| {
            (Tensor::<1>::from_data([1.0f32], &self.0) + 1.0)
                .try_into_vec_as::<f32>()
                .map_err(|e| Error::Gpu(e.to_string()))
        });
        if !two.is_ok_and(|two| two == [2.0]) {
            let mut gpu = GPU.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, _, works)) = gpu.as_mut().filter(|(device, ..)| *device == self.0) {
                *works = false;
            }
        }
        let _ = guarded(|| {
            self.0.memory_cleanup();
            Ok(())
        });
    }
}

/// Work on the card, where burn answers some failures (a card out of memory) with a panic raised again on
/// this thread: here it becomes an error.
fn guarded<T>(work: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        Err(Error::Gpu(said.unwrap_or_else(|| "the card stopped".into())))
    })
}

/// The largest file of the Sky and the Person that is read (our own design: over twice the largest there is, and small
/// enough to hold in memory).
const FILE_MOST: u64 = 64 << 20;

/// How much of a file is read between two looks at whether it is still wanted (our own design: a few thousandths of a
/// second each).
const PIECE: u64 = 4 << 20;

fn still_wanted(unwanted: &AtomicBool) -> Result<(), Error> {
    if unwanted.load(Ordering::Relaxed) {
        Err(Error::Gpu("no longer wanted".into()))
    } else {
        Ok(())
    }
}

/// A file of a network, checked by its SHA-256 to be the one this code was written for: one that is damaged, different or
/// forged on purpose stops here, before the card sees it.
/// Once `unwanted` is set it is not read to the end.
fn file(folder: &Path, name: &str, sum: &str, most: u64, unwanted: &AtomicBool) -> Result<Vec<u8>, Error> {
    let path = folder.join(name);
    let read = || {
        let mut file = std::fs::File::open(&path)?;
        let (mut bytes, mut digest) = (vec![], Sha256::new());
        if file.metadata()?.len() <= most {
            while !unwanted.load(Ordering::Relaxed) {
                let had = bytes.len();
                file.by_ref()
                    .take((most - had as u64).min(PIECE))
                    .read_to_end(&mut bytes)?;
                if bytes.len() == had {
                    break;
                }
                digest.update(&bytes[had..]);
            }
        }
        std::io::Result::Ok((bytes, format!("{:x}", digest.finalize())))
    };
    let read = read();
    still_wanted(unwanted)?;
    match read {
        Ok((bytes, its)) if its == sum => Ok(bytes),
        Ok(_) => Err(Error::File(
            path,
            "damaged, or not the file of this version".into(),
        )),
        Err(e) => Err(Error::File(path, e.to_string())),
    }
}

/// What the network `forward` answers for a picture (`rgba`, width, height), squashed to a square of `side`, with
/// the `usual` mean and spread of each channel taken out. The card's memory used on the way is given back before
/// this returns.
fn ask(
    device: &Device,
    (rgba, width, height): (&[u8], usize, usize),
    side: usize,
    usual: ([f64; 3], [f64; 3]),
    forward: impl FnOnce(Tensor<4>) -> Option<Tensor<4>>,
) -> Result<Plane, Error> {
    if rgba.is_empty() || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len()) {
        return Err(Error::Picture);
    }
    let picture = prepare(&resize::squash(rgba, width, height, side), usual);
    let values = guarded(|| {
        let picture = Tensor::<4>::from_data(TensorData::new(picture, [1, 3, side, side]), device);
        let answer = forward(picture).ok_or_else(|| Error::Gpu("the network gave no answer".into()))?;
        let values = answer
            .try_into_vec_as::<f32>()
            .map_err(|e| Error::Gpu(e.to_string()))?;
        // half precision holds no number over 65504: past it there is no answer, which is not an answer of nothing
        if values.iter().all(|v| v.is_finite()) {
            Ok(values)
        } else {
            Err(Error::Gpu("the network's answer is not a number".into()))
        }
    });
    guarded(|| {
        device.memory_cleanup();
        Ok(())
    })?;
    Ok(Plane {
        width: side,
        height: side,
        values: values?,
    })
}

/// How much of what is found must be found again in the mirrored picture, from 0 to 1 (our own design). On our test
/// photos the people who were the subject gave 0.599 or more, and it left out over half of the masks of photos with
/// nobody (many small people are left out too); photos of one clear subject gave 0.602 or more, and it left out a third
/// of the masks of photos with none.
const AGREES: f32 = 0.5;

/// What `look` finds in the picture (`rgba`, width), if it finds it again in the picture mirrored; else a plane of
/// nothing. A network that must always answer is seldom sure of what is not there.
fn twice(
    (rgba, width): (&[u8], usize),
    look: impl Fn(&[u8]) -> Result<Plane, Error>,
) -> Result<Plane, Error> {
    let mut found = look(rgba)?;
    let mirrored: Vec<u8> = rgba
        .chunks_exact(width * 4)
        .flat_map(|row| row.as_chunks::<4>().0.iter().rev().flatten().copied())
        .collect();
    if agreement(&found, &look(&mirrored)?) < AGREES {
        found.values.fill(0.0);
    }
    Ok(found)
}

/// What two planes share, of what either has; `b` is of the mirrored picture.
fn agreement(a: &Plane, b: &Plane) -> f32 {
    let mirrored = b.values.chunks_exact(b.width).flat_map(|row| row.iter().rev());
    let (shared, either) = a
        .values
        .iter()
        .zip(mirrored)
        .fold((0.0, 0.0f32), |(s, e), (a, b)| (s + a.min(*b), e + a.max(*b)));
    shared / either.max(f32::MIN_POSITIVE)
}

/// An RGB picture as a network takes it: each channel in its own plane, its usual mean and spread taken out.
fn prepare(small: &[u8], (mean, spread): ([f64; 3], [f64; 3])) -> Vec<f32> {
    (0..3)
        .flat_map(|c| {
            small
                .iter()
                .skip(c)
                .step_by(3)
                .map(move |v| ((f64::from(f32::from(*v) / 255.0) - mean[c]) / spread[c]) as f32)
        })
        .collect()
}

/// How much each place of a picture belongs to a mask: rows of values from 0 to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub values: Vec<f32>,
}

/// What the edge of a mask is made of, which says how it is brought to the photo's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    /// The sky's: what is seen between thin branches counts as sky.
    Branches,
    /// People's and subjects': soft, and already told by the network.
    Hair,
}

impl Plane {
    /// The same plane at another size, usually the photo's.
    pub fn resized(&self, width: usize, height: usize) -> Plane {
        let values = resize::plane(&self.values, (self.width, self.height), (width, height));
        Plane {
            width,
            height,
            values,
        }
    }

    /// The plane as weights from 0 to 255 at the photo's size, its edge following the edges of the photo
    /// `rgba` (8-bit sRGB, upright, four bytes a pixel; alpha is not looked at). No card; a fraction of a
    /// second, on every core.
    pub fn on_photo(&self, edge: Edge, rgba: &[u8], width: usize, height: usize) -> Result<Vec<u8>, Error> {
        if rgba.is_empty()
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
            || self.values.is_empty()
        {
            return Err(Error::Picture);
        }
        Ok(edge::follow(
            edge,
            &self.values,
            (self.width, self.height),
            rgba,
            (width, height),
        ))
    }
}
