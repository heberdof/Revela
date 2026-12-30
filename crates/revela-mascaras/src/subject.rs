//! The Subject network: read from its file (`data/masks/subject/subject.bin`) and run on the card.
//!
//! The file (`scripts/subject-weights.py` makes it) begins with lines of text, one for each table of numbers: its
//! name, "half" or "single" (floats of 16 or 32 bits), its sizes. After an empty line come the numbers.
//!
//! What is done with the tables is written here, after the network's own description (its authors' text is beside
//! the file): the picture is looked at whole and at half its size by a Swin Transformer (Liu et al., 2021), in
//! squares of [`WINDOW`] places and four stages, and the mask is drawn from the last stage back to the first, the
//! picture being shown again at each. The same tables serve pictures of any side that is a multiple of 64.

use crate::{Card, Error, Plane, ask, file, free_memory, gpu, guarded, still_wanted, twice};
use burn::tensor::module::{conv2d, deform_conv2d, interpolate, layer_norm, linear};
use burn::tensor::ops::{ConvOptions, DeformConvOptions, InterpolateMode, InterpolateOptions, PadMode};
use burn::tensor::{DType, Device, Int, Tensor, TensorData, activation, f16};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The side of the square picture the network is given, by the memory free on the card, in bytes (our own design; on
/// an 8 GB card a mask was measured to take at most 1.6 GB, 1 GB and 0.5 GB). It was trained at the first; in smaller
/// pictures it loses thin things.
pub(crate) const SIDES: [(u64, usize); 3] = [(2560 << 20, 1024), (1536 << 20, 768), (1024 << 20, 512)];
/// The usual mean and spread of each channel, as the Sky's.
const USUAL: ([f64; 3], [f64; 3]) = ([0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
/// The file, its size and its SHA-256.
pub(crate) const FILE: &str = "subject.bin";
pub(crate) const FILE_SIZE: u64 = 88_920_723;
pub(crate) const SUM: &str = "b9dca8bf46b46fe756f7d7e001ca2af348ef1ecced034ab0b411e3046d070a83";
/// The numbers on the way: half precision takes half the memory. The evening out of the channels is done in single.
const HALF: DType = DType::F16;
/// Added to a variance, by the network's description.
const EPSILON: f64 = 1e-5;
/// The side of the squares of places that look at each other, and how far they are moved every other time.
const WINDOW: usize = 7;
const MOVED: usize = WINDOW / 2;
/// The blocks of each stage, and in how many parts the channels look around.
const STAGES: [(usize, usize); 4] = [(2, 3), (2, 6), (6, 12), (2, 24)];
/// Takes a place out of the sight of another: added before the exponential, it leaves nothing (our own design: the
/// description adds minus infinity; this is as good, and half precision holds it).
const UNSEEN: f32 = -1e4;

/// The Subject network on the card, ready to be asked for masks.
pub struct Subject {
    tables: Tables,
    side: usize,
    unwanted: Arc<AtomicBool>,
    card: Card,
}

/// The tables by name, each with its sizes and its numbers in one row.
type Tables = HashMap<String, (Vec<usize>, Tensor<1>)>;

/// The side for a card with this much memory free. A card that does not tell is asked for the least.
fn side(free: Option<u64>) -> Result<usize, Error> {
    let Some(free) = free else {
        return Ok(SIDES[SIDES.len() - 1].1);
    };
    SIDES
        .iter()
        .find(|(least, _)| free >= *least)
        .map(|(_, side)| *side)
        .ok_or(Error::LittleMemory(free))
}

impl Subject {
    /// Reads `subject.bin` from `folder`. How closely the picture will be looked at is chosen here, by the memory
    /// free on the card.
    pub fn load(folder: &Path) -> Result<Self, Error> {
        Self::load_with(folder, |free| free, Arc::default())
    }

    /// The same with what `free` makes of the memory the card says is free: a card with less can be tried on any other.
    /// Once `unwanted` is set, the reading or the mask being made stops at the next step, with an error, and the card is
    /// given back.
    pub fn load_with(
        folder: &Path,
        free: impl FnOnce(Option<u64>) -> Option<u64>,
        unwanted: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        Self::load_at(folder, |told| side(free(told)), unwanted)
    }

    pub(crate) fn load_at(
        folder: &Path,
        side: impl FnOnce(Option<u64>) -> Result<usize, Error>,
        unwanted: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        // what can be known at once is said before the whole file is read
        let path = folder.join(FILE);
        match std::fs::metadata(&path) {
            Ok(m) if m.len() == FILE_SIZE => {}
            Ok(_) => return Err(Error::File(path, "not the file of this version".into())),
            Err(e) => return Err(Error::File(path, e.to_string())),
        }
        let card = Card(gpu()?);
        if !guarded(|| Ok(card.0.supports_dtype(HALF)))? {
            return Err(Error::NoGpu("it has no half precision".into()));
        }
        let side = side(free_memory())?;
        let bytes = file(folder, FILE, SUM, FILE_SIZE, &unwanted)?;
        let tables = guarded(|| Ok(parse(&bytes, &card.0, || !unwanted.load(Ordering::Relaxed))))?;
        still_wanted(&unwanted)?;
        let tables =
            tables.ok_or_else(|| Error::File(folder.into(), "not a network this version can run".into()))?;
        Ok(Subject {
            tables,
            side,
            unwanted,
            card,
        })
    }

    /// How much each place of the picture is of its main subject, as a square plane of the side chosen; the rest
    /// as [`crate::Sky::mask`]. Where nothing stands out the network may still take something, but less often the same
    /// twice (see [`twice`]). In the smaller pictures it is asked once: there it takes less that is not there, and on our
    /// test photos asking again lost more subjects than wrong masks.
    pub fn mask(&self, rgba: &[u8], width: usize, height: usize) -> Result<Plane, Error> {
        let look = |rgba: &[u8]| {
            ask(&self.card.0, (rgba, width, height), self.side, USUAL, |picture| {
                self.forward(picture)
            })
        };
        if self.side == SIDES[0].1 {
            twice((rgba, width), look)
        } else {
            look(rgba)
        }
    }

    /// Every step of the network begins by asking for its tables: here it stops once it is not wanted.
    fn table<const D: usize>(&self, name: &str) -> Option<Tensor<D>> {
        if self.unwanted.load(Ordering::Relaxed) {
            return None;
        }
        let (sizes, numbers) = self.tables.get(name)?;
        Some(
            numbers
                .clone()
                .reshape(<[usize; D]>::try_from(sizes.as_slice()).ok()?),
        )
    }

    /// The offsets of the layer `at`, where it has them.
    fn bias(&self, at: &str) -> Option<Tensor<1>> {
        self.table::<1>(&format!("{at}.bias")).map(|b| b.cast(HALF))
    }

    /// A convolution that keeps the picture's size, or takes it down by its own.
    fn convolve(&self, at: &str, x: Tensor<4>, down: bool) -> Option<Tensor<4>> {
        let weights = self.table::<4>(&format!("{at}.weight"))?;
        let kernel = weights.dims()[2];
        let (stride, pad) = if down { (kernel, 0) } else { (1, kernel / 2) };
        Some(conv2d(
            x,
            weights,
            self.bias(at),
            ConvOptions::new([stride; 2], [pad; 2], [1; 2], 1),
        ))
    }

    /// Takes each channel to the mean and spread found in training.
    fn even(&self, at: &str, x: Tensor<4>) -> Option<Tensor<4>> {
        let of = |name: &str| self.table::<1>(&format!("{at}.{name}"));
        let by = of("weight")? / (of("running_var")? + EPSILON).sqrt();
        let plus = of("bias")? - of("running_mean")? * by.clone();
        let [by, plus] = [by, plus].map(|t| t.cast(HALF).reshape([1, x.dims()[1], 1, 1]));
        Some(x * by + plus)
    }

    /// Takes each place to a mean and a spread of its own, over its channels (the last dimension).
    fn level(&self, at: &str, x: Tensor<4>) -> Option<Tensor<4>> {
        let of = |name: &str| self.table::<1>(&format!("{at}.{name}"));
        Some(layer_norm(x.cast(DType::F32), of("weight")?, Some(of("bias")?), EPSILON).cast(HALF))
    }

    /// A product by a table, over the channels in the last dimension.
    fn product<const D: usize>(&self, at: &str, x: Tensor<D>) -> Option<Tensor<D>> {
        Some(linear(
            x,
            self.table::<2>(&format!("{at}.weight"))?.transpose(),
            self.bias(at),
        ))
    }

    /// The four stages of a square picture, each half the size of the one before.
    fn stages(&self, picture: Tensor<4>) -> Option<Vec<Tensor<4>>> {
        let x = self.convolve("bb.patch_embed.proj", picture, true)?;
        // from here on the channels come last
        let mut x = self.level("bb.patch_embed.norm", x.permute([0, 2, 3, 1]))?;
        let mut out = vec![];
        for (stage, (blocks, heads)) in STAGES.into_iter().enumerate() {
            let [_, n, _, channels] = x.dims();
            let apart = Tensor::<4>::from_data(apart(n.next_multiple_of(WINDOW)), (&self.card.0, HALF));
            for block in 0..blocks {
                x = self.block(
                    &format!("bb.layers.{stage}.blocks.{block}"),
                    x,
                    heads,
                    (block % 2 == 1).then(|| apart.clone()),
                )?;
            }
            out.push(
                self.level(&format!("bb.norm{stage}"), x.clone())?
                    .permute([0, 3, 1, 2]),
            );
            if stage + 1 < STAGES.len() {
                // each four places become one, their channels in a row: by columns, then by rows
                x = x
                    .reshape([1, n / 2, 2, n / 2, 2, channels])
                    .permute([0, 1, 3, 4, 2, 5])
                    .reshape([1, n / 2, n / 2, channels * 4]);
                x = self.product(
                    &format!("bb.layers.{stage}.downsample.reduction"),
                    self.level(&format!("bb.layers.{stage}.downsample.norm"), x)?,
                )?;
            }
        }
        Some(out)
    }

    /// Each place takes from those of its square, and then works on its own. With `apart`, the squares are moved.
    fn block(&self, at: &str, x: Tensor<4>, heads: usize, apart: Option<Tensor<4>>) -> Option<Tensor<4>> {
        const SQUARE: usize = WINDOW * WINDOW;
        let [_, n, _, channels] = x.dims();
        let whole = n.next_multiple_of(WINDOW);
        let (across, by) = (whole / WINDOW, MOVED as i64);
        let mut y = self.level(&format!("{at}.norm1"), x.clone())?;
        if whole > n {
            y = y.pad(
                [(0, 0), (0, whole - n), (0, whole - n), (0, 0)],
                PadMode::Constant(0.0),
            );
        }
        if apart.is_some() {
            y = y.roll(&[-by, -by], &[1, 2]);
        }
        let y = y
            .reshape([1, across, WINDOW, across, WINDOW, channels])
            .permute([0, 1, 3, 2, 4, 5])
            .reshape([across * across, SQUARE, channels]);

        let asked = self
            .product(&format!("{at}.attn.qkv"), y)?
            .reshape([across * across, SQUARE, 3, heads, channels / heads])
            .permute([2, 0, 3, 1, 4]);
        let [q, k, v] = [0, 1, 2].map(|i| asked.clone().narrow(0, i, 1).squeeze_dim::<4>(0));
        // how much is taken by where the other place is, seen from this one
        let steps = |i: usize, j: usize| {
            (i / WINDOW + WINDOW - 1 - j / WINDOW) * (2 * WINDOW - 1) + i % WINDOW + WINDOW - 1 - j % WINDOW
        };
        let steps: Vec<i32> = (0..SQUARE * SQUARE)
            .map(|i| steps(i / SQUARE, i % SQUARE) as i32)
            .collect();
        let steps = Tensor::<1, Int>::from_data(TensorData::new(steps, [SQUARE * SQUARE]), &self.card.0);
        let near = self
            .table::<2>(&format!("{at}.attn.relative_position_bias_table"))?
            .select(0, steps)
            .reshape([1, SQUARE, SQUARE, heads])
            .permute([0, 3, 1, 2]);
        let mut seen = (q * ((channels / heads) as f64).powf(-0.5)).matmul(k.swap_dims(2, 3)) + near;
        let moved = apart.is_some();
        if let Some(apart) = apart {
            seen = seen + apart;
        }
        let y = activation::softmax(seen, 3).matmul(v).swap_dims(1, 2).reshape([
            across * across,
            SQUARE,
            channels,
        ]);
        let y = self.product(&format!("{at}.attn.proj"), y)?;

        let mut y = y
            .reshape([1, across, across, WINDOW, WINDOW, channels])
            .permute([0, 1, 3, 2, 4, 5])
            .reshape([1, whole, whole, channels]);
        if moved {
            y = y.roll(&[by, by], &[1, 2]);
        }
        let x = x + y.slice([0..1, 0..n, 0..n]);
        let y = self.product(
            &format!("{at}.mlp.fc1"),
            self.level(&format!("{at}.norm2"), x.clone())?,
        )?;
        Some(x + self.product(&format!("{at}.mlp.fc2"), activation::gelu(y))?)
    }

    /// A step of the drawing: takes from places around that it chooses itself, at three distances, and from the whole.
    fn draw(&self, at: &str, x: Tensor<4>) -> Option<Tensor<4>> {
        let x = activation::relu(self.even(
            &format!("{at}.bn_in"),
            self.convolve(&format!("{at}.conv_in"), x, false)?,
        )?);
        let n = x.dims()[2];
        let at_dec = format!("{at}.dec_att");
        let mut parts = vec![];
        for part in ["aspp1", "aspp_deforms.0", "aspp_deforms.1", "aspp_deforms.2"] {
            let at = format!("{at_dec}.{part}");
            let weights = self.table::<4>(&format!("{at}.atrous_conv.regular_conv.weight"))?;
            let pad = weights.dims()[2] / 2;
            let places = self.convolve(&format!("{at}.atrous_conv.offset_conv"), x.clone(), false)?;
            let much = activation::sigmoid(self.convolve(
                &format!("{at}.atrous_conv.modulator_conv"),
                x.clone(),
                false,
            )?) * 2.0;
            let y = deform_conv2d(
                x.clone(),
                places,
                weights,
                Some(much),
                None,
                DeformConvOptions::new([1; 2], [pad; 2], [1; 2], 1, 1),
            );
            parts.push(activation::relu(self.even(&format!("{at}.bn"), y)?));
        }
        // the sum of so many places does not fit in half precision
        let mean = x.cast(DType::F32).mean_dims(&[2, 3]).cast(HALF);
        let mean = self.even(
            &format!("{at_dec}.global_avg_pool.2"),
            self.convolve(&format!("{at_dec}.global_avg_pool.1"), mean, false)?,
        )?;
        parts.push(activation::relu(mean).expand([1, -1, n as i32, n as i32]));
        let x = self.convolve(&format!("{at_dec}.conv1"), Tensor::cat(parts, 1), false)?;
        let x = activation::relu(self.even(&format!("{at_dec}.bn1"), x)?);
        self.even(
            &format!("{at}.bn_out"),
            self.convolve(&format!("{at}.conv_out"), x, false)?,
        )
    }

    /// The picture again, at `n` places each way, all of its points in the channels.
    fn again(&self, step: usize, picture: &Tensor<4>, n: usize) -> Option<Tensor<4>> {
        let each = picture.dims()[2] / n;
        let x = picture
            .clone()
            .reshape([1, 3, each, n, each, n])
            .permute([0, 1, 2, 4, 3, 5])
            .reshape([1, 3 * each * each, n, n]);
        self.convolve(
            &format!("decoder.ipt_blk{step}.conv_out"),
            self.convolve(&format!("decoder.ipt_blk{step}.conv1"), x, false)?,
            false,
        )
    }

    fn forward(&self, picture: Tensor<4>) -> Option<Tensor<4>> {
        let side = picture.dims()[2];
        let picture = picture.cast(HALF);
        let smaller = self.stages(sized(picture.clone(), side / 2))?;
        let mut stages: Vec<_> = self
            .stages(picture.clone())?
            .into_iter()
            .zip(smaller)
            .map(|(x, small)| {
                let n = x.dims()[2];
                Tensor::cat(vec![x, sized(small, n)], 1)
            })
            .collect();
        let last = stages.pop()?;
        let n = last.dims()[2];
        let all = stages.iter().map(|x| sized(x.clone(), n)).chain([last]).collect();
        let mut x = self.draw("squeeze_module.0", Tensor::cat(all, 1))?;
        for step in [4, 3, 2] {
            let again = self.again(step + 1, &picture, x.dims()[2])?;
            x = self.draw(
                &format!("decoder.decoder_block{step}"),
                Tensor::cat(vec![x, again], 1),
            )?;
            let edges = self.convolve(&format!("decoder.gdt_convs_{step}.0"), x.clone(), false)?;
            let edges = activation::relu(self.even(&format!("decoder.gdt_convs_{step}.1"), edges)?);
            x = x * activation::sigmoid(self.convolve(
                &format!("decoder.gdt_convs_attn_{step}.0"),
                edges,
                false,
            )?);
            let stage = stages.pop()?;
            x = sized(x, stage.dims()[2])
                + self.convolve(&format!("decoder.lateral_block{step}.conv"), stage, false)?;
        }
        let again = self.again(2, &picture, x.dims()[2])?;
        let x = self.draw("decoder.decoder_block1", Tensor::cat(vec![x, again], 1))?;
        // the description enlarges `x`, puts the picture beside it, and adds the channels up by one table. The sums
        // are the same with each part added up on its own, `x` before it is enlarged, for a third of the memory
        let table = self.table::<4>("decoder.conv_out1.0.weight")?;
        let sum = |x: Tensor<4>, from: usize| {
            let table = table.clone().narrow(1, from, x.dims()[1]);
            conv2d(x, table, None, ConvOptions::new([1; 2], [0; 2], [1; 2], 1)).cast(DType::F32)
        };
        let drawn = x.dims()[1];
        let x = sized(sum(x, 0), side) + sum(self.again(1, &picture, side)?, drawn);
        Some(activation::sigmoid(
            x + self.table::<1>("decoder.conv_out1.0.bias")?.reshape([1, 1, 1, 1]),
        ))
    }
}

/// At another size, corner to corner.
fn sized(x: Tensor<4>, n: usize) -> Tensor<4> {
    interpolate(
        x,
        InterpolateOptions::new(InterpolateMode::Bilinear)
            .with_align_corners(true)
            .with_output_size([n; 2]),
    )
}

/// For `n` places each way moved round by [`MOVED`]: what keeps those that came from the other end out of the sight of
/// their neighbours, square by square.
fn apart(n: usize) -> TensorData {
    let across = n / WINDOW;
    let part = |v: usize| usize::from(v + WINDOW >= n) + usize::from(v + MOVED >= n);
    let part = |square: usize, i: usize| {
        (
            part(square / across * WINDOW + i / WINDOW),
            part(square % across * WINDOW + i % WINDOW),
        )
    };
    let places = WINDOW * WINDOW;
    let mut values = vec![0.0f32; across * across * places * places];
    for (at, row) in values.chunks_exact_mut(places).enumerate() {
        let (square, i) = (at / places, at % places);
        for (j, v) in row.iter_mut().enumerate() {
            if part(square, i) != part(square, j) {
                *v = UNSEEN;
            }
        }
    }
    TensorData::new(values, [across * across, 1, places, places])
}

/// `None` where the file does not follow its format, or once it is not wanted.
pub(crate) fn parse(file: &[u8], device: &Device, wanted: impl Fn() -> bool) -> Option<Tables> {
    let end = file.windows(2).position(|two| two == b"\n\n")?;
    let mut numbers = &file[end + 2..];
    let mut tables = Tables::new();
    for line in std::str::from_utf8(&file[..end]).ok()?.lines() {
        if !wanted() {
            return None;
        }
        let mut words = line.split(' ');
        let (name, kind) = (words.next()?, words.next()?);
        let sizes = words
            .map(|w| w.parse().ok().filter(|n| *n > 0))
            .collect::<Option<Vec<usize>>>()?;
        let count = sizes.iter().try_fold(1usize, |n, size| n.checked_mul(*size))?;
        let mut take = |bytes: usize| {
            let (these, rest) = numbers.split_at_checked(count.checked_mul(bytes)?)?;
            numbers = rest;
            Some(these)
        };
        let numbers = match kind {
            "half" => Tensor::from_data(
                TensorData::new(
                    take(2)?
                        .as_chunks()
                        .0
                        .iter()
                        .map(|c| f16::from_le_bytes(*c))
                        .collect::<Vec<_>>(),
                    [count],
                ),
                (device, HALF),
            ),
            "single" => Tensor::from_data(
                TensorData::new(
                    take(4)?
                        .as_chunks()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect::<Vec<_>>(),
                    [count],
                ),
                (device, DType::F32),
            ),
            _ => return None,
        };
        tables.insert(name.to_owned(), (sizes, numbers));
    }
    numbers.is_empty().then_some(tables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{NETS, largest_asked_for, on_card};

    #[test]
    fn the_packages_take_the_file_this_code_was_written_for() {
        let read = |recipe: &str| {
            std::fs::read_to_string(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(recipe))
                .unwrap()
        };
        for recipe in [
            "pacote/arch/PKGBUILD",
            "flatpak/org.koema.Revela.yml",
            "scripts/appimage.sh",
        ] {
            assert!(read(recipe).contains(SUM), "{recipe}");
        }
        // the only recipe that cannot work out the version by itself
        let address = concat!("/download/v", env!("CARGO_PKG_VERSION"), "/subject.bin");
        assert!(
            read("flatpak/org.koema.Revela.yml").contains(address),
            "the Flatpak takes the file of another version"
        );
    }

    /// `scripts/subject-weights.py` never leaves a file of another sum under the name, nor its own unfinished one.
    #[test]
    fn the_file_made_from_the_authors_is_there_whole_or_not_at_all() {
        let run = match std::process::Command::new("python3")
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/subject-weights-test.py"
            ))
            .output()
        {
            Ok(run) => run,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return println!("skipped, this machine has no python3");
            }
            Err(e) => panic!("{e}"),
        };
        let said = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{said}");
        if said.contains("skipped") {
            println!("{said}");
        }
    }

    #[test]
    fn the_picture_is_as_large_as_the_free_memory_lets_it() {
        let mib = |n: u64| Some(n << 20);
        for (free, wanted) in [
            (None, 512),
            (mib(8000), 1024),
            (mib(2560), 1024),
            (mib(2559), 768),
            (mib(1536), 768),
            (mib(1535), 512),
            (mib(1024), 512),
        ] {
            assert_eq!(side(free).unwrap(), wanted, "{free:?}");
        }
        for free in [mib(1023), Some(0)] {
            assert!(
                matches!(side(free), Err(Error::LittleMemory(f)) if Some(f) == free),
                "{free:?}"
            );
        }
    }

    #[test]
    fn places_from_the_two_ends_do_not_see_each_other() {
        // two squares each way: the last three rows and columns came round from the first ones
        let values: Vec<f32> = apart(14).try_to_vec().unwrap();
        let sees = |square: usize, a: (usize, usize), b: (usize, usize)| {
            values[(square * 49 + a.0 * 7 + a.1) * 49 + b.0 * 7 + b.1] == 0.0
        };
        assert!(sees(0, (0, 0), (6, 6)), "the first square is of one piece");
        assert!(sees(3, (0, 0), (3, 3)) && sees(3, (4, 4), (6, 6)));
        assert!(!sees(3, (3, 0), (4, 0)) && !sees(3, (0, 4), (0, 3)) && !sees(3, (0, 4), (4, 0)));
        assert!(
            sees(1, (0, 0), (6, 3)) && !sees(1, (0, 3), (0, 4)),
            "at the right only the columns are apart"
        );
    }

    fn small_file() -> Vec<u8> {
        [
            &b"first.weight half 2 3\nfirst.bias single 2\n\n"[..],
            &[0, 0x3c].repeat(6),
            &1f32.to_le_bytes().repeat(2),
        ]
        .concat()
    }

    #[test]
    fn a_file_cut_or_changed_anywhere_is_an_error_and_never_a_panic() {
        if on_card(&NETS[0]).is_none() {
            return;
        }
        let card = gpu().unwrap();
        let (whole, wanted) = (small_file(), std::cell::Cell::new(true));
        let tables = parse(&whole, &card, || true).unwrap();
        assert_eq!(
            (
                tables.len(),
                &tables["first.weight"].0,
                tables["first.weight"].1.dtype()
            ),
            (2, &vec![2, 3], HALF)
        );
        assert_eq!(
            tables["first.bias"]
                .1
                .clone()
                .into_data()
                .try_to_vec::<f32>()
                .unwrap(),
            [1.0, 1.0]
        );
        let read = |bytes: &[u8], what: &str| {
            let (read, most) = largest_asked_for(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    parse(bytes, &card, || wanted.get()).is_some()
                }))
            });
            assert!(most <= 64 * whole.len(), "{what}: {most} bytes asked for at once");
            read.unwrap_or_else(|_| panic!("{what}: a panic"))
        };
        for n in 0..whole.len() {
            assert!(!read(&whole[..n], &format!("cut at {n}")), "cut at {n}");
        }
        for (at, change) in (0..whole.len())
            .flat_map(|at| [0, 0xff, whole[at] ^ 1, whole[at] ^ 0x80, b' ', b'\n', b'9'].map(|b| (at, b)))
        {
            let mut bytes = whole.clone();
            bytes[at] = change;
            read(&bytes, &format!("byte {at} as {change}"));
        }
        for sizes in [
            "18446744073709551615",
            "4294967296 4294967296",
            "9223372036854775807",
            "0",
            "-1",
            "x",
            "7",
        ] {
            assert!(
                !read(format!("a half {sizes}\n\nab").as_bytes(), sizes),
                "{sizes}"
            );
        }
        wanted.set(false);
        assert!(
            !read(&whole, "whole, and no longer wanted"),
            "it goes to the card all the same"
        );
    }
}
