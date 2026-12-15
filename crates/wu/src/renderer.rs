use crate::{
    channel::{AboutIcon, AboutView, Scope},
    worker,
};
use anyhow::{Context as _, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) fn apply(tree: &mut Vec<String>, updates: &[(usize, String)]) -> Result<()> {
    let mut candidate = tree.clone();
    for (index, text) in updates {
        candidate
            .get_mut(*index)
            .context("Missing text slot")?
            .clone_from(text);
    }
    *tree = candidate;
    Ok(())
}

const MAX_NODES: usize = 64;
type Id = usize;

#[derive(Clone, Copy)]
enum Operation<'a> {
    Create(Id),
    Append(Id, Id),
    SetText(Id, &'a str),
    Style(Id, &'a str),
    Event(Id, &'a str),
    Remove(Id),
    Root(Id),
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct Node {
    children: Vec<Id>,
    bold: bool,
    copy: bool,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct Tree {
    root: Option<Id>,
    nodes: BTreeMap<Id, Node>,
    text: Vec<String>,
}

impl Tree {
    fn node(&mut self, id: Id) -> Result<&mut Node> {
        self.nodes.get_mut(&id).context("Missing node")
    }

    fn update(&mut self, batch: &[Operation<'_>]) -> Result<()> {
        use Operation::*;
        let mut texts = BTreeMap::new();
        for &operation in batch {
            match operation {
                Create(id) => {
                    ensure!(
                        id < MAX_NODES && !self.nodes.contains_key(&id),
                        "Invalid node ID"
                    );
                    self.nodes.insert(id, Node::default());
                    if self.text.len() <= id {
                        self.text.resize(id + 1, String::new());
                    }
                }
                Append(parent, child) => {
                    ensure!(self.nodes.contains_key(&child), "Missing child");
                    ensure!(
                        !self
                            .nodes
                            .values()
                            .any(|node| node.children.contains(&child)),
                        "Duplicate parent"
                    );
                    self.node(parent)?.children.push(child);
                }
                SetText(id, text) => {
                    ensure!(self.nodes.contains_key(&id), "Missing text node");
                    ensure!(
                        text.len() <= 128 && !text.chars().any(char::is_control),
                        "Invalid text"
                    );
                    texts.insert(id, text.to_owned());
                }
                Style(id, style) => {
                    self.node(id)?.bold = match style {
                        "bold" => true,
                        "normal" => false,
                        _ => anyhow::bail!("Unsupported style"),
                    }
                }
                Event(id, "copy") => self.node(id)?.copy = true,
                Event(..) => anyhow::bail!("Unsupported event"),
                Remove(id) => {
                    ensure!(self.node(id)?.children.is_empty(), "Remove children first");
                    self.nodes.remove(&id);
                    for node in self.nodes.values_mut() {
                        node.children.retain(|child| *child != id);
                    }
                    if self.root == Some(id) {
                        self.root = None;
                    }
                    texts.insert(id, String::new());
                }
                Root(id) => {
                    ensure!(self.nodes.contains_key(&id), "Missing root");
                    self.root = Some(id);
                }
            }
        }
        let mut pending = vec![self.root.context("No root")?];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            ensure!(seen.insert(id), "Tree cycle");
            pending.extend(self.node(id)?.children.iter().copied());
        }
        ensure!(seen.len() == self.nodes.len(), "Detached nodes");
        apply(&mut self.text, &texts.into_iter().collect::<Vec<_>>())
    }
}

#[derive(Default)]
struct Queue<'a> {
    batches: Vec<(Scope, Vec<Operation<'a>>)>,
}

impl<'a> Queue<'a> {
    fn push(mut self, scope: Scope, batch: Vec<Operation<'a>>) -> Result<Self> {
        ensure!(self.batches.len() < 64, "Renderer queue overflow, use Rust");
        ensure!((1..=256).contains(&batch.len()), "Invalid batch size");
        self.batches.push((scope, batch));
        Ok(self)
    }

    fn commit(self, scope: Scope, tree: &mut Tree) -> Result<()> {
        let mut candidate = tree.clone();
        for (source, batch) in self.batches {
            ensure!(source == scope, "Stale renderer scope");
            candidate.update(&batch)?;
        }
        *tree = candidate;
        Ok(())
    }
}

fn about(view: &AboutView) -> Vec<Operation<'_>> {
    use Operation::*;
    let icon = match view.icon_id {
        AboutIcon::Wu => "wu",
    };
    let mut batch = vec![Create(0), Root(0)];
    for (index, text) in [icon, view.headline.as_str(), view.version.as_str()]
        .into_iter()
        .chain(view.commit.as_deref())
        .enumerate()
    {
        let id = index + 1;
        batch.extend([Create(id), Append(0, id), SetText(id, text)]);
    }
    batch.extend([Style(2, "bold"), Event(3, "copy")]);
    batch
}

pub(crate) fn mount_about(view: &AboutView, source: Scope, current: Scope) -> Result<AboutView> {
    let mut tree = Tree::default();
    Queue::default()
        .push(source, about(view))?
        .commit(current, &mut tree)?;
    ensure!(
        tree.node(2)?.bold && tree.node(3)?.copy,
        "Missing About style or control"
    );
    let field = |id: usize| tree.text.get(id).cloned().context("Missing About field");
    ensure!(field(1)? == "wu", "Unknown About icon");
    Ok(AboutView {
        icon_id: AboutIcon::Wu,
        headline: field(2)?,
        version: field(3)?,
        commit: tree.text.get(4).cloned(),
    })
}

pub(crate) fn probe() -> Result<()> {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let package = checkout.join("ui/gpui-native").canonicalize()?;
    let profile = checkout.join("target/gpui-native-b-probe");
    std::fs::create_dir_all(&profile)?;
    let scope = (1, 1, 1);
    let snapshot = worker::snapshot(
        &profile,
        &package,
        scope,
        true,
        true,
        AboutView {
            headline: "Wu".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            commit: None,
            icon_id: AboutIcon::Wu,
        },
    )?;
    let mut tree = Tree::default();
    Queue::default()
        .push(scope, about(&snapshot.view))?
        .commit(scope, &mut tree)?;
    ensure!(
        tree.text.get(3) == Some(&snapshot.view.version),
        "Version mismatch"
    );
    snapshot.finish()?;
    eprintln!(
        "About shadow tree validated ({} nodes). Rust retains all windows.",
        tree.nodes.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Operation::*;

    const SCOPE: Scope = (1, 2, 3);

    #[test]
    fn gpui_b_renderer() {
        let mut tree = vec![String::from("old")];
        assert!(apply(&mut tree, &[(0, "new".into()), (9, "bad".into())]).is_err());
        assert_eq!(tree, ["old"]);
    }

    #[test]
    fn gpui_b_renderer_atomic() -> Result<()> {
        let mut tree = Tree::default();
        Queue::default()
            .push(SCOPE, vec![Create(0), Root(0), Create(1), Append(0, 1)])?
            .commit(SCOPE, &mut tree)?;
        let original = tree.clone();
        for bad in [
            Append(1, 0),
            Append(0, 1),
            Create(1),
            Create(2),
            Create(MAX_NODES),
            Root(9),
            Remove(0),
            SetText(9, "bad"),
            Style(1, "unknown"),
            Event(1, "write"),
        ] {
            let queue = Queue::default()
                .push(SCOPE, vec![SetText(1, "new")])?
                .push(SCOPE, vec![bad])?;
            assert!(queue.commit(SCOPE, &mut tree).is_err());
            assert_eq!(tree, original);
        }
        let stale = Queue::default().push(SCOPE, vec![Remove(1)])?;
        assert!(stale.commit((1, 3, 3), &mut tree).is_err());
        assert_eq!(tree, original);
        Ok(())
    }

    #[test]
    fn gpui_b_renderer_about() -> Result<()> {
        let view = AboutView {
            headline: "Wu".into(),
            version: "1".into(),
            commit: Some("abc".into()),
            icon_id: AboutIcon::Wu,
        };
        let mut tree = Tree::default();
        Queue::default()
            .push(SCOPE, about(&view))?
            .commit(SCOPE, &mut tree)?;
        assert_eq!(tree.text, ["", "wu", "Wu", "1", "abc"]);
        assert!(tree.node(2)?.bold && tree.node(3)?.copy);
        Queue::default()
            .push(SCOPE, vec![Remove(4), SetText(3, "2"), SetText(3, "3")])?
            .commit(SCOPE, &mut tree)?;
        assert_eq!(tree.text, ["", "wu", "Wu", "3", ""]);
        assert_eq!(tree.node(0)?.children, [1, 2, 3]);
        Ok(())
    }

    #[test]
    fn gpui_b_renderer_bounds() -> Result<()> {
        assert!(Queue::default().push(SCOPE, vec![Create(0); 257]).is_err());
        let mut queue = Queue::default();
        for _ in 0..64 {
            queue = queue.push(SCOPE, vec![Root(0)])?;
        }
        assert!(queue.push(SCOPE, vec![Root(0)]).is_err());
        Ok(())
    }
}
