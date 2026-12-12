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
impl Presentation {
    pub fn update(&mut self, ctx: &Context, index: usize, image: ColorImage) {
        if let Some(texture) = &mut self.texture {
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
