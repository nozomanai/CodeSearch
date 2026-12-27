//! Small line icons in a common 24-unit grid. No icon font or external assets.
use crate::{canvas::{Canvas, rect}, logo::rounded};
use tiny_skia::{PathBuilder, Transform};

#[derive(Clone, Copy)]
pub enum Icon {
    Grid, Pulse, Link, Folder, Files, Layers, Chip, Plus, Refresh, Stop, Play,
    Copy, Tray, More, Left, Right, Check, Down, Eye, Search, Edit,
}

impl Canvas<'_> {
    pub fn icon(&mut self, icon: Icon, x: f32, y: f32, size: f32, color: u32) {
        use Icon::*;
        let s = size / 24.;
        let pos = Transform::from_row(s, 0., 0., s, x, y);
        let mut path = PathBuilder::new();
        let line = |path: &mut PathBuilder, points: &[(f32, f32)]| {
            path.move_to(points[0].0, points[0].1);
            for &(x, y) in &points[1..] { path.line_to(x, y); }
        };
        match icon {
            Edit => {
                line(&mut path, &[(3., 21.), (4.5, 15.), (16.5, 3.), (21., 7.5), (9., 19.5)]);
                path.close();
                line(&mut path, &[(13.5, 6.), (18., 10.5)]);
            }
            Search => {
                path.push_circle(10., 10., 7.2);
                line(&mut path, &[(15.2, 15.2), (21., 21.)]);
            }
            Grid => {
                for (x, y) in [(3., 3.), (14., 3.), (3., 14.), (14., 14.)] {
                    path.push_path(&rounded(x, y, 7., 7., 1.8));
                }
            }
            Pulse => line(&mut path, &[(1.8, 12.), (6.5, 12.), (10., 4.), (14., 20.), (17.5, 12.), (22.2, 12.)]),
            Link => {
                path.move_to(9.5, 14.5);
                path.line_to(14.5, 9.5);
                path.move_to(11.2, 7.5);
                path.line_to(14.6, 4.1);
                path.cubic_to(18.6, 0.1, 24., 5.5, 20., 9.5);
                path.line_to(16.6, 12.9);
                path.move_to(12.8, 16.5);
                path.line_to(9.4, 19.9);
                path.cubic_to(5.4, 23.9, 0., 18.5, 4., 14.5);
                path.line_to(7.4, 11.1);
            }
            Folder => {
                path.move_to(2.2, 6.);
                path.quad_to(2.2, 4., 4.4, 4.);
                path.line_to(9.2, 4.);
                path.line_to(12., 7.);
                path.line_to(19.6, 7.);
                path.quad_to(21.8, 7., 21.8, 9.2);
                path.line_to(21.8, 17.8);
                path.quad_to(21.8, 20., 19.6, 20.);
                path.line_to(4.4, 20.);
                path.quad_to(2.2, 20., 2.2, 17.8);
                path.close();
                line(&mut path, &[(2.5, 10.), (21.4, 10.)]);
            }
            Files => {
                line(&mut path, &[(7., 2.5), (15., 2.5), (20., 7.5), (20., 21.5), (4., 21.5), (4., 2.5)]);
                path.close();
                line(&mut path, &[(14., 3.), (14., 8.5), (19., 8.5)]);
                for y in [12.5, 16.5] { line(&mut path, &[(8., y), (15., y)]); }
            }
            Layers => {
                line(&mut path, &[(2., 7.5), (12., 2.5), (22., 7.5), (12., 12.5)]);
                path.close();
                for y in [12., 16.5] { line(&mut path, &[(2., y), (12., y + 5.), (22., y)]); }
            }
            Chip => {
                path.push_path(&rounded(5., 5., 14., 14., 2.));
                path.push_path(&rounded(9., 9., 6., 6., 1.));
                for p in [8., 12., 16.] {
                    for (a, b) in [(2., 5.), (19., 22.)] {
                        line(&mut path, &[(p, a), (p, b)]);
                        line(&mut path, &[(a, p), (b, p)]);
                    }
                }
            }
            Plus => {
                line(&mut path, &[(3.5, 12.), (20.5, 12.)]);
                line(&mut path, &[(12., 3.5), (12., 20.5)]);
            }
            Refresh => {
                path.move_to(3., 10.);
                path.cubic_to(5., 2., 15., 0.5, 20.5, 8.);
                line(&mut path, &[(20.8, 3.), (20.8, 8.6), (15.2, 8.6)]);
                path.move_to(21., 14.);
                path.cubic_to(19., 22., 9., 23.5, 3.5, 16.);
                line(&mut path, &[(3.2, 21.), (3.2, 15.4), (8.8, 15.4)]);
            }
            Stop => path.push_path(&rounded(5., 5., 14., 14., 2.)),
            Play => {
                line(&mut path, &[(6., 4.), (20., 12.), (6., 20.)]);
                path.close();
            }
            Copy => {
                path.push_path(&rounded(8., 8., 13., 13., 2.));
                line(&mut path, &[(15.5, 4.5), (15.5, 3.), (3., 3.), (3., 15.5), (4.5, 15.5)]);
            }
            Tray => {
                line(&mut path, &[(2., 13.), (6., 5.), (18., 5.), (22., 13.), (22., 19.), (2., 19.)]);
                path.close();
                line(&mut path, &[(2., 13.), (8., 13.), (10., 15.5), (14., 15.5), (16., 13.), (22., 13.)]);
            }
            More => {
                for p in [5., 12., 19.] { self.dot(x + p * s, y + size / 2., 1.85 * s, color); }
                return;
            }
            Left => line(&mut path, &[(14.5, 5.), (7.5, 12.), (14.5, 19.)]),
            Right => line(&mut path, &[(9.5, 5.), (16.5, 12.), (9.5, 19.)]),
            Down => line(&mut path, &[(5., 9.), (12., 16.), (19., 9.)]),
            Check => line(&mut path, &[(3., 12.), (9., 18.), (21., 6.)]),
            Eye => {
                path.move_to(1.5, 12.);
                path.cubic_to(7., 2., 17., 2., 22.5, 12.);
                path.cubic_to(17., 22., 7., 22., 1.5, 12.);
                path.push_circle(12., 12., 3.2);
            }
        }
        if let Some(p) = path.finish().and_then(|p| p.transform(pos)) {
            self.path(&p, color, (s * 2.).max(1.4));
        }
    }

    /// Empty-state illustration, drawn at the screen's actual pixel density.
    pub fn empty_folder(&mut self, center: f32, cy: f32) {
        let (x, y) = (center - 54., cy - 40.);
        self.dot(center, cy, 39., 0xf1f5ff);
        self.fill(rect(x + 4., y + 70., 104., 3.), 1.5, 0xe6ecfe);
        self.fill(rect(x + 18., y + 18., 32., 29.), 5., 0x708ff6);
        self.fill(rect(x + 18., y + 24., 70., 42.), 6., 0x708ff6);
        self.border(rect(x + 31., y + 8., 48., 44.), 5., 0xffffff, 0xafc1ff);
        for (dy, length) in [(17., 26.), (23., 19.), (29., 30.)] {
            self.fill(rect(x + 39., y + dy, length, 2.4), 1., 0xbdccfc);
        }
        self.border(rect(x + 15., y + 33., 73., 35.), 6., 0xcad9ff, 0x8eabff);
        self.dot(x + 77., y + 52., 15., 0xffffff);
        self.dot(x + 77., y + 52., 12.5, 0x4164df);
        self.dot(x + 77., y + 52., 9., 0xf4f7ff);
        self.line(&[(x + 85., y + 60.), (x + 95., y + 70.)], 0x4164df, 4.5);
        self.icon(Icon::Plus, x - 1., y + 18., 11., 0x93abfa);
        self.icon(Icon::Plus, x + 88., y + 5., 13., 0x93abfa);
        self.dot(x + 102., y + 31., 2., 0xa8bcff);
    }
}
