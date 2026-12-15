//! Binaural rendering of Atmos tracks, over `adam-dsp`: Cavern JOC when `CavernPipeServer` is installed, FFmpeg otherwise.

use std::sync::Arc;

use adam_apple::{SpatialKind, SpatialRenderer};
use adam_core::pipeline::Source;
use adam_dsp::spatial::{self, Mode};

/// The renderer the provider uses.
pub struct DspSpatial;

impl SpatialRenderer for DspSpatial {
    fn kind(&self) -> Option<SpatialKind> {
        spatial::mode().map(|m| match m {
            Mode::Lossless => SpatialKind::Lossless,
            Mode::Lossy => SpatialKind::Lossy,
        })
    }

    fn wrap(&self, kind: SpatialKind, inner: Arc<dyn Source>) -> Arc<dyn Source> {
        spatial::wrap(
            match kind {
                SpatialKind::Lossless => Mode::Lossless,
                SpatialKind::Lossy => Mode::Lossy,
            },
            inner,
        )
    }
}
