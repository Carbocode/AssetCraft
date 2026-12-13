use craft::{
    behavior::{CanvasView, PixelSize, kurbo::Rect as Rect64},
    egui::{
        Color32, ColorImage, Context, TextureHandle, TextureOptions,
        epaint::{Mesh, Shape, Vertex},
        pos2,
    },
    ui::primitives::ContentPainterCx,
};
#[derive(Default)]
pub(crate) struct Presentation {
    texture: Option<TextureHandle>,
    pub index: Option<usize>,
    pub pass: Option<u64>,
}
fn corners(orientation: u16) -> [usize; 4] {
    match orientation {
        2 => [1, 0, 3, 2],
        3 => [2, 3, 0, 1],
        4 => [3, 2, 1, 0],
        5 => [0, 3, 2, 1],
        6 => [3, 0, 1, 2],
        7 => [2, 1, 0, 3],
        8 => [1, 2, 3, 0],
        _ => [0, 1, 2, 3],
    }
}
fn clamp_to_texture_side(image: ColorImage, max_side: usize) -> ColorImage {
    let [w, h] = image.size;
    if w == 0 || h == 0 || (w <= max_side && h <= max_side) || max_side == 0 {
        return image;
    }
    let max_dim = w.max(h);
    let out_w = (w * max_side / max_dim).max(1);
    let out_h = (h * max_side / max_dim).max(1);
    let mut pixels = Vec::with_capacity(out_w * out_h);
    for oy in 0..out_h {
        let sy = (oy * h / out_h).min(h - 1);
        let row = sy * w;
        for ox in 0..out_w {
            let sx = (ox * w / out_w).min(w - 1);
            pixels.push(image.pixels[row + sx]);
        }
    }
    ColorImage {
        size: [out_w, out_h],
        source_size: craft::egui::vec2(out_w as f32, out_h as f32),
        pixels,
    }
}

impl Presentation {
    pub fn update(&mut self, ctx: &Context, index: usize, image: ColorImage) {
        let max_side = ctx.input(|i| i.max_texture_side);
        let image = clamp_to_texture_side(image, max_side);
        if let Some(texture) = &mut self.texture
            && texture.size() == image.size
        {
            texture.set_partial([0, 0], image, TextureOptions::LINEAR)
        } else {
            self.texture = Some(ctx.load_texture("animation", image, TextureOptions::LINEAR))
        }
        self.index = Some(index);
    }
    pub fn paint(
        &self,
        cx: &ContentPainterCx<'_>,
        view: CanvasView,
        size: PixelSize,
        orientation: u16,
    ) {
        let Some(texture) = &self.texture else { return };
        let points = view.quad(Rect64::new(0., 0., size.width.into(), size.height.into()));
        cx.data_shapes([quad(texture, points, orientation)]);
    }
}

pub(crate) fn quad(
    texture: &TextureHandle,
    points: [craft::egui::Pos2; 4],
    orientation: u16,
) -> Shape {
    let mut mesh = Mesh::with_texture(texture.id());
    let uv = [pos2(0., 0.), pos2(1., 0.), pos2(1., 1.), pos2(0., 1.)];
    for (pos, i) in points.into_iter().zip(corners(orientation)) {
        mesh.vertices.push(Vertex {
            pos,
            uv: uv[i],
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    Shape::mesh(mesh)
}

#[test]
fn all_exif_uvs_match_oriented_corner_pixels() {
    use craft::image_codecs::{ChannelLayout, Image};
    for o in 1..=8 {
        let mut src = vec![0; 3 * 2 * 4];
        for (i, p) in [0, 2, 5, 3].into_iter().enumerate() {
            src[p * 4] = i as u8;
        }
        let image = Image::from_u8(3, 2, ChannelLayout::Rgba, src)
            .unwrap()
            .oriented(o)
            .unwrap();
        let w = image.width() as usize;
        assert_eq!(
            corners(o),
            [0, w - 1, 5, 6 - w].map(|p| image.data()[p * 4] as usize)
        );
    }
}
