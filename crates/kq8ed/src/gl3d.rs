//! The 3D view drawn by the graphics card (OpenGL), into a texture that
//! the window shows where the map is.
//!
//! Works with what Slint's own renderer runs on: OpenGL 2.1 and later, or
//! OpenGL ES 2 and later. The ground is one mesh with one big texture
//! baked from the ground painter; every building and model is a mesh
//! made once and drawn wherever an object uses it.

use std::collections::HashMap;
use std::num::NonZeroU32;

use glow::HasContext;
use kq8_formats::mapimage::GroundPainter;
use kq8_formats::lighting::{Lights, SurfaceLight};
use kq8_formats::{Palette, Terrain};

use crate::view::{Category, Scene};
use crate::view3d::{rotate, Camera, Models, HAZE};

const SKY_TOP: [f32; 3] = [70.0 / 255.0, 110.0 / 255.0, 170.0 / 255.0];
const HORIZON: [f32; 3] = [168.0 / 255.0, 188.0 / 255.0, 208.0 / 255.0];
const LIGHT: [f32; 3] = [-0.45, 0.45, 0.77];
/// Floats per mesh corner: position, texture coordinate, normal.
const CORNER: usize = 10;

const GROUND_VS: &str = "
ATTRIBUTE vec3 a_pos;
uniform vec3 u_eye;
uniform mat4 u_vp;
uniform vec3 u_brush;
VARYING vec2 v_xy;
VARYING vec2 v_brush;
VARYING float v_depth;
void main() {
    gl_Position = u_vp * vec4(a_pos - u_eye, 1.0);
    v_xy = a_pos.xy;
    v_brush = a_pos.xy - u_brush.xy;
    v_depth = gl_Position.w;
}";

const GROUND_FS: &str = "
uniform sampler2D u_tex;
uniform sampler2D u_light;
uniform vec3 u_light_grid;
uniform vec2 u_extent;
uniform vec3 u_brush;
uniform float u_haze;
uniform vec3 u_horizon;
VARYING vec2 v_xy;
VARYING vec2 v_brush;
VARYING float v_depth;
void main() {
    // The light's points sit on a grid over the world, the first and last on its edges.
    vec2 at = (v_xy / u_extent * (u_light_grid.xy - 1.0) + 0.5) / u_light_grid.xy;
    vec3 c = TEXTURE(u_tex, v_xy / u_extent).rgb * TEXTURE(u_light, at).rgb * u_light_grid.z;
    if (u_brush.z > 0.0 && abs(length(v_brush) - u_brush.z) < v_depth * 0.0012) {
        c = vec3(1.0);
    }
    FRAGMENT = vec4(mix(c, u_horizon, 1.0 - exp(-v_depth / u_haze)), 1.0);
}";

const MESH_VS: &str = "
ATTRIBUTE vec3 a_pos;
ATTRIBUTE vec2 a_uv;
ATTRIBUTE vec3 a_normal;
ATTRIBUTE vec2 a_uv2;
uniform mat4 u_mvp;
uniform mat4 u_model;
uniform vec3 u_ambient;
uniform vec3 u_sun;
uniform vec3 u_aim;
VARYING vec2 v_uv;
VARYING vec2 v_uv2;
VARYING vec3 v_shade;
VARYING float v_depth;
void main() {
    gl_Position = u_mvp * vec4(a_pos, 1.0);
    vec3 n = normalize((u_model * vec4(a_normal, 0.0)).xyz);
    // The sun's aim is not of length 1, and that counts.
    v_shade = clamp(u_ambient + u_sun * max(-dot(u_aim, n), 0.0), 0.0, 1.0);
    v_uv = a_uv;
    v_uv2 = a_uv2;
    v_depth = gl_Position.w;
}";

const MESH_FS: &str = "
uniform sampler2D u_tex;
uniform sampler2D u_lightmap;
uniform vec4 u_color;
uniform float u_keyed;
uniform vec2 u_lit;
uniform float u_tint;
uniform float u_haze;
uniform vec3 u_horizon;
VARYING vec2 v_uv;
VARYING vec2 v_uv2;
VARYING vec3 v_shade;
VARYING float v_depth;
void main() {
    vec4 t = TEXTURE(u_tex, v_uv);
    if (u_keyed > 0.5 && t.a < 0.5) {
        discard;
    }
    // Lit by the lights, by a light map of its own, or not at all.
    vec3 light = mix(vec3(1.0), v_shade, u_lit.x);
    if (u_lit.y > 0.5) {
        light = TEXTURE(u_lightmap, v_uv2).rgb;
    }
    vec3 c = t.rgb * u_color.rgb * light;
    c = mix(c, vec3(1.0, 0.78, 0.35), u_tint);
    FRAGMENT = vec4(mix(c, u_horizon, 1.0 - exp(-v_depth / u_haze)), u_color.a);
}";

const SKY_VS: &str = "
ATTRIBUTE vec3 a_pos;
VARYING float v_y;
void main() {
    gl_Position = vec4(a_pos.xy, 1.0, 1.0);
    v_y = a_pos.y;
}";

const SKY_FS: &str = "
uniform vec3 u_top;
uniform vec3 u_horizon;
VARYING float v_y;
void main() {
    FRAGMENT = vec4(mix(u_top, u_horizon, min((1.0 - v_y) / 1.2, 1.0)), 1.0);
}";

