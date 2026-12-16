use super::*;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

fn workload(state: &mut BuilderState, count: usize) -> Result<Activity> {
    state.saved = state.document.clone();
    state.start("Frame budget", &vec!["agent".into(); count])?;
    let graph = state.document.as_mut().context("graph")?;
    let columns = if count == 500 { 50 } else { 10 };
    for (index, node) in graph.nodes.iter_mut().enumerate() {
        node.x = (index % columns) as f32 * 300.;
        node.y = (index / columns) as f32 * 180.;
    }
    let mut activity = Activity::default();
    activity.start(graph);
    for [source, target] in graph.nodes.as_chunks::<2>().0.iter().take(20) {
        let attempt = Uuid::new_v4();
        activity.dispatch(attempt, source.id.clone());
        activity.apply(&[RunEvent::Succeeded {
            attempt,
            condition: None,
            outputs: vec![],
            error: false,
        }]);
        activity.dispatch(Uuid::new_v4(), target.id.clone());
    }
    for (source, target) in graph
        .nodes
        .iter()
        .skip(1)
        .step_by(2)
        .zip(graph.nodes.iter().skip(3).step_by(2))
        .chain(graph.nodes.iter().zip(graph.nodes.iter().skip(4)))
        .take(count / 2 + 1)
    {
        graph.edges.push(Edge {
            id: Uuid::new_v4().to_string(),
            from: Endpoint {
                node: source.id.clone(),
                port: "out".into(),
            },
            to: Endpoint {
                node: target.id.clone(),
                port: "in".into(),
            },
            branch: EdgeBranch::Always,
            kind: EdgeKind::Flow,
        });
    }
    Ok(activity)
}

#[test]
fn workflow_frame_budget_zoom_below_eight_percent() {
    let board = size(px(800.), px(600.));
    let mut viewport = Viewport::fit(
        board,
        Some(Bounds::new(Point::default(), size(px(15000.), px(1800.)))),
    );
    let before = viewport.zoom;
    let anchor = point(px(123.), px(456.));
    let world = viewport.screen_to_world(anchor);
    viewport.zoom_at(anchor, 0.9);
    assert!(viewport.zoom < before);
    viewport.zoom_at(anchor, 1.2);
    assert!((viewport.zoom - before * 1.08).abs() < 0.0001);
    assert!((viewport.screen(world) - anchor).magnitude() < 0.01);
}

#[gpui::test]
fn workflow_frame_budget(cx: &mut gpui::TestAppContext) {
    use futures::{FutureExt, StreamExt};
    let (_root, panel, view, cx) = builder_canvas::native_fixture(cx);
    cx.run_until_parked();
    let activity = panel.update(cx, |panel, cx| {
        let activity = workload(&mut panel.builder, 500).expect("fixture");
        let graph = panel.builder.document.as_mut().expect("graph");
        assert_eq!(
            (
                graph.nodes.len(),
                graph.edges.len(),
                graph
                    .edges
                    .iter()
                    .filter(|edge| activity.active(edge))
                    .count()
            ),
            (500, 750, 20)
        );
        graph.nodes.last_mut().expect("last").node_type = "far".into();
        cx.notify();
        activity
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("node-agent").is_some());
    assert!(cx.debug_bounds("node-far").is_none());
    view.update(cx, |view, cx| {
        view.builder.as_mut().expect("builder").activity = activity;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.update(|window, cx| window.simulate_next_frame(cx)) > 0);
    cx.run_until_parked();
    let mut notifications = cx.notifications(&view);
    view.update(cx, |view, cx| {
        view.apply_events(&[RunEvent::Pause, RunEvent::Resume, RunEvent::Cancel], cx)
    });
    cx.run_until_parked();
    assert_eq!(notifications.next().now_or_never(), Some(Some(())));
    view.update(cx, |view, cx| view.apply_events(&[RunEvent::Cancel], cx));
    cx.run_until_parked();
    assert_eq!(notifications.next().now_or_never(), None);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    view.update(cx, |view, cx| {
        let canvas = view.builder.as_mut().expect("board");
        canvas
            .viewport
            .center_at(point(px(14700.), px(1620.)), canvas.board_bounds.size);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("node-far").is_some());
}

struct Replay {
    _root: tempfile::TempDir,
    _panel: Entity<WorkflowPanel>,
    view: Entity<WorkflowView>,
    started: Option<Instant>,
    input: Option<Instant>,
    paints: Rc<RefCell<Vec<(Instant, Duration)>>>,
    inactive: usize,
}

impl Render for Replay {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let paints = self.paints.clone();
        let input = self.input.take();
        div().size_full().child(self.view.clone()).child(
            gpui::canvas(
                |_, _, _| (),
                move |_, _, _, _| {
                    if let Some(input) = input {
                        let now = Instant::now();
                        paints.borrow_mut().push((now, now - input));
                    }
                },
            )
            .absolute()
            .size_full(),
        )
    }
}

impl Replay {
    fn step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let seconds = (now - *self.started.get_or_insert(now)).as_secs_f32();
        if seconds >= 30. {
            let paints = self.paints.borrow();
            let intervals = paints
                .windows(2)
                .map(|pair| pair[1].0 - pair[0].0)
                .collect();
            let latency = paints.iter().map(|(_, latency)| *latency).collect();
            println!(
                "paints={} inactive={} elapsed={seconds:.3}s p95_interval={:?} p95_input_to_paint={:?}",
                paints.len(),
                self.inactive,
                p95(intervals),
                p95(latency)
            );
            cx.quit();
            return;
        }
        if !window.is_window_active() {
            self.inactive += 1;
        }
        let zoom = 0.88 + 0.23 * (seconds * 1.5).sin();
        let (position, current) = self.view.update(cx, |view, cx| {
            let canvas = view.builder.as_mut().expect("board");
            let board = canvas.board_bounds;
            canvas.viewport.center_at(
                point(
                    px(1300. + 700. * seconds.sin()),
                    px(350. + 160. * (seconds * 0.7).cos()),
                ),
                board.size,
            );
            cx.notify();
            (board.center(), canvas.viewport.zoom)
        });
        self.input = Some(Instant::now());
        window.dispatch_event(
            gpui::PlatformInput::ScrollWheel(gpui::ScrollWheelEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px((zoom / current).ln() * 500.))),
                modifiers: Default::default(),
                touch_phase: Default::default(),
            }),
            cx,
        );
        let actual = self
            .view
            .read(cx)
            .builder
            .as_ref()
            .expect("board")
            .viewport
            .zoom;
        assert!(
            (actual - zoom).abs() < 0.001,
            "zoom event missed: {actual} vs {zoom}"
        );
        cx.notify();
        cx.on_next_frame(window, Replay::step);
    }
}

