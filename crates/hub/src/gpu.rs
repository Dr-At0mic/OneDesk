//! Draws the laptop's picture on the GPU, colour conversion included.
use hub::platform::video::Nv12;
use eframe::glow::{self, HasContext, PixelUnpackData};

pub struct Gpu {
    prog: glow::Program,
    vao: glow::VertexArray,
    tex: [glow::Texture; 2],
    size: (u32, u32),
}

const VS: &str = "#version 140
out vec2 uv;
void main() {
    vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 2.0;
    uv = vec2(p.x, 1.0 - p.y);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";

const FS: &str = "#version 140
in vec2 uv;
out vec4 color;
uniform sampler2D ty;
uniform sampler2D tc;
void main() {
    float y = (texture(ty, uv).r * 255.0 - 16.0) / 219.0;
    vec2 c = (texture(tc, uv).rg * 255.0 - 128.0) / 224.0;
    color = vec4(clamp(vec3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x), 0.0, 1.0), 1.0);
}";

impl Gpu {
    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.prog);
            gl.delete_vertex_array(self.vao);
            self.tex.iter().for_each(|t| gl.delete_texture(*t));
        }
    }

    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let prog = gl.create_program()?;
            for (t, s) in [(glow::VERTEX_SHADER, VS), (glow::FRAGMENT_SHADER, FS)] {
                let sh = gl.create_shader(t)?;
                gl.shader_source(sh, s);
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    return Err(gl.get_shader_info_log(sh));
                }
                gl.attach_shader(prog, sh);
                gl.delete_shader(sh);
            }
            gl.link_program(prog);
            if !gl.get_program_link_status(prog) {
                return Err(gl.get_program_info_log(prog));
            }
            let tex = [gl.create_texture()?, gl.create_texture()?];
            for t in tex {
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                for (k, v) in [
                    (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                    (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                    (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                    (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                ] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
                }
            }
            Ok(Gpu { prog, vao: gl.create_vertex_array()?, tex, size: (0, 0) })
        }
    }

    pub fn upload(&mut self, gl: &glow::Context, p: &Nv12) {
        let split = p.stride * p.rows;
        let planes = [
            (&p.data[..split], p.w, p.h, p.stride as i32, glow::R8, glow::RED),
            (&p.data[split..], p.w / 2, p.h / 2, p.stride as i32 / 2, glow::RG8, glow::RG),
        ];
        unsafe {
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            for (t, (d, w, h, row, int, fmt)) in self.tex.iter().zip(planes) {
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, row);
                let (w, h) = (w as i32, h as i32);
                let px = PixelUnpackData::Slice(Some(d));
                if self.size != (p.w, p.h) {
                    gl.tex_image_2d(glow::TEXTURE_2D, 0, int as i32, w, h, 0, fmt, glow::UNSIGNED_BYTE, px);
                } else {
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, h, fmt, glow::UNSIGNED_BYTE, px);
                }
            }
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
        self.size = (p.w, p.h);
    }

    pub fn draw(&self, gl: &glow::Context) {
        if self.size.0 == 0 {
            return;
        }
        unsafe {
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.prog));
            gl.bind_vertex_array(Some(self.vao));
            for (i, (t, n)) in self.tex.iter().zip(["ty", "tc"]).enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
                gl.uniform_1_i32(gl.get_uniform_location(self.prog, n).as_ref(), i as i32);
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::BLEND);
        }
    }
}