type Mat = [[f64; 4]; 4];

fn multiply(a: &Mat, b: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

/// Column-major, as OpenGL takes it.
fn flat(m: &Mat) -> [f32; 16] {
    std::array::from_fn(|k| m[k % 4][k / 4] as f32)
}

fn bytes(values: &[f32]) -> &[u8] {
    // Plain floats: any bit pattern is valid as bytes.
    unsafe { std::slice::from_raw_parts(values.as_ptr() as *const u8, std::mem::size_of_val(values)) }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Adds a triangle whose front shows `normal` (or, without one, whose
/// corners run clockwise seen from the front).
fn push_triangle(out: &mut Vec<f32>, p: [[f32; 3]; 3], uv: [[f32; 2]; 3], normal: Option<[f32; 3]>) {
    push_lit_triangle(out, p, uv, [[0.0; 2]; 3], normal)
}

/// The same, with each corner's place in a light map.
fn push_lit_triangle(out: &mut Vec<f32>, mut p: [[f32; 3]; 3], mut uv: [[f32; 2]; 3], mut uv2: [[f32; 2]; 3], normal: Option<[f32; 3]>) {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let mut n = cross(sub(p[2], p[0]), sub(p[1], p[0]));
    if let Some(wanted) = normal {
        if n[0] * wanted[0] + n[1] * wanted[1] + n[2] * wanted[2] < 0.0 {
            p.swap(1, 2);
            uv.swap(1, 2);
            uv2.swap(1, 2);
        }
        n = wanted;
    }
    let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if length == 0.0 {
        return;
    }
    for k in 0..3 {
        out.extend_from_slice(&[p[k][0], p[k][1], p[k][2], uv[k][0], uv[k][1], n[0] / length, n[1] / length, n[2] / length, uv2[k][0], uv2[k][1]]);
    }
}

/// A building's light maps side by side in one picture, each with a rim
/// of its own edge colours so that neighbours do not bleed in.
struct LightAtlas {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
    /// Where each surface's map starts (without its rim), if it has one.
    places: Vec<Option<(usize, usize)>>,
    offsets: Vec<[u8; 2]>,
}

impl LightAtlas {
    fn pack(maps: &[Option<SurfaceLight>]) -> Self {
        let area: usize = maps.iter().flatten().map(|m| (m.width + 2) * (m.height + 2)).sum();
        let width = if area > 1024 * 1500 { 2048 } else if area > 256 * 200 { 1024 } else { 256 };
        // Rows of maps, each as tall as its tallest.
        let (mut x, mut y, mut row) = (0, 0, 0);
        let mut places = Vec::with_capacity(maps.len());
        for map in maps {
            let Some(map) = map.as_ref().filter(|m| m.width + 2 <= width) else {
                places.push(None);
                continue;
            };
            if x + map.width + 2 > width {
                (x, y, row) = (0, y + row, 0);
            }
            places.push(Some((x + 1, y + 1)));
            x += map.width + 2;
            row = row.max(map.height + 2);
        }
        let height = (y + row).max(1);
        let mut rgb = vec![255u8; width * height * 3];
        for (map, place) in maps.iter().zip(&places) {
            let (Some(map), Some((px, py))) = (map, place) else { continue };
            for j in 0..map.height + 2 {
                for i in 0..map.width + 2 {
                    // The rim repeats the nearest texel of the map.
                    let (si, sj) = (i.clamp(1, map.width) - 1, j.clamp(1, map.height) - 1);
                    let (from, to) = ((sj * map.width + si) * 3, ((py - 1 + j) * width + px - 1 + i) * 3);
                    rgb[to..to + 3].copy_from_slice(&map.rgb[from..from + 3]);
                }
            }
        }
        let offsets = maps.iter().map(|m| m.as_ref().map_or([0; 2], |m| m.offset)).collect();
        LightAtlas { width, height, rgb, places, offsets }
    }

    /// Where in the picture (0-1) the light for a point of surface
    /// `number` is, the point given in texels of the surface's own texture.
    fn place(&self, number: usize, texel: [f32; 2]) -> [f32; 2] {
        let Some((x, y)) = self.places.get(number).copied().flatten() else { return [0.0; 2] };
        // One light point for every 16 texels, the first at minus the offset.
        let at = |k: usize| (texel[k] + self.offsets[number][k] as f32) / 16.0 + 0.5;
        [(x as f32 + at(0)) / self.width as f32, (y as f32 + at(1)) / self.height as f32]
    }
}

struct Program {
    program: glow::Program,
    uniforms: HashMap<&'static str, glow::UniformLocation>,
}

struct Group {
    /// Number of the texture in `Models`, or none for a plain colour.
    texture: Option<usize>,
    color: [f32; 3],
    keyed: bool,
    /// The game's lights shine on it (some materials are always fully bright).
    lit: bool,
    first: i32,
    count: i32,
}

struct Mesh {
    /// All the building's light maps in one picture.
    lightmap: Option<glow::Texture>,
    buffer: glow::Buffer,
    groups: Vec<Group>,
}

struct Target {
    framebuffer: glow::Framebuffer,
    color: glow::Texture,
    depth: glow::Renderbuffer,
    width: usize,
    height: usize,
}

struct Ground {
    texture: glow::Texture,
    /// The light over the ground, its points per side, and whether it is the game's.
    light: glow::Texture,
    light_side: usize,
    game_light: bool,
    /// Texels per ground square.
    detail: usize,
    buffer: glow::Buffer,
    corners: i32,
}

/// What to draw.
pub struct Frame<'a> {
    pub scene: &'a Scene<'a>,
    pub camera: Camera,
    pub models: &'a Models,
    /// Changes when another world is loaded.
    pub world_serial: u64,
    /// Ground squares that changed since the last frame.
    pub ground_changed: Option<(usize, usize, usize, usize)>,
    /// Light the world as the game does (else evenly, for working in).
    pub game_light: bool,
}

pub struct Gl3d {
    gl: glow::Context,
    vertex_array: Option<glow::VertexArray>,
    ground_program: Program,
    mesh_program: Program,
    sky_program: Program,
    target: Option<Target>,
    world_serial: u64,
    ground: Option<Ground>,
    textures: HashMap<usize, glow::Texture>,
    meshes: HashMap<String, Option<Mesh>>,
    cube: glow::Buffer,
    sky: glow::Buffer,
    white: glow::Texture,
}

impl Gl3d {
    /// Sets up for the OpenGL context that is current.
    pub fn new(gl: glow::Context) -> Result<Self, String> {
        unsafe {
            let ground_program = Self::program(&gl, GROUND_VS, GROUND_FS, &["u_eye", "u_vp", "u_brush", "u_tex", "u_light", "u_light_grid", "u_extent", "u_haze", "u_horizon"])?;
            let mesh_program = Self::program(
                &gl,
                MESH_VS,
                MESH_FS,
                &["u_mvp", "u_model", "u_ambient", "u_sun", "u_aim", "u_lit", "u_tex", "u_lightmap", "u_color", "u_keyed", "u_tint", "u_haze", "u_horizon"],
            )?;
            let sky_program = Self::program(&gl, SKY_VS, SKY_FS, &["u_top", "u_horizon"])?;
            let saved_array = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            // Needed by newer OpenGL; older ones do without.
            let version = gl.version();
            let vertex_array = if version.major >= 3 { gl.create_vertex_array().ok() } else { None };

            // A cube from 0 to 1 for boxes.
            let mut cube = Vec::new();
            for axis in 0..3 {
                for side in [0.0f32, 1.0] {
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    let corner = |a: f32, b: f32| {
                        let mut p = [0.0; 3];
                        (p[axis], p[u], p[v]) = (side, a, b);
                        p
                    };
                    let mut normal = [0.0; 3];
                    normal[axis] = side * 2.0 - 1.0;
                    let q = [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)];
                    push_triangle(&mut cube, [q[0], q[1], q[2]], [[0.0; 2]; 3], Some(normal));
                    push_triangle(&mut cube, [q[0], q[2], q[3]], [[0.0; 2]; 3], Some(normal));
                }
            }
            let cube = Self::buffer(&gl, &cube)?;
            let sky = Self::buffer(&gl, &[-1.0, -1.0, 0.0, 3.0, -1.0, 0.0, -1.0, 3.0, 0.0])?;
            let white = Self::texture(&gl, 1, 1, &[255, 255, 255, 255], false)?;
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(saved_array);
            Ok(Gl3d {
                gl,
                vertex_array,
                ground_program,
                mesh_program,
                sky_program,
                target: None,
                world_serial: u64::MAX,
                ground: None,
                textures: HashMap::new(),
                meshes: HashMap::new(),
                cube,
                sky,
                white,
            })
        }
    }

    unsafe fn program(gl: &glow::Context, vertex: &str, fragment: &str, uniforms: &[&'static str]) -> Result<Program, String> {
        let version = gl.version();
        // The same shader text for every kind of OpenGL, through a few names.
        let prelude = |fragment: bool| {
            if version.is_embedded {
                let precision = "precision highp float;\n";
                format!("#version 100\n{precision}#define ATTRIBUTE attribute\n#define VARYING varying\n#define TEXTURE texture2D\n#define FRAGMENT gl_FragColor\n")
            } else if (version.major, version.minor) >= (3, 2) {
                if fragment {
                    "#version 150\n#define VARYING in\n#define TEXTURE texture\nout vec4 fragment_color;\n#define FRAGMENT fragment_color\n".to_string()
                } else {
                    "#version 150\n#define ATTRIBUTE in\n#define VARYING out\n".to_string()
                }
            } else {
                "#version 120\n#define ATTRIBUTE attribute\n#define VARYING varying\n#define TEXTURE texture2D\n#define FRAGMENT gl_FragColor\n".to_string()
            }
        };
        let program = gl.create_program()?;
        let mut shaders = Vec::new();
        for (kind, source, is_fragment) in [(glow::VERTEX_SHADER, vertex, false), (glow::FRAGMENT_SHADER, fragment, true)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{}{source}", prelude(is_fragment)));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(format!("shader: {}", gl.get_shader_info_log(shader)));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        for (location, name) in ["a_pos", "a_uv", "a_normal", "a_uv2"].iter().enumerate() {
            gl.bind_attrib_location(program, location as u32, name);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!("shader program: {}", gl.get_program_info_log(program)));
        }
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        let uniforms = uniforms.iter().filter_map(|name| Some((*name, gl.get_uniform_location(program, name)?))).collect();
        Ok(Program { program, uniforms })
    }

    unsafe fn buffer(gl: &glow::Context, values: &[f32]) -> Result<glow::Buffer, String> {
        let buffer = gl.create_buffer()?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(values), glow::STATIC_DRAW);
        Ok(buffer)
    }

    unsafe fn texture(gl: &glow::Context, width: usize, height: usize, rgba: &[u8], repeat: bool) -> Result<glow::Texture, String> {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(rgba)),
        );
        // Old OpenGL ES only repeats and shrinks textures whose sides are powers of two.
        let simple = gl.version().is_embedded && gl.version().major < 3 && !(width.is_power_of_two() && height.is_power_of_two());
        let wrap = if repeat && !simple { glow::REPEAT } else { glow::CLAMP_TO_EDGE } as i32;
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        if simple {
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        } else {
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.generate_mipmap(glow::TEXTURE_2D);
        }
        Ok(texture)
    }

    /// A picture of light: plain colours, blended between its points, not repeated.
    unsafe fn light_texture(gl: &glow::Context, texture: Option<glow::Texture>, width: usize, height: usize, rgb: &[u8]) -> Result<glow::Texture, String> {
        let texture = match texture {
            Some(t) => t,
            None => gl.create_texture()?,
        };
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGB as i32,
            width as i32,
            height as i32,
            0,
            glow::RGB,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(rgb)),
        );
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        Ok(texture)
    }

    /// The light over the ground: the game's map, or the editor's slope
    /// shading (stored at half strength, as it goes above 1).
    fn ground_light(frame: &Frame, painter: &GroundPainter) -> (usize, Vec<u8>, bool) {
        if let (true, Some(Some(map))) = (frame.game_light, &frame.models.ground_light) {
            return (map.side, map.rgb.clone(), true);
        }
        let (side, shade) = painter.shading();
        let level = |s: &f32| (s * 127.5).clamp(0.0, 255.0) as u8;
        // A world without a map is fully lit in the game.
        let rgb = shade.iter().flat_map(|s| if frame.game_light { [255; 3] } else { [level(s); 3] }).collect();
        (side, rgb, frame.game_light)
    }

    /// The texture the last frame was drawn into, for showing.
    pub fn picture(&self) -> Option<(NonZeroU32, u32, u32)> {
        self.target.as_ref().map(|t| (t.color.0, t.width as u32, t.height as u32))
    }

    unsafe fn ensure_target(&mut self, width: usize, height: usize) -> Result<(), String> {
        if self.target.as_ref().is_some_and(|t| t.width == width && t.height == height) {
            return Ok(());
        }
        let gl = &self.gl;
        if let Some(old) = self.target.take() {
            gl.delete_framebuffer(old.framebuffer);
            gl.delete_texture(old.color);
            gl.delete_renderbuffer(old.depth);
        }
        let color = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(color));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        let framebuffer = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(color), 0);
        let depth = gl.create_renderbuffer()?;
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
        // 24 bits of depth where there are; the oldest OpenGL ES only promises 16.
        let fine = !gl.version().is_embedded || gl.version().major >= 3;
        gl.renderbuffer_storage(glow::RENDERBUFFER, if fine { glow::DEPTH_COMPONENT24 } else { glow::DEPTH_COMPONENT16 }, width as i32, height as i32);
        gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::DEPTH_ATTACHMENT, glow::RENDERBUFFER, Some(depth));
        gl.bind_renderbuffer(glow::RENDERBUFFER, None);
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            return Err("the graphics card cannot draw into a texture of this kind".into());
        }
        self.target = Some(Target { framebuffer, color, depth, width, height });
        Ok(())
    }

    /// Colours of ground squares `i0..=i1` by `j0..=j1`, `detail` texels a
    /// square, rows from the south.
    fn bake(painter: &GroundPainter, detail: usize, (i0, j0, i1, j1): (usize, usize, usize, usize)) -> (usize, usize, Vec<u8>) {
        let (width, height) = ((i1 - i0 + 1) * detail, (j1 - j0 + 1) * detail);
        let step = painter.square() / detail as f64;
        let level = painter.level_for(detail as f64);
        let mut rgba = vec![255u8; width * height * 4];
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
        let band = height.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (k, rows) in rgba.chunks_mut(band * width * 4).enumerate() {
                scope.spawn(move || {
                    for (r, row) in rows.chunks_exact_mut(width * 4).enumerate() {
                        let y = ((j0 * detail + k * band + r) as f64 + 0.5) * step;
                        for (c, px) in row.chunks_exact_mut(4).enumerate() {
                            let x = ((i0 * detail + c) as f64 + 0.5) * step;
                            px[..3].copy_from_slice(&painter.texture_at(x, y, level).unwrap_or([0, 0, 0]));
                        }
                    }
                });
            }
        });
        (width, height, rgba)
    }

    fn ground_corners(terrain: &Terrain) -> Vec<f32> {
        let (cols, rows) = terrain.squares();
        let square = terrain.square();
        let mut out = Vec::with_capacity(cols * rows * 18);
        let corner = |i: usize, j: usize| {
            let (x, y) = (i as f64 * square, j as f64 * square);
            [x as f32, y as f32, terrain.height_at(x, y).unwrap_or(0.0) as f32]
        };
        for j in 0..rows {
            for i in 0..cols {
                let (p00, p10, p01, p11) = (corner(i, j), corner(i + 1, j), corner(i, j + 1), corner(i + 1, j + 1));
                // Split like a chessboard, as the game does.
                let triangles = if (i + j) % 2 == 0 { [p00, p10, p11, p00, p11, p01] } else { [p00, p10, p01, p10, p11, p01] };
                triangles.iter().for_each(|p| out.extend_from_slice(p));
            }
        }
        out
    }

    unsafe fn sync_ground(&mut self, frame: &Frame) -> Result<(), String> {
        let (Some(terrain), Some(painter)) = (&frame.scene.world.terrain, frame.scene.painter) else { return Ok(()) };
        let gl = &self.gl;
        let (cols, rows) = terrain.squares();
        if self.ground.is_none() {
            let limit = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(256) as usize;
            let detail = (limit.min(4096) / cols.max(rows).max(1)).clamp(1, 32);
            let (width, height, rgba) = Self::bake(painter, detail, (0, 0, cols - 1, rows - 1));
            let texture = Self::texture(gl, width, height, &rgba, false)?;
            let corners = Self::ground_corners(terrain);
            let buffer = Self::buffer(gl, &corners)?;
            let (light_side, rgb, game_light) = Self::ground_light(frame, painter);
            let light = Self::light_texture(gl, None, light_side, rgb.len() / 3 / light_side, &rgb)?;
            self.ground = Some(Ground { texture, light, light_side, game_light, detail, buffer, corners: (corners.len() / 3) as i32 });
            return Ok(());
        }
        // The light again when its kind changes, or when the slopes it shades did.
        if let Some(ground) = &mut self.ground {
            if ground.game_light != frame.game_light || (!frame.game_light && frame.ground_changed.is_some()) {
                let (side, rgb, game_light) = Self::ground_light(frame, painter);
                Self::light_texture(gl, Some(ground.light), side, rgb.len() / 3 / side, &rgb)?;
                (ground.light_side, ground.game_light) = (side, game_light);
            }
        }
        let (Some(ground), Some((i0, j0, i1, j1))) = (&self.ground, frame.ground_changed) else { return Ok(()) };
        // Shading reaches one square further than the change.
        let rect = (i0.saturating_sub(1), j0.saturating_sub(1), (i1 + 1).min(cols - 1), (j1 + 1).min(rows - 1));
        let (width, height, rgba) = Self::bake(painter, ground.detail, rect);
        gl.bind_texture(glow::TEXTURE_2D, Some(ground.texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            (rect.0 * ground.detail) as i32,
            (rect.1 * ground.detail) as i32,
            width as i32,
            height as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&rgba)),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(ground.buffer));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&Self::ground_corners(terrain)), glow::DYNAMIC_DRAW);
        Ok(())
    }

    /// The graphics card's copy of texture number `index` of `models`.
    unsafe fn model_texture(&mut self, models: &Models, palette: &Palette, index: usize) -> glow::Texture {
        if let Some(texture) = self.textures.get(&index) {
            return *texture;
        }
        let (width, height, pixels) = models.textures[index].level(0);
        let mut rgba = Vec::with_capacity(pixels.len() * 4);
        for &p in pixels {
            let c = palette.colors[p as usize];
            // Black is the see-through colour of materials that have one.
            rgba.extend_from_slice(&[c[0], c[1], c[2], if c == [0, 0, 0] { 0 } else { 255 }]);
        }
        let texture = Self::texture(&self.gl, width, height, &rgba, true).unwrap_or(self.white);
        self.textures.insert(index, texture);
        texture
    }

    unsafe fn mesh(&mut self, key: &str, build: impl FnOnce() -> (Vec<f32>, Vec<Group>, Option<(usize, usize, Vec<u8>)>)) -> bool {
        if !self.meshes.contains_key(key) {
            let (corners, groups, light) = build();
            let mesh = if groups.is_empty() {
                None
            } else {
                let lightmap = light.and_then(|(width, height, rgb)| Self::light_texture(&self.gl, None, width, height, &rgb).ok());
                Self::buffer(&self.gl, &corners).ok().map(|buffer| Mesh { lightmap, buffer, groups })
            };
            self.meshes.insert(key.to_string(), mesh);
        }
        self.meshes[key].is_some()
    }

    unsafe fn forget_world(&mut self) {
        let gl = &self.gl;
        if let Some(ground) = self.ground.take() {
            gl.delete_texture(ground.texture);
            gl.delete_texture(ground.light);
            gl.delete_buffer(ground.buffer);
        }
        self.textures.drain().for_each(|(_, t)| gl.delete_texture(t));
        for mesh in self.meshes.drain().flat_map(|(_, m)| m) {
            gl.delete_buffer(mesh.buffer);
            if let Some(lightmap) = mesh.lightmap {
                gl.delete_texture(lightmap);
            }
        }
    }

    /// Draws the frame into the texture `picture` returns.
    pub fn render(&mut self, frame: &Frame) -> Result<(), String> {
        unsafe {
            // Leave the window's own drawing as we found it.
            let gl = &self.gl;
            let saved_framebuffer = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
            let saved_array = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            let saved_program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            let saved_buffer = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
            let saved_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let switches = [glow::SCISSOR_TEST, glow::BLEND, glow::DEPTH_TEST, glow::CULL_FACE, glow::STENCIL_TEST].map(|s| (s, gl.is_enabled(s)));

            let result = self.draw(frame);

            let gl = &self.gl;
            for (switch, on) in switches {
                if on { gl.enable(switch) } else { gl.disable(switch) }
            }
            for location in 0..4 {
                gl.disable_vertex_attrib_array(location);
            }
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.depth_mask(true);
            gl.front_face(glow::CCW);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, saved_texture);
            gl.bind_buffer(glow::ARRAY_BUFFER, saved_buffer);
            gl.use_program(saved_program);
            gl.bind_vertex_array(saved_array);
            gl.bind_framebuffer(glow::FRAMEBUFFER, saved_framebuffer);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            result
        }
    }

    unsafe fn draw(&mut self, frame: &Frame) -> Result<(), String> {
        let camera = &frame.camera;
        let (width, height) = (camera.width.max(1), camera.height.max(1));
        if frame.world_serial != self.world_serial {
            self.forget_world();
            self.world_serial = frame.world_serial;
        }
        if let Some(array) = self.vertex_array {
            self.gl.bind_vertex_array(Some(array));
        }
        self.gl.active_texture(glow::TEXTURE0);
        self.sync_ground(frame)?;
        self.ensure_target(width, height)?;

        // From the world (seen from the eye) to the screen.
        let (eye, right, up, forward) = camera.frame();
        let focal = camera.focal();
        let haze = HAZE;
        // Close enough to stand in a room and look at its wall.
        let near = 40.0;
        let far = haze * 4.0;
        let view: Mat = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [-forward[0], -forward[1], -forward[2], 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let projection: Mat = [
            [2.0 * focal / width as f64, 0.0, 0.0, 0.0],
            [0.0, 2.0 * focal / height as f64, 0.0, 0.0],
            [0.0, 0.0, -(far + near) / (far - near), -2.0 * far * near / (far - near)],
            [0.0, 0.0, -1.0, 0.0],
        ];
        let view_projection = multiply(&projection, &view);

        let gl = &self.gl;
        gl.bind_framebuffer(glow::FRAMEBUFFER, self.target.as_ref().map(|t| t.framebuffer));
        gl.viewport(0, 0, width as i32, height as i32);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::STENCIL_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::CULL_FACE);
        gl.depth_mask(true);
        gl.clear_color(HORIZON[0], HORIZON[1], HORIZON[2], 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
        gl.enable_vertex_attrib_array(0);

        // Sky.
        gl.disable(glow::DEPTH_TEST);
        gl.use_program(Some(self.sky_program.program));
        gl.uniform_3_f32_slice(self.sky_program.uniforms.get("u_top"), &SKY_TOP);
        gl.uniform_3_f32_slice(self.sky_program.uniforms.get("u_horizon"), &HORIZON);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.sky));
        gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
        gl.draw_arrays(glow::TRIANGLES, 0, 3);
        gl.enable(glow::DEPTH_TEST);
        gl.depth_func(glow::LEQUAL);

        // Ground.
        if let (Some(ground), Some(terrain), true) = (&self.ground, &frame.scene.world.terrain, frame.scene.painter.is_some()) {
            // Seen from below the ground is not there, so that it does not
            // roof over what lies under it.
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::BACK);
            gl.front_face(glow::CCW);
            let p = &self.ground_program;
            gl.use_program(Some(p.program));
            gl.uniform_matrix_4_f32_slice(p.uniforms.get("u_vp"), false, &flat(&view_projection));
            gl.uniform_3_f32_slice(p.uniforms.get("u_eye"), &eye.map(|v| v as f32));
            let (w, h) = terrain.extent();
            gl.uniform_2_f32(p.uniforms.get("u_extent"), w as f32, h as f32);
            let brush = frame.scene.brush.map_or([0.0, 0.0, -1.0], |(at, radius)| [at[0] as f32, at[1] as f32, radius as f32]);
            gl.uniform_3_f32_slice(p.uniforms.get("u_brush"), &brush);
            gl.uniform_1_f32(p.uniforms.get("u_haze"), haze as f32);
            gl.uniform_3_f32_slice(p.uniforms.get("u_horizon"), &HORIZON);
            gl.uniform_1_i32(p.uniforms.get("u_tex"), 0);
            gl.uniform_1_i32(p.uniforms.get("u_light"), 1);
            // The editor's own shading is stored at half strength.
            gl.uniform_3_f32(p.uniforms.get("u_light_grid"), ground.light_side as f32, ground.light_side as f32, if ground.game_light { 1.0 } else { 2.0 });
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(ground.light));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(ground.texture));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(ground.buffer));
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
            gl.draw_arrays(glow::TRIANGLES, 0, ground.corners);
        }

        // Buildings and models; boxes are collected for later.
        let scene = frame.scene;
        let world = scene.world;
        let palette = frame.models.palette();
        let mut boxes = Vec::new();
        let mut draws = Vec::new();
        for index in (0..world.objects.len()).filter(|&i| scene.shown(i)) {
            let o = &world.objects[index];
            let origin = scene.place3(index);
            let active = scene.selected == Some(index) || scene.hover == Some(index);
            // The object's own turn, then its place as seen from the eye.
            let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| rotate(axis, o.angles));
            let mut model: Mat = [[0.0; 4]; 4];
            for row in 0..3 {
                for column in 0..3 {
                    model[row][column] = axes[column][row];
                }
                model[row][3] = origin[row] - eye[row];
            }
            model[3][3] = 1.0;
            if let Some((key, building)) = frame.models.building_entry(world, index) {
                let key = format!("b:{key}");
                let found = self.mesh(&key, || {
                    let (mut corners, mut groups) = (Vec::new(), Vec::new());
                    let atlas = building.lights.as_ref().map(|lights| LightAtlas::pack(lights));
                    let mut textures: Vec<usize> = building.textures.iter().flatten().copied().collect();
                    textures.sort_unstable();
                    textures.dedup();
                    for texture in textures {
                        let first = corners.len() / CORNER;
                        let size = [frame.models.textures[texture].width as f32, frame.models.textures[texture].height as f32];
                        for (surface, &number) in building.shape.surfaces.iter().zip(&building.shape.surface_numbers) {
                            if building.textures.get(surface.material as usize).copied().flatten() != Some(texture) {
                                continue;
                            }
                            let corner = |k: usize| {
                                let (point, uv) = surface.corners[k];
                                let own = [uv[0] * surface.tex_size[0], uv[1] * surface.tex_size[1]];
                                let texel = [surface.tex_offset[0] + own[0], surface.tex_offset[1] + own[1]];
                                let light = atlas.as_ref().map_or([0.0; 2], |a| a.place(number, own));
                                (building.shape.points[point as usize], [texel[0] / size[0], texel[1] / size[1]], light)
                            };
                            for k in 1..surface.corners.len() - 1 {
                                let (a, b, c) = (corner(0), corner(k), corner(k + 1));
                                push_lit_triangle(&mut corners, [a.0, b.0, c.0], [a.1, b.1, c.1], [a.2, b.2, c.2], Some(surface.normal));
                            }
                        }
                        let count = corners.len() / CORNER - first;
                        groups.push(Group { texture: Some(texture), color: [1.0; 3], keyed: false, lit: true, first: first as i32, count: count as i32 });
                    }
                    (corners, groups, atlas.map(|a| (a.width, a.height, a.rgb)))
                });
                if found {
                    draws.push((key, model, active));
                }
            } else if let Some((key, shape)) = frame.models.shape_entry(world, index) {
                let key = format!("s:{key}");
                let found = self.mesh(&key, || {
                    let (mut corners, mut groups) = (Vec::new(), Vec::new());
                    for (number, material) in shape.model.materials.iter().enumerate() {
                        let texture = shape.textures.get(number).copied().flatten();
                        let color = match (material.flags & 0xF, texture) {
                            (3, Some(_)) => [1.0; 3],
                            (2, _) => material.rgb.map(|c| c as f32 / 255.0),
                            _ => continue,
                        };
                        let first = corners.len() / CORNER;
                        for t in shape.model.triangles.iter().filter(|t| t.material == number) {
                            push_triangle(&mut corners, t.points, t.coords, None);
                        }
                        let count = corners.len() / CORNER - first;
                        if count > 0 {
                            let keyed = material.flags & 0x1000 != 0 && texture.is_some();
                            // Materials marked unlit, see-through or blended are always fully bright.
                            let lit = material.flags & 0xF00 != 0x100 && material.flags & 0x3000 == 0;
                            groups.push(Group { texture: texture.filter(|_| color == [1.0; 3]), color, keyed, lit, first: first as i32, count: count as i32 });
                        }
                    }
                    (corners, groups, None)
                });
                if found {
                    draws.push((key, model, active));
                }
            } else if let Some(b) = o.bounds {
                // From the unit cube to the object's box.
                let mut cube: Mat = [[0.0; 4]; 4];
                for k in 0..3 {
                    cube[k][k] = (b.max[k] - b.min[k]) as f64;
                    cube[k][3] = b.min[k] as f64;
                }
                cube[3][3] = 1.0;
                let large = (0..2).any(|k| b.max[k] - b.min[k] > 3000.0);
                let alpha = if active { 0.6 } else if large { 0.1 } else { 0.4 };
                boxes.push((multiply(&model, &cube), Category::of(o).color(), alpha));
            }
        }

        let gl = &self.gl;
        gl.enable(glow::CULL_FACE);
        gl.cull_face(glow::BACK);
        // The game's triangles run clockwise seen from the front.
        gl.front_face(glow::CW);
        let p = &self.mesh_program;
        gl.use_program(Some(p.program));
        // The game's lights, or an even light of our own to work in.
        let lights = frame.models.lights.filter(|_| frame.game_light).unwrap_or(Lights { ambient: [0.58; 3], sun: [0.52; 3], aim: LIGHT.map(|v| -v) });
        gl.uniform_3_f32_slice(p.uniforms.get("u_ambient"), &lights.ambient);
        gl.uniform_3_f32_slice(p.uniforms.get("u_sun"), &lights.sun);
        gl.uniform_3_f32_slice(p.uniforms.get("u_aim"), &lights.aim);
        gl.uniform_1_i32(p.uniforms.get("u_lightmap"), 1);
        gl.uniform_1_f32(p.uniforms.get("u_haze"), haze as f32);
        gl.uniform_3_f32_slice(p.uniforms.get("u_horizon"), &HORIZON);
        gl.uniform_1_i32(p.uniforms.get("u_tex"), 0);
        gl.enable_vertex_attrib_array(1);
        gl.enable_vertex_attrib_array(2);
        gl.enable_vertex_attrib_array(3);
        let stride = (CORNER * 4) as i32;
        let mut bound = None;
        for (key, model, active) in &draws {
            // Textures first: making one needs `self` whole.
            let groups: Vec<(Option<glow::Texture>, [f32; 3], bool, bool, i32, i32)> = {
                let wanted: Vec<_> = self.meshes[key].as_ref().map_or(Vec::new(), |m| m.groups.iter().map(|g| (g.texture, g.color, g.keyed, g.lit, g.first, g.count)).collect());
                wanted.into_iter().map(|(t, color, keyed, lit, first, count)| (t.map(|t| self.model_texture(frame.models, &palette, t)), color, keyed, lit, first, count)).collect()
            };
            let gl = &self.gl;
            let p = &self.mesh_program;
            let Some(mesh) = &self.meshes[key] else { continue };
            if bound != Some(mesh.buffer) {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(mesh.buffer));
                gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
                gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 12);
                gl.vertex_attrib_pointer_f32(2, 3, glow::FLOAT, false, stride, 20);
                gl.vertex_attrib_pointer_f32(3, 2, glow::FLOAT, false, stride, 32);
                bound = Some(mesh.buffer);
            }
            // A building is lit by its own light maps alone.
            let mapped = mesh.lightmap.filter(|_| frame.game_light);
            if let Some(lightmap) = mapped {
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(lightmap));
                gl.active_texture(glow::TEXTURE0);
            }
            gl.uniform_matrix_4_f32_slice(p.uniforms.get("u_mvp"), false, &flat(&multiply(&view_projection, model)));
            gl.uniform_matrix_4_f32_slice(p.uniforms.get("u_model"), false, &flat(model));
            gl.uniform_1_f32(p.uniforms.get("u_tint"), if *active { 0.3 } else { 0.0 });
            for (texture, color, keyed, lit, first, count) in groups {
                // Out of the game's light everything but cut-outs is shaded, to show its shape.
                let shaded = if frame.game_light { lit } else { !keyed };
                gl.uniform_2_f32(p.uniforms.get("u_lit"), if shaded { 1.0 } else { 0.0 }, if mapped.is_some() { 1.0 } else { 0.0 });
                gl.bind_texture(glow::TEXTURE_2D, Some(texture.unwrap_or(self.white)));
                gl.uniform_4_f32(p.uniforms.get("u_color"), color[0], color[1], color[2], 1.0);
                gl.uniform_1_f32(p.uniforms.get("u_keyed"), if keyed { 1.0 } else { 0.0 });
                gl.draw_arrays(glow::TRIANGLES, first, count);
            }
        }

        // Boxes, see-through, over everything solid.
        let gl = &self.gl;
        let p = &self.mesh_program;
        gl.enable(glow::BLEND);
        gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE);
        gl.depth_mask(false);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.cube));
        gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 12);
        gl.vertex_attrib_pointer_f32(2, 3, glow::FLOAT, false, stride, 20);
        gl.vertex_attrib_pointer_f32(3, 2, glow::FLOAT, false, stride, 32);
        gl.bind_texture(glow::TEXTURE_2D, Some(self.white));
        gl.uniform_1_f32(p.uniforms.get("u_keyed"), 0.0);
        gl.uniform_1_f32(p.uniforms.get("u_tint"), 0.0);
        // Boxes are the editor's own: always in its even light.
        gl.uniform_3_f32_slice(p.uniforms.get("u_ambient"), &[0.58; 3]);
        gl.uniform_3_f32_slice(p.uniforms.get("u_sun"), &[0.52; 3]);
        gl.uniform_3_f32_slice(p.uniforms.get("u_aim"), &LIGHT.map(|v| -v));
        gl.uniform_2_f32(p.uniforms.get("u_lit"), 1.0, 0.0);
        for (model, color, alpha) in &boxes {
            gl.uniform_matrix_4_f32_slice(p.uniforms.get("u_mvp"), false, &flat(&multiply(&view_projection, model)));
            gl.uniform_matrix_4_f32_slice(p.uniforms.get("u_model"), false, &flat(model));
            gl.uniform_4_f32(p.uniforms.get("u_color"), color[0] as f32 / 255.0, color[1] as f32 / 255.0, color[2] as f32 / 255.0, *alpha);
            gl.draw_arrays(glow::TRIANGLES, 0, 36);
        }
        // The picture itself must come out opaque.
        gl.depth_mask(true);
        gl.color_mask(false, false, false, true);
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.color_mask(true, true, true, true);
        Ok(())
    }
}