fn p95(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values
        .get((values.len() * 95).div_ceil(100).saturating_sub(1))
        .copied()
        .expect("paint samples")
}

#[allow(dead_code)]
pub(crate) fn run() -> Result<()> {
    let count = if std::env::args().any(|arg| arg == "60") {
        60
    } else {
        500
    };
    let comfortable = std::env::args().any(|arg| arg == "comfortable");
    let reduced = std::env::args().any(|arg| arg == "reduced");
    let root = tempfile::tempdir()?;
    let path = root.path().to_owned();
    let mut state = builder_canvas::fixture(&path)?;
    let activity = workload(&mut state, count)?;
    gpui_platform::application().run(move |cx| {
        let mut settings = settings::SettingsStore::test(cx);
        settings.update_user_settings(cx, |content| {
            content.theme.ui_density = Some(if comfortable {
                settings::UiDensity::Comfortable
            } else {
                settings::UiDensity::Compact
            });
            content.theme.ui_font_size = Some(settings::FontSize(18.));
        });
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        cx.set_reduce_motion(reduced);
        let panel = cx.new(|cx| {
            WorkflowPanel::with_root(
                WeakEntity::new_invalid(),
                path.clone(),
                Some(path.clone()),
                path,
                cx,
            )
        });
        panel.update(cx, |panel, _| panel.builder = state);
        let bounds = Bounds::new(point(px(32.), px(64.)), size(px(840.), px(570.)));
        let options = gpui::WindowOptions {
            // A non-focusing window must still request frames at the display rate.
            kind: gpui::WindowKind::PopUp,
            focus: false,
            inactive_frame_interval: None,
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.open_window(options, move |window, cx| {
            window.set_window_title("Wu Workflow Builder • Frame benchmark");
            theme_settings::setup_ui_font(window, cx);
            let view = cx.new(|cx| WorkflowView::new_builder(&panel, window, cx));
            println!(
                "idle nodes={count} comfortable={comfortable} reduced={reduced} rem={:?} scale={}",
                window.rem_size(),
                window.scale_factor()
            );
            cx.new(|cx| {
                let idle = cx.background_executor().timer(Duration::from_secs(8));
                cx.spawn_in(window, async move |this, cx| {
                    idle.await;
                    this.update_in(cx, |this: &mut Replay, window, cx| {
                        println!("replay");
                        this.view.update(cx, |view, _| {
                            view.builder.as_mut().expect("board").activity = activity
                        });
                        cx.on_next_frame(window, Replay::step);
                    })
                })
                .detach_and_log_err(cx);
                Replay {
                    _root: root,
                    _panel: panel,
                    view,
                    started: None,
                    input: None,
                    paints: Default::default(),
                    inactive: 0,
                }
            })
        })
        .expect("open benchmark");
    });
    Ok(())
}
