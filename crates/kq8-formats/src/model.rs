//! Object models (`.kqs`, class `KQ8::Shape`).
//!
//! A model is a `PERS` block holding, in order: radius and centre, counts,
//! mesh nodes (a placement plus which frame of which mesh), sub-sequences
//! (runs of nodes shown together), sequences (animation frames: one
//! sub-sequence each), key times, loops (named animations: runs of
//! sequences), names, lights, then the meshes (`TS::CelAnimMesh` blocks)
//! and a material list (`TS::MaterialList`).
//!
//! A mesh stores its corners as bytes that a per-frame scale and origin
//! turn into positions, texture coordinates (0-1) and triangles. Corners
//! run clockwise seen from the triangle's front.

use crate::interior::{block, materials_at, Material};

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let s = self.bytes.get(self.at..self.at.checked_add(len)?)?;
        self.at += len;
        Some(s)
    }
    fn i16(&mut self) -> Option<i16> {
        Some(i16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn vec3(&mut self) -> Option<[f32; 3]> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
    /// A count that the rest of the data could hold.
    fn count(&mut self) -> Option<usize> {
        let n = usize::try_from(self.i32()?).ok()?;
        (n <= self.bytes.len()).then_some(n)
    }
}

/// A 3x3 matrix and a shift; points are rows multiplied from the left.
#[derive(Clone, Copy)]
struct Transform {
    m: [[f32; 3]; 3],
    p: [f32; 3],
}

impl Transform {
    fn read(r: &mut Reader) -> Option<Self> {
        r.take(4)?; // hint flags
        Some(Transform { m: [r.vec3()?, r.vec3()?, r.vec3()?], p: r.vec3()? })
    }
    fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|j| v[0] * self.m[0][j] + v[1] * self.m[1][j] + v[2] * self.m[2][j] + self.p[j])
    }
}

struct Mesh {
    vertices: Vec<[u8; 4]>,
    coords: Vec<[f32; 2]>,
    coords_per_frame: usize,
    /// Three (corner, texture coordinate) pairs and the material.
    faces: Vec<[i32; 7]>,
    /// First corner, scale and origin of each frame.
    frames: Vec<(i32, [f32; 3], [f32; 3])>,
}

