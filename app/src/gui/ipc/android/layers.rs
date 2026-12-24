//! Android-only frame placement. Ordinary and held frames keep their
//! original encoding. A compact frame adds fixed fills after each raster.

use super::{Arc, Decode, Encode, PageLayer, Reader, WireError, Writer};
use crate::gui::content::MobileLayerBudget;
use rabbithole_engine::layout::paint::{SolidBand, SolidBudget};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Moving,
    Held,
    Compact,
}

impl Mode {
    pub(super) fn for_frame(held: bool, layers: &[Arc<PageLayer>]) -> Self {
        if held { Self::Held }
        else if layers.iter().any(|l| !l.solid_bands().is_empty()) { Self::Compact }
        else { Self::Moving }
    }

    pub(super) fn write_layers(self, layers: &[Arc<PageLayer>], w: &mut Writer) {
        w.len(layers.len());
        for layer in layers {
            layer.encode(w);
            if self == Self::Compact {
                w.len(layer.solid_bands().len());
                for band in layer.solid_bands() {
                    let (top, rows, width, color) = band.parts();
                    w.u32(top);
                    w.u32(rows);
                    w.u32(width);
                    w.u32(color);
                }
            }
        }
    }

    pub(super) fn read_layers(self, r: &mut Reader) -> Result<Vec<Arc<PageLayer>>, WireError> {
        let n = r.len(12)?;
        if n > MobileLayerBudget::MAX_LAYERS || (self == Self::Held && n != 0) {
            return Err(WireError::Invalid("mobile layer count"));
        }
        let mut budget = MobileLayerBudget::new();
        let mut layers = Vec::with_capacity(n);
        for _ in 0..n {
            let mut layer = super::read_layer(r, budget.remaining(), budget.remaining_bands())?;
            if self == Self::Compact {
                let count = r.len(SolidBand::BYTES)?;
                if count > SolidBudget::MAX_BANDS { return Err(WireError::Length(count as u64)); }
                let mut bands = Vec::with_capacity(count);
                for _ in 0..count {
                    let b = SolidBand::new(r.u32()?, r.u32()?, r.u32()?, r.u32()?).ok_or(WireError::Invalid("solid band"))?;
                    bands.push(b);
                }
                layer = layer.with_solids(bands).ok_or(WireError::Invalid("solid placement"))?;
            }
            budget.charge(&layer).ok_or(WireError::Invalid("mobile layer budget"))?;
            layers.push(Arc::new(layer));
        }
        if self == Self::Compact && layers.iter().all(|l| l.solid_bands().is_empty()) {
            return Err(WireError::Invalid("missing solid bands"));
        }
        Ok(layers)
    }
}

impl Encode for Mode {
    fn encode(&self, w: &mut Writer) {
        w.u8(match self { Self::Moving => 0, Self::Held => 1, Self::Compact => 2 });
    }
}

