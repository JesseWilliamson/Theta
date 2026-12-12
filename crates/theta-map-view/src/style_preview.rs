//! Small, geometry-aware samples for the style picker. No feature scans or tile requests.
use crate::style::LayerKind;
use gpui_kit::{
    AnyElement, BorderStyle, Bounds, Corners, Hsla, IntoElement, PathBuilder, Styled as _, Window, canvas,
    point, px, quad, rgb, size,
};

pub(crate) fn sample(kind: LayerKind) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |b, _, win, _| {
            let scale = b.size.height / px(30.);
            let pt = |x: f32, y: f32| {
                point(b.origin.x + b.size.width * 0.5 + px(x * scale), b.origin.y + px(y * scale))
            };
            let dot = |win: &mut Window, x, y, r: f32, c: Hsla| {
                let rect =
                    Bounds { origin: pt(x - r, y - r), size: size(px(2. * r * scale), px(2. * r * scale)) };
                win.paint_quad(quad(rect, Corners::all(px(r * scale)), c, px(0.), c, BorderStyle::default()));
            };
            let path = |win: &mut Window, pts: &[(f32, f32)], width, c: Hsla| {
                let mut p = if width == 0. { PathBuilder::fill() } else { PathBuilder::stroke(px(width)) };
                p.move_to(pt(pts[0].0, pts[0].1));
                for &(x, y) in &pts[1..] {
                    p.line_to(pt(x, y));
                }
                if width == 0. {
                    p.close();
                }
                if let Ok(p) = p.build() {
                    win.paint_path(p, c);
                }
            };
            let blue: Hsla = rgb(0x428cf2).into();
            let ramp: [Hsla; 4] = [0x7460b8, 0x407fc9, 0x23b89d, 0xebce54].map(|c| rgb(c).into());
            match kind {
                LayerKind::Heatmap => {
                    for (x, y, r) in [(-14., 17., 10.), (14., 11., 9.), (0., 14., 14.)] {
                        for (scale, c, a) in [
                            (1., 0x2485ed, 0.32),
                            (0.82, 0x3cbaf7, 0.5),
                            (0.62, 0x86d9fa, 0.85),
                            (0.45, 0xffdd86, 1.),
                            (0.29, 0xfa7243, 1.),
                            (0.16, 0xe62d41, 1.),
                        ] {
                            let c: Hsla = rgb(c).into();
                            dot(win, x, y, r * scale, c.opacity(a));
                        }
                    }
                }
                LayerKind::Grid | LayerKind::Hexagons => {
                    let hex = kind == LayerKind::Hexagons;
                    for i in 0..15 {
                        let x = (i % 5) as f32 * 9. - 18.;
                        let y = (i / 5) as f32 * 8. + 5.;
                        let c = ramp[[0, 0, 1, 1, 0, 0, 1, 3, 2, 1, 1, 2, 2, 1, 0][i]];
                        if hex {
                            let y = y + (i % 2) as f32 * 4.;
                            path(
                                win,
                                &[
                                    (x - 5., y),
                                    (x - 2.5, y - 3.5),
                                    (x + 2.5, y - 3.5),
                                    (x + 5., y),
                                    (x + 2.5, y + 3.5),
                                    (x - 2.5, y + 3.5),
                                ],
                                0.,
                                c,
                            );
                        } else {
                            path(
                                win,
                                &[(x - 4., y - 3.5), (x + 4., y - 3.5), (x + 4., y + 3.5), (x - 4., y + 3.5)],
                                0.,
                                c,
                            );
                        }
                    }
                }
                LayerKind::Arcs => {
                    for (x, y) in [(1., 18.), (22., 12.)] {
                        let mut p = PathBuilder::stroke(px(1.6));
                        p.move_to(pt(-21., 22.));
                        p.curve_to(pt(x, y), pt(-6., -7.));
                        if let Ok(p) = p.build() {
                            win.paint_path(p, blue);
                        }
                        dot(win, x, y, 3., blue);
                    }
                    dot(win, -21., 22., 3., blue);
                }
                LayerKind::Lines => {
                    for i in 0..3 {
                        let y = 10. + i as f32 * 8.;
                        path(win, &[(-23., y), (-7., y - 6.), (4., y - 3.), (23., y - 9.)], 2.3, blue);
                    }
                }
                LayerKind::Auto => {
                    path(win, &[(-23., 9.), (-8., 2.), (-2., 12.), (-7., 23.), (-21., 21.)], 0., blue);
                    path(win, &[(-6., 2.), (11., 5.), (10., 15.), (-1., 11.)], 0., blue);
                    path(win, &[(13., 5.), (22., 9.), (19., 25.), (11., 17.)], 0., blue);
                    path(win, &[(-1., 13.), (9., 17.), (16., 25.), (-6., 25.)], 0., blue);
                }
                _ => {
                    for (x, y) in [(-21., 18.), (-11., 7.), (-7., 22.), (5., 13.), (19., 21.), (20., 5.)] {
                        dot(win, x, y, 3.3, blue);
                    }
                }
            }
        },
    )
    .h(px(24.))
    .w_full()
    .into_any_element()
}
