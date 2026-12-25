//! A network with fixed weights, planned once for each input shape it is asked for. Both
//! detectors are fully convolutional, so a picture does not have to be padded to a square: the
//! padding costs as much to compute as picture does.

use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tract_onnx::prelude::*;

pub(crate) type Plan = TypedRunnableModel<TypedModel>;

pub(crate) struct Net {
    weights: Vec<u8>,
    plans: Mutex<HashMap<(usize, usize), Arc<Plan>>>,
}

impl Net {
    /// Plans the given shape at once, so that a file that is not a network fails here.
    pub fn new(weights: Vec<u8>, width: usize, height: usize) -> Result<Self> {
        let net = Self {
            weights,
            plans: Mutex::default(),
        };
        net.plan(width, height)?;
        Ok(net)
    }

    pub fn plan(&self, width: usize, height: usize) -> Result<Arc<Plan>> {
        let mut plans = self.plans.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(plan) = plans.get(&(width, height)) {
            return Ok(plan.clone());
        }
        // The shapes written in the file, for the output and for the steps between, are those of
        // the input it was exported with: left in, no other shape can be planned.
        let onnx = tract_onnx::onnx().with_ignore_output_shapes(true);
        let mut proto = onnx.proto_model_for_read(&mut &self.weights[..])?;
        if let Some(graph) = proto.graph.as_mut() {
            graph.value_info.clear();
        }
        let plan = onnx
            .model_for_proto_model(&proto)?
            .with_input_fact(0, f32::fact([1, 3, height, width]).into())?
            .into_optimized()?
            .into_runnable()?;
        let plan = Arc::new(plan);
        plans.insert((width, height), plan.clone());
        Ok(plan)
    }
}

/// The input that holds a picture of this width and height, its longer side already `side` or
/// less. Parts of a picture have every shape and a plan takes memory, so there are only three:
/// wide, tall and square. The networks halve up to six times, hence the multiples of 64.
pub(crate) fn shape(width: usize, height: usize, side: usize) -> (usize, usize) {
    let long = side.next_multiple_of(64);
    let short = (side / 2).next_multiple_of(64);
    if height <= short {
        (long, short)
    } else if width <= short {
        (short, long)
    } else {
        (long, long)
    }
}

/// The input length that holds this many pixels of picture, for the variants being compared.
pub(crate) fn whole(pixels: usize) -> usize {
    pixels.div_ceil(32).max(1) * 32
}
