//! The few icons in use, from Lucide. Its licence is in `lucide-LICENSE`.

use std::sync::LazyLock;

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};
use kurbo::{BezPath, PathEl};

/// The size of the square that Lucide draws in, and of its lines on that scale.
const GRID: f32 = 24.0;
const LINE: f32 = 1.75;

pub struct Icon(LazyLock<Vec<Vec<Pos2>>>);

/// Lines as SVG paths.
macro_rules! icon {
    ($name:ident, $path:expr) => {
        pub static $name: Icon = Icon(LazyLock::new(|| lines($path)));
    };
}

icon!(
    APP_WINDOW,
    "M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM10 4v4M2 8h20M6 4v4"
);
icon!(
    EYE,
    "M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 \
     1-19.876 0M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0Z"
);
icon!(
    EYE_OFF,
    "M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 \
     2.49M14.084 14.158a3 3 0 0 1-4.242-4.242M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 \
     0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143M2 2l20 20"
);
icon!(X, "M18 6 6 18M6 6l12 12");
icon!(CHEVRON_DOWN, "M6 9l6 6 6-6");
icon!(CHECK, "M20 6 9 17l-5-5");
icon!(ARROW_UP_RIGHT, "M7 7h10v10M7 17 17 7");

impl Icon {
    /// Draws the icon in a square around `center`.
    pub fn paint(&self, painter: &Painter, center: Pos2, size: f32, color: Color32) {
        let scale = size / GRID;
        let area = Rect::from_center_size(center, vec2(size, size));
        let stroke = Stroke::new(LINE * scale, color);
        for line in self.0.iter() {
            let points: Vec<Pos2> = line
                .iter()
                .map(|p| area.min + p.to_vec2() * scale)
                .collect();
            let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
                continue;
            };
            if first == last {
                painter.add(Shape::closed_line(points[1..].to_vec(), stroke));
            } else {
                painter.add(Shape::line(points, stroke));
                // Lucide's lines end round.
                for end in [first, last] {
                    painter.circle_filled(end, stroke.width / 2.0, color);
                }
            }
        }
    }
}

/// Turns a path into straight lines short enough to look round.
fn lines(path: &str) -> Vec<Vec<Pos2>> {
    let path = BezPath::from_svg(path).unwrap_or_default();
    let mut lines: Vec<Vec<Pos2>> = Vec::new();
    kurbo::flatten(&path, 0.02, |part| match part {
        PathEl::MoveTo(p) => lines.push(vec![pos2(p.x as f32, p.y as f32)]),
        PathEl::LineTo(p) => {
            if let Some(line) = lines.last_mut() {
                line.push(pos2(p.x as f32, p.y as f32));
            }
        }
        PathEl::ClosePath => {
            if let Some(line) = lines.last_mut() {
                line.push(line[0]);
            }
        }
        PathEl::QuadTo(..) | PathEl::CurveTo(..) => {}
    });
    lines
}
