//! What the window shows, without the window. Folds the daemon's news into one picture.

use crate::link::News;
use agent_hub::model::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Output that is kept for a command on show. The rest is in the daemon's file.
const MAX_OUTPUT: usize = 256 * 1024;

#[derive(Default)]
pub struct State {
    pub threads: HashMap<String, ThreadSummary>,
    /// Why there is no connection. The threads are then as they were.
    pub offline: Option<String>,
    /// There was a connection at some time, so the list means something.
    pub loaded: bool,
    pub open: Option<Conversation>,
}

pub struct Conversation {
    pub thread: Thread,
    pub turns: Vec<Turn>,
    pub items: HashMap<String, Item>,
    /// The IDs of each turn's items, in order.
    order: HashMap<String, Vec<String>>,
    pub approvals: Vec<Approval>,
    pub more: bool,
    pub outputs: HashMap<String, Output>,
    /// Items and turns that look different since the window last asked.
    changed: HashSet<String>,
}

pub struct Output {
    seq: u64,
    pub text: String,
    pub whole: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    NeedsYou,
    Working,
    Finished,
}

pub fn group(t: &ThreadSummary) -> Group {
    match t.status {
        _ if !t.approvals.is_empty() => Group::NeedsYou,
        Some(TurnStatus::NeedsReview) => Group::NeedsYou,
        Some(status) if !status.is_over() => Group::Working,
        _ => Group::Finished,
    }
}

/// A thread, and those it delegated to.
pub struct Family<'a> {
    pub parent: &'a ThreadSummary,
    pub children: Vec<&'a ThreadSummary>,
}

impl Family<'_> {
    /// A child that needs you brings its parent along.
    fn group(&self) -> Group {
        self.children.iter().map(|c| group(c)).chain([group(self.parent)]).min().expect("has a parent")
    }

    fn updated_at(&self) -> i64 {
        self.children.iter().map(|c| c.updated_at).max().unwrap_or(0).max(self.parent.updated_at)
    }
}

/// One line of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Older,
    /// The thread that this one was copied from.
    Origin(String),
    Prompt(String),
    Item(String),
    /// A thread that got work from this one.
    Child(String),
    /// How a turn stands or ended, if that needs saying.
    End(String),
}

impl State {
    pub fn apply(&mut self, news: News) {
        match news {
            News::Threads(list) => {
                self.threads = list.threads.into_iter().map(|t| (t.thread.id.clone(), t)).collect();
                self.offline = None;
                self.loaded = true;
            }
            News::Thread(t) if t.archived => {
                self.threads.remove(&t.thread.id);
            }
            News::Thread(t) => {
                // Its model may be another one now.
                if let Some(open) = self.open.as_mut().filter(|o| o.thread.id == t.thread.id) {
                    open.thread = t.thread.clone();
                }
                self.threads.insert(t.thread.id.clone(), t);
            }
            News::Offline(why) => self.offline = Some(why),
            News::Opened(snapshot) => {
                let old = self.open.take().filter(|c| c.thread.id == snapshot.thread.id);
                self.open = Some(Conversation::new(snapshot, old));
            }
            News::Event(e) => {
                if let Some(open) = &mut self.open {
                    open.apply(e);
                }
            }
            News::Older { before, page } => {
                if let Some(open) = &mut self.open
                    && open.turns.first().is_some_and(|t| t.id == before)
                {
                    open.prepend(page);
                }
            }
            News::Output { item_id, end } => {
                if let Some(open) = &mut self.open {
                    open.changed.insert(item_id.clone());
                    open.outputs.insert(item_id, Output { seq: end.seq, text: end.text, whole: end.whole });
                }
            }
            News::NoOutput { item_id, why } => {
                if let Some(open) = &mut self.open {
                    open.changed.insert(item_id.clone());
                    let text = format!("cannot read the output: {why}");
                    open.outputs.insert(item_id, Output { seq: u64::MAX, text, whole: true });
                }
            }
            News::NoOlder
            | News::Done { .. }
            | News::Sessions { .. }
            | News::Imported { .. }
            | News::Graph { .. }
            | News::Models { .. }
            | News::Usage(_) => {}
        }
    }

