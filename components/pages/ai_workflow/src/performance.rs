use super::*;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

pub fn frame_fixture(nodes: usize, edges: usize, active: usize) -> GraphV2 {
    let root = tempfile::tempdir().expect("fixture root");
    let mut state = builder_canvas::fixture(root.path()).expect("fixture");
    state.saved = state.document.clone();
    state
        .start("Frame budget", &vec!["agent".into(); nodes])
        .expect("start");
    let mut graph = state.document.take().expect("graph");
    let columns = if nodes >= 200 { 50 } else { 10 };
    for (index, node) in graph.nodes.iter_mut().enumerate() {
        node.x = (index % columns) as f32 * 300.;
        node.y = (index / columns) as f32 * 180.;
    }
    let extra = edges.saturating_sub(graph.edges.len());
    let shortcuts: Vec<_> = graph
        .nodes
        .iter()
        .skip(1)
        .step_by(2)
        .zip(graph.nodes.iter().skip(3).step_by(2))
        .chain(graph.nodes.iter().zip(graph.nodes.iter().skip(4)))
        .take(extra)
        .map(|(source, target)| Edge {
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
        })
        .collect();
    graph.edges.extend(shortcuts);
    assert!(active * 2 <= graph.nodes.len());
    graph
}

pub(crate) fn frame_activity(graph: &GraphV2, active: usize) -> Activity {
    let mut activity = Activity::default();
    activity.start(graph);
    for [source, target] in graph.nodes.as_chunks::<2>().0.iter().take(active) {
        let attempt = Uuid::new_v4();
        activity.dispatch(attempt, source.id.clone());
        activity.apply_event_batch(&[RunEvent::Succeeded {
            attempt,
            condition: None,
            outputs: vec![],
            error: false,
        }]);
        activity.dispatch(Uuid::new_v4(), target.id.clone());
    }
    activity
}

pub struct FrameReport {
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub max_ms: f32,
    pub idle_redraws: u32,
    pub peak_rss: u64,
}

fn peak_rss() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmHWM:"))
                .and_then(|value| value.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        })
        .map_or(0, |kilobytes| kilobytes * 1024)
}

fn percentile(sorted: &[f32], percent: usize) -> f32 {
    sorted
        .get((sorted.len() * percent).div_ceil(100).saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

/// Frame cost without a GPU: layout, prepaint and paint of the element tree,
/// each timed from the viewport change to the end of the draw it triggers.
fn measure_frames(
    cx: &mut gpui::TestAppContext,
    nodes: usize,
    edges: usize,
    active: usize,
    comfortable: bool,
    reduced: bool,
) -> (GraphV2, FrameReport) {
    use futures::{FutureExt, StreamExt};
    let (_root, panel, view, cx) = builder_canvas::native_fixture(cx);
    cx.update(|_, cx| {
        cx.set_reduce_motion(reduced);
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.theme.ui_density = Some(if comfortable {
                    settings::UiDensity::Comfortable
                } else {
                    settings::UiDensity::Compact
                });
            })
        });
    });
    let graph = frame_fixture(nodes, edges, active);
    panel.update(cx, |panel, cx| {
        panel.builder.document = Some(graph.clone());
        panel.builder.saved = panel.builder.document.clone();
        cx.notify();
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.builder.as_mut().expect("builder").activity = frame_activity(&graph, active);
        cx.notify();
    });
    cx.run_until_parked();
    let mut samples = Vec::new();
    for frame in 0..180 {
        let seconds = frame as f32 / 60.;
        let started = Instant::now();
        view.update(cx, |view, cx| {
            let canvas = view.builder.as_mut().expect("board");
            canvas.viewport.zoom = 0.88 + 0.23 * (seconds * 1.5).sin();
            canvas.viewport.center_at(
                point(
                    px(1300. + 700. * seconds.sin()),
                    px(350. + 160. * (seconds * 0.7).cos()),
                ),
                canvas.board_bounds.size,
            );
            cx.notify();
        });
        cx.run_until_parked();
        samples.push(started.elapsed().as_secs_f32() * 1000.);
    }
    let mut notifications = cx.notifications(&view);
    cx.run_until_parked();
    while notifications.next().now_or_never().flatten().is_some() {}
    // Callbacks queued by the last pan frame drain here; anything left after is a real idle redraw.
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| window.simulate_next_frame(cx));
    }
    while notifications.next().now_or_never().flatten().is_some() {}
    let mut idle_redraws = 0;
    for tick in 0..60 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        let callbacks = cx.update(|window, cx| window.simulate_next_frame(cx)) as u32;
        let mut notified = 0;
        while notifications.next().now_or_never().flatten().is_some() {
            notified += 1;
        }
        if callbacks + notified > 0 {
            println!("idle tick {tick}: frame callbacks={callbacks} notifications={notified}");
        }
        idle_redraws += callbacks + notified;
    }
    samples.sort_by(f32::total_cmp);
    let report = FrameReport {
        p50_ms: percentile(&samples, 50),
        p95_ms: percentile(&samples, 95),
        max_ms: percentile(&samples, 100),
        idle_redraws,
        peak_rss: peak_rss(),
    };
    (graph, report)
}

async fn budget_fixture(cx: &mut gpui::TestAppContext) -> (GraphV2, u32) {
    let (graph, report) = measure_frames(cx, 500, 750, 20, false, true);
    println!(
        "frames p50={:.2}ms p95={:.2}ms max={:.2}ms idle_redraws={} peak_rss={}MiB",
        report.p50_ms,
        report.p95_ms,
        report.max_ms,
        report.idle_redraws,
        report.peak_rss >> 20
    );
    // Debug builds are several times slower than the shipping renderer.
    #[cfg(not(debug_assertions))]
    assert!(report.p95_ms <= 16.7, "p95 {:.2} ms", report.p95_ms);
    (graph, report.idle_redraws)
}

