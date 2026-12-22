//! Style settings, with overrides per zoom range.
//!
//! ```json
//! { "shadow": [0.64, 0.52, 0.38], "zooms": { "0-9": { "z_factor": 2.5, "simplify": 1.0 } } }
//! ```

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    /// Level `k` holds everything at least as dark (or bright) as threshold `k`. Levels overlap and
    /// are drawn with low opacity on top of each other, so tile seams and band gaps never show.
    #[default]
    Stacked,
    /// Level `k` holds only the band between thresholds `k` and `k + 1`. Smaller areas, but
    /// neighbouring bands share edges, which can show hairline gaps when drawn.
    Bands,
}

/// Settings for one zoom level.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Style {
    /// Light direction in degrees clockwise from north.
    pub azimuth: f32,
    /// Light height above the horizon in degrees. Flat ground gets shade `sin(altitude)`.
    pub altitude: f32,
    /// Vertical exaggeration. Raise it at low zooms, where slopes average out.
    pub z_factor: f32,
    /// Shade thresholds for shadow levels: level `k` is where shade <= `shadow[k]`.
    pub shadow: Vec<f32>,
    /// Shade thresholds for highlight levels: level `k` is where shade >= `highlight[k]`.
    pub highlight: Vec<f32>,
    /// Gaussian blur of the DEM before shading, in pixels of a 256-pixel tile.
    pub blur: f32,
    /// Douglas–Peucker tolerance in pixels. Larger values give more angular, smaller tiles.
    pub simplify: f32,
    /// Rings smaller than this many square pixels are dropped.
    pub min_area: f32,
    /// Chaikin smoothing passes (0 keeps the faceted look).
    pub smooth: u8,
    /// MVT extent. 256 DEM pixels per tile need no more than 1024 (4 units per pixel).
    pub extent: u32,
    /// Geometry kept outside the tile edge, in pixels.
    pub buffer: u32,
    pub encoding: Encoding,
    pub layer: String,
}

impl Style {
    /// Rejects values that make no sense or would take forever.
    fn validate(&self) -> Result<(), String> {
        let within = |name: &str, v: f32, lo: f32, hi: f32| {
            if (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{name} is {v}; it must be {lo} to {hi}"))
            }
        };
        within("azimuth", self.azimuth, -360.0, 360.0)?;
        within("altitude", self.altitude, 0.0, 90.0)?;
        within("z_factor", self.z_factor, 0.0, 1000.0)?;
        within("blur", self.blur, 0.0, 50.0)?;
        within("simplify", self.simplify, 0.0, 50.0)?;
        within("min_area", self.min_area, 0.0, 65536.0)?;
        within("smooth", f32::from(self.smooth), 0.0, 5.0)?;
        within("extent", self.extent as f32, 64.0, 32768.0)?;
        within("buffer", self.buffer as f32, 0.0, 128.0)?;
        for (name, levels) in [("shadow", &self.shadow), ("highlight", &self.highlight)] {
            if levels.len() > 16 {
                return Err(format!(
                    "{name} has {} levels; 16 is the most",
                    levels.len()
                ));
            }
            levels.iter().try_for_each(|&t| within(name, t, 0.0, 1.0))?;
        }
        Ok(())
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            azimuth: 315.0,
            altitude: 45.0,
            z_factor: 1.0,
            shadow: vec![0.64, 0.52, 0.38, 0.22],
            highlight: vec![0.8, 0.9],
            blur: 1.0,
            simplify: 0.6,
            min_area: 6.0,
            smooth: 0,
            extent: 1024,
            buffer: 4,
            encoding: Encoding::Stacked,
            layer: "hillshade".into(),
        }
    }
}