    /// The threads by what they need, each group with the latest first.
    pub fn groups(&self) -> [(Group, Vec<Family<'_>>); 3] {
        let mut children: HashMap<&str, Vec<&ThreadSummary>> = HashMap::new();
        let mut roots = Vec::new();
        for t in self.threads.values() {
            match t.parent.as_deref().filter(|p| self.threads.contains_key(*p)) {
                Some(parent) => children.entry(parent).or_default().push(t),
                None => roots.push(t),
            }
        }
        let mut groups =
            [Group::NeedsYou, Group::Working, Group::Finished].map(|g| (g, Vec::<Family>::new()));
        for parent in roots {
            let mut children = children.remove(parent.thread.id.as_str()).unwrap_or_default();
            children.sort_by_key(|c| (c.created_at, &c.thread.id));
            let family = Family { parent, children };
            groups[family.group() as usize].1.push(family);
        }
        for (_, families) in &mut groups {
            families.sort_by_key(|f| (std::cmp::Reverse(f.updated_at()), &f.parent.thread.id));
        }
        groups
    }

    /// How many agents a thread started, and how many of them work: its provider's own, and threads.
    pub fn agents(&self, id: &str) -> Subagents {
        let mut all = self.threads.get(id).map(|t| t.subagents).unwrap_or_default();
        for child in self.threads.values().filter(|t| t.parent.as_deref() == Some(id)) {
            all.total += 1;
            all.working += u32::from(child.status.is_some_and(|s| !s.is_over()));
        }
        all
    }

    pub fn rows(&self) -> Vec<Row> {
        let Some(open) = &self.open else { return vec![] };
        let mut children: Vec<_> =
            self.threads.values().filter(|t| t.parent.as_deref() == Some(open.thread.id.as_str())).collect();
        children.sort_by_key(|c| (c.created_at, &c.thread.id));
        let mut rows = Vec::new();
        if open.more {
            rows.push(Row::Older);
        } else if let Some(origin) = &open.thread.forked_from {
            rows.push(Row::Origin(origin.thread_id.clone()));
        }
        for turn in &open.turns {
            rows.push(Row::Prompt(turn.id.clone()));
            let items = open.order.get(&turn.id).into_iter().flatten();
            // What came too late for its turn is a turn itself, below.
            let items =
                items.filter(|id| open.items[*id].kind != ItemKind::Prompt || open.turn(id).is_none());
            rows.extend(items.filter(|id| shows(&open.items[*id])).cloned().map(Row::Item));
            let mine = children.iter().filter(|c| c.thread.parent_turn.as_ref() == Some(&turn.id));
            rows.extend(mine.map(|c| Row::Child(c.thread.id.clone())));
            if turn.status != TurnStatus::Completed {
                rows.push(Row::End(turn.id.clone()));
            }
        }
        rows
    }

    /// What waits for an answer anywhere, those of the oldest thread first.
    pub fn all_approvals(&self) -> Vec<(&ThreadSummary, &Approval)> {
        let mut threads: Vec<_> = self.threads.values().collect();
        threads.sort_by_key(|t| (t.created_at, &t.thread.id));
        threads.into_iter().flat_map(|t| t.approvals.iter().map(move |a| (t, a))).collect()
    }

    /// Folders that were used lately, the last one first.
    pub fn folders(&self, max: usize) -> Vec<String> {
        let mut threads: Vec<_> = self.threads.values().filter(|t| t.parent.is_none()).collect();
        threads.sort_by_key(|t| (std::cmp::Reverse(t.updated_at), &t.thread.id));
        let mut folders = Vec::new();
        for folder in threads.into_iter().map(|t| origin(&t.thread)) {
            if folders.len() < max && !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        folders
    }

    /// What waits for an answer in the open thread, and in those it delegated to.
    pub fn open_approvals(&self) -> Vec<(Option<&ThreadSummary>, &Approval)> {
        let Some(open) = &self.open else { return vec![] };
        let mut children: Vec<_> =
            self.threads.values().filter(|t| t.parent.as_deref() == Some(open.thread.id.as_str())).collect();
        children.sort_by_key(|c| (c.created_at, &c.thread.id));
        let theirs = children.into_iter().flat_map(|c| c.approvals.iter().map(move |a| (Some(c), a)));
        open.approvals.iter().map(|a| (None, a)).chain(theirs).collect()
    }
}

/// The folder a thread was made for, also if it works in a worktree.
pub fn origin(t: &Thread) -> String {
    let made_for = t.worktree.as_ref().and_then(|w| {
        let inside = Path::new(&t.cwd).strip_prefix(&w.path).ok()?;
        Some(Path::new(&w.repo).parent()?.join(inside).to_string_lossy().trim_end_matches('/').to_owned())
    });
    made_for.unwrap_or_else(|| t.cwd.clone())
}

/// Some agents send empty thoughts and messages.
fn shows(item: &Item) -> bool {
    // What subagents start is on the map.
    if item.parent.is_some() {
        return false;
    }
    !matches!(item.kind, ItemKind::Message | ItemKind::Reasoning) || !item.text.trim().is_empty()
}

impl Conversation {
    fn new(s: Snapshot, old: Option<Conversation>) -> Self {
        let mut new = Self {
            thread: s.thread,
            turns: s.turns,
            items: HashMap::new(),
            order: HashMap::new(),
            approvals: s.approvals,
            more: s.more,
            outputs: HashMap::new(),
            changed: HashSet::new(),
        };
        for item in s.items {
            new.add_item(item);
        }
        // After a lost connection, keep the older turns that were already here.
        if let Some(mut old) = old
            && let Some(first) = new.turns.first()
            && let Some(at) = old.turns.iter().position(|t| t.id == first.id)
            && old.turns[..at].iter().all(|t| t.status.is_over())
        {
            old.turns.truncate(at);
            let ids: Vec<_> = old.turns.iter().filter_map(|t| old.order.remove(&t.id)).flatten().collect();
            let items = ids.iter().filter_map(|id| old.items.remove(id)).collect();
            new.prepend(Page { turns: old.turns, items, more: old.more });
        }
        let all: Vec<_> = new.items.keys().chain(new.turns.iter().map(|t| &t.id)).cloned().collect();
        new.changed.extend(all);
        new
    }

    fn prepend(&mut self, page: Page) {
        self.turns.splice(..0, page.turns);
        self.more = page.more;
        for item in page.items {
            self.add_item(item);
        }
    }

    fn add_item(&mut self, mut item: Item) {
        self.changed.insert(item.id.clone());
        match self.items.get(&item.id) {
            None => self.order.entry(item.turn_id.clone()).or_default().push(item.id.clone()),
            // Its streamed text is not in it until it is over.
            Some(old) => {
                if item.status == ItemStatus::InProgress && old.text.starts_with(&item.text) {
                    item.text = old.text.clone();
                }
            }
        }
        self.items.insert(item.id.clone(), item);
    }

    fn apply(&mut self, e: Envelope) {
        if e.thread_id != self.thread.id {
            return; // A delegated thread. The list tells about those.
        }
        match e.event {
            Event::Turn { turn } => {
                self.changed.insert(turn.id.clone());
                match self.turns.iter_mut().find(|t| t.id == turn.id) {
                    Some(old) => *old = turn,
                    None => self.turns.push(turn),
                }
            }
            Event::Item { item } => self.add_item(item),
            Event::Text { item_id, text } => {
                if let Some(item) = self.items.get_mut(&item_id) {
                    item.text += &text;
                    self.changed.insert(item_id);
                }
            }
            Event::Output { item_id, text } => {
                if let Some(output) = self.outputs.get_mut(&item_id)
                    && e.seq > output.seq
                {
                    output.text += &text;
                    if output.text.len() > MAX_OUTPUT {
                        let cut = output.text.ceil_char_boundary(output.text.len() - MAX_OUTPUT / 2);
                        output.text.drain(..cut);
                        output.whole = false;
                    }
                    self.changed.insert(item_id);
                }
            }
            Event::Approval { approval } => {
                self.approvals.retain(|a| a.id != approval.id);
                if approval.status == ApprovalStatus::Open {
                    self.approvals.push(approval);
                }
            }
            Event::Delegated { .. } | Event::Thread { .. } | Event::Lagged => {}
        }
    }

    pub fn turn(&self, id: &str) -> Option<&Turn> {
        self.turns.iter().find(|t| t.id == id)
    }

    /// A turn is at work or waits.
    pub fn busy(&self) -> bool {
        self.turns.iter().any(|t| !t.status.is_over())
    }

    pub fn take_changed(&mut self) -> HashSet<String> {
        std::mem::take(&mut self.changed)
    }
}