#[gpui::test]
async fn workflow_frame_budget_holds_for_large_graphs(cx: &mut gpui::TestAppContext) {
    let (graph, idle) = budget_fixture(cx).await;
    assert_eq!(graph.nodes.len(), 500);
    assert_eq!(graph.edges.len(), 750);
    assert_eq!(idle, 0);
}

#[gpui::test]
#[ignore = "prints the frame matrix; run with --ignored --nocapture"]
fn workflow_frame_matrix(cx: &mut gpui::TestAppContext) {
    let (_, animated) = measure_frames(cx, 500, 750, 20, false, false);
    println!(
        "matrix nodes=500 edges=750 comfortable=false reduced=false running=20 p50={:.2}ms p95={:.2}ms max={:.2}ms (animating by design)",
        animated.p50_ms, animated.p95_ms, animated.max_ms
    );
    for (nodes, edges) in [(500, 750), (60, 90)] {
        for comfortable in [false, true] {
            let (_, report) = measure_frames(cx, nodes, edges, 20, comfortable, true);
            println!(
                "matrix nodes={nodes} edges={edges} comfortable={comfortable} reduced=true p50={:.2}ms p95={:.2}ms max={:.2}ms idle_redraws={} peak_rss={}MiB",
                report.p50_ms,
                report.p95_ms,
                report.max_ms,
                report.idle_redraws,
                report.peak_rss >> 20
            );
        }
    }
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
        let fixture = frame_fixture(500, 750, 20);
        let activity = frame_activity(&fixture, 20);
        panel.builder.document = Some(fixture);
        panel.builder.saved = panel.builder.document.clone();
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
    let fixture = frame_fixture(count, count * 3 / 2, 20);
    let activity = frame_activity(&fixture, 20);
    state.document = Some(fixture);
    state.saved = state.document.clone();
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

#[gpui::test]
fn offscreen_nodes_build_no_cards(cx: &mut gpui::TestAppContext) {
    let (_root, panel, view, cx) = builder_canvas::native_fixture(cx);
    let graph = frame_fixture(500, 750, 20);
    panel.update(cx, |panel, cx| {
        panel.builder.document = Some(graph.clone());
        panel.builder.saved = panel.builder.document.clone();
        cx.notify();
    });
    cx.run_until_parked();
    for center in [point(px(300.), px(200.)), point(px(14000.), px(1500.))] {
        let expected = view.update(cx, |view, cx| {
            let canvas = view.builder.as_mut().expect("board");
            canvas.viewport.zoom = 1.;
            canvas.viewport.center_at(center, canvas.board_bounds.size);
            canvas.cards_built.set(0);
            cx.notify();
            let visible = canvas
                .viewport
                .visible(canvas.board_bounds.size)
                .dilate(px(14.));
            graph
                .nodes
                .iter()
                .filter(|node| visible.intersects(&node_bounds(node)))
                .count()
        });
        cx.run_until_parked();
        let built = view.read_with(cx, |view, _| {
            view.builder.as_ref().expect("board").cards_built.get()
        });
        assert!(expected > 0 && expected < 60, "{expected} visible");
        assert_eq!(built, expected, "cards are built for visible nodes only");
    }
}

#[gpui::test]
fn idle_graph_requests_no_frames_with_or_without_reduced_motion(cx: &mut gpui::TestAppContext) {
    for (reduced, running) in [(true, 20), (true, 0), (false, 0)] {
        let (_, report) = measure_frames(cx, 60, 90, running, false, reduced);
        assert_eq!(
            report.idle_redraws, 0,
            "reduced={reduced} running={running}"
        );
    }
}

#[test]
fn event_batches_report_one_change() {
    let graph = frame_fixture(60, 90, 0);
    let mut activity = frame_activity(&graph, 0);
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    activity.dispatch(first, graph.nodes[0].id.clone());
    activity.dispatch(second, graph.nodes[1].id.clone());
    let batch = [
        RunEvent::Succeeded {
            attempt: first,
            condition: None,
            outputs: vec![],
            error: false,
        },
        RunEvent::Failed(second),
    ];
    assert!(activity.apply_event_batch(&batch));
    assert!(!activity.apply_event_batch(&batch), "replaying changes nothing");
}

#[gpui::test]
fn n8n_cards_label_branches_errors_pins_and_unresolved_nodes(cx: &mut gpui::TestAppContext) {
    use workflow_core::{Port, PortDirection, PortType};
    let (_root, panel, _view, cx) = builder_canvas::native_fixture(cx);
    let mut graph = frame_fixture(2, 1, 0);
    graph.edges.clear();
    graph.source = Some(serde_json::json!({"pinData": {"Fetch": [{"json": {}}]}}));
    let node = &mut graph.nodes[0];
    node.label = "Fetch".into();
    node.ports = [
        ("in", PortDirection::Input),
        ("out", PortDirection::Output),
        ("out1", PortDirection::Output),
        ("error", PortDirection::Output),
    ]
    .into_iter()
    .map(|(name, direction)| Port {
        name: name.into(),
        direction,
        kind: PortType::Flow,
        required: false,
    })
    .collect();
    panel.update(cx, |panel, cx| {
        panel.builder.document = Some(graph.clone());
        panel.builder.saved = panel.builder.document.clone();
        cx.notify();
    });
    cx.run_until_parked();
    for selector in [
        "label-agent-out",
        "label-agent-out1",
        "label-agent-error",
        "pinned-Fetch",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(cx.debug_bounds("label-agent-in").is_none());
}
