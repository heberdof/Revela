//! The Person network: read from its file (`data/masks/person/person.onnx`) and run on the card.
//!
//! The file is in the ONNX format (onnx.proto of the ONNX project, on the wire format of Protocol Buffers): a list
//! of nodes, each an operation with the names of what it takes and gives, and the tables of numbers they use.
//! Only what this one file holds is read.

use crate::{Card, Error, FILE_MOST, Plane, ask, file, gpu, guarded, twice};
use burn::tensor::module::{conv2d, interpolate};
use burn::tensor::ops::{ConvOptions, InterpolateMode, InterpolateOptions};
use burn::tensor::{Device, Tensor, TensorData, activation};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// The side of the square picture the network is given and of the plane it gives: the size it was trained and
/// published with (it would take others).
const SIDE: usize = 512;
/// Each channel is taken from 0..1 to -1..1, as the network was trained.
const HALF: [f64; 3] = [0.5; 3];
/// The SHA-256 of the file.
const SUM: &str = "07c308cf0fc7e6e8b2065a12ed7fc07e1de8febb7dc7839d7b7f15dd66584df9";
/// Added to a channel's variance (`epsilon` of the file's normalisations, the same in all).
const EPSILON: f32 = 1e-5;

/// What one node does to the picture, with its numbers already on the card.
enum Op {
    /// A convolution; a product by a table is one of a single place.
    Convolve {
        weights: Tensor<4>,
        offsets: Option<Tensor<1>>,
        stride: usize,
        pad: usize,
        groups: usize,
    },
    /// Times the first, plus the second, channel by channel; true: each channel first taken to mean 0 and spread 1.
    Scale(Tensor<4>, Tensor<4>, bool),
    Clamp(f32, f32),
    Relu,
    Sigmoid,
    Add,
    Multiply,
    /// The mean of each channel.
    Mean,
    /// To this many times the size.
    Resize(f64),
    /// The channels from one to another.
    Channels(usize, usize),
    Join,
    /// Changes only how the numbers are laid out, which here stay in four dimensions.
    Same,
}

struct Step {
    op: Op,
    inputs: Vec<String>,
    output: String,
}

/// The Person network on the card, ready to be asked for masks.
pub struct Person {
    steps: Vec<Step>,
    card: Card,
}

impl Person {
    /// Reads `person.onnx` from `folder`.
    pub fn load(folder: &Path) -> Result<Self, Error> {
        let bytes = file(folder, "person.onnx", SUM, FILE_MOST, &AtomicBool::new(false))?;
        let card = Card(gpu()?);
        let steps = guarded(|| Ok(parse(&bytes, &card.0)))?
            .ok_or_else(|| Error::File(folder.into(), "not a network this version can run".into()))?;
        Ok(Person { steps, card })
    }

    /// How much each place of the picture is a person, as a plane of 512 × 512; the rest as [`crate::Sky::mask`].
    ///
    /// The network was made for pictures with a person in them, and in others it takes whatever stands out: a flower, a
    /// hill. There it seldom says the same twice (see [`twice`]).
    pub fn mask(&self, rgba: &[u8], width: usize, height: usize) -> Result<Plane, Error> {
        twice((rgba, width), |rgba| {
            ask(
                &self.card.0,
                (rgba, width, height),
                SIDE,
                (HALF, HALF),
                |picture| self.forward(picture),
            )
        })
    }

