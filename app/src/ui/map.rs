//! Which agent started which, as a drawing that keeps up with the work.

use super::*;
use gpui_kit::{Bounds, PathBuilder, Pixels, canvas, point};
use std::time::Duration;

const WIDTH: f32 = 232.;
const HEIGHT: f32 = 60.;
const ACROSS: f32 = WIDTH + 64.;
const DOWN: f32 = HEIGHT + 14.;
const EDGE: f32 = 28.;

pub struct Map {
    graph: Option<Result<Graph, String>>,
    /// The daemon was asked, and has not answered yet.
    waiting: bool,
    /// Something changed after the daemon was asked.
    old: bool,
    /// Moves the times on.
    _clock: Task<()>,
}

/// Each node's column, and its row, which may lie between two others. Parents stand in the middle
/// of what they started.
pub fn places(nodes: &[Node]) -> Vec<(usize, f32)> {
    let index: HashMap<&str, usize> =
        nodes.iter().enumerate().map(|(n, node)| (node.id.as_str(), n)).collect();
    let parents: Vec<Option<usize>> = nodes
        .iter()
        .enumerate()
        // A parent always comes first, so this cannot go round in circles.
        .map(|(n, node)| index.get(node.parent.as_deref()?).copied().filter(|p| *p < n))
        .collect();
    let mut children = vec![Vec::new(); nodes.len()];
    let mut places = vec![(0, 0.); nodes.len()];
    for (n, parent) in parents.iter().enumerate() {
        if let Some(p) = *parent {
            children[p].push(n);
            places[n].0 = places[p].0 + 1;
        }
    }
    // Those that started nothing take the rows, from the top down.
    let mut open: Vec<usize> = (0..nodes.len()).rev().filter(|n| parents[*n].is_none()).collect();
    let mut row = 0.;
    while let Some(n) = open.pop() {
        if children[n].is_empty() {
            places[n].1 = row;
            row += 1.;
        }
        open.extend(children[n].iter().rev());
    }
    for n in (0..nodes.len()).rev() {
        if let (Some(first), Some(last)) = (children[n].first(), children[n].last()) {
            places[n].1 = (places[*first].1 + places[*last].1) / 2.;
        }
    }
    places
}

