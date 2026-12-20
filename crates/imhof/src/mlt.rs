//! MapLibre Tile (MLT) output, written with the reference encoder, `mlt-core`.
//!
//! The layer holds the same features as the MVT output: one polygon or multipolygon per level, with
//! the same ids and the properties `class` (string) and `level` (u32). Rings keep MVT winding,
//! which the MLT spec also requires.

use crate::mvt::Polygon;
use mlt_core::encoder::{EncoderConfig, Network, Profile};
use mlt_core::geo_types::Coord;
use mlt_core::{GeometryType, LayerWriter, MltError, PropKind};

/// One level of one class, as the tile builder hands it to an encoder.
pub struct LevelFeature<'a> {
    pub id: u64,
    pub class: &'a str,
    pub level: u32,
    pub polygons: &'a [Polygon],
}

/// Encodes one layer as an MLT tile. A tile is a sequence of layers, so this is a whole tile.
///
/// Uses the encoder's profile for MapLibre GL JS: no tessellation (which GL JS ignores) and no
/// codecs that lose bytes after HTTP compression.
pub fn encode_layer(
    name: &str,
    extent: u32,
    features: &[LevelFeature],
) -> Result<Vec<u8>, MltError> {
    let mut layer = LayerWriter::new(name, extent)?;
    let class = layer.add_property("class", PropKind::Str)?;
    let level = layer.add_property("level", PropKind::U32)?;
    let coords = |ring: &[[i32; 2]]| {
        ring.iter()
            .map(|&[x, y]| Coord { x, y })
            .collect::<Vec<_>>()
    };
    for f in features {
        let kind = if f.polygons.len() == 1 {
            GeometryType::Polygon
        } else {
            GeometryType::MultiPolygon
        };
        let mut out = layer.feature(kind);
        out.id(Some(f.id));
        for p in f.polygons {
            out.exterior_ring(coords(&p.exterior))?;
            for hole in &p.holes {
                out.hole(coords(hole))?;
            }
        }
        out.property(class, f.class)?.property(level, f.level)?;
        out.finish()?;
    }
    layer.encode(EncoderConfig::from_profile(Profile::Web(
        Network::Cellular4G,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mlt_core::{Decoder, Parser};

    fn square(x: i32, size: i32) -> Vec<[i32; 2]> {
        // Positive signed area in y-down tile coordinates (clockwise on screen), as MVT and MLT want.
        vec![[x, 0], [x + size, 0], [x + size, size], [x, size]]
    }

    #[test]
    fn decodes_with_the_reference_parser() {
        let one = [Polygon {
            exterior: square(0, 100),
            holes: vec![square(10, 20).into_iter().rev().collect()],
        }];
        let two = [
            Polygon {
                exterior: square(0, 50),
                holes: vec![],
            },
            Polygon {
                exterior: square(200, 50),
                holes: vec![],
            },
        ];
        let bytes = encode_layer(
            "hillshade",
            1024,
            &[
                LevelFeature {
                    id: 1,
                    class: "shadow",
                    level: 0,
                    polygons: &one,
                },
                LevelFeature {
                    id: 101,
                    class: "highlight",
                    level: 1,
                    polygons: &two,
                },
            ],
        )
        .unwrap();

        let layers = Parser::default().parse_layers(&bytes).unwrap();
        assert_eq!(layers.len(), 1);
        let tile = layers
            .into_iter()
            .next()
            .unwrap()
            .into_tile(&mut Decoder::default())
            .unwrap()
            .expect("a feature table layer");
        assert_eq!(tile.name(), "hillshade");
        assert_eq!(tile.extent().get(), 1024);
        let names: Vec<_> = tile
            .property_names()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(names, ["class", "level"]);
        let feats: Vec<_> = tile.features().iter().collect();
        assert_eq!(feats.len(), 2);
        assert_eq!(feats[0].id(), Some(1));
        assert_eq!(feats[1].id(), Some(101));
        let dbg = format!("{:?}", feats[1].properties());
        assert!(dbg.contains("highlight") && dbg.contains('1'), "{dbg}");
        match (feats[0].geometry(), feats[1].geometry()) {
            (
                mlt_core::geo_types::Geometry::Polygon(p),
                mlt_core::geo_types::Geometry::MultiPolygon(m),
            ) => {
                assert_eq!(p.interiors().len(), 1);
                assert_eq!(m.0.len(), 2);
            }
            other => panic!("unexpected geometries: {other:?}"),
        }
    }
}