    /// Each picture on the way leaves the card with its last use.
    fn forward(&self, picture: Tensor<4>) -> Option<Tensor<4>> {
        let mut uses = HashMap::<&str, usize>::new();
        for name in self.steps.iter().flat_map(|s| &s.inputs) {
            *uses.entry(name).or_default() += 1;
        }
        let mut made = HashMap::from([("input", picture)]);
        for s in &self.steps {
            let mut inputs = Vec::with_capacity(s.inputs.len());
            for name in &s.inputs {
                let left = uses.get_mut(name.as_str())?;
                *left -= 1;
                inputs.push(if *left == 0 {
                    made.remove(name.as_str())?
                } else {
                    made.get(name.as_str())?.clone()
                });
            }
            let mut inputs = inputs.into_iter();
            let x = inputs.next()?;
            let y = match &s.op {
                Op::Convolve {
                    weights,
                    offsets,
                    stride,
                    pad,
                    groups,
                } => conv2d(
                    x,
                    weights.clone(),
                    offsets.clone(),
                    ConvOptions::new([*stride; 2], [*pad; 2], [1; 2], *groups),
                ),
                Op::Scale(by, plus, even) => {
                    let x = if *even {
                        let from_mean = x.clone() - x.mean_dims(&[2, 3]);
                        from_mean.clone() / (from_mean.powi_scalar(2).mean_dims(&[2, 3]) + EPSILON).sqrt()
                    } else {
                        x
                    };
                    x * by.clone() + plus.clone()
                }
                Op::Clamp(least, most) => x.clamp(*least, *most),
                Op::Relu => activation::relu(x),
                Op::Sigmoid => activation::sigmoid(x),
                Op::Add => x + inputs.next()?,
                Op::Multiply => x * inputs.next()?,
                Op::Mean => x.mean_dims(&[2, 3]),
                Op::Resize(times) => {
                    let [_, _, h, w] = x.dims();
                    let to = [h, w].map(|n| (n as f64 * times) as usize);
                    // no picture on the way is larger than the one given
                    if to.iter().any(|n| !(1..=SIDE).contains(n)) {
                        return None;
                    }
                    interpolate(
                        x,
                        InterpolateOptions::new(InterpolateMode::Bilinear)
                            .with_align_corners(false)
                            .with_output_size(to),
                    )
                }
                Op::Channels(from, to) => {
                    let to = x.dims()[1].min(*to);
                    x.narrow(1, *from, to.checked_sub(*from)?)
                }
                Op::Join => Tensor::cat(std::iter::once(x).chain(inputs).collect(), 1),
                Op::Same => x,
            };
            made.insert(&s.output, y);
        }
        made.remove("output")
    }
}

/// A field of a Protocol Buffers message: its number, its value when it is a whole number, its bytes otherwise.
type Field<'a> = (u64, i64, &'a [u8]);

