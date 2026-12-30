//! The Sky network: read from its two files (`data/masks/sky`) and run on the card.
//!
//! `sky.param` lists the layers, one per line: kind, name, how many inputs and outputs, their names, then
//! `number=value` settings. `sky.bin` holds the weights of the convolutions, in the same order.

use crate::{Card, Error, FILE_MOST, Plane, ask, file, gpu, guarded};
use burn::tensor::module::{conv2d, interpolate, max_pool2d};
use burn::tensor::ops::{ConvOptions, InterpolateMode, InterpolateOptions, MaxPoolOptions};
use burn::tensor::{Device, Tensor, TensorData, activation, f16};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// The side of the square picture the network takes and of the plane it gives (fixed inside `sky.param`).
const SIDE: usize = 384;
/// The mean and spread of each channel the network expects taken out of the picture: those of the
/// ImageNet pictures (Deng et al., 2009), as published with torchvision. Without them its answer is much worse.
const MEAN: [f64; 3] = [0.485, 0.456, 0.406];
const SPREAD: [f64; 3] = [0.229, 0.224, 0.225];
/// The output that joins the network's six partial answers.
const ANSWER: &str = "1959";
/// Comes before the weights of each convolution: they are 16-bit floats (ncnn's file format).
const HALF_FLOATS: [u8; 4] = 0x0130_6b47_u32.to_le_bytes();
/// The SHA-256 of the two files.
const PARAM_SUM: &str = "7af3523130445db42d94503558c08ce991932f843b92e4e921c99d732768895e";
const BIN_SUM: &str = "ff1e18f71dc0a0cf8a56b634c59f68d296deffd015cbed27a6d5e302f991faf2";

struct Layer {
    kind: String,
    inputs: Vec<String>,
    outputs: Vec<String>,
    settings: HashMap<u32, usize>,
    /// A convolution's weights and offsets.
    weights: Option<(Tensor<4>, Tensor<1>)>,
}

impl Layer {
    fn setting(&self, key: u32, default: usize) -> usize {
        self.settings.get(&key).copied().unwrap_or(default)
    }
}

/// The Sky network on the card, ready to be asked for masks.
pub struct Sky {
    layers: Vec<Layer>,
    card: Card,
}

impl Sky {
    /// Reads `sky.param` and `sky.bin` from `folder`.
    pub fn load(folder: &Path) -> Result<Self, Error> {
        let (param, bin) = read(folder)?;
        let card = Card(gpu()?);
        let layers = guarded(|| Ok(parse(&param, &bin, &card.0)))?
            .ok_or_else(|| Error::File(folder.into(), "not a network this version can run".into()))?;
        Ok(Sky { layers, card })
    }

    /// How much each place of the picture is sky, as a plane of 384 × 384 whatever the picture's shape
    /// ([`Plane::resized`] takes it back). `rgba` is 8-bit sRGB, upright, four bytes a pixel; alpha is not
    /// looked at. The card's memory used on the way is given back before this returns.
    pub fn mask(&self, rgba: &[u8], width: usize, height: usize) -> Result<Plane, Error> {
        ask(
            &self.card.0,
            (rgba, width, height),
            SIDE,
            (MEAN, SPREAD),
            |picture| self.forward(picture),
        )
    }

    /// Every output is used by one layer only (the file has a "Split" where two need it), so each is
    /// taken out of the map when used and its memory can serve the next ones.
    fn forward(&self, picture: Tensor<4>) -> Option<Tensor<4>> {
        let mut made = HashMap::from([("", picture)]);
        for l in &self.layers {
            let mut inputs = l
                .inputs
                .iter()
                .map(|n| made.remove(n.as_str()))
                .collect::<Option<Vec<_>>>()?
                .into_iter();
            let set = |key, default| l.setting(key, default);
            let out = match l.kind.as_str() {
                "Input" => made.remove("")?,
                "Split" => inputs.next()?,
                "Convolution" => {
                    let (w, b) = l.weights.clone()?;
                    let options = ConvOptions::new([1, 1], [set(4, 0); 2], [set(2, 1); 2], 1);
                    let y = conv2d(inputs.next()?, w, Some(b), options);
                    match set(9, 0) {
                        0 => y,
                        1 => activation::relu(y),
                        4 => activation::sigmoid(y),
                        _ => return None,
                    }
                }
                "Pooling" => max_pool2d(
                    inputs.next()?,
                    MaxPoolOptions::new([set(1, 2); 2]).with_stride([set(2, 1); 2]),
                ),
                "Interp" => {
                    let options =
                        InterpolateOptions::new(InterpolateMode::Bilinear).with_align_corners(false);
                    interpolate(inputs.next()?, options.with_output_size([set(3, 0), set(4, 0)]))
                }
                "Concat" => Tensor::cat(inputs.collect(), 1),
                "BinaryOp" => inputs.next()? + inputs.next()?,
                "Sigmoid" => activation::sigmoid(inputs.next()?),
                _ => return None,
            };
            made.extend(l.outputs.iter().map(|n| (n.as_str(), out.clone())));
        }
        made.remove(ANSWER)
    }
}

/// The two files.
fn read(folder: &Path) -> Result<(String, Vec<u8>), Error> {
    let param = file(folder, "sky.param", PARAM_SUM, FILE_MOST, &AtomicBool::new(false))?;
    let text = String::from_utf8(param).map_err(|e| Error::File(folder.join("sky.param"), e.to_string()))?;
    Ok((
        text,
        file(folder, "sky.bin", BIN_SUM, FILE_MOST, &AtomicBool::new(false))?,
    ))
}

/// `None` where the files do not follow their format.
fn parse(param: &str, mut bin: &[u8], device: &Device) -> Option<Vec<Layer>> {
    let mut layers = Vec::new();
    // The first two lines are the format's number and the counts.
    for line in param.lines().skip(2) {
        let mut words = line.split_whitespace();
        let kind = words.next()?.to_owned();
        let (inputs, outputs): (usize, usize) = (words.nth(1)?.parse().ok()?, words.next()?.parse().ok()?);
        let mut names = |n| words.by_ref().take(n).map(str::to_owned).collect::<Vec<_>>();
        let (inputs, outputs) = (names(inputs), names(outputs));
        let settings = words
            .map(|w| {
                w.split_once('=')
                    .and_then(|(k, v)| Some((k.parse().ok()?, v.parse().ok()?)))
            })
            .collect::<Option<_>>()?;
        let mut layer = Layer {
            kind,
            inputs,
            outputs,
            settings,
            weights: None,
        };
        if layer.kind == "Convolution" {
            let (made, kernel, count) = (layer.setting(0, 0), layer.setting(1, 0), layer.setting(6, 0));
            bin = bin.strip_prefix(&HALF_FLOATS)?;
            // Padded to four bytes.
            let (halves, rest) = bin.split_at_checked((count * 2).next_multiple_of(4))?;
            let (floats, rest) = rest.split_at_checked(made * 4)?;
            bin = rest;
            let w: Vec<f32> = halves
                .as_chunks()
                .0
                .iter()
                .take(count)
                .map(|c| f16::from_le_bytes(*c).to_f32())
                .collect();
            let b: Vec<f32> = floats
                .as_chunks()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let taken = count.checked_div(made * kernel * kernel)?;
            layer.weights = Some((
                Tensor::from_data(TensorData::new(w, [made, taken, kernel, kernel]), device),
                Tensor::from_data(TensorData::new(b, [made]), device),
            ));
        }
        layers.push(layer);
    }
    bin.is_empty().then_some(layers)
}