fn took(seconds: i64) -> String {
    match seconds.max(0) {
        s @ ..60 => format!("{s} s"),
        s @ ..3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

fn status(n: &Node) -> &'static str {
    match n.status {
        NodeStatus::Waiting => "waiting",
        NodeStatus::Working => "working",
        NodeStatus::NeedsYou => "needs approval",
        NodeStatus::Started => "started",
        NodeStatus::Done => "done",
        NodeStatus::Failed => "failed",
        NodeStatus::Stopped => "stopped",
        NodeStatus::Unclear => "needs a look",
    }
}

impl Desk {
    pub fn map(&self) -> Option<&Graph> {
        self.map.as_ref()?.graph.as_ref()?.as_ref().ok()
    }

    pub(super) fn toggle_map(&mut self, cx: &mut Context<Self>) {
        self.map = match self.map {
            Some(_) => None,
            None => Some(Map {
                graph: None,
                waiting: false,
                old: false,
                _clock: cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        let tick = |this: &mut Self, cx: &mut Context<Self>| {
                            if this.map().is_some_and(|g| g.nodes.iter().any(|n| n.ended_at.is_none())) {
                                cx.notify();
                            }
                        };
                        if this.update(cx, tick).is_err() {
                            return;
                        }
                    }
                }),
            }),
        };
        self.update_map();
        cx.notify();
    }

    /// Asks for the map again. While one is on its way, only once more after it.
    pub(super) fn update_map(&mut self) {
        let (Some(map), Some(id)) = (&mut self.map, &self.selected) else { return };
        map.old = map.waiting;
        if !map.waiting {
            map.waiting = true;
            let _ = self.asks.send(Ask::Graph(id.clone()));
        }
    }

    pub(super) fn mapped(&mut self, id: &str, result: Result<Graph, String>, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(id) {
            return;
        }
        let Some(map) = &mut self.map else { return };
        map.waiting = false;
        // An error must not take away what there is.
        if result.is_ok() || !matches!(map.graph, Some(Ok(_))) {
            map.graph = Some(result);
        }
        if map.old {
            self.update_map();
        }
        cx.notify();
    }

    fn node(
        &self,
        n: &Node,
        (column, row): (usize, f32),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = colors(cx);
        let color = match n.status {
            NodeStatus::NeedsYou | NodeStatus::Unclear => c.ask,
            NodeStatus::Working => c.work,
            NodeStatus::Failed => c.bad,
            _ => cx.theme().muted_foreground,
        };
        let live = matches!(n.status, NodeStatus::Working | NodeStatus::NeedsYou);
        let time = match (n.started_at, n.ended_at) {
            (Some(start), Some(end)) if end > start => Some(took(end - start)),
            (Some(start), None) if live => Some(took(now() - start)),
            _ => None,
        };
        let who = match n.kind {
            NodeKind::Thread => agent(n.provider),
            NodeKind::Turn => "Prompt",
            NodeKind::Agent => "Subagent",
        };
        let here = n.kind == NodeKind::Thread && self.selected.as_ref() == Some(&n.thread);
        let thread = n.thread.clone();
        let title = if n.title.is_empty() { "New thread".to_owned() } else { plain(&n.title) };
        v_flex()
            .id(SharedString::from(format!("node-{}", n.id)))
            .test_support()
            .absolute()
            .left(px(EDGE + column as f32 * ACROSS))
            .top(px(EDGE + row * DOWN))
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .px_3()
            .justify_center()
            .rounded(px(if n.kind == NodeKind::Turn { 18. } else { 9. }))
            .border_1()
            .border_color(if live { color } else { cx.theme().border })
            .when(here, |d| d.border_2())
            .bg(if n.kind == NodeKind::Thread { cx.theme().background } else { cx.theme().muted })
            .cursor_pointer()
            .hover(|d| d.bg(cx.theme().accent))
            .child(div().truncate().when(n.kind == NodeKind::Thread, |d| d.font_semibold()).child(title))
            .child(
                h_flex()
                    .gap_1()
                    .text_size(px(12.))
                    .child(div().text_color(cx.theme().muted_foreground).child(format!("{who}  ·")))
                    .child(div().text_color(color).child(status(n)))
                    .children(time.map(|t| {
                        div().text_color(cx.theme().muted_foreground).truncate().child(format!("·  {t}"))
                    })),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.map = None;
                this.select(thread.clone(), window, cx);
            }))
    }

    pub(super) fn draw_map(&self, map: &Map, cx: &mut Context<Self>) -> AnyElement {
        let graph = match &map.graph {
            None => return div().flex_1().p(px(EDGE)).child(quiet("Loading", cx)).into_any_element(),
            Some(Err(why)) => return div().flex_1().p(px(EDGE)).child(plain(why)).into_any_element(),
            Some(Ok(graph)) => graph,
        };
        let places = places(&graph.nodes);
        let columns = places.iter().map(|p| p.0).max().unwrap_or(0) as f32;
        let rows = places.iter().map(|p| p.1).fold(0., f32::max);
        let index: HashMap<&str, usize> =
            graph.nodes.iter().enumerate().map(|(n, node)| (node.id.as_str(), n)).collect();
        let c = colors(cx);
        let line = |(n, node): (usize, &Node)| {
            let from = places[*index.get(node.parent.as_deref()?)?];
            let live = matches!(node.status, NodeStatus::Working | NodeStatus::NeedsYou);
            Some((from, places[n], if live { c.work } else { cx.theme().muted_foreground.opacity(0.5) }))
        };
        let lines: Vec<_> = graph.nodes.iter().enumerate().filter_map(line).collect();
        let draw = move |area: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
            for ((column, row), (_, to_row), color) in &lines {
                let y = |row: f32| area.origin.y + px(EDGE + row * DOWN + HEIGHT / 2.);
                let start = point(area.origin.x + px(EDGE + *column as f32 * ACROSS + WIDTH), y(*row));
                let end = point(start.x + px(ACROSS - WIDTH), y(*to_row));
                let middle = start.x + px((ACROSS - WIDTH) / 2.);
                let mut path = PathBuilder::stroke(px(1.5));
                path.move_to(start);
                path.cubic_bezier_to(end, point(middle, start.y), point(middle, end.y));
                if let Ok(path) = path.build() {
                    window.paint_path(path, *color);
                }
            }
        };
        let nodes: Vec<_> =
            graph.nodes.iter().zip(&places).map(|(n, place)| self.node(n, *place, cx)).collect();
        div()
            .id("map")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_scroll()
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(2. * EDGE + columns * ACROSS + WIDTH))
                    .h(px(2. * EDGE + rows * DOWN + HEIGHT))
                    .child(canvas(|_, _, _| (), draw).absolute().size_full())
                    .children(nodes),
            )
            .into_any_element()
    }
}