impl Mesh {
    /// Reads the mesh block at `at`; also returns where the next block starts.
    fn read(bytes: &[u8], at: usize) -> Option<(Self, usize)> {
        let (data, end) = block(bytes, at, "TS::CelAnimMesh")?;
        let mut r = Reader { bytes, at: data };
        let version = r.i32()?;
        let vertex_count = r.count()?;
        let _per_frame = r.count()?;
        let coord_count = r.count()?;
        let face_count = r.count()?;
        let frame_count = r.count()?;
        let coords_per_frame = if version >= 2 { r.count()? } else { coord_count };
        let whole = if version < 3 { (r.vec3()?, r.vec3()?) } else { ([1.0; 3], [0.0; 3]) };
        r.f32()?; // radius
        let vertices = (0..vertex_count).map(|_| r.take(4)?.try_into().ok()).collect::<Option<_>>()?;
        let coords = (0..coord_count).map(|_| Some([r.f32()?, r.f32()?])).collect::<Option<_>>()?;
        let mut faces = Vec::with_capacity(face_count);
        for _ in 0..face_count {
            let mut f = [0; 7];
            for v in &mut f {
                *v = r.i32()?;
            }
            faces.push(f);
        }
        let mut frames = Vec::with_capacity(frame_count.max(1));
        for _ in 0..frame_count {
            let first = r.i32()?;
            let (scale, origin) = if version >= 3 { (r.vec3()?, r.vec3()?) } else { whole };
            frames.push((first, scale, origin));
        }
        if frames.is_empty() {
            frames.push((0, whole.0, whole.1));
        }
        Some((Mesh { vertices, coords, coords_per_frame, faces, frames }, end))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Triangle {
    pub points: [[f32; 3]; 3],
    /// Texture coordinates, 0-1 across the texture.
    pub coords: [[f32; 2]; 3],
    pub material: usize,
}

/// One pose of a model, ready to draw.
#[derive(Debug, Clone, Default)]
pub struct Model {
    pub triangles: Vec<Triangle>,
    pub materials: Vec<Material>,
}

impl Model {
    /// Reads a model in the first frame of the animation called
    /// `animation` (or of its first animation).
    pub fn parse(bytes: &[u8], animation: Option<&str>) -> Option<Self> {
        let (data, _) = block(bytes, 0, "KQ8::Shape")?;
        let mut r = Reader { bytes, at: data };
        let version = r.i32()?;
        r.take(16)?; // radius, centre
        let counts: Vec<usize> = (0..7).map(|_| r.count()).collect::<Option<_>>()?;
        let [node_count, sub_count, sequence_count, key_count, loop_count, name_count, mesh_count] = counts[..] else { return None };
        let light_count = if version >= 2 { r.count()? } else { 0 };

        // Nodes: placement, mesh, vertex frame, texture frame, name.
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            nodes.push((Transform::read(&mut r)?, r.i16()?, r.i16()?, r.i16()?, r.i16()?));
        }
        let subs: Vec<(i16, i16)> = (0..sub_count).map(|_| Some((r.i16()?, r.i16()?))).collect::<Option<_>>()?;
        let mut sequences = Vec::with_capacity(sequence_count);
        for _ in 0..sequence_count {
            r.take(52)?; // the step the whole object makes; not used for drawing
            sequences.push(r.i16()?);
            r.take(2)?;
        }
        r.take(key_count.checked_mul(4)?)?;
        // Loops: name and first sequence.
        let mut loops = Vec::with_capacity(loop_count);
        for _ in 0..loop_count {
            r.take(4)?;
            let name = r.i16()?;
            r.take(4)?;
            loops.push((name, r.i16()?));
            r.take(4)?;
        }
        let mut names = Vec::with_capacity(name_count);
        for _ in 0..name_count {
            let raw = r.take(24)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(24);
            names.push(String::from_utf8_lossy(&raw[..end]).into_owned());
        }
        let light_size = 24 + if version >= 3 { 4 } else { 0 } + if version >= 4 { 8 } else { 0 };
        r.take(light_count.checked_mul(light_size)?)?;
        let mut meshes = Vec::with_capacity(mesh_count);
        for _ in 0..mesh_count {
            let (mesh, end) = Mesh::read(bytes, r.at)?;
            meshes.push(mesh);
            r.at = end;
        }
        let materials = if r.i32()? != 0 { materials_at(bytes, r.at)? } else { Vec::new() };

        let named = animation.and_then(|wanted| {
            loops.iter().find(|l| usize::try_from(l.0).ok().and_then(|n| names.get(n)).is_some_and(|n| n.eq_ignore_ascii_case(wanted)))
        });
        let sequence = named.or(loops.first()).map_or(0, |l| l.1.max(0) as usize);
        let mut triangles = Vec::new();
        let shown = sequences.get(sequence).and_then(|&s| usize::try_from(s).ok()).and_then(|s| subs.get(s));
        if let Some(&(first, count)) = shown {
            let first = first.max(0) as usize;
            for (place, mesh, frame, coord_frame, _) in nodes.iter().skip(first).take(count.max(0) as usize) {
                let Some(mesh) = usize::try_from(*mesh).ok().and_then(|m| meshes.get(m)) else { continue };
                let Some(&(base, scale, origin)) = usize::try_from(*frame).ok().and_then(|f| mesh.frames.get(f)) else { continue };
                let coord_base = (*coord_frame >= 0 && mesh.coords_per_frame > 0).then(|| *coord_frame as usize * mesh.coords_per_frame);
                'faces: for face in &mesh.faces {
                    let mut t = Triangle { points: [[0.0; 3]; 3], coords: [[0.0; 2]; 3], material: face[6].max(0) as usize };
                    for k in 0..3 {
                        let Some(v) = base.checked_add(face[k * 2]).and_then(|i| usize::try_from(i).ok()).and_then(|i| mesh.vertices.get(i)) else {
                            continue 'faces;
                        };
                        t.points[k] = place.apply(std::array::from_fn(|i| v[i] as f32 * scale[i] + origin[i]));
                        if let Some(coord_base) = coord_base {
                            let Some(c) = usize::try_from(face[k * 2 + 1]).ok().and_then(|i| mesh.coords.get(coord_base + i)) else {
                                continue 'faces;
                            };
                            t.coords[k] = *c;
                        }
                    }
                    triangles.push(t);
                }
            }
        }
        Some(Model { triangles, materials })
    }
}