/// Any subset of [`Style`] for a zoom range.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Override {
    pub azimuth: Option<f32>,
    pub altitude: Option<f32>,
    pub z_factor: Option<f32>,
    pub shadow: Option<Vec<f32>>,
    pub highlight: Option<Vec<f32>>,
    pub blur: Option<f32>,
    pub simplify: Option<f32>,
    pub min_area: Option<f32>,
    pub smooth: Option<u8>,
    pub extent: Option<u32>,
    pub buffer: Option<u32>,
    pub encoding: Option<Encoding>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    #[serde(flatten)]
    pub style: Style,
    /// Everything below this elevation, in metres, is flattened to it. At 0 the sea floor gets no
    /// shading, and neither does land below sea level. `None` (`null`) shades both.
    pub sea_level: Option<f32>,
    /// Keys are a zoom (`"12"`) or an inclusive range (`"0-9"`). Later keys win where ranges overlap.
    pub zooms: BTreeMap<String, Override>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            style: Style::default(),
            sea_level: Some(0.0),
            zooms: BTreeMap::new(),
        }
    }
}

fn parse_range(key: &str) -> Option<(u8, u8)> {
    match key.split_once('-') {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => key.trim().parse().ok().map(|z| (z, z)),
    }
}

impl Config {
    /// Checks zoom keys and values, so a typo fails before a build starts.
    pub fn validate(&self) -> Result<(), String> {
        for key in self.zooms.keys() {
            parse_range(key)
                .ok_or_else(|| format!("zoom key {key:?} is not a zoom or a range like \"0-9\""))?;
        }
        self.style.validate()?;
        (0..=24).try_for_each(|z| {
            self.style_for(z)
                .validate()
                .map_err(|e| format!("at zoom {z}, {e}"))
        })
    }

    /// The style for `zoom`, with thresholds sorted from broadest to narrowest.
    pub fn style_for(&self, zoom: u8) -> Style {
        let mut s = self.style.clone();
        for (key, o) in &self.zooms {
            let Some((a, b)) = parse_range(key) else {
                continue;
            };
            if zoom < a || zoom > b {
                continue;
            }
            macro_rules! take {
                ($($f:ident),*) => { $( if let Some(v) = &o.$f { s.$f = v.clone(); } )* };
            }
            take!(
                azimuth, altitude, z_factor, shadow, highlight, blur, simplify, min_area, smooth,
                extent, buffer, encoding
            );
        }
        s.shadow.sort_by(|a, b| b.total_cmp(a));
        s.highlight.sort_by(f32::total_cmp);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_apply_to_their_range() {
        let c: Config =
            serde_json::from_str(r#"{"blur":2,"zooms":{"0-9":{"blur":3},"12":{"blur":0.5}}}"#)
                .unwrap();
        assert!(c.validate().is_ok());
        assert_eq!(c.style_for(8).blur, 3.0);
        assert_eq!(c.style_for(10).blur, 2.0);
        assert_eq!(c.style_for(12).blur, 0.5);
        assert_eq!(c.style_for(12).shadow, Style::default().shadow);
    }

    #[test]
    fn sea_level_is_zero_unless_changed() {
        let level = |json| serde_json::from_str::<Config>(json).unwrap().sea_level;
        assert_eq!(level("{}"), Some(0.0));
        assert_eq!(level(r#"{"sea_level":-430}"#), Some(-430.0));
        assert_eq!(level(r#"{"sea_level":null}"#), None);
    }

    #[test]
    fn unknown_override_field_is_an_error() {
        assert!(serde_json::from_str::<Config>(r#"{"zooms":{"3":{"blurr":1}}}"#).is_err());
    }

    #[test]
    fn senseless_values_fail_validation() {
        let check = |json| serde_json::from_str::<Config>(json).unwrap().validate();
        assert_eq!(check(r#"{"z_factor":30,"shadow":[]}"#), Ok(()));
        let err = check(r#"{"smooth":200}"#).unwrap_err();
        assert!(err.contains("smooth is 200"), "{err}");
        let err = check(r#"{"zooms":{"3":{"extent":0}}}"#).unwrap_err();
        assert!(err.contains("at zoom 3, extent is 0"), "{err}");
    }

    #[test]
    fn bad_zoom_key_fails_validation() {
        let c: Config = serde_json::from_str(r#"{"zooms":{"low":{"blur":1}}}"#).unwrap();
        assert!(c.validate().is_err());
    }
}
