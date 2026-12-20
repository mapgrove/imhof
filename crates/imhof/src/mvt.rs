//! A small Mapbox Vector Tile (spec 2.1) encoder for polygon layers. No protobuf code generation:
//! the few messages a hillshade tile needs are written by hand.

/// A polygon in tile coordinates: exterior (positive area) followed by its holes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Polygon {
    pub exterior: Vec<[i32; 2]>,
    pub holes: Vec<Vec<[i32; 2]>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    String(String),
    Uint(u64),
}

#[derive(Default)]
struct Feature {
    id: u64,
    tags: Vec<u32>,
    geometry: Vec<u32>,
}

/// Collects polygon features for one layer, interning property keys and values.
pub struct LayerBuilder {
    name: String,
    extent: u32,
    keys: Vec<String>,
    values: Vec<Value>,
    features: Vec<Feature>,
}

impl LayerBuilder {
    pub fn new(name: &str, extent: u32) -> Self {
        Self {
            name: name.into(),
            extent,
            keys: Vec::new(),
            values: Vec::new(),
            features: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    /// Adds one (multi)polygon feature. Polygons with no exterior are skipped.
    pub fn add(&mut self, id: u64, props: &[(&str, Value)], polygons: &[Polygon]) {
        let geometry = encode_polygons(polygons);
        if geometry.is_empty() {
            return;
        }
        let mut tags = Vec::with_capacity(props.len() * 2);
        for (k, v) in props {
            let ki = match self.keys.iter().position(|x| x == k) {
                Some(i) => i,
                None => {
                    self.keys.push((*k).into());
                    self.keys.len() - 1
                }
            };
            let vi = match self.values.iter().position(|x| x == v) {
                Some(i) => i,
                None => {
                    self.values.push(v.clone());
                    self.values.len() - 1
                }
            };
            tags.extend([ki as u32, vi as u32]);
        }
        self.features.push(Feature { id, tags, geometry });
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let mut l = Vec::new();
        put_bytes(&mut l, 1, self.name.as_bytes());
        for f in &self.features {
            let mut m = Vec::new();
            put_varint_field(&mut m, 1, f.id);
            put_packed(&mut m, 2, &f.tags);
            put_varint_field(&mut m, 3, 3); // POLYGON
            put_packed(&mut m, 4, &f.geometry);
            put_bytes(&mut l, 2, &m);
        }
        for k in &self.keys {
            put_bytes(&mut l, 3, k.as_bytes());
        }
        for v in &self.values {
            let mut m = Vec::new();
            match v {
                Value::String(s) => put_bytes(&mut m, 1, s.as_bytes()),
                Value::Uint(u) => put_varint_field(&mut m, 5, *u),
            }
            put_bytes(&mut l, 4, &m);
        }
        put_varint_field(&mut l, 5, u64::from(self.extent));
        put_varint_field(&mut l, 15, 2);
        put_bytes(out, 3, &l);
    }
}

/// Encodes layers into one tile. Empty layers are left out.
pub fn encode_tile(layers: &[LayerBuilder]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in layers.iter().filter(|l| !l.is_empty()) {
        l.encode(&mut out);
    }
    out
}

fn zigzag(n: i32) -> u32 {
    ((n << 1) ^ (n >> 31)) as u32
}

fn command(id: u32, count: u32) -> u32 {
    (id & 7) | (count << 3)
}

/// Geometry commands for rings: MoveTo, LineTo × n, ClosePath, with delta-encoded cursor.
pub fn encode_polygons(polygons: &[Polygon]) -> Vec<u32> {
    let mut g = Vec::new();
    let mut cursor = [0i32, 0i32];
    for p in polygons {
        if p.exterior.len() < 3 {
            continue;
        }
        for ring in std::iter::once(&p.exterior).chain(p.holes.iter()) {
            if ring.len() < 3 {
                continue;
            }
            let mut push = |pt: [i32; 2], g: &mut Vec<u32>| {
                g.push(zigzag(pt[0] - cursor[0]));
                g.push(zigzag(pt[1] - cursor[1]));
                cursor = pt;
            };
            g.push(command(1, 1));
            push(ring[0], &mut g);
            g.push(command(2, (ring.len() - 1) as u32));
            for &pt in &ring[1..] {
                push(pt, &mut g);
            }
            g.push(command(7, 1));
        }
    }
    g
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, u64::from(field << 3));
    put_varint(out, v);
}

fn put_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    put_varint(out, u64::from((field << 3) | 2));
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn put_packed(out: &mut Vec<u8>, field: u32, vals: &[u32]) {
    if vals.is_empty() {
        return;
    }
    let mut m = Vec::with_capacity(vals.len() * 2);
    for &v in vals {
        put_varint(&mut m, u64::from(v));
    }
    put_bytes(out, field, &m);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zigzag_matches_spec() {
        assert_eq!(zigzag(0), 0);
        assert_eq!(zigzag(-1), 1);
        assert_eq!(zigzag(1), 2);
        assert_eq!(zigzag(-2), 3);
    }

    #[test]
    fn spec_example_polygon() {
        // MVT spec 4.3.5.1: polygon (3,6) (8,12) (20,34).
        let p = Polygon {
            exterior: vec![[3, 6], [8, 12], [20, 34]],
            holes: vec![],
        };
        assert_eq!(
            encode_polygons(&[p]),
            vec![9, 6, 12, 18, 10, 12, 24, 44, 15]
        );
    }

    #[test]
    fn layer_has_version_and_extent() {
        let mut l = LayerBuilder::new("hillshade", 1024);
        let sq = Polygon {
            exterior: vec![[0, 0], [10, 0], [10, 10], [0, 10]],
            holes: vec![],
        };
        l.add(
            1,
            &[
                ("class", Value::String("shadow".into())),
                ("level", Value::Uint(0)),
            ],
            &[sq],
        );
        let t = encode_tile(&[l]);
        assert_eq!(t[0], 0x1a); // field 3, length-delimited
        assert!(t.windows(2).any(|w| w == [0x78, 0x02])); // version = 2
        assert!(t.windows(3).any(|w| w == [0x28, 0x80, 0x08])); // extent = 1024
    }
}
