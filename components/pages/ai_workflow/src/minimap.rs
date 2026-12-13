use gpui::{Bounds, Hsla, Pixels, Point, Size, Window, point, px};

#[derive(Clone, Copy)]
pub struct Viewport {
    pub offset: Point<Pixels>,
    pub zoom: f32,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            offset: point(px(70.), px(120.)),
            zoom: 1.,
        }
    }
}
impl Viewport {
    pub fn screen_to_world(&self, point: Point<Pixels>) -> Point<Pixels> {
        (point - self.offset) / self.zoom
    }
    pub(crate) fn screen(&self, world: Point<Pixels>) -> Point<Pixels> {
        world * self.zoom + self.offset
    }

    pub(crate) fn zoom_at(&mut self, anchor: Point<Pixels>, factor: f32) {
        let world = self.screen_to_world(anchor);
        self.zoom = (self.zoom * factor).clamp(self.zoom.min(0.001), 3.);
        self.offset = anchor - world * self.zoom;
    }

    pub(crate) fn center_at(&mut self, world: Point<Pixels>, board: Size<Pixels>) {
        self.offset = board.center() - world * self.zoom;
    }

    pub(crate) fn visible(&self, board: Size<Pixels>) -> Bounds<Pixels> {
        Bounds::new(self.screen_to_world(Point::default()), board / self.zoom)
    }

    pub(crate) fn fit(board: Size<Pixels>, graph: Option<Bounds<Pixels>>) -> Self {
        let Some(graph) = graph else {
            return Self::default();
        };
        let available = board.map(|side| (side - px(36.)).max(px(1.)));
        let mut viewport = Self {
            zoom: scale(available, graph.size).min(1.35),
            ..Self::default()
        };
        viewport.center_at(graph.center(), board);
        viewport
    }
}

fn scale(area: Size<Pixels>, content: Size<Pixels>) -> f32 {
    (area.width.max(px(1.)) / content.width.max(px(1.)))
        .min(area.height.max(px(1.)) / content.height.max(px(1.)))
}

#[derive(Clone, Copy)]
pub struct Minimap {
    pub(crate) transform: Viewport,
    board: Size<Pixels>,
}

impl Minimap {
    pub fn new(
        board: Size<Pixels>,
        area: Size<Pixels>,
        graph: Option<Bounds<Pixels>>,
        viewport: Viewport,
    ) -> Self {
        let visible = viewport.visible(board);
        let extent = graph.map_or(visible, |bounds| visible.union(&bounds));
        let mut transform = Viewport {
            zoom: scale(area, extent.size) / 1.12,
            ..Viewport::default()
        };
        transform.center_at(extent.center(), area);
        Self { transform, board }
    }

    pub fn visible_rect(&self, viewport: &Viewport) -> Bounds<Pixels> {
        self.project(viewport.visible(self.board))
    }

    pub(crate) fn project(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds::new(
            self.transform.screen(bounds.origin),
            bounds.size.map(|side| side * self.transform.zoom),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MapDrag {
    pub map: Minimap,
    start: Point<Pixels>,
    world: Point<Pixels>,
    grab: Point<Pixels>,
}

impl MapDrag {
    pub fn begin(
        map: Minimap,
        start: Point<Pixels>,
        local: Point<Pixels>,
        viewport: &mut Viewport,
    ) -> Self {
        let world = map.transform.screen_to_world(local);
        if !map.visible_rect(viewport).contains(&local) {
            viewport.center_at(world, map.board);
        }
        let grab = viewport.visible(map.board).center() - world;
        Self {
            map,
            start,
            world,
            grab,
        }
    }

    pub fn pan(&self, position: Point<Pixels>, release: bool, viewport: &mut Viewport) {
        let delta = position - self.start;
        let center = if release && delta.magnitude() < 3. {
            self.world
        } else {
            self.world + self.grab + delta / self.map.transform.zoom
        };
        viewport.center_at(center, self.map.board);
    }
}

impl Minimap {
    pub(crate) fn paint(
        &self,
        bounds: Bounds<Pixels>,
        viewport: Viewport,
        markers: Vec<(Bounds<Pixels>, Hsla, bool)>,
        wires: Vec<(Point<Pixels>, Point<Pixels>, Hsla)>,
        accent: Hsla,
        window: &mut Window,
    ) {
        // Keep painter order while tessellating adjacent wires of one color together.
        for group in wires.chunk_by(|a, b| a.2 == b.2) {
            let Some(&(_, _, color)) = group.first() else {
                continue;
            };
            let mut stroke = gpui::PathBuilder::stroke(px(1.));
            for &(start, end, _) in group {
                let start = bounds.origin + self.transform.screen(start);
                let end = bounds.origin + self.transform.screen(end);
                stroke.move_to(start);
                // At overview scale, many forward curves fit in a single pixel row.
                if end.x > start.x && (start.y - end.y).abs() <= px(0.5) {
                    stroke.line_to(end);
                    continue;
                }
                let span = (end.x - start.x).abs() * 0.5;
                stroke.cubic_bezier_to(end, start + point(span, px(0.)), end - point(span, px(0.)));
            }
            if let Ok(path) = stroke.build() {
                window.paint_path(path, color.opacity(0.7));
            }
        }
        for (node, color, active) in markers {
            let mut marker = self.project(node);
            marker.origin += bounds.origin;
            marker.size = marker.size.map(|side| side.max(px(2.)));
            if active {
                window.paint_quad(gpui::fill(marker.dilate(px(3.)), color.opacity(0.4)));
                window.paint_quad(gpui::outline(
                    marker.dilate(px(2.)),
                    color,
                    Default::default(),
                ));
            }
            window.paint_quad(gpui::fill(marker, color));
        }
        let mut lens = self.visible_rect(&viewport);
        lens.origin += bounds.origin;
        window.paint_quad(gpui::quad(
            lens,
            px(2.),
            accent.opacity(0.08),
            px(1.5),
            accent,
            Default::default(),
        ));
    }
}