fn fields(mut b: &[u8]) -> Option<Vec<Field<'_>>> {
    fn whole(b: &mut &[u8]) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let (byte, rest) = b.split_first()?;
            *b = rest;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut out = vec![];
    while !b.is_empty() {
        let key = whole(&mut b)?;
        let length = match key & 7 {
            0 => {
                out.push((key >> 3, whole(&mut b)? as i64, &b[..0]));
                continue;
            }
            1 => 8,
            2 => usize::try_from(whole(&mut b)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (bytes, rest) = b.split_at_checked(length)?;
        b = rest;
        out.push((key >> 3, 0, bytes));
    }
    Some(out)
}

fn text(b: &[u8]) -> Option<String> {
    String::from_utf8(b.to_vec()).ok()
}

/// A table of numbers of the file (TensorProto).
#[derive(Default)]
struct Table {
    dims: Vec<usize>,
    floats: Vec<f32>,
    wholes: Vec<i64>,
}

fn table(b: &[u8]) -> Option<(String, Table)> {
    let (mut name, mut kind, mut raw, mut t) = (String::new(), 0, &b[..0], Table::default());
    for (number, value, bytes) in fields(b)? {
        match number {
            1 => t.dims.push(usize::try_from(value).ok()?),
            2 => kind = value,
            8 => name = text(bytes)?,
            9 => raw = bytes,
            _ => return None,
        }
    }
    match kind {
        1 => t.floats = raw.as_chunks().0.iter().map(|c| f32::from_le_bytes(*c)).collect(),
        7 => t.wholes = raw.as_chunks().0.iter().map(|c| i64::from_le_bytes(*c)).collect(),
        _ => return None,
    }
    let said = t.dims.iter().try_fold(1usize, |n, d| n.checked_mul(*d))?;
    (t.floats.len() + t.wholes.len() == said).then_some((name, t))
}

/// `None` where the file is not laid out as this one is.
fn parse(file: &[u8], device: &Device) -> Option<Vec<Step>> {
    let graph = fields(fields(file)?.iter().find(|f| f.0 == 7)?.2)?;
    let mut tables = graph
        .iter()
        .filter(|f| f.0 == 5)
        .map(|f| table(f.2))
        .collect::<Option<HashMap<_, _>>>()?;
    let mut steps = vec![];
    for node in graph.iter().filter(|f| f.0 == 1) {
        let (mut inputs, mut output, mut kind, mut settings) = (
            vec![],
            String::new(),
            String::new(),
            HashMap::<String, Vec<i64>>::new(),
        );
        for (number, _, bytes) in fields(node.2)? {
            match number {
                1 => inputs.push(text(bytes)?),
                2 => output = text(bytes)?,
                4 => kind = text(bytes)?,
                5 => {
                    let of = fields(bytes)?;
                    let name = text(of.iter().find(|f| f.0 == 1)?.2)?;
                    if let Some(value) = of.iter().find(|f| f.0 == 5) {
                        tables.insert(output.clone(), table(value.2)?.1);
                    }
                    settings.insert(
                        name,
                        of.iter().filter(|f| f.0 == 3 || f.0 == 8).map(|f| f.1).collect(),
                    );
                }
                _ => {}
            }
        }
        let set = |name: &str| {
            settings
                .get(name)
                .and_then(|v| v.first())
                .and_then(|v| usize::try_from(*v).ok())
        };
        let of = |i: usize| tables.get(inputs.get(i)?);
        let whole = |i: usize| usize::try_from(*of(i)?.wholes.first()?).ok();
        let floats = |i: usize| of(i).filter(|t| !t.floats.is_empty());
        // one number a channel, laid over the picture
        let channels =
            |v: Vec<f32>| Tensor::<4>::from_data(TensorData::new(v.clone(), [1, v.len(), 1, 1]), device);
        let mut taken = 1;
        let op = match kind.as_str() {
            // the sizes the file works out for itself, for the layouts that stay as they are here
            "Constant" | "Shape" | "Gather" | "Unsqueeze" => continue,
            "Concat" if set("axis")? == 0 => continue,
            "Conv" => {
                let (w, b) = (floats(1)?, floats(2)?);
                let dims = <[usize; 4]>::try_from(w.dims.clone()).ok()?;
                let (stride, pad, groups) = (set("strides")?, set("pads")?, set("group")?);
                // what would ask the card for more than the picture and the numbers read can fill
                if !(1..=SIDE).contains(&stride)
                    || pad >= dims[2]
                    || groups == 0
                    || dims[0] % groups != 0
                    || b.floats.len() != dims[0]
                {
                    return None;
                }
                let weights = Tensor::from_data(TensorData::new(w.floats.clone(), dims), device);
                let offsets = Some(Tensor::from_data(
                    TensorData::new(b.floats.clone(), [b.floats.len()]),
                    device,
                ));
                Op::Convolve {
                    weights,
                    offsets,
                    stride,
                    pad,
                    groups,
                }
            }
            "MatMul" => {
                let w = floats(1)?;
                let [from, to] = <[usize; 2]>::try_from(w.dims.clone()).ok()?;
                let weights = Tensor::<2>::from_data(TensorData::new(w.floats.clone(), [from, to]), device)
                    .transpose()
                    .reshape([to, from, 1, 1]);
                Op::Convolve {
                    weights,
                    offsets: None,
                    stride: 1,
                    pad: 0,
                    groups: 1,
                }
            }
            "BatchNormalization" => {
                // the means and spreads found in training, folded into one scale and one offset
                let [w, b, mean, variance] = [
                    &floats(1)?.floats,
                    &floats(2)?.floats,
                    &floats(3)?.floats,
                    &floats(4)?.floats,
                ];
                if [b, mean, variance].iter().any(|t| t.len() != w.len()) {
                    return None;
                }
                let by: Vec<f32> = w
                    .iter()
                    .zip(variance)
                    .map(|(w, v)| w / (v + EPSILON).sqrt())
                    .collect();
                let plus = b
                    .iter()
                    .zip(mean)
                    .zip(&by)
                    .map(|((b, m), by)| b - m * by)
                    .collect();
                Op::Scale(channels(by), channels(plus), false)
            }
            "InstanceNormalization" => Op::Scale(
                channels(floats(1)?.floats.clone()),
                channels(floats(2)?.floats.clone()),
                true,
            ),
            "Clip" => Op::Clamp(*of(1)?.floats.first()?, *of(2)?.floats.first()?),
            "Relu" => Op::Relu,
            "Sigmoid" => Op::Sigmoid,
            "GlobalAveragePool" => Op::Mean,
            "Resize" => Op::Resize(f64::from(*of(2)?.floats.get(3)?)),
            "Slice" if whole(3)? == 1 && whole(4)? == 1 => Op::Channels(whole(1)?, whole(2)?),
            "Reshape" | "Expand" => Op::Same,
            "Add" | "Mul" | "Concat" => {
                taken = inputs.len();
                match kind.as_str() {
                    "Add" => Op::Add,
                    "Mul" => Op::Multiply,
                    _ => Op::Join,
                }
            }
            _ => return None,
        };
        inputs.truncate(taken);
        steps.push(Step { op, inputs, output });
    }
    Some(steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{NETS, files, largest_asked_for, on_card};

    /// What each byte is changed to: nothing, a number that goes on, its neighbour, and the same number going on.
    const CHANGES: [fn(u8) -> u8; 4] = [|_| 0, |_| 0xff, |b| b ^ 1, |b| b ^ 0x80];

    fn number(mut v: u64) -> Vec<u8> {
        let mut out = vec![];
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
        out
    }

    fn whole(field: u64, v: u64) -> Vec<u8> {
        [number(field << 3), number(v)].concat()
    }

    fn part(field: u64, bytes: &[u8]) -> Vec<u8> {
        [number(field << 3 | 2), number(bytes.len() as u64), bytes.to_vec()].concat()
    }

    fn table_of(name: &str, dims: &[u64], kind: u64, raw: &[u8]) -> Vec<u8> {
        [
            dims.iter().flat_map(|d| whole(1, *d)).collect(),
            whole(2, kind),
            part(8, name.as_bytes()),
            part(9, raw),
        ]
        .concat()
    }

    fn floats(name: &str, dims: &[u64], v: f32) -> Vec<u8> {
        part(
            5,
            &table_of(
                name,
                dims,
                1,
                &v.to_le_bytes().repeat(dims.iter().product::<u64>() as usize),
            ),
        )
    }

    fn wholes(name: &str, v: u64) -> Vec<u8> {
        part(5, &table_of(name, &[1], 7, &v.to_le_bytes()))
    }

    fn node(kind: &str, inputs: &[&str], output: &str, settings: &[(&str, u64)]) -> Vec<u8> {
        let settings = settings
            .iter()
            .flat_map(|(name, v)| part(5, &[part(1, name.as_bytes()), whole(3, *v)].concat()));
        part(
            1,
            &[
                inputs.iter().flat_map(|i| part(1, i.as_bytes())).collect(),
                part(2, output.as_bytes()),
                part(4, kind.as_bytes()),
                settings.collect(),
            ]
            .concat(),
        )
    }

    /// A file laid out as the network's, with one of each kind of record the reader knows, for pictures of any size:
    /// `conv` are the stride, the pad and the groups of its first convolution, `times` what it is resized by.
    fn small_file([stride, pad, groups]: [u64; 3], times: f32) -> Vec<u8> {
        let scales = [1.0, 1.0, times, times]
            .iter()
            .flat_map(|v: &f32| v.to_le_bytes())
            .collect::<Vec<_>>();
        let axis = part(
            5,
            &[
                part(1, b"value"),
                part(5, &table_of("", &[1], 7, &1u64.to_le_bytes())),
            ]
            .concat(),
        );
        let constant = part(1, &[part(2, b"one"), part(4, b"Constant"), axis].concat());
        let tables = [
            floats("w", &[4, 3, 3, 3], 0.1),
            floats("four", &[4], 0.5),
            floats("square", &[4, 4], 0.2),
            floats("last", &[1, 5, 1, 1], 0.3),
            floats("half", &[1], 0.5),
            floats("none", &[1], 0.0),
            wholes("from", 0),
            wholes("to", 1),
            part(5, &table_of("scales", &[4], 1, &scales)),
        ];
        let nodes = [
            constant,
            node(
                "Conv",
                &["input", "w", "four"],
                "a",
                &[("strides", stride), ("pads", pad), ("group", groups)],
            ),
            node(
                "BatchNormalization",
                &["a", "four", "four", "four", "four"],
                "b",
                &[],
            ),
            node("InstanceNormalization", &["b", "four", "four"], "c", &[]),
            node("Relu", &["c"], "d", &[]),
            node("GlobalAveragePool", &["d"], "e", &[]),
            node("Reshape", &["e", "shape"], "f", &[]),
            node("MatMul", &["f", "square"], "g", &[]),
            node("Sigmoid", &["g"], "h", &[]),
            node("Mul", &["d", "h"], "i", &[]),
            node("Add", &["i", "d"], "j", &[]),
            node("Slice", &["j", "from", "to", "one", "one"], "k", &[]),
            node("Concat", &["k", "j"], "l", &[("axis", 1)]),
            node("Resize", &["l", "", "scales"], "m", &[]),
            node(
                "Conv",
                &["m", "last", "half"],
                "n",
                &[("strides", 1), ("pads", 0), ("group", 1)],
            ),
            node("Clip", &["n", "none", "half"], "output", &[]),
        ];
        [whole(1, 6), part(7, &[nodes.concat(), tables.concat()].concat())].concat()
    }

    /// What the network of `bytes` answers, the check of the sum stepped over: `None` where the file is refused.
    fn answer(bytes: &[u8], card: &Device) -> Option<Result<[usize; 4], Error>> {
        let person = Person {
            steps: parse(bytes, card)?,
            card: Card(card.clone()),
        };
        let picture = Tensor::<4>::from_data(TensorData::new(vec![0.5f32; 3 * 64], [1, 3, 8, 8]), card);
        Some(guarded(|| {
            person
                .forward(picture)
                .map(|t| t.dims())
                .ok_or_else(|| Error::Gpu("no answer".into()))
        }))
    }

    #[test]
    fn a_file_cut_or_changed_anywhere_is_an_error_and_never_a_panic() {
        if on_card(&NETS[1]).is_none() {
            return;
        }
        let card = gpu().unwrap();
        let whole = small_file([1, 1, 1], 2.0);
        assert_eq!(
            answer(&whole, &card).unwrap().unwrap(),
            [1, 1, 16, 16],
            "whole, it runs"
        );
        let read = |bytes: &[u8], what: &str| {
            let (steps, most) = largest_asked_for(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parse(bytes, &card).is_some()))
            });
            assert!(most <= 64 * whole.len(), "{what}: {most} bytes asked for at once");
            steps.unwrap_or_else(|_| panic!("{what}: a panic"))
        };
        // the first two bytes say the version of the layout, which is not looked at
        for n in (0..whole.len()).filter(|n| *n != 2) {
            assert!(!read(&whole[..n], &format!("cut at {n}")), "cut at {n}");
        }
        for (at, (which, change)) in
            (0..whole.len()).flat_map(|at| CHANGES.iter().enumerate().map(move |c| (at, c)))
        {
            let mut bytes = whole.clone();
            bytes[at] = change(bytes[at]);
            read(&bytes, &format!("byte {at} changed by {which}"));
        }
        // the network's own file, cut at every hundredth part
        let own = std::fs::read(files(&NETS[1]).join("person.onnx")).unwrap();
        for part in 0..100 {
            assert!(!read(
                &own[..own.len() / 100 * part],
                &format!("its own, cut at {part} of 100")
            ));
        }
    }

    #[test]
    fn a_size_that_lies_is_an_error_and_takes_no_memory() {
        let far = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f];
        let lies = |bytes: &[u8]| largest_asked_for(|| fields(bytes).is_some());
        for length in [&far[..], &[0xff; 11], &[0x80, 0x80, 0x80, 0x80, 0x10], &[3]] {
            let (read, most) = lies(&[&[0x3a], length, b"ab"].concat());
            assert!(!read && most < 1024, "{length:x?}: {most}");
        }
        for dims in [
            vec![1 << 32, 1 << 32],
            vec![u64::MAX],
            vec![1 << 63, 2],
            vec![1 << 40],
            vec![3],
        ] {
            for kind in [1, 7] {
                let bytes = table_of("t", &dims, kind, &[]);
                let (read, most) = largest_asked_for(|| std::panic::catch_unwind(|| table(&bytes).is_some()));
                assert!(!read.unwrap_or(true) && most < 1024, "{dims:?}: {most}");
            }
        }
    }

    #[test]
    fn a_setting_that_lies_never_reaches_the_card() {
        if on_card(&NETS[1]).is_none() {
            return;
        }
        let card = gpu().unwrap();
        for conv in [
            [0, 1, 1],
            [1 << 40, 1, 1],
            [1, 1 << 40, 1],
            [1, 100, 1],
            [1, 1, 0],
            [1, 1, 3],
            [1, 1, 1 << 40],
        ] {
            assert!(
                parse(&small_file(conv, 2.0), &card).is_none(),
                "stride, pad and groups {conv:?}"
            );
        }
        for times in [0.0, -1.0, 1e-9, 65.0, 1e9, f32::INFINITY, f32::NAN] {
            assert!(
                matches!(answer(&small_file([1, 1, 1], times), &card), None | Some(Err(_))),
                "resized by {times}"
            );
        }
    }
}