impl Decode for Mode {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.u8()? {
            0 => Ok(Self::Moving),
            1 => Ok(Self::Held),
            2 => Ok(Self::Compact),
            tag => Err(WireError::Tag("mobile frame placement", u32::from(tag))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{LayerMotion, RasterForeground, Rect};

    fn read(data: &[u8]) -> Result<Vec<Arc<PageLayer>>, WireError> {
        let mut r = Reader::new(data);
        let result = Mode::decode(&mut r)?.read_layers(&mut r)?;
        assert!(r.is_empty());
        Ok(result)
    }

    fn encode(held: bool, layers: &[Arc<PageLayer>]) -> Vec<u8> {
        let mode = Mode::for_frame(held, layers);
        let mut w = Writer::new();
        mode.encode(&mut w);
        mode.write_layers(layers, &mut w);
        w.buf
    }

    fn layer() -> PageLayer {
        let rect = Rect::new(0.0, 10.0, 100.0, 3.0);
        let raster = RasterForeground::from_parts(100, vec![0xff12_3456; 300]).unwrap();
        PageLayer::from_bands(LayerMotion::Fixed, vec![(rect, raster)]).unwrap()
    }

    #[test]
    fn moving_and_held_keep_the_original_encoding() {
        let mut expected = Writer::new();
        false.encode(&mut expected);
        expected.len(1);
        layer().encode(&mut expected);
        let data = encode(false, &[Arc::new(layer())]);
        assert_eq!(data, expected.buf);
        assert_eq!(read(&data).unwrap().len(), 1);
        assert!(read(&encode(true, &[Arc::new(layer())])).is_err());
        let held = encode(true, &[]);
        assert_eq!(held[0], 1);
        assert!(read(&held).unwrap().is_empty());
        for tag in 3..=255 { assert!(Mode::decode(&mut Reader::new(&[tag])).is_err()); }
    }

    #[test]
    fn the_worker_sends_as_many_layers_as_the_browser_takes() {
        for n in 0..=40 {
            let layers = vec![Arc::new(layer()); n];
            let mut budget = MobileLayerBudget::new();
            let sent = layers.iter().all(|l| budget.charge(l).is_some());
            assert_eq!(sent, read(&encode(false, &layers)).is_ok(), "{n} layers");
        }
    }

    #[test]
    fn mixed_layers_round_trip_and_reject_truncation() {
        let bands = vec![SolidBand::new(0, 10, 100, 0x7f12_3456).unwrap(), SolidBand::new(13, 30, 100, 0xff00_0099).unwrap()];
        let flat = Arc::new(layer().with_solids(bands.clone()).unwrap());
        let data = encode(false, &[Arc::new(layer()), flat]);
        assert_eq!(data[0], 2);
        let got = read(&data).unwrap();
        assert!(got[0].solid_bands().is_empty());
        assert_eq!(got[1].solid_bands(), bands);
        assert_eq!(got[1].approx_bytes(), 1200 + 2 * SolidBand::BYTES);
        for i in 0..data.len() { assert!(read(&data[..i]).is_err()); }
    }

    #[test]
    fn bound_the_total_raster_band_count_before_decoding_individual_bands() {
        let mut budget = MobileLayerBudget::new();
        let count = budget.remaining_bands();
        let runs = (0..count).map(|row| (Rect::new(0., row as f32, 1., 1.),
            RasterForeground::from_parts(1, vec![0xffff_ffff]).unwrap())).collect();
        let exact = Arc::new(PageLayer::from_bands(LayerMotion::Fixed, runs).unwrap());
        assert!(budget.charge(&exact).is_some());
        assert!(budget.charge(&layer()).is_none());
        assert!(read(&encode(false, &[exact.clone()])).is_ok());
        let data = encode(false, &[exact, Arc::new(layer())]);
        assert!(matches!(read(&data), Err(WireError::Length(1))));
    }

    #[test]
    fn charge_cached_raster_and_solid_storage_together() {
        // Exactly the 8 MiB budget, then one more band just above it.
        assert_eq!(crate::gui::content::MOBILE_LAYER_BYTES, 2048 * 1024 * 4);
        let raster = RasterForeground::from_parts(2048, vec![0xff44_7766; 2048 * 1024]).unwrap();
        let exact = Arc::new(PageLayer::from_bands(LayerMotion::Fixed,
            vec![(Rect::new(0., 0., 2048., 1024.), raster)]).unwrap());
        assert!(read(&encode(false, &[exact.clone()])).is_ok());
        let full = encode(false, &[exact.clone(), Arc::new(layer())]);
        assert!(matches!(read(&full), Err(WireError::Length(300))));
        let solid = Arc::new(PageLayer::from_bands(LayerMotion::Fixed, vec![]).unwrap()
            .with_solids(vec![SolidBand::new(0, 1, 100, 0xff00_0000).unwrap()]).unwrap());
        assert!(read(&encode(false, &[exact, solid])).is_err());
    }

    #[test]
    fn reject_invalid_geometry_and_bound_combined_compositing_work() {
        let invalid = |motion, runs: &[[u32; 4]]| {
            let mut w = Writer::new();
            Mode::Compact.encode(&mut w);
            w.len(1);
            let mut raster = layer();
            raster.motion = motion;
            raster.encode(&mut w);
            w.len(runs.len());
            for run in runs { for &v in run { w.u32(v); } }
            assert!(read(&w.buf).is_err());
        };
        let c = 0xff00_1111;
        invalid(LayerMotion::Scroll, &[[0, 10, 100, c]]);
        for band in [[0, 11, 100, c], [0, 0, 100, c], [0, 3, 0, c], [0, 3, 99, c], [0, 3, 16385, c],
            [u32::MAX, 2, 100, c], [16383, 2, 100, c], [0, 1, 100, 0x1011_0000], [0, 1, 100, 0]] {
            invalid(LayerMotion::Fixed, &[band]);
        }
        invalid(LayerMotion::Fixed, &[]);
        invalid(LayerMotion::Fixed, &[[0, 8, 100, c], [7, 2, 100, c]]);
        invalid(LayerMotion::Fixed, &[[0, 1, 100, c]; 65]);
        let flat = |bands| Arc::new(PageLayer::from_bands(LayerMotion::Fixed, Vec::new()).unwrap().with_solids(bands).unwrap());
        let full = flat(vec![SolidBand::new(0, 2048, 2048, c).unwrap()]);
        let tiny = flat(vec![SolidBand::new(0, 1, 1, c).unwrap()]);
        assert!(read(&encode(false, &[full.clone()])).is_ok());
        assert!(read(&encode(false, &[full, tiny.clone()])).is_err());
        let many = flat((0..64).map(|i| SolidBand::new(i, 1, 1, c).unwrap()).collect());
        assert!(read(&encode(false, &[many, tiny])).is_err());
    }
}
