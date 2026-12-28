//! Topic store: the live topic tree, per-topic history and the message list.
//!
//! The UI owns one `TopicStore` and calls it on the UI thread, so every method must be fast.
//! See the TopicStore section of the plan and ADR 0003.
//!
//! # Data
//!
//! - **Tree:** an arena of nodes. Each node has the full topic (`Arc<str>`), counts, the latest
//!   message and a history ring.
//! - **Message list:** one bounded list of rows, oldest first inside the store. Rows are received
//!   messages, sent messages and "Reconnected" markers. Each row has a [`RowId`]. Ids rise by one
//!   for every row, are never reused (not even after `clear`) and rows leave only at the old end.
//!   Row `id` is therefore at index `id - oldest_id`.
//!
//! # Memory
//!
//! One budget covers all of it. Every holder (latest value, history entry, list row, snapshot)
//! records its own charge when it is added and gives back exactly that charge when it is removed.
//! The store never looks at reference counts. `Bytes` buffers are shared between holders, so the
//! budget is an upper bound of the real memory.
//!
//! The budget is a soft target. An insert never evicts: it only checks the hard ceiling
//! ([`TopicStore::hard_limit`], the budget plus a quarter) and drops the message above it.
//! [`TopicStore::work`] evicts in batches: when the used bytes are above the budget, it evicts
//! down to 90 % of the budget. The eviction order is: oldest history entries, oldest list rows,
//! oldest latest payloads. The Messages view has priority over history, because history grows
//! with the topic count.
//!
//! Node metadata has its own caps (`topic_cap`, `node_budget`). When a cap is 95 % full, `work`
//! removes idle leaf topics (least recently updated first) down to 90 %. A removed node frees
//! its slot. A [`NodeId`] has a generation, so an old id is never wrong: it gives `None`.
//!
//! # Views and work
//!
//! - The list view and the tree view have filters. The list filter is kept up to date on each
//!   insert. A filter change starts a rebuild. The rebuild runs in slices in [`TopicStore::work`].
//!   While it runs, the list shows the newest matches first (the rebuild scans from new to old).
//! - [`TopicStore::set_paused`] freezes both views. Ingest continues inside the budget. The
//!   snapshot of the tree is built in slices by `work`.

use std::cmp::Ordering;
use std::collections::btree_map::Values;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Bound;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::model::{Incoming, MsgProps, Qos};
use crate::net::Protocol;
use crate::topic;

/// Items one step of node eviction handles. A node can hold a whole history ring, so this is
/// smaller than `WORK_CHUNK`.
const NODE_CHUNK: usize = 16;

/// Most topic levels. A deeper topic is dropped (counted as a topic drop).
pub const MAX_TOPIC_LEVELS: usize = 64;

/// The text filter looks at this many bytes of the payload.
pub const TEXT_FILTER_PAYLOAD_BYTES: usize = 1024;

/// Most rows in the frozen tree view (paused). Rows after this are not shown while paused.
pub const SNAPSHOT_MAX_ROWS: usize = 10_000;

/// Characters of the value preview in the frozen tree view.
const SNAPSHOT_PREVIEW_BYTES: usize = 64;

/// While paused, the list may grow to this many times `list_len`, so the frozen rows stay.
const PAUSED_LIST_FACTOR: usize = 10;

/// Items one step of `work` handles before it looks at the clock. `work` always does one step.
/// Eviction in a full store touches cold memory: a step of 256 items took up to 2.2 ms in a
/// load run (Xvfb, 50k msg/s), and that broke the 4 ms frame budget. 32 items take about 0.3 ms.
const WORK_CHUNK: usize = 32;

/// Units one snapshot step handles. A unit walks the tree and copies a row. A round of 256
/// units took up to 0.73 ms with a warm cache.
const SNAP_CHUNK: usize = 16;

/// Most rows an insert removes because the list is above its cap (after a pause).
const MAX_TRIM_PER_INSERT: usize = 8;

/// Longest text of `SendStatus::Rejected` that the store keeps. A sent row reserves this.
const STATUS_MAX: usize = 256;

/// Identity of a node: a slot in the arena and the generation of the slot. The store reuses the
/// slot of a removed node, but with a new generation. So an old `NodeId` never points to another
/// topic: [`TopicStore::get`] and the other lookups give `None` (or an empty result) for it, after
/// the node was removed (memory pressure, see [`TopicStore::work`]) or after `clear`.
/// [`TopicStore::node`] panics for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    idx: u32,
    generation: u32,
}

impl NodeId {
    fn ix(self) -> usize {
        self.idx as usize
    }

    /// An id that no store has issued yet, for tests of stale ids.
    #[cfg(test)]
    fn raw(idx: u32) -> Self {
        Self { idx, generation: 0 }
    }
}

/// The order of the sibling topics in the Tree. It applies at every level.
///
/// The keys of these orders never change after a node exists, so a new node has a fixed place.
/// To add an order, add one arm to `sibling_cmp`, one to `children_in` and one to `next_child`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeSort {
    /// The newest topic first (the order in which the topics were made, reversed).
    #[default]
    NewAtTop,
    /// The oldest topic first.
    NewAtBottom,
    /// Name, A to Z (byte order).
    NameAsc,
    /// Name, Z to A.
    NameDesc,
    /// The topic with the newest message first. "Updated" means a message on the topic or
    /// below it. The order changes in steps (see `TopicStore::publish_step`).
    RecentFirst,
    /// The topic with the newest message last.
    RecentLast,
}

impl TreeSort {
    /// A recency order: the key is the last message, which changes, so the rows are not spliced.
    pub fn is_recent(self) -> bool {
        matches!(self, Self::RecentFirst | Self::RecentLast)
    }

    /// Where sibling `a` goes, compared with sibling `b`, in this order.
    fn sibling_cmp(self, a: &Node, b: &Node) -> Ordering {
        match self {
            Self::NameAsc => a.name.cmp(&b.name),
            Self::NameDesc => b.name.cmp(&a.name),
            Self::NewAtBottom => a.born.cmp(&b.born),
            Self::NewAtTop => b.born.cmp(&a.born),
            // No fixed key: the recency lists give the order (see `row_place`).
            Self::RecentFirst | Self::RecentLast => Ordering::Equal,
        }
    }
}

/// The siblings of one parent, in one order (see `TopicStore::children_in`).
enum Children<'a> {
    Name(Values<'a, Box<str>, NodeId>),
    NameRev(std::iter::Rev<Values<'a, Box<str>, NodeId>>),
    /// The arrival list from slot `at`, forward or backward.
    Arrival {
        store: &'a TopicStore,
        at: u32,
        back: bool,
    },
    /// The recency list from slot `at`, forward or backward.
    Recency {
        store: &'a TopicStore,
        at: u32,
        back: bool,
    },
}

impl Iterator for Children<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        match self {
            Self::Name(it) => it.next().copied(),
            Self::NameRev(it) => it.next().copied(),
            Self::Arrival { store, at, back } => {
                let id = store.id_of(*at)?;
                let n = &store.nodes[id.ix()];
                *at = if *back { n.prev } else { n.next };
                Some(id)
            }
            Self::Recency { store, at, back } => {
                let id = store.id_of(*at)?;
                let n = &store.nodes[id.ix()];
                *at = if *back { n.rprev } else { n.rnext };
                Some(id)
            }
        }
    }
}

/// No node: the end of a sibling list.
const NIL: u32 = u32::MAX;

/// Bytes that the sibling lists, `born` and `rseq` add to a node (`born`, `rseq`, and `prev`,
/// `next`, `head`, `tail` for the arrival list and for the recency list). The store charges them
/// for each arena slot that has no live node.
const NODE_NEW_BYTES: usize = 2 * size_of::<u64>() + 2 * 4 * size_of::<u32>();

/// Identity of one row of the message list. Never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowId(pub u64);

/// Default memory budget of the store: 128 MiB.
pub const BUDGET_DEFAULT: usize = 128 * 1024 * 1024;
/// Smallest budget that [`Limits::with_budget`] and [`TopicStore::set_budget`] accept: 32 MiB.
pub const BUDGET_MIN: usize = 32 * 1024 * 1024;
/// Largest budget that [`Limits::with_budget`] and [`TopicStore::set_budget`] accept: 2 GiB.
pub const BUDGET_MAX: usize = 2 * 1024 * 1024 * 1024;

/// Store limits. All values are in bytes except `topic_cap`, `history_len` and `list_len`.
/// A zero value becomes the default value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest stored latest-value payload. A longer payload is truncated (copied).
    pub latest_payload_max: usize,
    /// Most topic nodes (internal and leaf).
    pub topic_cap: usize,
    /// Budget for all stored data (latest values, history, list, properties, node metadata).
    pub budget: usize,
    /// Budget for node metadata only. Must not be more than `budget`.
    pub node_budget: usize,
    /// Most history messages for each topic (the newest message is one of them).
    pub history_len: usize,
    /// Largest payload in a history entry. A longer payload is truncated (copied).
    pub history_payload_max: usize,
    /// Most rows in the message list.
    pub list_len: usize,
}

impl Limits {
    /// The default limits with another budget. The budget is clamped to
    /// [`BUDGET_MIN`]..=[`BUDGET_MAX`]. The node budget is a quarter of it.
    pub fn with_budget(bytes: usize) -> Self {
        let budget = bytes.clamp(BUDGET_MIN, BUDGET_MAX);
        Self {
            latest_payload_max: 1024 * 1024,
            topic_cap: 200_000,
            budget,
            node_budget: budget / 4,
            history_len: 100,
            history_payload_max: 64 * 1024,
            list_len: 10_000,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::with_budget(BUDGET_DEFAULT)
    }
}

/// Stored copy of a message.
#[derive(Clone, Debug)]
pub struct Msg {
    /// Stored payload. It is the full payload unless `truncated` is true.
    pub payload: Bytes,
    pub truncated: bool,
    /// Size of the payload on the wire.
    pub original_size: usize,
    pub qos: Qos,
    pub retain: bool,
    /// Shared by the latest value, the history entry and the list row of one message. The
    /// memory budget still counts it once for each copy, so it stays an upper bound.
    pub props: Arc<MsgProps>,
    pub received_at: SystemTime,
    /// The MQTT version that carried the message. An MQTT 3.1.1 message has no properties.
    pub protocol: Protocol,
}

/// What `insert` and `record_sent` did with a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    /// A received message is in the tree, the history and the list.
    Stored(NodeId),
    /// A sent message is in the list only (`record_sent`).
    Recorded(RowId),
    /// The topic is new and the topic cap or the node budget is full.
    TopicDropped,
    /// The message does not fit in the budget.
    Dropped,
}

/// Whether a list row is a received or a sent message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Received,
    Sent,
}

/// The "All | Received | Sent" filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectionFilter {
    #[default]
    All,
    Received,
    Sent,
}

/// Progress of a sent message. `Rejected` text is cut to 256 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendStatus {
    Sending,
    Sent,
    Acknowledged,
    Rejected(String),
    TimedOut,
    LostOnDisconnect,
}

/// Filter of the message list. The default filter shows everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// Case-insensitive text. It must be in the topic, or in the first 1 KiB of the payload
    /// (decoded lossily). Empty means no text filter. Case folding is Unicode lowercase of the
    /// text and of the topic or payload.
    pub text: String,
    pub direction: DirectionFilter,
    /// A subscription filter. Only topics that match it (MQTT 5 rules) show.
    pub show_only: Option<String>,
    /// Only messages with the retain flag show.
    pub retained_only: bool,
}

/// Filter of the tree. The default filter shows everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeFilter {
    /// Case-insensitive text in the full topic path. Empty means no text filter.
    pub text: String,
    /// A subscription filter. Only topics that match it (MQTT 5 rules) show.
    pub show_only: Option<String>,
    /// Only topics with a retained message at the broker show (see [`NodeView::retained`]).
    pub retained_only: bool,
}

/// Read-only view of one list row.
#[derive(Clone, Copy, Debug)]
pub enum RowView<'a> {
    Message {
        id: RowId,
        /// The tree node of the topic. `None` for a sent message whose topic has no node.
        node: Option<NodeId>,
        topic: &'a str,
        msg: &'a Msg,
        direction: Direction,
        /// `Some` for a sent message.
        status: Option<&'a SendStatus>,
        /// Identity of the message: the same number as `NodeView::latest_seq` and the entry of
        /// `TopicStore::history_seq`. 0 for a sent message.
        seq: u64,
    },
    /// A marker row: the session connected again.
    Reconnected { id: RowId, at: SystemTime },
    /// Paused only: this row was in the frozen list, and the store removed it.
    Removed { id: RowId },
    /// Paused only: one row, above the `Removed` rows. Text: "Older messages were removed
    /// (memory limit)".
    RemovedMarker,
}

/// Read-only view of one node, for rendering one row.
#[derive(Clone, Copy, Debug)]
pub struct NodeView<'a> {
    pub id: NodeId,
    /// Last topic level, for example `temp` in `factory/line1/temp`.
    pub name: &'a str,
    /// Full topic, for example `factory/line1/temp`.
    pub topic: &'a str,
    pub depth: u16,
    /// With a tree filter: the node has visible children.
    pub has_children: bool,
    /// With a tree filter: the node shows its visible children (the filter opens them).
    pub expanded: bool,
    /// Tick (see `tick`) of the last message on this topic or below it. 0: none. Paused: the value
    /// at the time of the snapshot.
    pub fresh: u32,
    /// Messages received on this exact topic. Paused: the value at the time of the snapshot.
    pub msg_count: u64,
    /// Messages received on this topic and all topics below it. Paused: as `msg_count`.
    pub subtree_msgs: u64,
    /// Topics with a message below this node (not counting this node). Paused: as `msg_count`.
    pub subtree_topics: u32,
    /// The latest message. Paused: the message at the time of the pause.
    pub latest: Option<&'a Msg>,
    /// Identity of the latest value (paused: at the pause). It is unique in the store and changes when the node gets a
    /// new latest value, or when the store empties it (memory limit). 0: no message yet.
    pub latest_seq: u64,
    /// Paused: the start (64 bytes, lossy UTF-8) of the latest payload at the time of the
    /// snapshot. `None` when the view is live, or when the node is not in the snapshot.
    pub preview: Option<&'a str>,
    /// The broker keeps a retained message for this exact topic, as far as this client knows
    /// (see [`TopicStore::has_retained`]). Paused: the state at the pause.
    /// [`TopicStore::expire_retained`] ends the state of an expired message.
    pub retained: bool,
}

/// Counters for the status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    pub topics: usize,
    /// Received messages that the store accepted.
    pub messages: u64,
    pub used_bytes: usize,
    pub topic_drops: u64,
    pub drops: u64,
    /// Bytes charged for history entries.
    pub history_bytes: usize,
    /// Rows in the message list (all rows, also the rows that a filter hides).
    pub list_rows: usize,
    /// Bytes charged for list rows.
    pub list_bytes: usize,
    /// List rows that the store removed because of the memory budget. The `list_len` cap does
    /// not count.
    pub list_drops: u64,
}

/// One history entry. `charge` is the amount that the store added to `hist_bytes`.
struct HistEntry {
    seq: u64,
    charge: usize,
    msg: Msg,
}

/// One node of the arena. Internal nodes and leaves look the same.
struct Node {
    name: Box<str>,
    /// Full topic. A leaf shares the `Arc` of the first message.
    topic: Arc<str>,
    parent: Option<NodeId>,
    depth: u16,
    /// Sorted by byte order of the name: `""` first, then `A`..`Z`, then `a`..`z`.
    children: BTreeMap<Box<str>, NodeId>,
    expanded: bool,
    msg_count: u64,
    subtree_msgs: u64,
    subtree_topics: u32,
    latest: Option<Msg>,
    /// Identity of the latest value (see `NodeView::latest_seq`). It is also the key in
    /// `TopicStore::order`, while `latest` has a cost above 0.
    seq: u64,
    /// Newest last.
    history: VecDeque<HistEntry>,
    /// Colour cache: the subscription revision, and the index (`NO_COLOUR` for none).
    colour_rev: u32,
    colour_idx: u32,
    /// The broker keeps a retained message for this topic (see [`TopicStore::has_retained`]).
    /// Only `TopicStore::set_retained` changes it on a node in use.
    retained: Option<Retained>,
    /// The retained state at a pause: the number of the pause (`TopicStore::pause_rev`), and the
    /// state in the lowest bit. 0: no pause. One `u32` fits in the padding of the node.
    retained_was: u32,
    /// Generation of the slot. Rises each time the slot is freed.
    generation: u32,
    /// False for a free slot.
    live: bool,
    /// Receive sequence of the last message. It is the key in `TopicStore::touch` while the node
    /// is a leaf. 0: no message yet.
    touch: u64,
    /// Tick of the last message on this topic or below it (see `NodeView::fresh`).
    fresh: u32,
    /// Receive sequence of the last message on this topic or below it. It is the key of the
    /// recency order, and the frozen tree sorts by its pause-time value. 0: none.
    rseq: u64,
    /// Receive sequence of the message that made this node. An inner level gets the sequence of
    /// the message that made it. Siblings never share it.
    born: u64,
    /// The arrival list: the siblings in the order of `born`. Slot indexes, `NIL` for none.
    prev: u32,
    next: u32,
    /// The first and the last child in the arrival list.
    head: u32,
    tail: u32,
    /// The recency list: the siblings, the last message first. A message moves its topic and
    /// each parent level to the front. Same layout as the arrival list.
    rprev: u32,
    rnext: u32,
    rhead: u32,
    rtail: u32,
}

/// A retained message that the broker is known to keep.
#[derive(Clone, Copy)]
struct Retained {
    /// The Message Expiry Interval of the retained message ends here. `None`: it has none.
    until: Option<SystemTime>,
}

const NO_COLOUR: u32 = u32::MAX;
const ARC_OVERHEAD: usize = 16;

/// Estimated bytes of one node besides its name and topic: the struct, one entry in the parent
/// map. The flag buffers are charged by their capacity (`fixed`). The name is stored twice (node and parent map
/// key). The topic is stored once, with its `Arc` header.
const NODE_OVERHEAD: usize = size_of::<Node>() + 48;

fn node_cost(name_len: usize, topic_len: usize) -> usize {
    NODE_OVERHEAD + 2 * name_len + topic_len + ARC_OVERHEAD
}

/// Bytes that a latest value costs. The node struct already holds the fixed part.
fn msg_cost(msg: &Msg) -> usize {
    msg.payload.len() + msg.props.heap_bytes() + props_block(&msg.props)
}

/// The `Arc` block of props with content. The latest value is the only copy that has no
/// `PROPS_OVERHEAD` in a fixed charge. Props with only a flag or an expiry cost 0 here: an empty
/// payload with such props must stay out of the eviction queue (ponytail: one block for each
/// such topic is not charged).
fn props_block(props: &MsgProps) -> usize {
    if props.heap_bytes() == 0 {
        0
    } else {
        PROPS_OVERHEAD
    }
}

/// What the inline `MsgProps` cost before `Msg.props` was an `Arc`. Each copy of a message still
/// pays it, so the budget stays an upper bound for the shared `Arc` block (and the RSS at the
/// budget stays where it was).
const PROPS_OVERHEAD: usize = size_of::<MsgProps>() + ARC_OVERHEAD;

/// Fixed part of the charge of a history entry. The `VecDeque` can have spare room, so the
/// struct counts twice. The extra bytes are the entry in `hist_order`.
const HIST_OVERHEAD: usize = 2 * size_of::<HistEntry>() + 48 + 2 * PROPS_OVERHEAD;

/// Most retained publishes that wait for their end (see `TopicStore::pending_retained`).
const MAX_PENDING_RETAINED: usize = 64;
/// Most topics in `TopicStore::sent_retained`.
const MAX_SENT_RETAINED: usize = 1024;
/// Most topics that one call of `TopicStore::expire_retained` handles (it runs in a frame).
const EXPIRE_MAX: usize = 1024;

/// Topics with our own acknowledged retained publish. A map for the lookup, and a second map for
/// the order, so the oldest topic goes first when the cap is full.
#[derive(Default)]
struct SentRetained {
    by_topic: HashMap<Arc<str>, (u64, Retained)>,
    /// Insert counter to topic. The first entry is the oldest.
    order: BTreeMap<u64, Arc<str>>,
    counter: u64,
}

impl SentRetained {
    fn remove(&mut self, topic: &str) {
        if let Some((n, _)) = self.by_topic.remove(topic) {
            self.order.remove(&n);
        }
    }

    fn insert(&mut self, topic: Arc<str>, r: Retained) {
        self.remove(&topic);
        if self.by_topic.len() >= MAX_SENT_RETAINED
            && let Some((_, old)) = self.order.pop_first()
        {
            self.by_topic.remove(&old);
        }
        self.counter += 1;
        self.order.insert(self.counter, Arc::clone(&topic));
        self.by_topic.insert(topic, (self.counter, r));
    }

    fn get(&self, topic: &str) -> Option<Retained> {
        self.by_topic.get(topic).map(|&(_, r)| r)
    }
}

struct PendingRetained {
    op_id: u64,
    topic: Arc<str>,
    qos: Qos,
    /// An empty payload: the publish deletes the retained message.
    delete: bool,
    until: Option<SystemTime>,
}

/// Fixed part of the charge of a list row. The extra bytes are the entry in the filter index.
const ROW_OVERHEAD: usize = size_of::<Row>() + 16 + PROPS_OVERHEAD;

/// Extra charge of a sent row: the entry in the `op_id` map and the room for the status text.
const SENT_EXTRA: usize = 48 + STATUS_MAX;

/// One row of the message list.
struct Row {
    id: RowId,
    /// The amount that the store added to `list_bytes`.
    charge: usize,
    kind: RowKind,
}

// ponytail: a marker row wastes about 250 bytes (it is charged the same). Box `MsgRow` if markers
// ever become frequent.
#[allow(
    clippy::large_enum_variant,
    reason = "A marker row is rare. A box would cost more than the wasted bytes."
)]
enum RowKind {
    Message(MsgRow),
    Reconnected(SystemTime),
}

struct MsgRow {
    node: Option<NodeId>,
    /// The `Arc` of the node, or an own copy for a sent message without a node.
    topic: Arc<str>,
    msg: Msg,
    direction: Direction,
    status: Option<SendStatus>,
    /// Identity of a received message (see `RowView::Message::seq`). 0 for a sent one.
    seq: u64,
    /// The `op_id` of a sent message.
    op: Option<u64>,
}

impl Row {
    fn view(&self) -> RowView<'_> {
        match &self.kind {
            RowKind::Message(m) => RowView::Message {
                id: self.id,
                node: m.node,
                topic: &m.topic,
                msg: &m.msg,
                direction: m.direction,
                status: m.status.as_ref(),
                seq: m.seq,
            },
            RowKind::Reconnected(at) => RowView::Reconnected {
                id: self.id,
                at: *at,
            },
        }
    }
}

/// The subscription filters, parsed once and indexed by their first level.
///
/// A lookup collects the filters whose first level is the first level of the topic, and the
/// filters that start with a wildcard. The first filter in list order that matches wins. The cost
/// is O(topic depth + candidates), not O(all filters).
#[derive(Default)]
struct SubIndex {
    /// The list as the caller gave it. It is used to see that a new list is the same.
    raw: Vec<String>,
    /// Parsed filters. `None`: not valid, so it matches nothing.
    parsed: Vec<Option<topic::Filter>>,
    /// First literal level to the indexes (ascending) of the filters that start with it.
    by_first: HashMap<Box<str>, Vec<u32>>,
    /// Indexes (ascending) of the filters that start with `+` or `#`.
    wild: Vec<u32>,
}

impl SubIndex {
    fn new(raw: Vec<String>) -> Self {
        let mut by_first: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        let mut wild = Vec::new();
        let parsed = raw
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let f = topic::Filter::new(s)?;
                let i = u32::try_from(i).ok()?;
                if f.starts_with_wildcard() {
                    wild.push(i);
                } else {
                    by_first.entry(f.first_level().into()).or_default().push(i);
                }
                Some(f)
            })
            .collect();
        Self {
            raw,
            parsed,
            by_first,
            wild,
        }
    }

    /// Index of the first filter that matches `topic`.
    fn first_match(&self, topic: &str) -> Option<usize> {
        let first = topic.split('/').next().unwrap_or_default();
        let hit = |list: &[u32]| {
            list.iter().copied().find(|&i| {
                self.parsed[i as usize]
                    .as_ref()
                    .is_some_and(|f| f.matches(topic))
            })
        };
        let lit = self.by_first.get(first).and_then(|l| hit(l));
        let wild = hit(&self.wild);
        lit.into_iter().chain(wild).min().map(|i| i as usize)
    }
}

/// A case-insensitive text to look for.
#[derive(Default)]
struct Needle {
    lc: String,
    ascii: bool,
}

impl Needle {
    fn new(text: &str) -> Self {
        let ascii = text.is_ascii();
        let lc = if ascii {
            text.to_ascii_lowercase()
        } else {
            text.to_lowercase()
        };
        Self { lc, ascii }
    }

    /// An empty needle is in every text. The case rule is Unicode lowercase of both sides. The
    /// ASCII fast path gives the same result: it needs an ASCII needle and an ASCII text (for
    /// example the Kelvin sign U+212A lowercases to `k`).
    fn found_in(&self, hay: &str) -> bool {
        if self.lc.is_empty() {
            return true;
        }
        if self.ascii && hay.is_ascii() {
            // No allocation: this runs for each arriving message when a text filter is set.
            let n = self.lc.as_bytes();
            hay.as_bytes()
                .windows(n.len())
                .any(|w| w.eq_ignore_ascii_case(n))
        } else {
            // ponytail: allocates for a non-ASCII text. Add a char-wise search if it shows up.
            hay.to_lowercase().contains(&self.lc)
        }
    }
}

/// The list filter and the data that the matching needs.
#[derive(Default)]
struct ListFilterState {
    filter: ListFilter,
    needle: Needle,
    /// False for the default filter. Then the list itself is the view and there is no index.
    active: bool,
    /// `filter.show_only`, parsed once. `None` for a filter that is not valid.
    show: Option<topic::Filter>,
}

impl ListFilterState {
    fn new(filter: ListFilter) -> Self {
        Self {
            needle: Needle::new(&filter.text),
            show: filter.show_only.as_deref().and_then(topic::Filter::new),
            active: !filter.text.is_empty()
                || filter.direction != DirectionFilter::All
                || filter.show_only.is_some()
                || filter.retained_only,
            filter,
        }
    }
}

/// A marker row always matches. It separates sessions.
fn row_matches(row: &Row, f: &ListFilterState) -> bool {
    let RowKind::Message(m) = &row.kind else {
        return true;
    };
    match f.filter.direction {
        DirectionFilter::All => {}
        DirectionFilter::Received if m.direction == Direction::Received => {}
        DirectionFilter::Sent if m.direction == Direction::Sent => {}
        _ => return false,
    }
    if f.filter.retained_only && !m.msg.retain {
        return false;
    }
    if f.filter.show_only.is_some() && !f.show.as_ref().is_some_and(|s| s.matches(&m.topic)) {
        return false;
    }
    f.needle.found_in(&m.topic) || {
        let p = &m.msg.payload;
        let head = &p[..p.len().min(TEXT_FILTER_PAYLOAD_BYTES)];
        f.needle.found_in(&String::from_utf8_lossy(head))
    }
}

#[derive(Default)]
struct TreeFilterState {
    filter: TreeFilter,
    needle: Needle,
    active: bool,
    /// `filter.show_only`, parsed once. `None` for a filter that is not valid.
    show: Option<topic::Filter>,
}

/// Tree flags of a node, with a tree filter.
const T_MATCH: u8 = 1;
const T_VISIBLE: u8 = 2;
/// The node has a match below it. The filter shows such a node open.
const T_OPEN: u8 = 4;
/// Paused: the same as `T_VISIBLE` and `T_OPEN`, but a match made after the pause (a `born`
/// above `born_cutoff`) does not count. The snapshot reads these two bits.
const T_SNAP_VISIBLE: u8 = 8;
const T_SNAP_OPEN: u8 = 16;

/// The state of a filter scan (see `TopicStore::scan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scan {
    /// No scan. `tree_flags` are the flags of the current filter.
    None,
    /// The scan runs. It writes into `scan_flags`.
    Run,
    /// The scan could not reserve the memory of `scan_flags`. It is not work until a budget
    /// change, Clear or Resume.
    Parked,
    /// `scan_flags` are complete. The next render (or the paused snapshot) publishes them.
    Done,
}

/// How a rebuild of the rows that the splice shift count asked for gets its frame (see
/// `TopicStore::walk_bound`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoWalk {
    /// No automatic walk waits.
    None,
    /// The walk waits for the next merge allocation, which reserves its time.
    Held,
    /// The merge reserved the time. The next render walks.
    Due,
}

/// Time of one visited node in a rebuild walk, before the first measure.
const WALK_NS_DEFAULT: u64 = 50;

/// What the tree shows while paused, for one node.
struct SnapEntry {
    /// The node has children in the frozen tree, and it is open there.
    has_children: bool,
    expanded: bool,
    preview: Box<str>,
}

/// The values of one node at the moment of the pause. The store copies them before the first
/// change after the pause (see `TopicStore::cow`), so every reader sees the pause-time values.
struct Frozen {
    fresh: u32,
    msg_count: u64,
    subtree_msgs: u64,
    subtree_topics: u32,
    seq: u64,
    rseq: u64,
    latest: Option<Msg>,
}

/// Charge of one `Frozen` entry, without the payload.
const FROZEN_OVERHEAD: usize = size_of::<Frozen>() + size_of::<NodeId>() + 32;

/// The values that a reader sees for one node (see `TopicStore::vals`).
struct Vals<'a> {
    fresh: u32,
    msg_count: u64,
    subtree_msgs: u64,
    subtree_topics: u32,
    seq: u64,
    rseq: u64,
    latest: Option<&'a Msg>,
}

/// Charge of one entry of the frozen tree: the row id, the map entry and the entry itself.
const SNAP_OVERHEAD: usize = size_of::<SnapEntry>() + 3 * size_of::<NodeId>() + 32;

/// A resumable walk over the tree (depth first, siblings in the active order) that builds the frozen tree view.
struct SnapJob {
    /// The job is new: its first step drops the partial result of the job before it. So many
    /// restarts between two steps cost one drop.
    fresh: bool,
    /// One frame for each open level: the parent and the last child that the walk handled.
    /// A child is found again by its name or by its arrival link, so new nodes can arrive between
    /// two steps.
    stack: Vec<SnapFrame>,
    /// A recency order: the nodes in a fixed order (at most `SNAPSHOT_MAX_ROWS`). The job copies
    /// their data in this order and skips the ids that are gone. `at` is the next one.
    fixed: Option<Vec<NodeId>>,
    /// The first step builds `fixed` from these published rows. None: one walk of the live lists.
    window: Option<std::ops::Range<usize>>,
    /// The job uses the published flags, because its rows are the published ones.
    pub_flags: bool,
    at: usize,
    /// Bytes of `fixed` that the job charged to `new_bytes`.
    fixed_charge: usize,
}

struct SnapFrame {
    parent: Option<NodeId>,
    last: Option<NodeId>,
}

pub struct TopicStore {
    limits: Limits,
    /// Arena of slots. A `NodeId` is a slot and its generation. A free slot has `live == false`.
    nodes: Vec<Node>,
    /// Free slots (indexes).
    free: Vec<u32>,
    /// Nodes that are not free.
    live_nodes: usize,
    /// The leaves (nodes without children), oldest message first. Key is `Node::touch`.
    /// These are the nodes that memory pressure can remove.
    touch: BTreeMap<u64, NodeId>,
    /// Shared empty topic for the free slots.
    empty: Arc<str>,
    /// Shared empty props for the latest values that eviction emptied.
    empty_props: Arc<MsgProps>,
    /// A batch eviction of data runs (from above the budget to the low watermark).
    evicting: bool,
    /// A batch eviction of nodes runs.
    evicting_nodes: bool,
    /// The last batch found nothing to evict. Cleared by the next insert.
    stuck_mem: bool,
    stuck_nodes: bool,
    /// Children of the virtual root. Topics start at depth 0.
    roots: BTreeMap<Box<str>, NodeId>,
    /// The published rows: visible nodes in display order. Only `publish` (render) changes them,
    /// apart from the direct splices of a user action and of an insert. Valid only when
    /// `rows_dirty` is false.
    rows: Vec<NodeId>,
    rows_dirty: bool,
    /// A removed node can be in `rows`. `publish` keeps the live and visible rows.
    rows_stale: bool,
    auto_walk: AutoWalk,
    /// Time of one visited node in the last rebuild walk, in ns.
    walk_ns: u64,
    /// The order of the siblings in `rows` and in the walks.
    sort: TreeSort,
    /// Paused: the order that starts at Resume.
    pending_sort: Option<TreeSort>,
    /// The first and the last root in the arrival list.
    root_head: u32,
    root_tail: u32,
    /// The first and the last root in the recency list.
    root_rhead: u32,
    root_rtail: u32,
    /// The recency order of the live lists differs from the published rows, and a step can
    /// change a visible row. A recency step runs only when this is set (see `publish_step`).
    order_dirty: bool,
    /// Duration of the last rebuild walk.
    last_walk: Duration,
    /// The first row on screen, as the view told the store (see `set_view_top`).
    view_top: usize,
    /// The Tree is painted (the view says so): its published rows are on screen.
    tree_shown: bool,
    /// Pause in a recency sort: the published rows that the first snapshot job copies.
    /// `reset_snapshot_walk` takes it.
    pause_window: Option<std::ops::Range<usize>>,
    /// The recency step has its reserved merge allocation (see `set_step_reserved`).
    step_reserved: bool,
    /// Paused in a recency order: the published rows stay as they are until the first snapshot
    /// is published (see `pinned`).
    pinned_rows: bool,
    /// An expansion came while the rows were pinned: one more snapshot runs after the first
    /// one installs.
    restart_after: bool,

    /// Nodes that the last rebuild walk visited.
    last_visited: usize,
    /// The new snapshot was built with the flags of a complete scan (`install_snapshot` then
    /// publishes them).
    new_scan: bool,
    /// Rows that the splices moved since the last batch or rebuild (see `shift_ok`).
    shifted: usize,
    /// Full walks of the rows. For tests and measures.
    walks: u64,
    /// Nodes with a non-empty latest value, oldest first. Key is the receive sequence.
    order: BTreeMap<u64, NodeId>,
    /// History entries of all nodes, oldest first. The oldest entry is the front of a ring.
    hist_order: BTreeMap<u64, NodeId>,
    seq: u64,
    /// Bytes of node metadata.
    node_bytes: usize,
    /// Bytes of all latest values (payload and properties).
    latest_bytes: usize,
    hist_bytes: usize,
    list_bytes: usize,
    /// Bytes of the frozen tree view.
    snap_bytes: usize,
    messages: u64,
    topic_drops: u64,
    drops: u64,
    list_drops: u64,
    /// Counts the stores that `take` replaced. A `NodeId` is valid only in the epoch that gave it
    /// out (see [`TopicStore::epoch`]).
    epoch: u64,

    // Message list.
    /// Oldest first. Ids are consecutive.
    list: VecDeque<Row>,
    /// Id of the next row. It is not reset by `clear`.
    next_row: u64,
    /// `op_id` to the row of a sent message.
    ops: HashMap<u64, RowId>,
    /// Our own retained publishes that wait for the end of the send. They do not depend on a
    /// list row, which the store can evict. Oldest first.
    pending_retained: VecDeque<PendingRetained>,
    /// Topics where our own retained publish succeeded, also topics without a node (we do not
    /// subscribe to them). Oldest first.
    sent_retained: SentRetained,
    /// The nodes whose retained message has an expiry, the first one to expire first.
    // ponytail: not charged to the budget (about 40 bytes for each such topic).
    expiries: BTreeSet<(SystemTime, NodeId)>,
    lf: ListFilterState,
    /// With an active filter: the ids of the matching rows, ascending.
    matched: VecDeque<RowId>,
    /// A rebuild scans the rows with an id below `scan_below` (and not below the oldest row).
    scanning: bool,
    scan_below: u64,
    filter_gen: u64,

    // Tree filter.
    tf: TreeFilterState,
    /// The published flags: one byte for each node, only while the published filter is active
    /// (`pub_filtered`). `get` and the walks read them.
    tree_flags: Vec<u8>,
    pub_filtered: bool,
    /// The filter scan writes the flags of the current filter here (one byte for each arena
    /// slot, charged to the budget). `publish` swaps them in when the scan is complete.
    scan_flags: Vec<u8>,
    scan: Scan,
    /// `scan_flags` is allocated.
    scan_alloc: bool,
    /// The revision of the filter that the scan runs for.
    scan_rev: u64,
    /// "Retained only": a topic lost its retained message, so its match is old. A new scan of the
    /// same filter removes it (see `rescan_ready`).
    rescan_due: bool,
    /// Counts the tree filter changes. A result publishes only for the current revision.
    tree_rev: u64,
    /// Scan: nodes with an index below this one have their flags in `scan_flags`.
    tree_cursor: usize,

    // Pause.
    paused: bool,
    /// The number of the last pause. It starts at 1 (see `Node::retained_was`).
    pause_rev: u32,
    /// Paused: the values of the nodes that changed after the pause (copy on write).
    frozen: HashMap<NodeId, Frozen>,
    /// Charged bytes of `frozen`.
    frozen_bytes: usize,
    /// Paused: ids below this one are in the frozen list.
    cutoff: u64,
    /// Paused: nodes with a `born` above this one were made after the pause. The snapshot does
    /// not show them.
    born_cutoff: u64,
    paused_new: u64,
    /// The view watches the new rows (Follow is off). `watched_new` counts them.
    watch_new: bool,
    watched_new: u64,
    /// Paused: ids (ascending) of frozen rows that the store removed.
    removed: Vec<RowId>,
    /// Paused: the published snapshot (see `snap_pub`).
    snap_rows: Vec<NodeId>,
    snap: HashMap<NodeId, SnapEntry>,
    /// Paused: a complete snapshot is published. It stays on screen while a new one builds.
    snap_pub: bool,
    /// Paused: the snapshot is being built (see `work`) into `new_rows` and `new_snap`.
    snap_job: Option<SnapJob>,
    new_rows: Vec<NodeId>,
    new_snap: HashMap<NodeId, SnapEntry>,
    new_bytes: usize,
    /// The new snapshot is complete. The next render publishes it.
    new_ready: bool,
    new_rev: u64,
    /// A restart could not reserve memory. It tries again at a budget change, Clear or Resume.
    snap_parked: bool,

    // Subscription colours.
    subs: SubIndex,
    sub_rev: u32,
}

impl TopicStore {
    /// Creates a store. Bad limits are fixed, not rejected: a zero value becomes the default
    /// value, `topic_cap` is at most `u32::MAX` (ids are `u32`), and `node_budget` is at most
    /// `budget`.
    pub fn new(limits: Limits) -> Self {
        let d = Limits::default();
        let or_default = |v: usize, default: usize| if v == 0 { default } else { v };
        let budget = or_default(limits.budget, d.budget);
        let limits = Limits {
            latest_payload_max: or_default(limits.latest_payload_max, d.latest_payload_max),
            topic_cap: or_default(limits.topic_cap, d.topic_cap)
                .min(usize::try_from(u32::MAX).unwrap_or(usize::MAX)),
            budget,
            node_budget: or_default(limits.node_budget, d.node_budget).min(budget),
            history_len: or_default(limits.history_len, d.history_len),
            history_payload_max: or_default(limits.history_payload_max, d.history_payload_max),
            list_len: or_default(limits.list_len, d.list_len),
        };
        Self {
            limits,
            nodes: Vec::new(),
            free: Vec::new(),
            live_nodes: 0,
            touch: BTreeMap::new(),
            empty: Arc::from(""),
            empty_props: Arc::default(),
            evicting: false,
            evicting_nodes: false,
            stuck_mem: false,
            stuck_nodes: false,
            roots: BTreeMap::new(),
            rows: Vec::new(),
            rows_dirty: false,
            rows_stale: false,
            auto_walk: AutoWalk::None,
            walk_ns: WALK_NS_DEFAULT,
            sort: TreeSort::default(),
            pending_sort: None,
            root_head: NIL,
            root_tail: NIL,
            root_rhead: NIL,
            root_rtail: NIL,
            order_dirty: false,
            last_walk: Duration::ZERO,
            view_top: 0,
            tree_shown: false,
            pause_window: None,
            step_reserved: false,
            pinned_rows: false,
            restart_after: false,
            last_visited: 0,
            new_scan: false,
            shifted: 0,
            walks: 0,
            order: BTreeMap::new(),
            hist_order: BTreeMap::new(),
            seq: 0,
            node_bytes: 0,
            latest_bytes: 0,
            hist_bytes: 0,
            list_bytes: 0,
            snap_bytes: 0,
            messages: 0,
            topic_drops: 0,
            pending_retained: VecDeque::new(),
            sent_retained: SentRetained::default(),
            expiries: BTreeSet::new(),
            drops: 0,
            list_drops: 0,
            epoch: 0,
            list: VecDeque::new(),
            next_row: 0,
            ops: HashMap::new(),
            lf: ListFilterState::default(),
            matched: VecDeque::new(),
            scanning: false,
            scan_below: 0,
            filter_gen: 0,
            tf: TreeFilterState::default(),
            tree_flags: Vec::new(),
            pub_filtered: false,
            scan_flags: Vec::new(),
            scan: Scan::None,
            scan_alloc: false,
            scan_rev: 0,
            rescan_due: false,
            tree_rev: 0,
            tree_cursor: 0,
            paused: false,
            pause_rev: 1,
            frozen: HashMap::new(),
            frozen_bytes: 0,
            cutoff: 0,
            born_cutoff: 0,
            paused_new: 0,
            watch_new: false,
            watched_new: 0,
            removed: Vec::new(),
            snap_rows: Vec::new(),
            snap: HashMap::new(),
            snap_pub: false,
            snap_job: None,
            new_rows: Vec::new(),
            new_snap: HashMap::new(),
            new_bytes: 0,
            new_ready: false,
            new_rev: 0,
            snap_parked: false,
            subs: SubIndex::default(),
            sub_rev: 1,
        }
    }

    /// Removes all nodes, messages and rows. Counters reset too.
    ///
    /// These stay: the limits, the filters, the subscriptions, the next `RowId` and the next
    /// message identity (an old `RowId` or identity never points to a new one). Pause ends.
    pub fn clear(&mut self) {
        drop(self.take());
    }

    /// Like [`clear`](Self::clear), but returns the old store. Dropping a big store takes a long
    /// time, so the caller can drop the returned store on a background thread. The returned
    /// store keeps the data and the counters. Its filters and subscriptions are moved to the new
    /// store, so it is only good for reading or for a drop.
    pub fn take(&mut self) -> TopicStore {
        let mut fresh = Self::new(self.limits);
        fresh.next_row = self.next_row;
        // An old seq (identity of a message) never points to a new message.
        fresh.seq = self.seq;
        fresh.scan_below = self.next_row;
        fresh.filter_gen = self.filter_gen + 1;
        fresh.lf = std::mem::take(&mut self.lf);
        fresh.tf = std::mem::take(&mut self.tf);
        // The new store is empty, so its flags (none yet) are complete for the filter.
        fresh.pub_filtered = fresh.tf.active;
        fresh.tree_rev = self.tree_rev + 1;
        fresh.subs = std::mem::take(&mut self.subs);
        fresh.sub_rev = self.sub_rev.wrapping_add(1).max(1);
        fresh.epoch = self.epoch + 1;
        // The pause ends here, so a waiting order applies now.
        fresh.sort = self.pending_sort.take().unwrap_or(self.sort);
        fresh.born_cutoff = self.seq;
        std::mem::replace(self, fresh)
    }

    /// The epoch of this store. `take` and `clear` raise it, and `NodeId`s restart in a new store.
    /// A callback that keeps a `NodeId` also keeps the epoch, and ignores the id when it differs.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The "Clear" of the UI: like [`take`](Self::take), and the new store also keeps the pause
    /// and our own retained publishes that wait for a result. What we knew about the retained
    /// messages goes with the topics, also for our finished publishes: another client can have
    /// cleared them since. The broker sends its retained messages again on a subscribe. A
    /// paused new store has a finished empty snapshot, so its tree and list are empty at once.
    pub fn take_messages(&mut self) -> TopicStore {
        let pending = std::mem::take(&mut self.pending_retained);
        let paused = self.paused;
        let (sort, pending_sort) = (self.sort, self.pending_sort);
        let old = self.take();
        self.pending_retained = pending;
        if paused {
            self.paused = true;
            self.cutoff = self.next_row;
            // Clear keeps the active order and the waiting order.
            self.sort = sort;
            self.pending_sort = pending_sort;
            // The frozen tree of an empty store is empty: a topic after Clear does not show.
            self.snap_pub = true;
        }
        old
    }

    // ---------------------------------------------------------------------------------------
    // Insert
    // ---------------------------------------------------------------------------------------

    /// Inserts one received message. Creates missing nodes. Updates counts on the path. Adds the
    /// message to the latest value, the history of the topic and the message list.
    /// Never goes above the hard ceiling and the node caps. `msg.generation` is not checked here.
    ///
    /// The store checks the whole cost first. It never evicts here: it only drops the message if
    /// the memory would go above the hard ceiling (`hard_limit`). [`TopicStore::work`] evicts in
    /// batches, so the memory can be a little above the budget for a short time.
    /// The topic keeps its old latest value if the message is dropped.
    pub fn insert(&mut self, msg: Incoming) -> Insert {
        let Incoming {
            topic,
            payload,
            qos,
            retain,
            props,
            received_at,
            protocol,
            fresh_tick,
            ..
        } = msg;

        // A very deep topic would create many nodes in one insert and break the UI frame budget.
        if topic.bytes().filter(|&b| b == b'/').count() >= MAX_TOPIC_LEVELS {
            self.topic_drops += 1;
            return Insert::TopicDropped;
        }

        // Walk the existing part of the path. No allocation.
        let mut parent = None;
        let mut parts = topic.split('/');
        let mut first_missing = None;
        for part in parts.by_ref() {
            match self.children_of(parent).get(part) {
                Some(&id) => parent = Some(id),
                None => {
                    first_missing = Some(part);
                    break;
                }
            }
        }
        let missing = first_missing.into_iter().chain(parts);
        let (new_nodes, new_node_bytes) = missing.clone().fold((0, 0), |(n, b), part| {
            (n + 1, b + node_cost(part.len(), prefix_end(&topic, part)))
        });

        // The arena can grow. Its new slots cost `NODE_NEW_BYTES` each, until a node uses them.
        // A new node pays these bytes in its cost, and its slot stops being a spare one.
        let growth = if new_nodes > 0 {
            // The flag buffers grow with the arena: one byte for each slot in each buffer. The
            // published buffer of an active filter can be empty or short (an empty tree).
            let cap_after = self.arena_cap_after(new_nodes);
            (cap_after - self.nodes.capacity()) * (NODE_NEW_BYTES + usize::from(self.scan_alloc))
                + if self.pub_filtered {
                    cap_after.saturating_sub(self.tree_flags.capacity())
                } else {
                    0
                }
        } else {
            0
        };
        let used_delta = new_node_bytes + growth - new_nodes * NODE_NEW_BYTES;

        // Admission: compute the full cost before any change.
        let original_size = payload.len();
        let stored_len = original_size.min(self.limits.latest_payload_max);
        let props_cost = props.heap_bytes();
        let expiry = props.message_expiry;
        let latest_cost = stored_len + props_cost + props_block(&props);
        let hist_len = stored_len.min(self.limits.history_payload_max);
        let hist_cost = HIST_OVERHEAD + hist_len + props_cost;
        let row_cost = ROW_OVERHEAD + stored_len + props_cost;
        let cost = latest_cost + hist_cost + row_cost;
        if new_nodes > 0
            && (self.live_nodes + new_nodes > self.limits.topic_cap
                || self.node_bytes + new_node_bytes > self.limits.node_budget)
        {
            self.topic_drops += 1;
            return Insert::TopicDropped;
        }
        // The old latest value of this topic is replaced at once, so it counts as free space.
        let existing = if new_nodes == 0 { parent } else { None };
        // Paused: the pause-time copy keeps the old latest value, so it is not free. The copies
        // of the nodes on the path are charged now.
        let keeps = |id: NodeId| self.paused && self.nodes[id.ix()].born <= self.born_cutoff;
        // The copy holds the old latest value (and charges it) from the first replacement. Until
        // then the node and the copy share it (the same `seq`).
        // A node with `rseq` above the cutoff has an entry (see `vals`), and a node without one
        // has not changed.
        let unchanged = |id: NodeId| self.nodes[id.ix()].rseq <= self.born_cutoff;
        let holds = |id: NodeId| {
            keeps(id)
                && (unchanged(id)
                    || self
                        .frozen
                        .get(&id)
                        .is_none_or(|f| f.seq == self.nodes[id.ix()].seq))
        };
        let own = existing.filter(|&id| !holds(id)).map_or(0, |id| {
            self.nodes[id.ix()].latest.as_ref().map_or(0, msg_cost)
        });
        let mut used_delta = used_delta;
        if self.paused {
            let mut up = parent;
            while let Some(u) = up {
                if keeps(u) && unchanged(u) {
                    used_delta += FROZEN_OVERHEAD;
                }
                up = self.nodes[u.ix()].parent;
            }
        }
        if self.used() + used_delta + cost > self.hard_limit() + own {
            self.drops += 1;
            return Insert::Dropped;
        }
        self.stuck_mem = false;
        self.stuck_nodes = false;
        if let Some(id) = existing {
            self.release(id);
        }
        debug_assert!(self.used() + used_delta + cost <= self.hard_limit());
        if growth > 0 {
            let cap = self.arena_cap_after(new_nodes);
            self.nodes.reserve_exact(cap - self.nodes.len());
            if self.scan_alloc {
                self.scan_flags.reserve_exact(cap - self.scan_flags.len());
            }
            if self.pub_filtered {
                self.tree_flags.reserve_exact(cap - self.tree_flags.len());
            }
        }

        // Create the missing nodes.
        let mut leaf = parent;
        for (i, name) in missing.enumerate() {
            let depth = leaf.map_or(0, |p| self.nodes[p.ix()].depth.saturating_add(1));
            let end = prefix_end(&topic, name);
            let node_topic = if end == topic.len() {
                Arc::clone(&topic)
            } else {
                Arc::from(&topic[..end])
            };
            let id = self.alloc(Node {
                name: name.into(),
                topic: node_topic,
                parent: leaf,
                depth,
                children: BTreeMap::new(),
                expanded: false,
                msg_count: 0,
                subtree_msgs: 0,
                subtree_topics: 0,
                latest: None,
                seq: 0,
                history: VecDeque::new(),
                colour_rev: 0,
                colour_idx: NO_COLOUR,
                retained: None,
                retained_was: 0,
                generation: 0,
                live: true,
                touch: 0,
                fresh: 0,
                rseq: 0,
                born: self.seq + 1,
                prev: NIL,
                next: NIL,
                head: NIL,
                tail: NIL,
                rprev: NIL,
                rnext: NIL,
                rhead: NIL,
                rtail: NIL,
            });
            self.node_bytes += node_cost(name.len(), end);
            // Our own retained publish can be older than the node.
            if !self.sent_retained.by_topic.is_empty()
                && let Some(r) = self.sent_retained.get(&topic[..end])
            {
                self.nodes[id.ix()].retained = Some(r);
                self.expiries.extend(r.until.map(|t| (t, id)));
            }
            match leaf {
                None => self.roots.insert(name.into(), id),
                Some(p) => {
                    // The parent gets its first child: it is not a leaf any more.
                    let pn = &mut self.nodes[p.ix()];
                    if pn.children.is_empty() {
                        self.touch.remove(&pn.touch);
                    }
                    pn.children.insert(name.into(), id)
                }
            };
            self.link_tail(leaf, id);
            self.rlink_front(leaf, id);
            // Only the first new node can show up in the rows: the others are below a new
            // (collapsed) node. With a tree filter, `tree_test` decides. A recency order does
            // not splice: the new topic shows at the next step.
            if i == 0 && !self.pub_filtered && !self.rows_dirty && self.children_shown(parent) {
                if self.sort.is_recent() {
                    self.order_dirty = true;
                } else {
                    self.splice_new_row(id);
                }
            }
            // The published flags (while a scan runs for another filter): the node is hidden.
            if self.pub_filtered && self.scan != Scan::None {
                zero_flag(&mut self.tree_flags, id);
            }
            // The flags of the current filter: the published ones, or the ones of the scan.
            if self.tf.active && (self.scan == Scan::None || self.scan_alloc) {
                zero_flag(self.target_flags(), id);
                // A node above the cursor is tested by the rebuild. A node at the cursor or below
                // it (a reused slot) is tested now.
                if id.ix() <= self.tree_cursor {
                    self.tree_test(id);
                    if self.tree_cursor == id.ix() {
                        self.tree_cursor += 1;
                    }
                }
            }
            leaf = Some(id);
        }
        let Some(id) = leaf else {
            // A topic has at least one level, so this cannot happen.
            return Insert::Dropped;
        };

        // Paused: keep the values of the path before the counts and the latest value change.
        if self.paused {
            let mut up = Some(id);
            while let Some(u) = up {
                self.cow(u, u == id);
                up = self.nodes[u.ix()].parent;
            }
        }

        // Build the stored copies. A truncated payload is copied so it does not keep the big
        // buffer. Otherwise all copies share one buffer.
        let truncated = stored_len < original_size;
        let payload = if truncated {
            Bytes::copy_from_slice(&payload[..stored_len])
        } else {
            payload
        };
        let latest = Msg {
            payload,
            truncated,
            original_size,
            qos,
            retain,
            props: self.props_arc(props),
            received_at,
            protocol,
        };
        let hist_msg = if latest.payload.len() > hist_len {
            Msg {
                payload: Bytes::copy_from_slice(&latest.payload[..hist_len]),
                truncated: true,
                ..latest.clone()
            }
        } else {
            latest.clone()
        };
        let row_msg = latest.clone();

        // Store the latest value.
        // Any retained message from the broker is the newest record for its topic: the node keeps
        // it, and our own earlier retained publish no longer counts.
        if retain && !self.sent_retained.by_topic.is_empty() {
            self.sent_retained.remove(&topic);
        }
        // A retained message with a payload sets the broker state. A retained message with an
        // empty payload deletes it. A message without the flag changes nothing.
        if retain {
            let state = (original_size > 0).then(|| Retained {
                until: expiry
                    .and_then(|s| received_at.checked_add(Duration::from_secs(u64::from(s)))),
            });
            self.set_retained(id, state);
        }
        let node = &mut self.nodes[id.ix()];
        let first = node.msg_count == 0;
        node.msg_count += 1;
        node.latest = Some(latest);
        let node_topic = Arc::clone(&node.topic);
        // Every message gets a new seq, also a value with no cost: the seq is its identity. The
        // latest value and the history entry of one message share it.
        self.seq += 1;
        node.seq = self.seq;
        if latest_cost > 0 {
            self.order.insert(self.seq, id);
            self.latest_bytes += latest_cost;
        }
        self.messages += 1;

        // Store the history entry. The ring has a cap. The oldest entry of a full ring goes.
        node.history.push_back(HistEntry {
            seq: self.seq,
            charge: hist_cost,
            msg: hist_msg,
        });
        self.hist_order.insert(self.seq, id);
        self.hist_bytes += hist_cost;
        // A leaf is indexed by its last message, for the removal of idle topics.
        if node.children.is_empty() {
            self.touch.remove(&node.touch);
            self.touch.insert(self.seq, id);
        }
        node.touch = self.seq;
        while node.history.len() > self.limits.history_len {
            if let Some(old) = node.history.pop_front() {
                self.hist_order.remove(&old.seq);
                self.hist_bytes -= old.charge;
            }
        }

        // Counts and the fresh tick: this node and all ancestors.
        let leaf = &mut self.nodes[id.ix()];
        leaf.subtree_msgs += 1;
        leaf.fresh = leaf.fresh.max(fresh_tick);
        leaf.rseq = self.seq;
        let mut up = leaf.parent;
        while let Some(p) = up {
            let n = &mut self.nodes[p.ix()];
            n.subtree_msgs += 1;
            n.fresh = n.fresh.max(fresh_tick);
            n.rseq = self.seq;
            if first {
                n.subtree_topics += 1;
            }
            up = n.parent;
        }

        // The recency lists: this node and each parent level go to the front of their siblings.
        // A move that changes a link and can change a visible row asks for a step.
        let mut level = id;
        loop {
            let parent = self.nodes[level.ix()].parent;
            if self.move_front(parent, level)
                && self.sort.is_recent()
                && !self.order_dirty
                && self.row_shown(parent, level)
            {
                self.order_dirty = true;
            }
            match parent {
                Some(p) => level = p,
                None => break,
            }
        }

        // The list row.
        self.admit_row(
            RowKind::Message(MsgRow {
                node: Some(id),
                topic: node_topic,
                msg: row_msg,
                direction: Direction::Received,
                status: None,
                seq: self.seq,
                op: None,
            }),
            row_cost,
            true,
        );
        Insert::Stored(id)
    }

    /// Adds a sent message to the message list. It does not change the tree, the latest values
    /// or the history: the broker sends the message back as a normal received message.
    ///
    /// The row shows `SendStatus::Sending` until `set_send_status` changes it. The store keeps
    /// the `op_id` for as long as the row is in the list. Returns `Insert::Recorded` or
    /// `Insert::Dropped` (the row does not fit in the budget).
    #[allow(
        clippy::too_many_arguments,
        reason = "One call for one fact. A struct would only wrap the arguments."
    )]
    pub fn record_sent(
        &mut self,
        op_id: u64,
        topic: &str,
        payload: Bytes,
        qos: Qos,
        retain: bool,
        props: MsgProps,
        at: SystemTime,
        protocol: Protocol,
    ) -> Insert {
        let node = self.find(topic);
        let shared = node.map(|n| Arc::clone(&self.nodes[n.ix()].topic));
        let topic_cost = if shared.is_some() {
            0
        } else {
            topic.len() + ARC_OVERHEAD
        };
        let original_size = payload.len();
        let expiry = props.message_expiry;
        let stored_len = original_size.min(self.limits.latest_payload_max);
        let cost = ROW_OVERHEAD + SENT_EXTRA + topic_cost + stored_len + props.heap_bytes();
        if self.used() + cost > self.hard_limit() {
            self.drops += 1;
            return Insert::Dropped;
        }
        // A sent row is new data: the batch eviction may run again (as after an insert).
        self.stuck_mem = false;
        let truncated = stored_len < original_size;
        let payload = if truncated {
            Bytes::copy_from_slice(&payload[..stored_len])
        } else {
            payload
        };
        let id = self.admit_row(
            RowKind::Message(MsgRow {
                node,
                topic: shared.unwrap_or_else(|| Arc::from(topic)),
                msg: Msg {
                    payload,
                    truncated,
                    original_size,
                    qos,
                    retain,
                    props: self.props_arc(props),
                    received_at: at,
                    protocol,
                },
                direction: Direction::Sent,
                status: Some(SendStatus::Sending),
                seq: 0,
                op: Some(op_id),
            }),
            cost,
            true,
        );
        // A repeated `op_id` points to the newest row.
        self.ops.insert(op_id, id);
        if retain {
            self.push_pending(PendingRetained {
                op_id,
                topic: Arc::from(topic),
                qos,
                delete: original_size == 0,
                until: expiry.and_then(|s| at.checked_add(Duration::from_secs(u64::from(s)))),
            });
        }
        Insert::Recorded(id)
    }

    fn push_pending(&mut self, p: PendingRetained) {
        if self.pending_retained.len() >= MAX_PENDING_RETAINED {
            self.pending_retained.pop_front();
        }
        self.pending_retained.push_back(p);
    }

    /// Remembers a QoS 1 delete of a retained message (an empty retained publish) that has no
    /// list row. Its acknowledgement changes the retained state as for a sent row.
    pub fn note_retained_clear(&mut self, op_id: u64, topic: &str) {
        self.push_pending(PendingRetained {
            op_id,
            topic: Arc::from(topic),
            qos: Qos::AtLeastOnce,
            delete: true,
            until: None,
        });
    }

    /// Changes the status of the sent message with this `op_id`. Returns false if the row is
    /// not in the list any more (or never was).
    pub fn set_send_status(&mut self, op_id: u64, status: SendStatus) -> bool {
        self.finish_retained(op_id, &status);
        let Some(&id) = self.ops.get(&op_id) else {
            return false;
        };
        let status = match status {
            SendStatus::Rejected(mut s) => {
                if s.len() > STATUS_MAX {
                    s.truncate(s.floor_char_boundary(STATUS_MAX));
                }
                // The row reserves STATUS_MAX bytes. A kept big buffer would be unaccounted.
                s.shrink_to_fit();
                SendStatus::Rejected(s)
            }
            other => other,
        };
        let front = self.front_id();
        let Some(row) =
            id.0.checked_sub(front)
                .and_then(|i| self.list.get_mut(usize::try_from(i).ok()?))
        else {
            return false;
        };
        let RowKind::Message(m) = &mut row.kind else {
            return false;
        };
        m.status = Some(status);
        true
    }

    /// Our own retained publish succeeds when the broker acknowledges it (QoS 1) or when it is
    /// written (QoS 0). A retained message with a payload is then held by the broker. An empty
    /// one deletes it. Any other end only forgets the publish. This needs no list row and no
    /// node.
    fn finish_retained(&mut self, op_id: u64, status: &SendStatus) {
        if matches!(status, SendStatus::Sending) {
            return;
        }
        let Some(i) = self.pending_retained.iter().position(|p| p.op_id == op_id) else {
            return;
        };
        let done = matches!(
            (status, self.pending_retained[i].qos),
            (SendStatus::Acknowledged, _) | (SendStatus::Sent, Qos::AtMostOnce)
        );
        // A QoS 1 publish is still open after "Sent": the acknowledgement comes later.
        if !done && matches!(status, SendStatus::Sent) {
            return;
        }
        let Some(p) = self.pending_retained.remove(i) else {
            return;
        };
        if !done {
            return;
        }
        let state = (!p.delete).then_some(Retained { until: p.until });
        if let Some(id) = self.find(&p.topic) {
            self.set_retained(id, state);
        }
        self.sent_retained.remove(&p.topic);
        if let Some(r) = state {
            self.sent_retained.insert(p.topic, r);
        }
    }

    /// Changes the retained state of a node, and what depends on it: the state at the pause, the
    /// expiry index and the "Retained only" filter of the tree. A new match shows at once. A
    /// lost match goes with a new scan in `work`, because a wide parent makes a removal slow.
    fn set_retained(&mut self, id: NodeId, state: Option<Retained>) {
        let n = &mut self.nodes[id.ix()];
        let old = n.retained;
        if self.paused && n.retained_was >> 1 != self.pause_rev {
            n.retained_was = self.pause_rev << 1 | u32::from(old.is_some());
        }
        n.retained = state;
        if let Some(t) = old.and_then(|r| r.until) {
            self.expiries.remove(&(t, id));
        }
        self.expiries
            .extend(state.and_then(|r| r.until).map(|t| (t, id)));
        if !self.tf.filter.retained_only || old.is_some() == state.is_some() {
            return;
        }
        if state.is_none() {
            self.rescan_due = true;
        } else if (self.scan == Scan::None || self.scan_alloc) && id.ix() < self.tree_cursor {
            self.tree_test(id);
        }
    }

    /// The retained state that a reader sees: the state at the pause while paused.
    fn retained_shown(&self, n: &Node) -> bool {
        if self.paused && n.retained_was >> 1 == self.pause_rev {
            n.retained_was & 1 == 1
        } else {
            n.retained.is_some()
        }
    }

    /// Ends the retained state of the topics whose message expired before `now` (at most
    /// `EXPIRE_MAX` in one call). Paused: does nothing, because the view is frozen.
    pub fn expire_retained(&mut self, now: SystemTime) {
        for _ in 0..EXPIRE_MAX {
            match self.next_retained_expiry() {
                Some(t) if t <= now => {}
                _ => return,
            }
            if let Some((_, id)) = self.expiries.pop_first() {
                self.set_retained(id, None);
            }
        }
    }

    /// The time when the next call of [`expire_retained`](Self::expire_retained) has work.
    /// `None` while paused, or if no retained message has an expiry.
    pub fn next_retained_expiry(&self) -> Option<SystemTime> {
        let first = self.expiries.first().filter(|_| !self.paused);
        first.map(|&(t, _)| t)
    }

    /// [`has_retained`](Self::has_retained) for a topic path: the node state, or our own
    /// acknowledged retained publish to a topic that has no node.
    pub fn has_retained_topic(&self, topic: &str) -> bool {
        self.has_retained_topic_at(topic, SystemTime::now())
    }

    pub fn has_retained_topic_at(&self, topic: &str, now: SystemTime) -> bool {
        self.find(topic)
            .is_some_and(|id| self.has_retained_at(id, now))
            || self
                .sent_retained
                .get(topic)
                .is_some_and(|r| r.until.is_none_or(|u| now < u))
    }

    /// True if the broker keeps a retained message for this topic, as far as this client knows:
    /// a retained message with a payload arrived, and no retained delete (an empty retained
    /// message, or our own acknowledged "clear") came after it. A message without the retain flag
    /// does not change this. The Message Expiry Interval of the retained message ends it.
    pub fn has_retained(&self, id: NodeId) -> bool {
        self.has_retained_at(id, SystemTime::now())
    }

    /// [`has_retained`](Self::has_retained) at a given time. The expiry is computed on read:
    /// there is no timer.
    pub fn has_retained_at(&self, id: NodeId, now: SystemTime) -> bool {
        self.live(id)
            .and_then(|n| n.retained)
            .is_some_and(|r| r.until.is_none_or(|t| now < t))
    }

    /// True if the topic has a child in the live tree (not the filtered or paused view).
    pub fn has_live_children(&self, id: NodeId) -> bool {
        self.live(id).is_some_and(|n| !n.children.is_empty())
    }

    /// The topics strictly below `id` that have a live retained message at `now`, depth first
    /// by name. The filter and Pause have no effect. O(nodes below `id`).
    // ponytail: one walk on a user click, not time-sliced. Slice it if a profile shows a stall.
    pub fn retained_below(&self, id: NodeId, now: SystemTime) -> Vec<String> {
        let mut topics = Vec::new();
        let Some(node) = self.live(id) else {
            return topics;
        };
        let mut stack: Vec<NodeId> = node.children.values().rev().copied().collect();
        while let Some(id) = stack.pop() {
            if self.has_retained_at(id, now) {
                topics.push(self.path(id));
            }
            if let Some(n) = self.live(id) {
                stack.extend(n.children.values().rev().copied());
            }
        }
        topics
    }

    /// Adds a "Reconnected" marker row to the list. The marker has a small fixed charge and it
    /// is not counted in `paused_new`. Returns `None` if even a marker does not fit.
    pub fn mark_reconnected(&mut self, at: SystemTime) -> Option<RowId> {
        if self.used() + ROW_OVERHEAD > self.hard_limit() {
            return None;
        }
        Some(self.admit_row(RowKind::Reconnected(at), ROW_OVERHEAD, false))
    }

    // ---------------------------------------------------------------------------------------
    // Tree view
    // ---------------------------------------------------------------------------------------

    /// The published rows, in display order (depth first, siblings in the active order). This
    /// is a read: it never publishes a pending change, so the keyboard and the other inputs see
    /// what the last render drew (plus the direct splices of user actions). A row can name a
    /// node that was removed since: use [`TopicStore::get`], which gives `None` for it.
    ///
    /// - No tree filter: only the rows below expanded nodes.
    /// - With a tree filter: the matches and their ancestors. The filter opens the ancestors,
    ///   so `expanded` of the nodes does not matter.
    /// - Paused: the frozen rows (at most `SNAPSHOT_MAX_ROWS`). Until the first snapshot is
    ///   complete (`has_work`), this shows the live rows, as if not paused.
    pub fn rows(&self) -> &[NodeId] {
        if self.paused && self.snap_pub {
            &self.snap_rows
        } else {
            &self.rows
        }
    }

    /// Publishes every pending change of the Tree and returns the rows. Only the render calls
    /// this, so the rows change only there. One call makes at most one pass over the rows:
    ///
    /// 1. A finished filter scan (or a complete new snapshot, while paused) swaps in its flags.
    /// 2. A rebuild walk, if the structure, the order or the flags changed. It leaves out every
    ///    removed or hidden node.
    /// 3. Else a removal pass, if the store removed a published node. It keeps the live and
    ///    visible rows in their order.
    ///
    /// A rebuild that the shift count asked for waits for a merge allocation that reserved its
    /// time (see [`TopicStore::walk_bound`]).
    pub fn publish(&mut self) -> &[NodeId] {
        self.publish_step(false)
    }

    /// Like [`publish`](Self::publish). With `step_ok`, a recency step (`order_dirty`) also runs:
    /// one rebuild walk in the recency order of the lists, in place. The caller sets `step_ok`
    /// when its gates are open and its interval has passed (see [`TopicStore::step_gap`]). A
    /// step never runs paused, and not while a walk waits for its reserved merge allocation.
    /// A rebuild for another reason (a sort or filter change, a walk of the shift count) also
    /// shows the live order, and ends the step.
    pub fn publish_step(&mut self, step_ok: bool) -> &[NodeId] {
        self.shifted = 0;
        if self.paused {
            if self.new_ready {
                self.new_ready = false;
                if self.new_rev == self.tree_rev {
                    self.install_snapshot();
                }
            }
        } else if self.scan == Scan::Done {
            self.swap_flags();
        }
        if self.paused && self.snap_pub {
            return &self.snap_rows;
        }
        if self.pinned() {
            return &self.rows;
        }
        let step = step_ok
            && self.order_dirty
            && self.sort.is_recent()
            && !self.paused
            && self.step_reserved
            && self.auto_walk != AutoWalk::Held;
        if (self.rows_dirty && self.auto_walk != AutoWalk::Held) || step {
            let t = Instant::now();
            let mut rows = std::mem::take(&mut self.rows);
            rows.clear();
            let visited = self.walk_rows(self.children_in(self.sort, None), &mut rows);
            self.rows = rows;
            let spent = t.elapsed();
            let ns = u64::try_from(spent.as_nanos()).unwrap_or(u64::MAX);
            self.walk_ns = (ns / visited.max(1) as u64).max(1);
            self.last_walk = spent;
            self.last_visited = visited;
            self.order_dirty = false;
            self.step_reserved = false;
            self.rows_dirty = false;
            self.rows_stale = false;
            self.auto_walk = AutoWalk::None;
            self.walks += 1;
        } else if self.rows_stale {
            let filtered = self.pub_filtered;
            let mut rows = std::mem::take(&mut self.rows);
            rows.retain(|&id| {
                self.live(id).is_some()
                    && (!filtered
                        || self.tree_flags.get(id.ix()).copied().unwrap_or(0) & T_VISIBLE != 0)
            });
            self.rows = rows;
            self.rows_stale = false;
        }
        &self.rows
    }

    /// The first of `ids` that has a row: its place in `ids` and its row index. A paused
    /// snapshot is scanned once for the whole set, not once for each id.
    pub fn first_row_of(&self, ids: &[NodeId]) -> Option<(usize, usize)> {
        let frozen = self.paused && self.snap_pub;
        // A recency order scans for each id (no key), so one scan of the rows does it for all.
        if frozen || self.rows_dirty || self.rows_stale || self.sort.is_recent() {
            let at: std::collections::HashMap<NodeId, usize> =
                ids.iter().enumerate().map(|(k, id)| (*id, k)).collect();
            let mut best: Option<(usize, usize)> = None;
            for (row, id) in self.rows().iter().enumerate() {
                let Some(&k) = at.get(id) else { continue };
                if !frozen && self.live(*id).is_none() {
                    continue;
                }
                if best.is_none_or(|b| (k, row) < b) {
                    best = Some((k, row));
                    if k == 0 {
                        break; // the highest priority: no later row can beat it
                    }
                }
            }
            return best;
        }
        ids.iter()
            .enumerate()
            .find_map(|(k, id)| Some((k, self.row_index(*id)?)))
    }

    /// A publication is on its way: a paused snapshot builds or waits for its render, or a
    /// filter scan runs. The Tree shows the old rows until then.
    pub fn publication_coming(&self) -> bool {
        self.scan == Scan::Run || (self.paused && (self.snap_job.is_some() || self.new_ready))
    }

    /// The index of a node in [`rows`](Self::rows), or `None` when the node is gone or has no
    /// row. The rows are in the active order, so this is a binary search (the comparator of the
    /// splices). A paused snapshot, or rows that wait for a rebuild, are scanned once instead.
    pub fn row_index(&self, id: NodeId) -> Option<usize> {
        let rows = self.rows();
        let scan = || rows.iter().position(|r| *r == id);
        // A removed node has no row, also in a snapshot (its entry would be a blank row).
        self.live(id)?;
        if self.paused && self.snap_pub {
            return scan();
        }
        match self.row_place(id) {
            Ok(i) if rows.get(i) == Some(&id) => Some(i),
            _ if self.rows_dirty || self.rows_stale => scan(),
            _ => None,
        }
    }

    /// The rows need a rebuild or a removal pass, or a result waits: the next render changes
    /// the Tree.
    pub fn pending_publish(&self) -> bool {
        // A published snapshot freezes the Tree: only a finished new snapshot changes it.
        if self.frozen() {
            return self.new_ready;
        }
        self.rows_dirty
            || self.rows_stale
            || (self.paused && self.new_ready)
            || (!self.paused && self.scan == Scan::Done)
    }

    /// An upper bound of the time of the rebuild walk that the next render does for the shift
    /// count of the splices: the measured time of one visited node times the live nodes (a walk
    /// cannot visit more). `None`: no such walk waits. The merge allocation keeps this time
    /// free, or the walk gets a frame of its own (see `navigator-app/src/ingest.rs`).
    pub fn walk_bound(&self) -> Option<Duration> {
        self.walk_bound_with(false)
    }

    /// Like [`walk_bound`](Self::walk_bound). With `step_ok` (the caller allows a recency step in
    /// the next render), a due step is a walk too, so the merge reserves its time. The caller
    /// must pass the same `step_ok` to `publish_step` in that render.
    pub fn walk_bound_with(&self, step_ok: bool) -> Option<Duration> {
        let step = step_ok && self.order_dirty && self.sort.is_recent() && !self.paused;
        ((self.auto_walk != AutoWalk::None || step) && !self.frozen())
            .then(|| Duration::from_nanos(self.walk_ns.saturating_mul(self.live_nodes as u64)))
    }

    /// An upper bound of the removal pass that the next render can do, because the eviction of
    /// the next merge removes rows (the measured time of one visited node times the published
    /// rows). `None`: no eviction is due and no pass waits. The merge keeps this time free too.
    pub fn sweep_bound(&self) -> Option<Duration> {
        (!self.frozen() && (self.rows_stale || self.mem_pending() || self.nodes_pending()))
            .then(|| Duration::from_nanos(self.walk_ns.saturating_mul(self.rows.len() as u64)))
    }

    /// True while a rebuild that the shift count asked for waits for the next merge allocation.
    /// The caller asks for one (a kick), so the walk does not wait for a message.
    pub fn walk_held(&self) -> bool {
        self.auto_walk == AutoWalk::Held && !self.frozen()
    }

    /// The Tree shows a published snapshot: `publish` never walks the rows (Resume rebuilds
    /// them), so no walk waits and no time is reserved for one.
    fn frozen(&self) -> bool {
        self.paused && (self.snap_pub || self.pinned())
    }

    /// Paused in a recency order: the first snapshot is not published yet (a failed or parked job keeps the pin). The rows stay as they
    /// are (no walk, no removal pass), so the copy is what was on screen.
    fn pinned(&self) -> bool {
        self.paused && self.pinned_rows
    }

    /// A recency step is due: the lists changed the order of the rows (or their members) since
    /// the last walk. A step runs only when the caller passes `step_ok` to
    /// [`publish_step`](Self::publish_step). This is not work (`has_work`): it needs no merge
    /// time, only a render.
    pub fn order_dirty(&self) -> bool {
        self.order_dirty && self.sort.is_recent()
    }

    /// The caller says whether the allocation that starts now keeps the time of a walk free (or
    /// gives the walk its own frame). Call it before the ingest of each allocation. A step that
    /// becomes due during the allocation waits for the next one (see `step_waiting`), and a
    /// later allocation with no reservation cancels the reservation.
    pub fn set_step_reserved(&mut self, on: bool) {
        self.step_reserved = on && self.order_dirty;
    }

    /// A recency step is due, but no merge allocation reserved its time yet: the caller asks
    /// for an allocation (a kick), so the step does not wait for a message. This is not work.
    pub fn step_waiting(&self) -> bool {
        self.order_dirty() && !self.step_reserved && !self.paused
    }

    /// Nodes that the last rebuild walk visited, also the hidden ones.
    pub fn last_walk_visited(&self) -> usize {
        self.last_visited
    }

    /// The view tells the store that the Tree is painted (its published rows are on screen).
    /// A new store (Clear) starts with false. Pause in a recency order copies the published rows
    /// only if this is true.
    pub fn set_tree_shown(&mut self, on: bool) {
        self.tree_shown = on;
    }

    /// The count of rebuild walks so far. The view compares it to see that a render walked.
    pub fn walks(&self) -> u64 {
        self.walks
    }

    /// The time of the last rebuild walk (a step or another rebuild).
    pub fn last_walk(&self) -> Duration {
        self.last_walk
    }

    /// The cost limit: the least time between two steps, 50 times the last walk. So steps take
    /// at most 2 % of the UI thread, also when the interval is shorter.
    pub fn step_gap(&self) -> Duration {
        self.last_walk.saturating_mul(50)
    }

    /// Tells the store the first row that is on screen. Pause in a recency sort takes the
    /// published rows around it (see `set_paused`). The view calls this after each publication.
    pub fn set_view_top(&mut self, row: usize) {
        self.view_top = row;
    }

    /// A user action or a new filter result changes the rows by a rebuild at the next render.
    fn dirty_now(&mut self) {
        self.rows_dirty = true;
        self.auto_walk = AutoWalk::None;
    }

    /// The filter scan of the current revision is complete: its flags become the published ones.
    fn swap_flags(&mut self) {
        if self.scan_rev == self.tree_rev {
            self.tree_flags = std::mem::take(&mut self.scan_flags);
            self.pub_filtered = self.tf.active;
            self.scan = Scan::None;
            self.scan_alloc = false;
            self.dirty_now();
        }
    }

    /// The new snapshot (complete, current revision) becomes the published one, with the flags of
    /// its filter. The old snapshot goes.
    fn install_snapshot(&mut self) {
        self.snap_rows = std::mem::take(&mut self.new_rows);
        self.snap = std::mem::take(&mut self.new_snap);
        self.snap_bytes = std::mem::take(&mut self.new_bytes);
        self.snap_pub = true;
        self.pinned_rows = false;
        self.pause_window = None;
        if std::mem::take(&mut self.restart_after) && self.scan != Scan::Done {
            self.reset_snapshot_walk();
        }
        if self.scan == Scan::Done {
            if self.new_scan {
                self.swap_flags();
            } else {
                // The rows and flags on screen are the published ones. The result of the scan
                // gets its own walk.
                self.reset_snapshot_walk();
            }
        }
    }

    /// The visible rows, built from the tree: O(visible rows). For tests.
    #[cfg(test)]
    fn rebuild_rows(&self) -> Vec<NodeId> {
        let mut rows = Vec::with_capacity(self.rows.len());
        self.walk_rows(self.children_in(self.sort, None), &mut rows);
        rows
    }

    /// A render in the next frame: the merge of that frame reserved the time of a waiting walk
    /// (`begin_batch`), and the render publishes. For tests.
    #[cfg(test)]
    fn shown(&mut self) -> &[NodeId] {
        self.begin_batch();
        self.publish()
    }

    /// The live rows after a rebuild, also while paused. For tests.
    #[cfg(test)]
    fn live_rows(&mut self) -> &[NodeId] {
        if self.rows_dirty {
            self.rows = self.rebuild_rows();
            self.rows_dirty = false;
            self.order_dirty = false;
            self.rows_stale = false;
            self.auto_walk = AutoWalk::None;
        }
        &self.rows
    }

    /// Adds the visible rows below one list of siblings, depth first.
    /// Returns the number of visited nodes (also the hidden ones).
    fn walk_rows(&self, first: Children<'_>, rows: &mut Vec<NodeId>) -> usize {
        let mut visited = 0;
        let filtered = self.pub_filtered;
        let flag = |id: NodeId| self.tree_flags.get(id.ix()).copied().unwrap_or(0);
        let mut stack = vec![first];
        while let Some(it) = stack.last_mut() {
            match it.next() {
                Some(id) => {
                    visited += 1;
                    if filtered && flag(id) & T_VISIBLE == 0 {
                        continue;
                    }
                    rows.push(id);
                    let n = &self.nodes[id.ix()];
                    let open = if filtered {
                        flag(id) & T_OPEN != 0
                    } else {
                        n.expanded
                    };
                    if open {
                        stack.push(self.children_in(self.sort, Some(id)));
                    }
                }
                None => {
                    stack.pop();
                }
            }
        }
        visited
    }

    /// The children of `parent` (`None`: the root) in the order `order`. Every walk of the
    /// tree uses this, so an expanded branch has the same order as a rebuild.
    fn children_in(&self, order: TreeSort, parent: Option<NodeId>) -> Children<'_> {
        let map = self.children_of(parent);
        let (head, tail) = match parent {
            None => (self.root_head, self.root_tail),
            Some(p) => (self.nodes[p.ix()].head, self.nodes[p.ix()].tail),
        };
        match order {
            TreeSort::NameAsc => Children::Name(map.values()),
            TreeSort::NameDesc => Children::NameRev(map.values().rev()),
            TreeSort::NewAtBottom => Children::Arrival {
                store: self,
                at: head,
                back: false,
            },
            TreeSort::NewAtTop => Children::Arrival {
                store: self,
                at: tail,
                back: true,
            },
            TreeSort::RecentFirst => Children::Recency {
                store: self,
                at: self.rends(parent).0,
                back: false,
            },
            TreeSort::RecentLast => Children::Recency {
                store: self,
                at: self.rends(parent).1,
                back: true,
            },
        }
    }

    /// The id of the node in slot `idx`, or `None` for `NIL`.
    fn id_of(&self, idx: u32) -> Option<NodeId> {
        (idx != NIL).then(|| NodeId {
            idx,
            generation: self.nodes[idx as usize].generation,
        })
    }

    fn set_ends(&mut self, parent: Option<NodeId>, head: Option<u32>, tail: Option<u32>) {
        let (h, t) = match parent {
            None => (&mut self.root_head, &mut self.root_tail),
            Some(p) => {
                let n = &mut self.nodes[p.ix()];
                (&mut n.head, &mut n.tail)
            }
        };
        if let Some(v) = head {
            *h = v;
        }
        if let Some(v) = tail {
            *t = v;
        }
    }

    /// Appends a new node to the arrival list of its siblings: O(1).
    fn link_tail(&mut self, parent: Option<NodeId>, id: NodeId) {
        let tail = match parent {
            None => self.root_tail,
            Some(p) => self.nodes[p.ix()].tail,
        };
        let n = &mut self.nodes[id.ix()];
        (n.prev, n.next) = (tail, NIL);
        if tail == NIL {
            self.set_ends(parent, Some(id.idx), Some(id.idx));
        } else {
            self.nodes[tail as usize].next = id.idx;
            self.set_ends(parent, None, Some(id.idx));
        }
    }

    /// Takes a node out of the arrival list of its siblings: O(1).
    fn unlink(&mut self, parent: Option<NodeId>, id: NodeId) {
        let (prev, next) = (self.nodes[id.ix()].prev, self.nodes[id.ix()].next);
        if prev == NIL {
            self.set_ends(parent, Some(next), None);
        } else {
            self.nodes[prev as usize].next = next;
        }
        if next == NIL {
            self.set_ends(parent, None, Some(prev));
        } else {
            self.nodes[next as usize].prev = prev;
        }
    }

    /// The first and the last child in the recency list of `parent`.
    fn rends(&self, parent: Option<NodeId>) -> (u32, u32) {
        match parent {
            None => (self.root_rhead, self.root_rtail),
            Some(p) => (self.nodes[p.ix()].rhead, self.nodes[p.ix()].rtail),
        }
    }

    fn set_rends(&mut self, parent: Option<NodeId>, head: Option<u32>, tail: Option<u32>) {
        let (h, t) = match parent {
            None => (&mut self.root_rhead, &mut self.root_rtail),
            Some(p) => {
                let n = &mut self.nodes[p.ix()];
                (&mut n.rhead, &mut n.rtail)
            }
        };
        if let Some(v) = head {
            *h = v;
        }
        if let Some(v) = tail {
            *t = v;
        }
    }

    /// Puts a node at the front of the recency list of its siblings: O(1).
    fn rlink_front(&mut self, parent: Option<NodeId>, id: NodeId) {
        let head = self.rends(parent).0;
        let n = &mut self.nodes[id.ix()];
        (n.rprev, n.rnext) = (NIL, head);
        if head == NIL {
            self.set_rends(parent, Some(id.idx), Some(id.idx));
        } else {
            self.nodes[head as usize].rprev = id.idx;
            self.set_rends(parent, Some(id.idx), None);
        }
    }

    /// Takes a node out of the recency list of its siblings: O(1).
    fn runlink(&mut self, parent: Option<NodeId>, id: NodeId) {
        let (prev, next) = (self.nodes[id.ix()].rprev, self.nodes[id.ix()].rnext);
        if prev == NIL {
            self.set_rends(parent, Some(next), None);
        } else {
            self.nodes[prev as usize].rnext = next;
        }
        if next == NIL {
            self.set_rends(parent, None, Some(prev));
        } else {
            self.nodes[next as usize].rprev = prev;
        }
    }

    /// Moves a node to the front of its siblings. Returns false (and changes no link) when it is
    /// the first one already.
    fn move_front(&mut self, parent: Option<NodeId>, id: NodeId) -> bool {
        if self.rends(parent).0 == id.idx {
            return false;
        }
        self.runlink(parent, id);
        self.rlink_front(parent, id);
        true
    }

    /// True if node `id` (a child of `parent`) is a published row, or can be one: its parent is
    /// open. A tree filter also needs the node to be visible.
    fn row_shown(&self, parent: Option<NodeId>, id: NodeId) -> bool {
        if self.pub_filtered {
            let flag = |n: NodeId| self.tree_flags.get(n.ix()).copied().unwrap_or(0);
            flag(id) & T_VISIBLE != 0 && parent.is_none_or(|p| flag(p) & T_OPEN != 0)
        } else {
            // The immediate parent only: a node below a collapsed ancestor is a rare, cheap
            // walk with no change (plan 6.2). No climb up the tree for each level.
            parent.is_none_or(|p| self.nodes[p.ix()].expanded)
        }
    }

    /// The arena capacity after `new_nodes` more nodes: free slots first, then pushes. It is the
    /// capacity that `insert` reserves, so the charge of the growth is known before it happens.
    fn arena_cap_after(&self, new_nodes: usize) -> usize {
        let cap = self.nodes.capacity();
        let need = self.nodes.len() + new_nodes.saturating_sub(self.free.len());
        if need <= cap { cap } else { need.max(cap * 2) }
    }

    /// The bytes of `born` and the arrival links in the arena slots that have no live node. A
    /// live node pays them in `NODE_OVERHEAD`.
    fn slack_bytes(&self) -> usize {
        (self.nodes.capacity() - self.live_nodes) * NODE_NEW_BYTES
    }

    /// Starts a merge batch. The count of rows that the splices moved starts again (see
    /// `shift_ok`). The app calls it at the start of each ingest allocation.
    pub fn begin_batch(&mut self) {
        self.shifted = 0;
        // This allocation reserved the time of a waiting walk. The next render does it.
        if self.auto_walk == AutoWalk::Held {
            self.auto_walk = AutoWalk::Due;
        }
    }

    /// A splice of the rows moves `moved` rows (a memmove of 8 bytes each). Returns false when
    /// the batch has moved more rows than there are rows: then the rows are dirty, and the next
    /// `rows` does one rebuild walk instead. So a batch costs at most about 2 x O(visible rows).
    fn shift_ok(&mut self, moved: usize) -> bool {
        self.shifted += moved;
        if self.shifted > self.rows.len() {
            if !self.rows_dirty {
                // An automatic walk: its time is reserved first (see `walk_bound`).
                self.auto_walk = AutoWalk::Held;
            }
            self.rows_dirty = true;
            return false;
        }
        true
    }

    /// True if the children of `parent` (`None`: the root) are on screen when `parent` is
    /// expanded: `parent` and all its ancestors are expanded. Without a tree filter only.
    fn children_shown(&self, parent: Option<NodeId>) -> bool {
        let mut cur = parent;
        while let Some(id) = cur {
            let n = &self.nodes[id.ix()];
            if !n.expanded {
                return false;
            }
            cur = n.parent;
        }
        true
    }

    /// Where row `a` goes, compared with row `b`, in the active order. The first level where
    /// the two paths differ decides, with the comparison of the siblings. A parent goes before
    /// its descendants, in every order.
    fn row_cmp(&self, a: NodeId, b: NodeId) -> Ordering {
        let (mut x, mut y) = (a, b);
        let (da, db) = (self.nodes[a.ix()].depth, self.nodes[b.ix()].depth);
        for _ in db..da {
            x = self.nodes[x.ix()].parent.unwrap_or(x);
        }
        for _ in da..db {
            y = self.nodes[y.ix()].parent.unwrap_or(y);
        }
        if x == y {
            return da.cmp(&db);
        }
        loop {
            let (px, py) = (self.nodes[x.ix()].parent, self.nodes[y.ix()].parent);
            match (px, py) {
                (Some(p), Some(q)) if p != q => (x, y) = (p, q),
                _ => break,
            }
        }
        self.sort
            .sibling_cmp(&self.nodes[x.ix()], &self.nodes[y.ix()])
    }

    /// Place of a node in `rows`, or the place where it would go. The rows are sorted by path,
    /// level by level (depth first, siblings in the active order), so this is a binary search.
    ///
    /// A recency order has no key, and the published rows can be older than the lists: the
    /// rows are scanned (a user action or a removal, O(visible rows)).
    // ponytail: a linear scan in a recency order. Keep the row index of each node if a scan of
    // 100 000 rows (about 100 us) matters.
    fn row_place(&self, id: NodeId) -> Result<usize, usize> {
        if self.sort.is_recent() {
            return self
                .rows
                .iter()
                .position(|r| *r == id)
                .ok_or(self.rows.len());
        }
        self.rows.binary_search_by(|r| self.row_cmp(*r, id))
    }

    /// Puts a new node into `rows` (no tree filter, `rows` is not dirty, its parent shows its
    /// children). O(log V) to find the place, and one memmove.
    fn splice_new_row(&mut self, id: NodeId) {
        match self.row_place(id) {
            Err(at) => {
                if self.shift_ok(self.rows.len() - at) {
                    self.rows.insert(at, id);
                }
            }
            Ok(_) => self.dirty_now(), // cannot happen: the node is new
        }
    }

    /// Changes `rows` for an expand or a collapse (no tree filter, `rows` is not dirty).
    /// Costs the size of the changed part, and one memmove.
    fn splice_toggle(&mut self, id: NodeId) {
        let n = &self.nodes[id.ix()];
        let (expanded, depth, parent) = (n.expanded, n.depth, n.parent);
        if !self.children_shown(parent) {
            return; // the node is not on screen, so its rows do not change
        }
        let Ok(at) = self.row_place(id) else {
            self.dirty_now(); // cannot happen: a shown node has a row
            return;
        };
        if expanded {
            if self.shift_ok(self.rows.len() - at - 1) {
                let mut below = Vec::new();
                self.walk_rows(self.children_in(self.sort, Some(id)), &mut below);
                self.rows.splice(at + 1..at + 1, below);
            } else {
                self.dirty_now(); // a user action: no wait for a merge
            }
        } else {
            // The end of the branch: the first live row that is not deeper. A stale id (a removed
            // node, or a reused slot) is skipped: its slot says nothing about the branch.
            let end = self.rows[at + 1..]
                .iter()
                .position(|r| self.live(*r).is_some_and(|n| n.depth <= depth))
                .map_or(self.rows.len(), |k| at + 1 + k);
            if self.shift_ok(self.rows.len() - end) {
                self.rows.drain(at + 1..end);
            } else {
                self.dirty_now();
            }
        }
    }

    /// Sets the order of the siblings in the Tree. The rows rebuild in one walk (at the next
    /// `rows`), so the rows and the comparison of the splices always agree. Paused: the order
    /// waits for Resume (see [`TopicStore::pending_tree_sort`]), so the frozen tree does not
    /// move.
    pub fn set_tree_sort(&mut self, order: TreeSort) {
        if self.paused {
            self.pending_sort = (order != self.sort).then_some(order);
            return;
        }
        self.pending_sort = None;
        if order != self.sort {
            self.sort = order;
            // The old rows stay on screen until the walk publishes, in a frame that the merge
            // reserved for it (see `walk_bound`).
            self.rows_dirty = true;
            self.auto_walk = AutoWalk::Held;
        }
    }

    /// The order of the siblings in the Tree now.
    pub fn tree_sort(&self) -> TreeSort {
        self.sort
    }

    /// Paused: the order that starts at Resume, if the user chose another one. The menu shows
    /// it with "(at Resume)".
    pub fn pending_tree_sort(&self) -> Option<TreeSort> {
        self.pending_sort
    }

    /// View of one node. `id` must come from this store since the last `clear`, or this panics.
    /// Use [`TopicStore::get`] for an id that can be stale.
    pub fn node(&self, id: NodeId) -> NodeView<'_> {
        self.get(id).expect("NodeId from this store")
    }

    /// View of one node, or `None` if `id` is unknown (for example from before `clear`).
    /// While paused and with a complete snapshot, the counts and the preview come from the
    /// snapshot (if the node is in it).
    pub fn get(&self, id: NodeId) -> Option<NodeView<'_>> {
        let n = self.live(id)?;
        let frozen = self.paused && self.snap_pub;
        let snap = if frozen { self.snap.get(&id) } else { None };
        let v = self.vals(id);
        let (has_children, expanded) = if self.pub_filtered {
            // The frozen tree reads the flags of the snapshot (see `T_SNAP_OPEN`).
            let bit = if frozen { T_SNAP_OPEN } else { T_OPEN };
            let open = self.tree_flags.get(id.ix()).copied().unwrap_or(0) & bit != 0;
            (open, open)
        } else if let Some(s) = snap {
            // The entry has the state of the snapshot: a new expansion shows with its rows.
            (s.has_children, s.expanded)
        } else if frozen {
            // The arrival head is the oldest child. A node with only newer children is a leaf
            // in the frozen tree.
            let has = n.head != NIL && self.nodes[n.head as usize].born <= self.born_cutoff;
            (has, has && n.expanded)
        } else {
            (!n.children.is_empty(), n.expanded)
        };
        Some(NodeView {
            id,
            name: &n.name,
            topic: &n.topic,
            depth: n.depth,
            has_children,
            expanded,
            fresh: v.fresh,
            msg_count: v.msg_count,
            subtree_msgs: v.subtree_msgs,
            subtree_topics: v.subtree_topics,
            retained: self.retained_shown(n),
            latest: v.latest,
            latest_seq: v.seq,
            preview: snap.map(|s| &*s.preview),
        })
    }

    /// Full topic path of a node, for example `factory/line1/temp`.
    /// An unknown id gives an empty string.
    pub fn path(&self, id: NodeId) -> String {
        self.live(id)
            .map_or_else(String::new, |n| n.topic.to_string())
    }

    /// Node of an exact topic path, if it exists.
    pub fn find(&self, topic: &str) -> Option<NodeId> {
        let mut cur = None;
        for part in topic.split('/') {
            cur = Some(*self.children_of(cur).get(part)?);
        }
        cur
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.live(id)?.parent
    }

    /// Expands or collapses a node. An unknown id is ignored.
    /// A tree filter ignores the flag until the filter is cleared. While paused, this starts a
    /// new snapshot (built by `work`). It shows the values of the pause.
    pub fn set_expanded(&mut self, id: NodeId, expanded: bool) {
        if let Some(n) = self.live_mut(id)
            && n.expanded != expanded
        {
            n.expanded = expanded;
            // A tree filter shows its own set of rows, so the flag does not change them.
            if self.pinned() {
                self.restart_after = true;
            } else if !self.pub_filtered && !self.rows_dirty {
                self.splice_toggle(id);
            }
            if self.paused {
                self.reset_snapshot_walk();
            }
        }
    }

    /// The newest messages of a topic, newest first (at most `history_len`).
    /// The store can evict history entries while the latest value stays, so this can be empty
    /// or shorter than `msg_count` when the memory budget is tight. The payload of an entry is
    /// at most `history_payload_max` bytes, so it can be shorter than `NodeView::latest`.
    /// An unknown id gives an empty iterator.
    pub fn history(&self, id: NodeId) -> impl DoubleEndedIterator<Item = &Msg> + '_ {
        self.history_seq(id).map(|(_, m)| m)
    }

    /// As [`TopicStore::history`], with the identity of each entry. The identity is unique in
    /// the store: two messages can have the same time and size, but not the same identity.
    pub fn history_seq(&self, id: NodeId) -> impl DoubleEndedIterator<Item = (u64, &Msg)> + '_ {
        // Paused: the entries of the pause only. A ring that overflows after the pause loses
        // its oldest entries (see `set_paused`).
        let cut = if self.paused {
            self.born_cutoff
        } else {
            u64::MAX
        };
        self.live(id).into_iter().flat_map(move |n| {
            n.history
                .iter()
                .rev()
                .filter(move |h| h.seq <= cut)
                .map(|h| (h.seq, &h.msg))
        })
    }

    // ---------------------------------------------------------------------------------------
    // List view
    // ---------------------------------------------------------------------------------------

    /// Number of rows of the list view. The view has the filter and the pause applied.
    /// Paused: the frozen rows that the store still has, plus the removed rows, plus one marker
    /// row if the store removed any.
    pub fn list_len(&self) -> usize {
        let present = self.view_present();
        if self.paused && !self.removed.is_empty() {
            present + self.removed.len() + 1
        } else {
            present
        }
    }

    /// Row `i` of the list view. `i = 0` is the newest row. `None` if `i` is out of range.
    /// The view can change after each call that takes `&mut self`.
    pub fn list_row(&self, i: usize) -> Option<RowView<'_>> {
        let present = self.view_present();
        if i < present {
            return self.row(self.view_id(i, present)).map(|r| self.view_of(r));
        }
        if !self.paused || self.removed.is_empty() {
            return None;
        }
        let j = i - present;
        if j == 0 {
            return Some(RowView::RemovedMarker);
        }
        let k = self.removed.len().checked_sub(j)?;
        Some(RowView::Removed {
            id: self.removed[k],
        })
    }

    /// The view of a row. A node that the store removed shows as `None`.
    fn view_of<'a>(&self, row: &'a Row) -> RowView<'a> {
        let mut view = row.view();
        if let RowView::Message { node, .. } = &mut view {
            *node = node.filter(|&n| self.live(n).is_some());
        }
        view
    }

    /// The current send status of a sent row, by id. It does not depend on the list filter or
    /// on a pause: a row that a filter hides still has its status. `None`: the row is gone or
    /// it is not a sent message.
    pub fn row_send_status(&self, id: RowId) -> Option<&SendStatus> {
        match self.row(id).map(Row::view)? {
            RowView::Message { status, .. } => status,
            _ => None,
        }
    }

    /// True if the store removed the row (memory budget, list cap or `clear`): its id is older
    /// than the oldest row that the store keeps. False if the row is still in the list, even if
    /// a filter hides it, and for an id that the store has not issued yet. Paused: a row that is
    /// in the frozen list and that the store removed shows as `RowView::Removed`, and this is
    /// true for it.
    pub fn row_evicted(&self, id: RowId) -> bool {
        id.0 < self.front_id()
    }

    /// Index of a row in the list view (as for `list_row`), or `None` if the view does not
    /// have the row. Paused: a removed row still has its place.
    pub fn list_index_of(&self, id: RowId) -> Option<usize> {
        let present = self.view_present();
        let pos = if self.lf.active {
            self.matched.binary_search(&id).ok()
        } else {
            id.0.checked_sub(self.front_id())
                .and_then(|p| usize::try_from(p).ok())
        };
        if let Some(p) = pos
            && p < present
        {
            return Some(present - 1 - p);
        }
        if self.paused {
            let k = self.removed.binary_search(&id).ok()?;
            return Some(present + 1 + (self.removed.len() - 1 - k));
        }
        None
    }

    /// Sets the list filter. A new filter starts a rebuild (see `work`). Until the rebuild is
    /// complete, the view shows the matches among the newest rows. The filter generation changes.
    /// While paused, the list cutoff moves to now. The frozen tree keeps the topics of the pause
    /// (see `set_paused`).
    pub fn set_list_filter(&mut self, filter: ListFilter) {
        if filter == self.lf.filter {
            return;
        }
        self.lf = ListFilterState::new(filter);
        self.filter_gen += 1;
        self.matched = VecDeque::new();
        self.scanning = self.lf.active;
        self.scan_below = self.next_row;
        self.watched_new = 0;
        self.restart_baseline();
    }

    pub fn list_filter(&self) -> &ListFilter {
        &self.lf.filter
    }

    /// Sets the tree filter. A new filter starts a scan (see `work`). Until the scan is complete,
    /// the Tree keeps its rows and flags: the next render after the scan publishes both. A new
    /// filter during a scan starts a new scan, and the old one never publishes. The filter
    /// generation changes. While paused, the list cutoff moves to now. The frozen tree keeps the topics of
    /// the pause.
    pub fn set_tree_filter(&mut self, filter: TreeFilter) {
        if filter == self.tf.filter {
            return;
        }
        self.tf = TreeFilterState {
            needle: Needle::new(&filter.text),
            show: filter.show_only.as_deref().and_then(topic::Filter::new),
            active: !filter.text.is_empty() || filter.show_only.is_some() || filter.retained_only,
            filter,
        };
        self.filter_gen += 1;
        self.start_scan();
        self.snap_job = None;
        self.drop_new_snapshot();
        self.snap_parked = false;
        self.restart_baseline();
    }

    /// Starts a scan for the filter in `tf`.
    fn start_scan(&mut self) {
        self.rescan_due = false;
        self.tree_rev += 1;
        // The published flags and rows stay until the scan of this revision is complete. A
        // result of an older revision (a scan, or a paused snapshot) never publishes.
        self.scan_flags = Vec::new();
        self.scan_alloc = false;
        self.scan_rev = self.tree_rev;
        self.tree_cursor = 0;
        self.scan = if self.tf.active {
            Scan::Run
        } else {
            // No filter: there are no flags to scan. The next render publishes this.
            Scan::Done
        };
    }

    /// A match of "Retained only" is old, and a new scan can start. A running scan ends first, so
    /// a stream of deletes cannot stop its result. While paused the view is frozen: the scan
    /// waits for Resume.
    fn rescan_ready(&self) -> bool {
        self.rescan_due && self.scan == Scan::None && !self.paused
    }

    pub fn tree_filter(&self) -> &TreeFilter {
        &self.tf.filter
    }

    /// Counts the filter changes (list and tree). The UI can use it to see that the view changed.
    pub fn filter_generation(&self) -> u64 {
        self.filter_gen
    }

    // ---------------------------------------------------------------------------------------
    // Work
    // ---------------------------------------------------------------------------------------

    /// True while the used bytes are above the memory budget (eviction is due).
    pub fn over_budget(&self) -> bool {
        self.used() > self.limits.budget
    }

    /// True while `work` has something to do (a filter rebuild, a snapshot, or the list is above
    /// its cap).
    pub fn has_work(&self) -> bool {
        self.mem_pending()
            || self.nodes_pending()
            || self.scanning
            || self.snap_job.is_some()
            || self.scan == Scan::Run
            || self.rescan_ready()
            || self.list.len() > self.list_cap()
    }

    /// Does background work until `deadline`: eviction, the tree filter rebuild, the snapshot of
    /// the tree (paused), the list filter rebuild and the removal of rows above the cap (after a
    /// pause). Returns true while work remains.
    ///
    /// One round is one step of one task (at most 32 items, 16 for the snapshot). A step takes
    /// some microseconds and never depends on the size of the store. Every call does round 1 (an
    /// eviction step, if one is due) and round 2 (a tree filter rebuild step, if one is due),
    /// also when `deadline` has passed already. So neither task starves the other. If both have
    /// nothing to do, the call does one step of another task, so that repeated calls always make
    /// progress. Then the call does rounds until `deadline`. Near a limit (more than 12.5% over
    /// the budget, or a full node cap) it evicts first. Otherwise it alternates between eviction
    /// and rebuild. The UI should not call it after its frame budget is used.
    pub fn work(&mut self, deadline: Instant) -> bool {
        let evicted = self.evict_round();
        let rebuilt = self.tree_round();
        if !evicted && !rebuilt {
            self.other_round();
        }
        let mut rebuild_turn = false;
        loop {
            if !self.has_work() {
                return false;
            }
            if Instant::now() >= deadline {
                return true;
            }
            let urgent =
                self.used() > self.limits.budget + self.limits.budget / 8 || self.nodes_pending();
            let did = (rebuild_turn && !urgent && self.tree_round())
                || self.evict_round()
                || self.tree_round();
            if !did {
                self.other_round();
            }
            rebuild_turn = !rebuild_turn;
        }
    }

    /// One eviction step. Returns false if none is due.
    fn evict_round(&mut self) -> bool {
        if self.mem_pending() {
            self.evict_step(WORK_CHUNK);
        } else if self.nodes_pending() {
            self.evict_nodes_step(NODE_CHUNK);
        } else {
            return false;
        }
        true
    }

    /// One tree filter rebuild step. Returns false if none is due.
    fn tree_round(&mut self) -> bool {
        if self.rescan_ready() {
            self.start_scan();
        }
        if self.scan != Scan::Run {
            return false;
        }
        if self.scan_alloc || self.reserve_scan() {
            self.tree_step(WORK_CHUNK);
        }
        true
    }

    /// Reserves the bytes of `scan_flags` (one for each arena slot) against the budget, and
    /// allocates them. Maintenance makes room first, a few items in each call. If nothing is
    /// left to evict, the scan parks: it is not work until a budget change, Clear or Resume,
    /// and the published filter stays. Returns true when the buffer is allocated.
    fn reserve_scan(&mut self) -> bool {
        let cap = self.nodes.capacity();
        for _ in 0..WORK_CHUNK {
            if self.used() + cap <= self.limits.budget {
                let mut flags = Vec::with_capacity(cap);
                flags.resize(self.nodes.len(), 0);
                self.scan_flags = flags;
                self.scan_alloc = true;
                self.tree_cursor = 0;
                return true;
            }
            if !self.evict_one() {
                if self.nodes_pending() {
                    // The node eviction (in `work`) frees room: try again in the next round.
                    return false;
                }
                self.scan = Scan::Parked;
                if self.paused {
                    // An expansion during the scan waited for its end: show it from the
                    // published view now.
                    self.reset_snapshot_walk();
                }
                return false;
            }
        }
        false
    }

    /// One step of the snapshot, the list rebuild or the row trim.
    fn other_round(&mut self) {
        if self.snap_job.is_some() {
            self.snap_step(SNAP_CHUNK);
        } else if self.scanning {
            self.list_step(WORK_CHUNK);
        } else {
            self.trim_rows(WORK_CHUNK);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Pause
    // ---------------------------------------------------------------------------------------

    /// Freezes (true) or unfreezes (false) the list view and the tree view.
    ///
    /// - The list view stays at the rows that were in it at the moment of the call. The store
    ///   removes a row only because of the memory budget (or after 10 times `list_len`). Such a
    ///   row shows as `RowView::Removed`, and one `RowView::RemovedMarker` shows too.
    /// - The tree view uses a snapshot of its rows with the counts and a short preview. The
    ///   snapshot is charged to the budget. This call only starts the snapshot: `work` builds it
    ///   in small steps (`has_work` is true until it is complete). Until then the tree shows the
    ///   live rows. The snapshot has the nodes that existed at the call, with their counts and
    ///   latest values at the call. The store copies the values of a node before its first
    ///   change (`cow`), so `get`, the snapshot and `history_seq` show the pause. The copies
    ///   are charged to the budget. A history ring that overflows after the pause loses its
    ///   oldest entries.
    /// - `paused_new` counts the new messages.
    /// - Ingest goes on inside the budget.
    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            // 31 bits, and never 0.
            self.pause_rev = self.pause_rev % (u32::MAX >> 1) + 1;
            self.start_snapshot();
        } else {
            self.removed = Vec::new();
            self.snap_rows = Vec::new();
            self.snap = HashMap::new();
            self.snap_bytes = 0;
            self.frozen = HashMap::new();
            self.frozen_bytes = 0;
            self.snap_pub = false;
            self.snap_job = None;
            self.snap_parked = false;
            self.pinned_rows = false;
            self.restart_after = false;
            self.pause_window = None;
            self.drop_new_snapshot();
            if self.scan == Scan::Parked {
                self.scan = Scan::Run;
            }
            self.dirty_now();
            self.stuck_mem = false;
            if let Some(order) = self.pending_sort.take() {
                self.sort = order;
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Paused: the number of messages (received and sent) that the store admitted since the
    /// pause, or since the last filter change, and that match the list filter. It also counts
    /// the messages that the store removed later. It does not count drops and markers.
    pub fn paused_new(&self) -> u64 {
        self.paused_new
    }

    /// Starts or stops the count of new list rows (for "Jump to newest"). Both calls set the
    /// count to 0. Unlike `paused_new`, it counts also when the store is not paused.
    pub fn watch_new(&mut self, on: bool) {
        self.watch_new = on;
        self.watched_new = 0;
    }

    /// The messages (received and sent) that the store admitted since `watch_new(true)`, or
    /// since the last list filter change, and that match the list filter. It also counts the
    /// messages that the store removed later. It does not count drops and markers.
    pub fn watched_new(&self) -> u64 {
        self.watched_new
    }

    // ---------------------------------------------------------------------------------------
    // Subscription colours
    // ---------------------------------------------------------------------------------------

    /// Sets the subscription filters, in the order of the subscription list. This clears the
    /// colours (not when the list is the same). Invalid filters match nothing. The filters are
    /// checked and indexed once here, so a lookup does not depend on their number.
    pub fn set_subscriptions(&mut self, filters: Vec<String>) {
        if filters == self.subs.raw {
            return;
        }
        self.subs = SubIndex::new(filters);
        self.sub_rev = self.sub_rev.wrapping_add(1).max(1);
    }

    /// Index of the first subscription that matches the topic of the node. The result is cached
    /// for each node until the subscriptions change. Call it for visible rows only.
    /// An unknown node gives `None`.
    pub fn colour_of(&mut self, node: NodeId) -> Option<usize> {
        let rev = self.sub_rev;
        let subs = &self.subs;
        let n = self
            .nodes
            .get_mut(node.ix())
            .filter(|n| n.live && n.generation == node.generation)?;
        if n.colour_rev != rev {
            n.colour_rev = rev;
            n.colour_idx = subs
                .first_match(&n.topic)
                .map_or(NO_COLOUR, |i| u32::try_from(i).unwrap_or(NO_COLOUR));
        }
        (n.colour_idx != NO_COLOUR).then_some(n.colour_idx as usize)
    }

    /// Like `colour_of`, for a topic without a node (a sent message). It is not cached.
    pub fn colour_of_topic(&self, topic: &str) -> Option<usize> {
        self.subs.first_match(topic)
    }

    // ---------------------------------------------------------------------------------------

    pub fn stats(&self) -> StoreStats {
        StoreStats {
            topics: self.live_nodes,
            messages: self.messages,
            used_bytes: self.used(),
            topic_drops: self.topic_drops,
            drops: self.drops,
            history_bytes: self.hist_bytes,
            list_rows: self.list.len(),
            list_bytes: self.list_bytes,
            list_drops: self.list_drops,
        }
    }

    /// Puts a node into a free slot, or into a new one. The generation of a reused slot was
    /// raised when it was freed. Paused too: the frozen tree knows a node by its slot and its
    /// generation, and it skips a node with a `born` above the cutoff of the pause.
    fn alloc(&mut self, mut node: Node) -> NodeId {
        self.live_nodes += 1;
        if let Some(idx) = self.free.pop() {
            node.generation = self.nodes[idx as usize].generation;
            let id = NodeId {
                idx,
                generation: node.generation,
            };
            self.nodes[idx as usize] = node;
            return id;
        }
        // `topic_cap` is at most `u32::MAX`, and a slot is never freed without a node before it.
        let idx = self.nodes.len() as u32;
        self.nodes.push(node);
        NodeId { idx, generation: 0 }
    }

    /// The node with this id, if it is still in the store.
    fn live(&self, id: NodeId) -> Option<&Node> {
        self.nodes
            .get(id.ix())
            .filter(|n| n.live && n.generation == id.generation)
    }

    fn live_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes
            .get_mut(id.ix())
            .filter(|n| n.live && n.generation == id.generation)
    }

    /// The id of the node in slot `i`, if the slot is in use.
    fn id_at(&self, i: usize) -> Option<NodeId> {
        let n = self.nodes.get(i)?;
        n.live.then_some(NodeId {
            idx: i as u32,
            generation: n.generation,
        })
    }

    /// `None` is the virtual root.
    fn children_of(&self, id: Option<NodeId>) -> &BTreeMap<Box<str>, NodeId> {
        match id {
            None => &self.roots,
            Some(id) => &self.nodes[id.ix()].children,
        }
    }

    /// All charged bytes.
    fn used(&self) -> usize {
        self.fixed() + self.latest_bytes + self.hist_bytes + self.list_bytes
    }

    /// Charged bytes that the store cannot evict.
    fn fixed(&self) -> usize {
        self.node_bytes
            + self.slack_bytes()
            + self.snap_bytes
            + self.frozen_bytes
            + self.new_bytes
            + self.scan_flags.capacity()
            + self.tree_flags.capacity()
            + self.removed.len() * size_of::<RowId>()
    }

    /// Sets a new memory budget at once (clamped to [`BUDGET_MIN`]..=[`BUDGET_MAX`]) and returns
    /// the value that is in use. The node budget becomes a quarter of it.
    ///
    /// A lower budget evicts nothing here. It changes the targets: `has_work` becomes true, and
    /// [`TopicStore::work`] brings the memory down in time slices. Until then the memory can be
    /// above the budget (the insert drops a message only above the hard ceiling, which also
    /// moves). A higher budget needs no work.
    pub fn set_budget(&mut self, bytes: usize) -> usize {
        let budget = bytes.clamp(BUDGET_MIN, BUDGET_MAX);
        self.limits.budget = budget;
        self.limits.node_budget = budget / 4;
        self.stuck_mem = false;
        self.stuck_nodes = false;
        // A budget change is a retry for a parked scan and a parked snapshot restart.
        if self.scan == Scan::Parked {
            self.scan = Scan::Run;
        }
        if self.snap_parked {
            self.snap_parked = false;
            if self.paused {
                self.reset_snapshot_walk();
            }
        }
        budget
    }

    /// The memory budget in use.
    pub fn budget(&self) -> usize {
        self.limits.budget
    }

    /// The hard ceiling of the memory: the budget plus a quarter. An insert above it is dropped.
    /// The budget itself is the target of the batch eviction in [`TopicStore::work`].
    pub fn hard_limit(&self) -> usize {
        self.limits.budget + self.limits.budget / 4
    }

    /// Low watermark of the batch eviction: it stops here, so the next evictions come later.
    fn low_mark(&self) -> usize {
        self.limits.budget - self.limits.budget / 10
    }

    /// Data eviction is needed: used bytes are above the budget, or a batch is running.
    fn mem_pending(&self) -> bool {
        !self.stuck_mem && (self.evicting || self.used() > self.limits.budget)
    }

    /// One step of the data eviction: at most `n` items, oldest first, down to the low
    /// watermark. It goes on in the next call while `mem_pending`.
    fn evict_step(&mut self, n: usize) {
        self.evicting = true;
        let low = self.low_mark();
        for _ in 0..n {
            if self.used() <= low {
                self.evicting = false;
                return;
            }
            if !self.evict_one() {
                // Nothing left that can go (the rest is fixed).
                self.evicting = false;
                self.stuck_mem = self.used() > self.limits.budget;
                return;
            }
        }
    }

    /// Node eviction is needed: nodes or node bytes reached the high mark (95 % of their cap),
    /// or a batch is running. Not while paused: the frozen views hold node ids.
    fn nodes_pending(&self) -> bool {
        if self.paused || self.stuck_nodes {
            return false;
        }
        let (count_high, _) = marks(self.limits.topic_cap);
        let (bytes_high, _) = marks(self.limits.node_budget);
        self.evicting_nodes || self.live_nodes >= count_high || self.node_bytes >= bytes_high
    }

    /// One step of the node eviction: removes at most `n` idle leaves (and the empty parents
    /// above them), least recently updated first, down to 90 % of the caps.
    fn evict_nodes_step(&mut self, n: usize) {
        self.evicting_nodes = true;
        let (_, count_low) = marks(self.limits.topic_cap);
        let (_, bytes_low) = marks(self.limits.node_budget);
        for _ in 0..n {
            if self.live_nodes <= count_low && self.node_bytes <= bytes_low {
                self.evicting_nodes = false;
                return;
            }
            let victim = self.touch.values().copied().find(|&id| {
                let n = &self.nodes[id.ix()];
                // A node that is open, or that waits for the end of our own retained publish.
                !n.expanded && !self.pending_retained.iter().any(|p| p.topic == n.topic)
            });
            let Some(id) = victim else {
                self.evicting_nodes = false;
                self.stuck_nodes = true;
                return;
            };
            self.remove_leaf(id);
        }
    }

    // ponytail: list rows keep the topic `Arc` of a removed node, and nothing charges for it
    // (at most one topic of up to 64 KiB for each row). The budget is an estimate, not a strict
    // bound. Charge the row for its topic if this ever matters.
    /// Removes a leaf node, and then each parent that has no child and no message. The list rows
    /// keep their topic text but lose the node (`RowView::Message::node` is `None`). Counts of
    /// the ancestors drop by the counts of the node. `messages` (the total) does not change.
    fn remove_leaf(&mut self, mut id: NodeId) {
        loop {
            let parent = self.nodes[id.ix()].parent;
            self.unlink(parent, id);
            self.runlink(parent, id);
            // The rows first: the place of the node is found by its path.
            // The published rows and flags first. The next render leaves the node out (a rebuild
            // or a removal pass), so a removed node never stays published.
            let mut was_visible = false;
            if self.pub_filtered {
                was_visible = self.tree_flags[id.ix()] & T_VISIBLE != 0;
                self.rows_stale |= was_visible;
                self.order_dirty |= was_visible && self.sort.is_recent();
                self.tree_flags[id.ix()] = 0;
            } else if !self.rows_dirty && self.children_shown(parent) && self.sort.is_recent() {
                // No splice in a recency order: the removal pass drops the row, and a step
                // follows.
                self.rows_stale = true;
                self.order_dirty = true;
            } else if !self.rows_dirty && self.children_shown(parent) {
                match self.row_place(id) {
                    Ok(at) => {
                        if self.shift_ok(self.rows.len() - at - 1) {
                            self.rows.remove(at);
                        } else {
                            // The rebuild waits: the removal pass drops the node meanwhile.
                            self.rows_stale = true;
                        }
                    }
                    Err(_) => self.dirty_now(),
                }
            } else if self.rows_dirty {
                // A rebuild is due but can wait: the removal pass drops the node meanwhile.
                self.rows_stale = true;
            }
            // The flags of a running scan, for the filter that is not published yet.
            let mut scan_visible = false;
            if self.scan != Scan::None && self.scan_alloc && self.tf.active {
                scan_visible = self.scan_flags[id.ix()] & T_VISIBLE != 0;
                self.scan_flags[id.ix()] = 0;
            }
            let n = &mut self.nodes[id.ix()];
            let name = std::mem::take(&mut n.name);
            let topic = std::mem::replace(&mut n.topic, Arc::clone(&self.empty));
            let (msgs, had_msg) = (n.subtree_msgs, n.msg_count > 0);
            let cost = n.latest.take().as_ref().map_or(0, msg_cost);
            if cost > 0 {
                self.order.remove(&n.seq);
                self.latest_bytes -= cost;
            }
            for e in n.history.drain(..) {
                self.hist_order.remove(&e.seq);
                self.hist_bytes -= e.charge;
            }
            self.touch.remove(&n.touch);
            if let Some(t) = n.retained.and_then(|r| r.until) {
                self.expiries.remove(&(t, id));
            }
            *n = Node {
                name: Box::default(),
                topic: Arc::clone(&self.empty),
                parent: None,
                depth: 0,
                children: BTreeMap::new(),
                expanded: false,
                msg_count: 0,
                subtree_msgs: 0,
                subtree_topics: 0,
                latest: None,
                seq: 0,
                history: VecDeque::new(),
                colour_rev: 0,
                colour_idx: NO_COLOUR,
                retained: None,
                retained_was: 0,
                generation: n.generation.wrapping_add(1),
                live: false,
                touch: 0,
                fresh: 0,
                rseq: 0,
                born: 0,
                prev: NIL,
                next: NIL,
                head: NIL,
                tail: NIL,
                rprev: NIL,
                rnext: NIL,
                rhead: NIL,
                rtail: NIL,
            };
            self.node_bytes -= node_cost(name.len(), topic.len());
            self.free.push(id.idx);
            self.live_nodes -= 1;
            let mut up = parent;
            match parent {
                None => self.roots.remove(&*name),
                Some(p) => self.nodes[p.ix()].children.remove(&*name),
            };
            while let Some(a) = up {
                let n = &mut self.nodes[a.ix()];
                n.subtree_msgs -= msgs;
                if had_msg {
                    n.subtree_topics -= 1;
                }
                up = n.parent;
            }
            // With a tree filter, an ancestor that was open only for this node closes again. The
            // walk stops at the first ancestor that stays open. The open flag comes from the
            // visible children only: an ancestor that matches by itself stays visible, with no
            // chevron.
            // ponytail: the check scans the children of such an ancestor (it stops at the first
            // visible one). A very wide parent with no visible child is one long scan.
            if was_visible {
                close_ancestors(&self.nodes, &mut self.tree_flags, parent);
            }
            if scan_visible {
                close_ancestors(&self.nodes, &mut self.scan_flags, parent);
            }
            let Some(p) = parent else { return };
            let pn = &self.nodes[p.ix()];
            if !pn.children.is_empty() {
                return;
            }
            if pn.msg_count > 0 {
                // The parent has a message of its own and is a leaf now.
                self.touch.insert(pn.touch, p);
                return;
            }
            id = p; // an empty structure node: it goes too
        }
    }

    /// Evicts one item. The order: oldest history entry, oldest list row, oldest latest payload.
    fn evict_one(&mut self) -> bool {
        self.evict_history() || self.pop_row(true) || self.evict_latest()
    }

    /// Removes the oldest history entry of all topics. It is the front of one ring.
    fn evict_history(&mut self) -> bool {
        let Some((seq, id)) = self.hist_order.pop_first() else {
            return false;
        };
        if let Some(e) = self.nodes[id.ix()].history.pop_front() {
            debug_assert_eq!(e.seq, seq);
            self.hist_bytes -= e.charge;
        }
        true
    }

    /// Takes the bytes of the latest value of a node out of the accounting.
    /// The caller replaces the value right after.
    fn release(&mut self, id: NodeId) {
        let n = &self.nodes[id.ix()];
        let cost = n.latest.as_ref().map_or(0, msg_cost);
        if cost > 0 {
            self.order.remove(&n.seq);
            self.latest_bytes -= cost;
        }
    }

    /// Empty props share one `Arc`, so a message without properties holds no extra block.
    fn props_arc(&self, props: MsgProps) -> Arc<MsgProps> {
        if props == MsgProps::default() {
            Arc::clone(&self.empty_props)
        } else {
            Arc::new(props)
        }
    }

    /// Paused: keeps the values of a node before the first change after the pause. Only a node
    /// that existed at the pause needs a copy. `latest_goes`: the change replaces or empties the
    /// latest value, so the copy keeps the message alive and charges it from now on (a copy
    /// holds a charge of its own exactly when its `seq` differs from the `seq` of the node).
    /// Every write to the counts, `fresh`, `latest` or `seq` of a node calls this first. The
    /// memory eviction does not: while paused it takes only values newer than the pause.
    fn cow(&mut self, id: NodeId, latest_goes: bool) {
        let n = &self.nodes[id.ix()];
        // An entry exists when `rseq` is above the cutoff. Only a change of `latest` can still
        // need work then.
        if !self.paused || n.born > self.born_cutoff || (!latest_goes && n.rseq > self.born_cutoff)
        {
            return;
        }
        let bytes = &mut self.frozen_bytes;
        let e = self.frozen.entry(id).or_insert_with(|| {
            *bytes += FROZEN_OVERHEAD;
            Frozen {
                fresh: n.fresh,
                msg_count: n.msg_count,
                subtree_msgs: n.subtree_msgs,
                subtree_topics: n.subtree_topics,
                seq: n.seq,
                rseq: n.rseq,
                latest: n.latest.clone(),
            }
        });
        if latest_goes
            && e.seq == n.seq
            && let Some(m) = &e.latest
        {
            *bytes += msg_cost(m);
        }
    }

    /// The values of a node that a reader sees: the pause-time values while paused.
    ///
    /// Invariant: while paused, a node with `born <= born_cutoff` has an entry exactly when its
    /// `rseq` is above `born_cutoff` (`cow` runs in `insert` before it sets `rseq`, and no other
    /// write to these values makes a copy). So an unchanged node needs no lookup.
    fn vals(&self, id: NodeId) -> Vals<'_> {
        let n = &self.nodes[id.ix()];
        let entry = (self.paused && n.rseq > self.born_cutoff)
            .then(|| self.frozen.get(&id))
            .flatten();
        match entry {
            Some(f) => Vals {
                fresh: f.fresh,
                msg_count: f.msg_count,
                subtree_msgs: f.subtree_msgs,
                subtree_topics: f.subtree_topics,
                seq: f.seq,
                rseq: f.rseq,
                latest: f.latest.as_ref(),
            },
            None => Vals {
                fresh: n.fresh,
                msg_count: n.msg_count,
                subtree_msgs: n.subtree_msgs,
                subtree_topics: n.subtree_topics,
                seq: n.seq,
                rseq: n.rseq,
                latest: n.latest.as_ref(),
            },
        }
    }

    /// Empties the oldest non-empty latest value. Returns false if there is nothing to evict.
    /// Paused: only a value newer than the pause goes. A value of the pause stays, because a
    /// copy of it would cost more memory, not less.
    fn evict_latest(&mut self) -> bool {
        let first = if self.paused {
            self.order
                .range(self.born_cutoff + 1..)
                .next()
                .map(|(&k, _)| k)
        } else {
            self.order.keys().next().copied()
        };
        let Some(id) = first.and_then(|k| self.order.remove(&k)) else {
            return false;
        };
        self.seq += 1;
        self.nodes[id.ix()].seq = self.seq;
        if let Some(m) = self.nodes[id.ix()].latest.as_mut() {
            self.latest_bytes -= msg_cost(m);
            m.payload = Bytes::new();
            m.props = Arc::clone(&self.empty_props); // props go too, so the cost is exactly 0
            m.truncated = true;
        }
        true
    }

    /// Adds a row to the list. The charge is already admitted. Updates the filter
    /// index and `paused_new`. Removes the rows above the cap (a few at a time).
    fn admit_row(&mut self, kind: RowKind, charge: usize, counts_new: bool) -> RowId {
        let id = RowId(self.next_row);
        self.next_row += 1;
        let row = Row { id, charge, kind };
        let m = !self.lf.active || row_matches(&row, &self.lf);
        if self.lf.active && m {
            // A rebuild scans only older rows, so this id is above all ids in the index.
            self.matched.push_back(id);
        }
        if self.paused && counts_new && m {
            self.paused_new += 1;
        }
        if self.watch_new && counts_new && m {
            self.watched_new += 1;
        }
        self.list_bytes += charge;
        self.list.push_back(row);
        self.trim_rows(MAX_TRIM_PER_INSERT);
        id
    }

    /// Removes the oldest row. `memory` is true when the budget needs the room.
    fn pop_row(&mut self, memory: bool) -> bool {
        let Some(row) = self.list.pop_front() else {
            return false;
        };
        self.list_bytes -= row.charge;
        if memory {
            self.list_drops += 1;
        }
        let in_view = !self.lf.active
            || (self.matched.front() == Some(&row.id) && self.matched.pop_front().is_some());
        if self.paused && in_view && row.id.0 < self.cutoff {
            self.removed.push(row.id);
        }
        if let RowKind::Message(MsgRow { op: Some(op), .. }) = &row.kind
            && self.ops.get(op) == Some(&row.id)
        {
            self.ops.remove(op);
        }
        true
    }

    fn list_cap(&self) -> usize {
        if self.paused {
            self.limits.list_len.saturating_mul(PAUSED_LIST_FACTOR)
        } else {
            self.limits.list_len
        }
    }

    /// Removes up to `n` rows above the cap. Returns true if rows above the cap remain.
    fn trim_rows(&mut self, n: usize) -> bool {
        let cap = self.list_cap();
        let mut k = 0;
        while self.list.len() > cap && k < n {
            self.pop_row(false);
            k += 1;
        }
        self.list.len() > cap
    }

    /// Id of the oldest row, or the next id if the list is empty.
    fn front_id(&self) -> u64 {
        self.list.front().map_or(self.next_row, |r| r.id.0)
    }

    fn row(&self, id: RowId) -> Option<&Row> {
        let i = id.0.checked_sub(self.front_id())?;
        self.list.get(usize::try_from(i).ok()?)
    }

    /// Rows of the view that the store has. Paused: only the rows from before the pause.
    fn view_present(&self) -> usize {
        match (self.lf.active, self.paused) {
            (true, false) => self.matched.len(),
            (true, true) => self.matched.partition_point(|id| id.0 < self.cutoff),
            (false, false) => self.list.len(),
            (false, true) => usize::try_from(self.cutoff.saturating_sub(self.front_id()))
                .unwrap_or(usize::MAX)
                .min(self.list.len()),
        }
    }

    /// Id of the `i`-th newest of the `present` rows of the view.
    fn view_id(&self, i: usize, present: usize) -> RowId {
        let p = present - 1 - i;
        if self.lf.active {
            self.matched[p]
        } else {
            RowId(self.front_id() + p as u64)
        }
    }

    /// While paused: the list cutoff moves to now, and the frozen tree starts its walk again. The
    /// tree keeps the topics of the pause (`born_cutoff` does not move).
    fn restart_baseline(&mut self) {
        if self.paused {
            self.cutoff = self.next_row;
            self.paused_new = 0;
            self.removed = Vec::new();
            self.reset_snapshot_walk();
        }
    }

    /// At most `SNAPSHOT_MAX_ROWS` published rows around the first row on screen
    /// (`set_view_top`). The view anchor keeps the top row in place when the snapshot replaces
    /// the rows.
    fn window_range(&self) -> std::ops::Range<usize> {
        let len = self.rows.len();
        let start = (self.view_top.saturating_sub(SNAPSHOT_MAX_ROWS / 2))
            .min(len.saturating_sub(SNAPSHOT_MAX_ROWS));
        start..(start + SNAPSHOT_MAX_ROWS).min(len)
    }

    /// The siblings of one level for the frozen tree in a recency order: the siblings that show
    /// (`visible`), sorted by their pause-time key (`Vals::rseq`), so a topic with a message
    /// after the pause keeps its place. One pass over the level, and a partial selection (O(n))
    /// when more than `cap` siblings show: at most `cap` rows show.
    // ponytail: one level of 100 000 siblings takes about 1.2 ms, and about 4.2 ms when 50 000
    // of them changed after the pause (release, best of 5, see
    // `a_recency_snapshot_level_costs_one_frame_for_100k_siblings`). This is one rebuild after
    // an expand or a filter change while paused, not a cost in each frame. Slice the collect if
    // such a level must stay in one frame.
    fn snap_children(
        &self,
        parent: Option<NodeId>,
        cap: usize,
        visible: &dyn Fn(NodeId) -> bool,
    ) -> std::vec::IntoIter<NodeId> {
        let newest_first = self.sort == TreeSort::RecentFirst;
        let mut v: Vec<(u64, NodeId)> = self
            .children_in(self.sort, parent)
            .filter(|&id| visible(id))
            .map(|id| (self.vals(id).rseq, id))
            .collect();
        let cmp = |a: &(u64, NodeId), b: &(u64, NodeId)| {
            if newest_first {
                b.0.cmp(&a.0)
            } else {
                a.0.cmp(&b.0)
            }
        };
        if v.len() > cap {
            v.select_nth_unstable_by(cap, cmp);
            v.truncate(cap);
        }
        v.sort_by(cmp);
        // The level can be far longer than `cap`: the ids go to a new, small buffer.
        v.into_iter()
            .map(|(_, id)| id)
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// The rows of the snapshot from one walk of the live lists, in the active (recency) order,
    /// with the rules of `snap_step` (the `born` cutoff, the snapshot flags).
    // ponytail: one walk in one call, as the rebuild of the rows is. Slice it if a paused
    // expansion in a recency order shows frames over budget.
    fn snap_order(&self, cap: usize) -> Vec<NodeId> {
        let use_scan = self.scan == Scan::Done;
        let filtered = if use_scan {
            self.tf.active
        } else {
            self.pub_filtered
        };
        let flags = if use_scan {
            &self.scan_flags
        } else {
            &self.tree_flags
        };
        let visible = |id: NodeId| {
            let f = flags.get(id.ix()).copied().unwrap_or(0);
            self.nodes[id.ix()].born <= self.born_cutoff && !(filtered && f & T_SNAP_VISIBLE == 0)
        };
        let mut ids = Vec::with_capacity(cap);
        // Each level needs at most the rows that remain.
        let mut stack = vec![self.snap_children(None, cap, &visible)];
        while let Some(it) = stack.last_mut() {
            let Some(id) = it.next() else {
                stack.pop();
                continue;
            };
            let f = flags.get(id.ix()).copied().unwrap_or(0);
            let n = &self.nodes[id.ix()];
            if n.born > self.born_cutoff || (filtered && f & T_SNAP_VISIBLE == 0) {
                continue;
            }
            if ids.len() >= cap {
                break;
            }
            ids.push(id);
            if ids.len() >= cap {
                break;
            }
            if if filtered {
                f & T_SNAP_OPEN != 0
            } else {
                n.expanded
            } {
                stack.push(self.snap_children(Some(id), cap - ids.len(), &visible));
            }
        }
        ids
    }

    /// One step of the list filter rebuild. The rebuild scans from new to old, so the newest
    /// matches show first. Returns true if the scan has more rows.
    fn list_step(&mut self, n: usize) -> bool {
        if !self.scanning {
            return false;
        }
        let front = self.front_id();
        for _ in 0..n {
            if self.scan_below <= front {
                break;
            }
            self.scan_below -= 1;
            let row = usize::try_from(self.scan_below - front)
                .ok()
                .and_then(|i| self.list.get(i));
            if let Some(row) = row
                && row_matches(row, &self.lf)
            {
                self.matched.push_front(row.id);
            }
        }
        self.scanning = self.scan_below > front;
        self.scanning
    }

    /// One step of the tree filter scan. Returns true while the scan goes on. At the end the
    /// result waits for a render (`publish`). Paused, the new snapshot starts now, so the frozen
    /// tree takes the result once, when its snapshot is complete.
    fn tree_step(&mut self, n: usize) -> bool {
        if self.scan != Scan::Run {
            return false;
        }
        let start = self.tree_cursor;
        let end = (start + n).min(self.nodes.len());
        for i in start..end {
            if let Some(id) = self.id_at(i) {
                self.tree_test(id);
            }
        }
        self.tree_cursor = end;
        if end == self.nodes.len() {
            self.scan = Scan::Done;
            if self.paused {
                self.reset_snapshot_walk();
            }
        }
        self.scan == Scan::Run
    }

    /// The flags of the current filter: the scan buffer while a scan is in flight, else the
    /// published flags.
    fn target_flags(&mut self) -> &mut Vec<u8> {
        if self.scan == Scan::None {
            &mut self.tree_flags
        } else {
            &mut self.scan_flags
        }
    }

    /// Tests one node against the tree filter. A match and its ancestors become visible.
    fn tree_test(&mut self, id: NodeId) {
        let n = &self.nodes[id.ix()];
        let hit = self.tf.needle.found_in(&n.topic)
            && (self.tf.filter.show_only.is_none()
                || self.tf.show.as_ref().is_some_and(|s| s.matches(&n.topic)));
        if !hit {
            return;
        }
        // The retained state can change after the pause: the snapshot uses the old one.
        let any = !self.tf.filter.retained_only;
        let live_hit = any || n.retained.is_some();
        let snap_hit = self.paused && n.born <= self.born_cutoff && (any || self.retained_shown(n));
        let scanning = self.scan != Scan::None;
        let flags = if scanning {
            &mut self.scan_flags
        } else {
            &mut self.tree_flags
        };
        if live_hit {
            flags[id.ix()] |= T_MATCH | T_VISIBLE;
            // An ancestor that is open has open ancestors, so the walk stops there.
            let mut up = n.parent;
            while let Some(p) = up {
                let f = &mut flags[p.ix()];
                if *f & T_OPEN != 0 {
                    break;
                }
                *f |= T_OPEN | T_VISIBLE;
                up = self.nodes[p.ix()].parent;
            }
        }
        // Paused: the snapshot counts only a match that is not newer than the pause. A newer
        // match must not make its ancestors show. This walk has its own stop.
        if snap_hit {
            flags[id.ix()] |= T_SNAP_VISIBLE;
            let mut up = n.parent;
            while let Some(p) = up {
                let f = &mut flags[p.ix()];
                if *f & T_SNAP_OPEN != 0 {
                    break;
                }
                *f |= T_SNAP_OPEN | T_SNAP_VISIBLE;
                up = self.nodes[p.ix()].parent;
            }
        }
        // A match with no scan in flight changes the published flags: the next render rebuilds.
        // In a recency order the change waits for the next step.
        if live_hit && !scanning {
            if self.sort.is_recent() {
                self.order_dirty = true;
            } else {
                self.dirty_now();
            }
        }
    }

    /// The pause starts: the tree freezes now. The cutoff is set once here, and it stays until
    /// Resume. A restart of the walk (`reset_snapshot_walk`) keeps it.
    fn start_snapshot(&mut self) {
        self.born_cutoff = self.seq;
        // A recency order: the snapshot takes the order on screen, so Pause does not move the
        // rows. The rows stay as they are until the first step of the job copies them (see
        // `pinned`). With no painted Tree (for example the Messages view), the job walks the live
        // lists once.
        let pin = self.sort.is_recent() && self.tree_shown;
        self.pause_window = pin.then(|| self.window_range());
        self.pinned_rows = pin;
        // Every match so far is not newer than the cutoff.
        for f in self.tree_flags.iter_mut().chain(&mut self.scan_flags) {
            *f = (*f & (T_MATCH | T_VISIBLE | T_OPEN)) | ((*f & (T_VISIBLE | T_OPEN)) << 2);
        }
        self.restart_baseline();
        self.pinned_rows = pin && self.snap_job.is_some();
    }

    /// Asks for a new snapshot (an expansion, the end of a filter scan, a filter change). The
    /// published snapshot stays on screen until the new one is complete (`publish`). Requests
    /// between two steps join into one job. While a filter scan runs, a published snapshot stays
    /// and the end of the scan asks again. Without a published snapshot the job shows the
    /// published view at once (also for a parked scan). After a failed reserve only a budget
    /// change, Clear or Resume asks again.
    /// The cutoff and the `T_SNAP_*` flags stay, so a node made after the pause never shows.
    fn reset_snapshot_walk(&mut self) {
        if self.snap_parked || (self.snap_pub && self.scan == Scan::Run) {
            return;
        }
        self.new_ready = false;
        // The old job frees its id vector, so its charge goes too.
        if let Some(old) = self.snap_job.take() {
            self.new_bytes = self.new_bytes.saturating_sub(old.fixed_charge);
        }
        // A recency order has no stable walk over the live lists (a message moves a node), so
        // the first step makes a fixed order: the rows of Pause, or one live walk. Requests
        // between two steps join into one job, so they cost one walk.
        self.snap_job = Some(SnapJob {
            fresh: true,
            stack: vec![SnapFrame {
                parent: None,
                last: None,
            }],
            fixed: None,
            // While the rows are pinned, every job copies the same range of them. The pin ends
            // only when a snapshot installs, at Resume, or with the store.
            window: self.pause_window.clone().filter(|_| self.pinned_rows),
            pub_flags: false,
            at: 0,
            fixed_charge: 0,
        });
    }

    /// Drops the snapshot that is being built (or waits to publish).
    fn drop_new_snapshot(&mut self) {
        self.new_rows = Vec::new();
        self.new_snap = HashMap::new();
        self.new_bytes = 0;
        self.new_ready = false;
    }

    /// The child of `parent` after `last` in the active order, or the first child if `last` is
    /// `None`. In the arrival order that starts at the oldest topic, the walk ends at the first
    /// topic that is newer than the pause: all the next ones are newer too.
    fn next_child(&self, parent: Option<NodeId>, last: Option<NodeId>) -> Option<NodeId> {
        let children = self.children_of(parent);
        let name_of = |l: NodeId| &*self.nodes[l.ix()].name;
        let (head, tail) = match parent {
            None => (self.root_head, self.root_tail),
            Some(p) => (self.nodes[p.ix()].head, self.nodes[p.ix()].tail),
        };
        match self.sort {
            TreeSort::NameAsc => match last {
                None => children.values().next().copied(),
                Some(l) => children
                    .range::<str, _>((Bound::Excluded(name_of(l)), Bound::Unbounded))
                    .next()
                    .map(|(_, id)| *id),
            },
            TreeSort::NameDesc => match last {
                None => children.values().next_back().copied(),
                Some(l) => children
                    .range::<str, _>((Bound::Unbounded, Bound::Excluded(name_of(l))))
                    .next_back()
                    .map(|(_, id)| *id),
            },
            TreeSort::NewAtBottom => {
                let id = self.id_of(last.map_or(head, |l| self.nodes[l.ix()].next));
                id.filter(|id| self.nodes[id.ix()].born <= self.born_cutoff)
            }
            TreeSort::NewAtTop => self.id_of(last.map_or(tail, |l| self.nodes[l.ix()].prev)),
            // A recency snapshot walks a fixed order (`snap_order`), never the live lists.
            TreeSort::RecentFirst | TreeSort::RecentLast => None,
        }
    }

    /// One step of the snapshot: at most `n` units. A unit is one visited node (visible or not),
    /// one finished level or one evicted item. The rows are the rows of the live tree (with the
    /// same filter rules). The entries are charged to the budget. If the budget is short, the
    /// store evicts (without the cap of one insert, because this is a single action of the user)
    /// and, if that is not enough, the snapshot has fewer rows. Returns true if the job goes on.
    fn snap_step(&mut self, n: usize) -> bool {
        let Some(mut job) = self.snap_job.take() else {
            return false;
        };
        if job.fresh {
            // The first step of a restart drops what the job before it had built.
            job.fresh = false;
            self.drop_new_snapshot();
            if self.sort.is_recent() {
                // The ids are charged before they are allocated: the room below the hard
                // ceiling limits their number (at most 10 000, 80 KB).
                let room = self.hard_limit().saturating_sub(self.used()) / size_of::<NodeId>();
                let cap = room.min(SNAPSHOT_MAX_ROWS);
                let wanted = job
                    .window
                    .as_ref()
                    .map_or(self.live_nodes > 0, |w| !w.is_empty());
                if cap == 0 && wanted {
                    // No room for even one id: this is not an empty tree. The restart parks and
                    // the published view stays (a budget change, Clear or Resume tries again).
                    self.drop_new_snapshot();
                    self.snap_parked = true;
                    return false;
                }
                let ids = match job.window.take() {
                    Some(w) => {
                        job.pub_flags = true;
                        let end = w.end.min(self.rows.len());
                        let start = w.start.min(end);
                        let mut v = Vec::with_capacity((end - start).min(cap));
                        v.extend_from_slice(&self.rows[start..end.min(start + cap)]);
                        v
                    }
                    None => self.snap_order(cap),
                };
                job.fixed_charge = ids.capacity() * size_of::<NodeId>();
                self.new_bytes += job.fixed_charge;
                job.fixed = Some(ids);
            }
        }
        // A complete scan that waits for its snapshot gives its flags. Else the snapshot shows
        // the published view, also while a scan runs or is parked.
        let use_scan = self.scan == Scan::Done && !job.pub_flags;
        let filtered = if use_scan {
            self.tf.active
        } else {
            self.pub_filtered
        };
        let mut left = n;
        let mut done = false;
        'walk: while left > 0 {
            left -= 1;
            let id = if let Some(ids) = &job.fixed {
                let Some(&id) = ids.get(job.at) else {
                    done = true;
                    break;
                };
                job.at += 1;
                if self.live(id).is_none() {
                    continue; // removed since the order was taken
                }
                id
            } else {
                let Some(&SnapFrame { parent, last }) = job.stack.last() else {
                    done = true;
                    break;
                };
                let Some(id) = self.next_child(parent, last) else {
                    job.stack.pop();
                    continue;
                };
                id
            };
            // The flags of the current filter: a complete scan that waits for its snapshot, or the
            // published ones.
            let src = if use_scan {
                &self.scan_flags
            } else {
                &self.tree_flags
            };
            let flags = src.get(id.ix()).copied().unwrap_or(0);
            let skip = self.nodes[id.ix()].born > self.born_cutoff
                || (filtered && flags & T_SNAP_VISIBLE == 0);
            let mut open = false;
            if !skip {
                if self.new_rows.len() >= SNAPSHOT_MAX_ROWS {
                    done = true;
                    break;
                }
                let node = &self.nodes[id.ix()];
                open = if filtered {
                    flags & T_SNAP_OPEN != 0
                } else {
                    node.expanded
                };
                let v = self.vals(id);
                let preview: Box<str> = v.latest.map_or_else(Box::default, |m| {
                    // The same text as the live row: no control or direction characters.
                    crate::decode::preview(&m.payload, SNAPSHOT_PREVIEW_BYTES).into()
                });
                let has =
                    node.head != NIL && self.nodes[node.head as usize].born <= self.born_cutoff;
                let entry = SnapEntry {
                    has_children: if filtered { open } else { has },
                    expanded: open && has,
                    preview,
                };
                let cost = SNAP_OVERHEAD + entry.preview.len();
                while self.used() + cost > self.limits.budget {
                    if left == 0 {
                        // The node is not handled yet: the next step starts here.
                        job.at = job.at.saturating_sub(usize::from(job.fixed.is_some()));
                        break 'walk;
                    }
                    left -= 1;
                    if !self.evict_one() {
                        if self.snap_pub {
                            // The restart cannot make room: it ends, and the old snapshot
                            // stays. Only a budget change, Clear or Resume tries again.
                            self.drop_new_snapshot();
                            self.snap_parked = true;
                            return false;
                        }
                        done = true;
                        break 'walk;
                    }
                }
                self.new_bytes += cost;
                self.new_rows.push(id);
                self.new_snap.insert(id, entry);
            }
            if let Some(top) = job.stack.last_mut() {
                top.last = Some(id);
            }
            if open && job.fixed.is_none() {
                job.stack.push(SnapFrame {
                    parent: Some(id),
                    last: None,
                });
            }
        }
        if done || job.stack.is_empty() {
            self.new_bytes = self.new_bytes.saturating_sub(job.fixed_charge);
            self.new_scan = use_scan;
            self.new_ready = true;
            self.new_rev = self.tree_rev;
            return false;
        }
        self.snap_job = Some(job);
        true
    }
}

/// Sets the flag of the node in this slot to 0 (a new node, or a reused slot).
fn zero_flag(flags: &mut Vec<u8>, id: NodeId) {
    match flags.get_mut(id.ix()) {
        Some(f) => *f = 0,
        None => flags.push(0),
    }
}

/// A visible node left. Each ancestor that has no visible child closes: a node that matches by
/// itself stays visible with no chevron, any other one hides. The walk stops at the first
/// ancestor that stays open. The open flag comes from the visible children only.
// ponytail: the check scans the children of such an ancestor (it stops at the first visible
// one). A very wide parent with no visible child is one long scan.
fn close_ancestors(nodes: &[Node], flags: &mut [u8], parent: Option<NodeId>) {
    let mut up = parent;
    while let Some(a) = up {
        let f = flags[a.ix()];
        let n = &nodes[a.ix()];
        if n.children.values().any(|c| flags[c.ix()] & T_VISIBLE != 0) {
            break;
        }
        if f & T_MATCH != 0 {
            flags[a.ix()] = f & !(T_OPEN | T_SNAP_OPEN);
            break;
        }
        flags[a.ix()] = 0;
        up = n.parent;
    }
}

/// The 95 % and the 90 % mark of a cap (see `TopicStore::nodes_pending`). The low mark is below
/// the high mark, also for a tiny cap.
fn marks(cap: usize) -> (usize, usize) {
    (cap - cap / 20, cap - (cap / 10).max(1))
}

/// Byte offset of the end of `part` in `topic`. `part` must be a slice of `topic`.
fn prefix_end(topic: &str, part: &str) -> usize {
    part.as_ptr() as usize - topic.as_ptr() as usize + part.len()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use super::*;

    fn incoming(topic: &str, payload: Bytes, props: MsgProps) -> Incoming {
        Incoming {
            generation: 0,
            topic: Arc::from(topic),
            payload,
            qos: Qos::AtMostOnce,
            retain: false,
            props,
            received_at: SystemTime::UNIX_EPOCH,
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        }
    }

    fn msg(topic: &str, payload: &[u8]) -> Incoming {
        incoming(topic, Bytes::copy_from_slice(payload), MsgProps::default())
    }

    #[test]
    fn empty_props_share_one_arc() {
        let mut s = TopicStore::new(big());
        let a = stored(s.insert(msg("a", b"x")));
        let b = stored(s.insert(msg("b", b"x")));
        let props = |n: &str| MsgProps {
            content_type: Some(n.into()),
            ..MsgProps::default()
        };
        let c = stored(s.insert(incoming("c", Bytes::from_static(b"x"), props("t"))));
        let p = |id| Arc::clone(&s.node(id).latest.as_ref().expect("latest").props);
        assert!(Arc::ptr_eq(&p(a), &p(b)));
        assert!(Arc::ptr_eq(&p(a), &s.empty_props));
        assert!(!Arc::ptr_eq(&p(c), &s.empty_props));
    }

    fn big() -> Limits {
        Limits::default()
    }

    /// Limits for a test with 100k nodes (the default node budget is smaller).
    fn many_nodes() -> Limits {
        Limits {
            budget: 512 * 1024 * 1024,
            node_budget: 256 * 1024 * 1024,
            ..big()
        }
    }

    fn stored(r: Insert) -> NodeId {
        match r {
            Insert::Stored(id) => id,
            other => panic!("expected Stored, got {other:?}"),
        }
    }

    fn sent(s: &mut TopicStore, op: u64, topic: &str, payload: &[u8]) -> Insert {
        s.record_sent(
            op,
            topic,
            Bytes::copy_from_slice(payload),
            Qos::AtLeastOnce,
            false,
            MsgProps::default(),
            SystemTime::UNIX_EPOCH,
            Protocol::V5,
        )
    }

    fn row_paths(s: &mut TopicStore) -> Vec<String> {
        let rows = s.shown().to_vec();
        rows.into_iter().map(|id| s.path(id)).collect()
    }

    /// Charge of one message with the default limits and no properties: latest, history, row.
    fn per_msg(len: usize) -> usize {
        len + HIST_OVERHEAD + len.min(big().history_payload_max) + ROW_OVERHEAD + len
    }

    /// Charge of a root node.
    fn root_cost(name: &str) -> usize {
        node_cost(name.len(), name.len())
    }

    /// Runs `work` with a deadline in the past until it is done. Each call does one step.
    fn drain(s: &mut TopicStore) -> usize {
        let mut calls = 1;
        while s.work(Instant::now()) {
            calls += 1;
        }
        calls
    }

    /// Ids of the list view, newest first. A marker or a removed row is easy to see in the tests.
    fn view_ids(s: &TopicStore) -> Vec<u64> {
        (0..s.list_len())
            .map(|i| match s.list_row(i).expect("row in range") {
                RowView::Message { id, .. }
                | RowView::Reconnected { id, .. }
                | RowView::Removed { id } => id.0,
                RowView::RemovedMarker => u64::MAX,
            })
            .collect()
    }

    fn payload_of(s: &TopicStore, i: usize) -> Vec<u8> {
        match s.list_row(i).expect("row") {
            RowView::Message { msg, .. } => msg.payload.to_vec(),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    /// Reference filter, written the slow way. Newest first.
    fn naive_ids(s: &TopicStore, f: &ListFilter) -> Vec<u64> {
        let text = f.text.to_lowercase();
        s.list
            .iter()
            .rev()
            .filter(|r| match &r.kind {
                RowKind::Reconnected(_) => true,
                RowKind::Message(m) => {
                    let dir = match f.direction {
                        DirectionFilter::All => true,
                        DirectionFilter::Received => m.direction == Direction::Received,
                        DirectionFilter::Sent => m.direction == Direction::Sent,
                    };
                    let p = &m.msg.payload;
                    let head = String::from_utf8_lossy(&p[..p.len().min(1024)]).to_lowercase();
                    dir && (m.msg.retain || !f.retained_only)
                        && f.show_only
                            .as_ref()
                            .is_none_or(|x| topic::matches(x, &m.topic))
                        && (text.is_empty()
                            || m.topic.to_lowercase().contains(&text)
                            || head.contains(&text))
                }
            })
            .map(|r| r.id.0)
            .collect()
    }

    fn naive_tree(f: &TreeFilter, topic: &str, retained: bool) -> bool {
        (retained || !f.retained_only)
            && (f.text.is_empty() || topic.to_lowercase().contains(&f.text.to_lowercase()))
            && f.show_only
                .as_ref()
                .is_none_or(|x| topic::matches(x, topic))
    }

    /// Recomputes every counter from the content and compares it with the store.
    fn audit(s: &TopicStore) {
        let lim = s.limits;
        let (mut nodes, mut latest, mut hist, mut hist_n) = (0, 0, 0, 0);
        let free: HashSet<u32> = s.free.iter().copied().collect();
        assert_eq!(free.len(), s.free.len(), "no slot is free twice");
        let mut live_count = 0;
        for (i, n) in s.nodes.iter().enumerate() {
            let id = NodeId {
                idx: i as u32,
                generation: n.generation,
            };
            if !n.live {
                assert!(
                    free.contains(&(i as u32)),
                    "a dead slot is in the free list"
                );
                assert!(n.latest.is_none() && n.history.is_empty() && n.children.is_empty());
                assert!(s.live(id).is_none());
                continue;
            }
            assert!(!free.contains(&(i as u32)));
            live_count += 1;
            nodes += node_cost(n.name.len(), n.topic.len());
            // Counts of the subtree, from the children.
            let (mut msgs, mut topics) = (n.msg_count, 0u32);
            let mut stack: Vec<NodeId> = n.children.values().copied().collect();
            while let Some(c) = stack.pop() {
                let cn = s.live(c).expect("a child is live");
                msgs += cn.msg_count;
                topics += u32::from(cn.msg_count > 0);
                stack.extend(cn.children.values().copied());
            }
            assert_eq!(n.subtree_msgs, msgs, "subtree_msgs of {}", n.topic);
            assert_eq!(n.subtree_topics, topics, "subtree_topics of {}", n.topic);
            for c in n.children.values() {
                assert_eq!(s.live(*c).expect("a child is live").parent, Some(id));
            }
            // A leaf has a message and is in the touch index. Nothing else is.
            if n.children.is_empty() {
                assert!(n.msg_count > 0, "an empty leaf must not exist: {}", n.topic);
                assert_eq!(s.touch.get(&n.touch), Some(&id));
            } else {
                assert!(!s.touch.contains_key(&n.touch) || n.touch == 0);
            }
            let mut names = vec![&*n.name];
            let mut p = n.parent;
            while let Some(q) = p {
                names.push(&s.nodes[q.ix()].name);
                p = s.nodes[q.ix()].parent;
            }
            names.reverse();
            assert_eq!(names.join("/"), *n.topic, "topic is the path");
            latest += n.latest.as_ref().map_or(0, msg_cost);
            assert!(n.history.len() <= lim.history_len);
            let mut last = 0;
            for e in &n.history {
                let expect = HIST_OVERHEAD + e.msg.payload.len() + e.msg.props.heap_bytes();
                assert_eq!(e.charge, expect, "recorded history charge");
                assert!(e.msg.payload.len() <= lim.history_payload_max);
                assert!(e.seq > last);
                last = e.seq;
                assert_eq!(s.hist_order.get(&e.seq), Some(&id));
                hist += e.charge;
                hist_n += 1;
            }
        }
        if !s.rows_dirty && !(s.sort.is_recent() && s.order_dirty) {
            assert_eq!(
                s.rows,
                s.rebuild_rows(),
                "spliced rows equal a full rebuild"
            );
        }
        // The arrival lists: each one has all the live children of its parent, in the order of
        // `born`, with consistent links in both directions.
        let parents =
            std::iter::once(None).chain(s.nodes.iter().enumerate().filter_map(|(i, n)| {
                n.live.then_some(Some(NodeId {
                    idx: i as u32,
                    generation: n.generation,
                }))
            }));
        for parent in parents {
            let (head, tail) = match parent {
                None => (s.root_head, s.root_tail),
                Some(p) => (s.nodes[p.ix()].head, s.nodes[p.ix()].tail),
            };
            let mut seen = Vec::new();
            let (mut at, mut prev) = (head, NIL);
            while at != NIL {
                let n = &s.nodes[at as usize];
                assert!(n.live && n.parent == parent && n.prev == prev, "list link");
                assert!(seen.last().is_none_or(|b| *b < n.born), "born rises");
                seen.push(n.born);
                (prev, at) = (at, n.next);
            }
            assert_eq!(prev, tail, "tail");
            assert_eq!(seen.len(), s.children_of(parent).len(), "all children");
            // The recency list: all the live children, with consistent links.
            let (rhead, rtail) = s.rends(parent);
            let (mut at, mut prev, mut count) = (rhead, NIL, 0);
            while at != NIL {
                let n = &s.nodes[at as usize];
                assert!(
                    n.live && n.parent == parent && n.rprev == prev,
                    "recency link"
                );
                (prev, at) = (at, n.rnext);
                count += 1;
            }
            assert_eq!(prev, rtail, "recency tail");
            assert_eq!(count, s.children_of(parent).len(), "recency: all children");
        }
        for n in s.nodes.iter().filter(|n| n.live) {
            assert!(n.born >= 1 && n.born <= s.seq);
        }
        let expiries = s.nodes.iter().enumerate().filter_map(|(i, n)| {
            let id = NodeId {
                idx: i as u32,
                generation: n.generation,
            };
            Some((n.retained?.until?, id))
        });
        assert_eq!(s.expiries, expiries.collect());
        assert_eq!(s.live_nodes, live_count);
        assert_eq!(
            s.touch.len(),
            s.nodes
                .iter()
                .filter(|n| n.live && n.children.is_empty())
                .count()
        );
        assert_eq!(s.node_bytes, nodes);
        assert_eq!(s.latest_bytes, latest);
        assert_eq!(s.hist_bytes, hist);
        assert_eq!(s.hist_order.len(), hist_n);
        let live = s
            .nodes
            .iter()
            .filter(|n| n.live && n.latest.as_ref().is_some_and(|m| msg_cost(m) > 0));
        assert_eq!(s.order.len(), live.count());
        for (seq, id) in &s.order {
            assert_eq!(s.nodes[id.ix()].seq, *seq);
        }

        // List.
        let front = s.front_id();
        let mut list = 0;
        for (i, r) in s.list.iter().enumerate() {
            assert_eq!(r.id.0, front + i as u64, "ids are consecutive");
            let expect = match &r.kind {
                RowKind::Reconnected(_) => ROW_OVERHEAD,
                RowKind::Message(m) => {
                    let base = ROW_OVERHEAD + m.msg.payload.len() + m.msg.props.heap_bytes();
                    match m.direction {
                        Direction::Received => base,
                        Direction::Sent => {
                            let own_topic = m.topic.len() + ARC_OVERHEAD;
                            if m.node.is_some_and(|n| s.live(n).is_none()) {
                                // The node went away after the row was recorded: either charge.
                                assert!(
                                    r.charge == base + SENT_EXTRA
                                        || r.charge == base + SENT_EXTRA + own_topic
                                );
                                r.charge
                            } else {
                                base + SENT_EXTRA + if m.node.is_none() { own_topic } else { 0 }
                            }
                        }
                    }
                }
            };
            assert_eq!(r.charge, expect, "recorded row charge");
            list += r.charge;
        }
        assert_eq!(s.list_bytes, list);
        assert_eq!(s.next_row, front + s.list.len() as u64);
        assert!(s.list.len() <= s.list_cap() || s.has_work());
        for (op, id) in &s.ops {
            match &s.row(*id).expect("op row exists").kind {
                RowKind::Message(m) => assert_eq!(m.op, Some(*op)),
                RowKind::Reconnected(_) => panic!("op points to a marker"),
            }
        }

        // The filter index.
        if s.lf.active {
            assert!(s.matched.iter().is_sorted());
            assert!(s.matched.iter().all(|id| s.row(*id).is_some()));
            let truth = naive_ids(s, &s.lf.filter);
            let have: Vec<u64> = s.matched.iter().rev().map(|id| id.0).collect();
            if s.scanning {
                assert!(have.iter().all(|id| truth.contains(id)), "no false match");
                let tail = truth.iter().filter(|id| **id >= s.scan_below);
                assert!(
                    tail.clone().all(|id| have.contains(id)),
                    "scanned part complete"
                );
            } else {
                assert_eq!(have, truth, "index equals full recompute");
            }
        } else {
            assert!(s.matched.is_empty() && !s.scanning);
        }

        // The tree filter.
        if s.pub_filtered {
            assert_eq!(s.tree_flags.len(), s.nodes.len());
        } else {
            assert!(s.tree_flags.is_empty());
        }
        // The flags of the current filter: the published ones, or the ones of the scan.
        let current = match s.scan {
            _ if !s.tf.active => None,
            Scan::None => Some(&s.tree_flags),
            _ => s.scan_alloc.then_some(&s.scan_flags),
        };
        if let Some(flags) = current {
            assert_eq!(flags.len(), s.nodes.len());
            let c = s.tree_cursor;
            let mut want = vec![0u8; c];
            for i in 0..c {
                let n = &s.nodes[i];
                if n.live && naive_tree(&s.tf.filter, &n.topic, n.retained.is_some()) {
                    want[i] |= T_MATCH | T_VISIBLE;
                    let mut up = n.parent;
                    while let Some(p) = up {
                        want[p.ix()] |= T_OPEN | T_VISIBLE;
                        up = s.nodes[p.ix()].parent;
                    }
                }
            }
            let live_bits: Vec<u8> = flags.iter().map(|f| f & 7).collect();
            if s.rescan_due {
                // A lost match stays until the next scan. A match is never missing.
                assert!(want.iter().zip(&live_bits).all(|(w, f)| w & f == *w));
            } else {
                assert_eq!(&live_bits[..c], &want[..]);
            }
            assert!(live_bits[c..].iter().all(|&f| f == 0));
        }
        if s.scan == Scan::None {
            assert!(!s.scan_alloc && s.scan_flags.is_empty());
        }

        // Pause.
        let snap: usize = s
            .snap
            .values()
            .map(|e| SNAP_OVERHEAD + e.preview.len())
            .sum();
        assert_eq!(s.snap_bytes, snap);
        // A copy holds a charge of its own when its message is not the one of the node.
        let held: usize = s
            .frozen
            .iter()
            .map(|(id, f)| {
                let own = f.seq != s.nodes[id.ix()].seq;
                FROZEN_OVERHEAD + f.latest.as_ref().filter(|_| own).map_or(0, msg_cost)
            })
            .sum();
        assert_eq!(s.frozen_bytes, held);
        assert!(s.paused || s.frozen.is_empty());
        if s.paused {
            for (i, n) in s.nodes.iter().enumerate().filter(|(_, n)| n.live) {
                let id = NodeId {
                    idx: i as u32,
                    generation: n.generation,
                };
                if n.born <= s.born_cutoff {
                    assert_eq!(
                        s.frozen.contains_key(&id),
                        n.rseq > s.born_cutoff,
                        "{}",
                        n.topic
                    );
                }
            }
        }
        let new: usize = s
            .new_snap
            .values()
            .map(|e| SNAP_OVERHEAD + e.preview.len())
            .sum();
        assert_eq!(s.new_bytes, new);
        assert_eq!(s.snap.len(), s.snap_rows.len());
        assert!(s.removed.is_empty() || s.paused);
        assert!(s.removed.iter().is_sorted());
        assert!(s.removed.iter().all(|id| id.0 < front && id.0 < s.cutoff));

        let slack = (s.nodes.capacity() - live_count) * NODE_NEW_BYTES;
        let total = nodes
            + slack
            + latest
            + hist
            + list
            + snap
            + new
            + s.frozen_bytes
            + s.scan_flags.capacity()
            + s.tree_flags.capacity()
            + s.removed.len() * size_of::<RowId>();
        assert_eq!(s.stats().used_bytes, total);
        assert!(total <= s.hard_limit(), "over the hard ceiling");
        assert!(s.node_bytes <= lim.node_budget);
    }

    /// A tiny random number generator. No dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn creates_path_and_counts() {
        let mut s = TopicStore::new(big());
        let c = stored(s.insert(msg("a/b/c", b"1")));
        s.insert(msg("a/b/c", b"2"));
        let d = stored(s.insert(msg("a/b/d", b"3")));
        s.insert(msg("a/x", b"4"));

        assert_eq!(s.find("a/b/c"), Some(c));
        assert_eq!(s.path(d), "a/b/d");
        assert_eq!(s.find("a/b/zz"), None);
        let a = s.find("a").expect("a exists");
        let b = s.find("a/b").expect("a/b exists");
        assert_eq!(s.parent(c), Some(b));
        assert_eq!(s.parent(a), None);

        let nc = s.node(c);
        assert_eq!(
            (nc.msg_count, nc.subtree_msgs, nc.subtree_topics, nc.depth),
            (2, 2, 0, 2)
        );
        assert_eq!(nc.latest.expect("latest").payload, Bytes::from_static(b"2"));
        assert_eq!(nc.topic, "a/b/c");
        let nb = s.node(b);
        assert_eq!(
            (nb.msg_count, nb.subtree_msgs, nb.subtree_topics),
            (0, 3, 2)
        );
        assert!(nb.has_children && !nb.expanded && nb.latest.is_none());
        let na = s.node(a);
        assert_eq!((na.subtree_msgs, na.subtree_topics, na.depth), (4, 3, 0));

        // A message on an inner node counts it as a topic once.
        s.insert(msg("a/b", b"i"));
        s.insert(msg("a/b", b"i"));
        assert_eq!(s.node(a).subtree_topics, 4);
        assert_eq!(s.node(a).subtree_msgs, 6);
        let st = s.stats();
        assert_eq!((st.topics, st.messages), (5, 6));
        audit(&s);
    }

    #[test]
    fn rows_sorted_and_follow_expansion() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for t in ["b/y", "a/z", "a/b", "c"] {
            s.insert(msg(t, b"x"));
        }
        assert_eq!(row_paths(&mut s), ["a", "b", "c"]);
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        assert_eq!(row_paths(&mut s), ["a", "a/b", "a/z", "b", "c"]);
        // A new visible node shows up.
        s.insert(msg("a/aa", b"x"));
        s.insert(msg("0", b"x"));
        assert_eq!(
            row_paths(&mut s),
            ["0", "a", "a/aa", "a/b", "a/z", "b", "c"]
        );
        // A new node below a collapsed node does not change the rows.
        s.insert(msg("b/y/deep", b"x"));
        assert_eq!(row_paths(&mut s).len(), 7);
        // Nested expansion, and collapse again.
        let ab = s.find("a/b").expect("a/b");
        s.insert(msg("a/b/q", b"x"));
        s.set_expanded(ab, true);
        assert_eq!(row_paths(&mut s)[3], "a/b");
        assert_eq!(row_paths(&mut s)[4], "a/b/q");
        s.set_expanded(a, false);
        assert_eq!(row_paths(&mut s), ["0", "a", "b", "c"]);
        s.set_expanded(NodeId::raw(9999), true); // unknown id is ignored
        assert_eq!(s.path(NodeId::raw(9999)), "");
        assert_eq!(s.parent(NodeId::raw(9999)), None);
    }

    #[test]
    fn empty_levels_and_dollar_topics() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        let ab = stored(s.insert(msg("a//b", b"1")));
        let la = stored(s.insert(msg("/a", b"2")));
        stored(s.insert(msg("$SYS/broker/uptime", b"3")));
        stored(s.insert(msg("trailing/", b"4")));
        assert_eq!(s.path(ab), "a//b");
        assert_eq!(s.path(la), "/a");
        assert_eq!(s.node(ab).depth, 2);
        assert_eq!(s.node(la).name, "a");
        let empty = s.find("").expect("empty root level");
        assert_eq!(s.node(empty).name, "");
        assert!(s.find("a/").is_some());
        assert!(s.find("trailing/").is_some());
        assert!(s.find("$SYS/broker").is_some());
        // "" sorts first, then "$SYS", "a", "trailing".
        assert_eq!(row_paths(&mut s), ["", "$SYS", "a", "trailing"]);
        s.set_expanded(empty, true);
        assert_eq!(row_paths(&mut s)[..2], ["", "/a"]);
        audit(&s);
    }

    #[test]
    fn truncation_copies() {
        let limits = Limits {
            latest_payload_max: 4,
            ..big()
        };
        let mut s = TopicStore::new(limits);
        let long = Bytes::from_static(b"0123456789");
        let id = stored(s.insert(incoming("t", long.clone(), MsgProps::default())));
        let m = s.node(id).latest.expect("latest");
        assert_eq!(&m.payload[..], b"0123");
        assert!(m.truncated);
        assert_eq!(m.original_size, 10);
        assert_ne!(m.payload.as_ptr(), long.as_ptr(), "must be a copy");
        assert_eq!(
            s.stats().used_bytes,
            root_cost("t") + per_msg(4) + s.slack_bytes()
        );

        // Exactly at the limit: kept as is, same buffer in all three places.
        let exact = Bytes::from_static(b"abcd");
        let id = stored(s.insert(incoming("t", exact.clone(), MsgProps::default())));
        let m = s.node(id).latest.expect("latest");
        assert!(!m.truncated);
        assert_eq!(m.payload.as_ptr(), exact.as_ptr());
        assert_eq!(
            s.history(id).next().expect("history").payload.as_ptr(),
            exact.as_ptr()
        );
        match s.list_row(0).expect("row") {
            RowView::Message { msg, .. } => assert_eq!(msg.payload.as_ptr(), exact.as_ptr()),
            other => panic!("{other:?}"),
        }
        audit(&s);
    }

    #[test]
    fn topic_cap_drops_new_topics_only() {
        let mut s = TopicStore::new(Limits {
            topic_cap: 2,
            ..big()
        });
        stored(s.insert(msg("a/b", b"1"))); // 2 nodes
        assert_eq!(s.insert(msg("c", b"1")), Insert::TopicDropped);
        assert_eq!(s.insert(msg("a/b/c", b"1")), Insert::TopicDropped);
        assert_eq!(s.find("a/b/c"), None);
        assert_eq!(s.find("c"), None);
        stored(s.insert(msg("a/b", b"2")));
        stored(s.insert(msg("a", b"2"))); // existing inner node
        let st = s.stats();
        assert_eq!(
            (st.topics, st.topic_drops, st.drops, st.messages),
            (2, 2, 0, 3)
        );
        assert_eq!(st.list_rows, 3, "a dropped message adds no row");
        audit(&s);
    }

    #[test]
    fn node_budget_drops_new_topics() {
        let limits = Limits {
            node_budget: 2 * root_cost("x"),
            ..big()
        };
        let mut s = TopicStore::new(limits);
        stored(s.insert(msg("x", b"1")));
        stored(s.insert(msg("y", b"1")));
        assert_eq!(s.insert(msg("z", b"1")), Insert::TopicDropped);
        assert_eq!(s.insert(msg("x/y", b"1")), Insert::TopicDropped);
        assert_eq!(s.stats().topics, 2);
        assert_eq!(s.stats().topic_drops, 2);
        stored(s.insert(msg("y", b"2")));
        audit(&s);
    }

    #[test]
    fn budget_is_never_exceeded() {
        let limits = Limits {
            latest_payload_max: 8 * 1024,
            topic_cap: 400,
            budget: 96 * 1024,
            node_budget: 32 * 1024,
            history_len: 5,
            history_payload_max: 1024,
            list_len: 50,
        };
        let mut s = TopicStore::new(limits);
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let (mut stored_n, mut topic_dropped, mut dropped) = (0, 0, 0);
        for i in 0..4000 {
            let t = rng.below(500);
            let topic = format!(
                "{}/{}/{}",
                "site-with-a-rather-long-name".repeat(1 + t % 3),
                t % 7,
                format!("device-{t}-").repeat(1 + t % 5)
            );
            let len = match rng.below(4) {
                0 => 0,
                1 => 1,
                2 => rng.below(500),
                _ => rng.below(40_000),
            };
            let props = MsgProps {
                content_type: (i % 5 == 0).then(|| {
                    // Now and then a huge property, so that some messages never fit.
                    let max = if i % 50 == 0 { 120_000 } else { 2000 };
                    "x".repeat(rng.below(max))
                }),
                ..MsgProps::default()
            };
            match s.insert(incoming(&topic, Bytes::from(vec![7u8; len]), props)) {
                Insert::Stored(_) => stored_n += 1,
                Insert::TopicDropped => topic_dropped += 1,
                Insert::Dropped => dropped += 1,
                Insert::Recorded(_) => panic!("insert never records"),
            }
            assert!(
                s.stats().used_bytes <= s.hard_limit(),
                "over the hard ceiling at insert {i}"
            );
            if i % 50 == 0 {
                settle(&mut s);
                assert!(s.stats().used_bytes <= limits.budget, "over budget at {i}");
            }
            if i % 97 == 0 {
                audit(&s);
            }
        }
        audit(&s);
        assert!(stored_n > 0 && topic_dropped > 0 && dropped > 0);
        let st = s.stats();
        assert_eq!((st.topic_drops, st.drops), (topic_dropped, dropped));
        assert!(st.list_drops > 0);
    }

    #[test]
    fn eviction_keeps_metadata() {
        let n = root_cost("a"); // "b" costs the same
        let limits = Limits {
            budget: 2 * n + 2 * per_msg(600) - 50,
            node_budget: 6 * n,
            ..big()
        };
        let mut s = TopicStore::new(limits);
        let a = stored(s.insert(msg("a", &[1; 600])));
        let b = stored(s.insert(msg("b", &[2; 600])));
        // Both fit below the hard ceiling. The batch then removes the oldest history entry.
        assert!(s.has_work());
        settle(&mut s);
        assert!(s.stats().used_bytes <= limits.budget);
        assert_eq!(s.find("a"), Some(a));
        assert_eq!(s.node(a).msg_count, 1);
        assert_eq!(s.history(a).count(), 0);
        assert_eq!(s.history(b).count(), 1);
        assert_eq!(s.node(a).latest.expect("a").payload.len(), 600);
        assert_eq!(s.stats().list_drops, 0);
        audit(&s);

        // Past the hard ceiling the message is dropped. The old value stays.
        assert_eq!(s.insert(msg("b", &[3; 5000])), Insert::Dropped);
        assert_eq!(s.node(b).latest.expect("b").payload.len(), 600);
        assert_eq!(s.stats().drops, 1);
        audit(&s);
        // A smaller value fits: the old cost counts as free space.
        stored(s.insert(msg("b", &[3; 500])));
        assert_eq!(s.node(b).latest.expect("b").payload.len(), 500);
        audit(&s);

        // Eviction of the payloads keeps the message record (and the node).
        let mut t = TopicStore::new(limits);
        let a = stored(t.insert(msg("a", &[1; 600])));
        stored(t.insert(msg("b", &[2; 600])));
        t.limits.budget = 2 * n + 10; // memory pressure: everything must go
        settle(&mut t);
        let ma = t.node(a).latest.expect("a keeps its message record");
        assert!(ma.payload.is_empty() && ma.truncated);
        assert_eq!(ma.original_size, 600);
        assert_eq!(t.node(a).msg_count, 1);
        assert_eq!(t.history(a).count(), 0);
        audit(&t);
    }

    #[test]
    fn eviction_order_is_history_then_list_then_latest() {
        let limits = Limits {
            budget: 300 * 1024,
            node_budget: 100 * 1024,
            ..big()
        };
        let mut s = TopicStore::new(limits);
        let emptied = |s: &TopicStore| {
            s.nodes
                .iter()
                .filter(|n| {
                    n.latest
                        .as_ref()
                        .is_some_and(|m| m.truncated && m.payload.is_empty())
                })
                .count()
        };
        let (mut hist_gone, mut list_gone, mut latest_gone) = (false, false, false);
        for i in 0..400 {
            let before = emptied(&s);
            let had = (s.hist_order.len(), s.list.len());
            s.insert(msg(&format!("t/{}", i % 150), &[1u8; 3000]));
            settle(&mut s);
            assert!(s.stats().used_bytes <= limits.budget);
            if emptied(&s) > before {
                // A latest value was evicted: the batch had removed all history and rows first.
                assert_eq!((s.hist_order.len(), s.list.len()), (0, 0), "at {i}");
                latest_gone = true;
            } else if s.list.len() < had.1 + 1 {
                // A list row was evicted: the batch had removed all history first.
                assert_eq!(s.hist_order.len(), 0, "at {i}");
                list_gone = true;
            } else if s.hist_order.len() < had.0 + 1 {
                // Only history was evicted: no row left the list.
                assert_eq!(s.list.len(), had.1 + 1, "at {i}");
                hist_gone = true;
            }
            audit(&s);
        }
        assert!(hist_gone && list_gone && latest_gone);
    }

    /// Many topics with repeated messages. Node metadata, the latest values and the full list fit
    /// in the budget, but the history does not. The history goes. The list and the latest values
    /// stay.
    #[test]
    fn history_is_evicted_before_the_list() {
        const TOPICS: usize = 200;
        let topic = |i: usize| format!("t/{}", i % TOPICS);
        let payload = |n: u64| {
            let mut p = n.to_le_bytes().to_vec();
            p.resize(100, b'x');
            p
        };
        let mut reference = TopicStore::new(big());
        for i in 0..TOPICS {
            stored(reference.insert(msg(&topic(i), &payload(0))));
        }
        let list_len = 100;
        let budget = reference.node_bytes
            + TOPICS * 100
            + list_len * (ROW_OVERHEAD + 100)
            + 20 * (HIST_OVERHEAD + 100);
        // The batch frees a tenth of the budget, so the budget has room for that, too.
        let budget = budget + budget / 16;
        let mut s = TopicStore::new(Limits {
            budget,
            list_len,
            ..big()
        });
        let total = TOPICS * 20;
        for i in 0..total {
            stored(s.insert(msg(&topic(i), &payload(i as u64))));
            settle(&mut s);
            assert!(s.stats().used_bytes <= budget, "over budget at {i}");
            if i % 97 == 0 {
                audit(&s);
            }
        }
        audit(&s);
        let st = s.stats();
        assert_eq!(
            (st.drops, st.list_drops),
            (0, 0),
            "no row left because of memory"
        );
        assert!(
            st.history_bytes <= 40 * (HIST_OVERHEAD + 100),
            "history was evicted"
        );
        assert!(s.hist_order.len() <= 40 && s.hist_order.len() < total / 10);
        // The list is full, newest first.
        assert_eq!(s.list_len(), list_len);
        for i in 0..list_len {
            let want = (total - 1 - i) as u64;
            assert_eq!(payload_of(&s, i)[..8], want.to_le_bytes());
        }
        // Every latest value is intact.
        for n in &s.nodes {
            if let Some(m) = &n.latest {
                assert!(!m.truncated && m.payload.len() == 100);
            }
        }
    }

    #[test]
    fn empty_and_one_byte_payloads() {
        let n = root_cost("a");
        let mut s = TopicStore::new(Limits {
            budget: 2 * n + 4 * per_msg(1),
            node_budget: 4 * n,
            ..big()
        });
        for i in 0..300 {
            let p: &[u8] = if i % 3 == 0 { b"" } else { b"x" };
            stored(s.insert(msg("a", p)));
            settle(&mut s);
            stored(s.insert(msg("b", p)));
            settle(&mut s);
            audit(&s);
        }
        assert_eq!(s.stats().drops, 0);

        // Exactly one empty message fits under the hard ceiling. One byte less does not.
        let hard = n + per_msg(0);
        let budget = (0..).find(|&b: &usize| b + b / 4 >= hard).expect("budget");
        let mut t = TopicStore::new(Limits {
            budget: budget - 1,
            node_budget: n,
            ..big()
        });
        assert_eq!(t.insert(msg("a", b"")), Insert::Dropped);
        assert_eq!(t.stats().topics, 0, "a dropped message creates no node");
        let mut t = TopicStore::new(Limits {
            budget,
            node_budget: n,
            ..big()
        });
        stored(t.insert(msg("a", b"")));
        audit(&t);
        assert_eq!(t.stats().used_bytes, n + per_msg(0));
    }

    #[test]
    fn zero_byte_payloads_in_all_views() {
        let mut s = TopicStore::new(big());
        let a = stored(s.insert(msg("a", b"")));
        sent(&mut s, 1, "a", b"");
        assert_eq!(s.history(a).next().expect("history").payload.len(), 0);
        assert_eq!(payload_of(&s, 1), b"");
        s.set_list_filter(ListFilter {
            text: "a".into(),
            ..ListFilter::default()
        });
        drain(&mut s);
        assert_eq!(s.list_len(), 2, "the topic matches");
        s.set_list_filter(ListFilter {
            text: "zz".into(),
            ..ListFilter::default()
        });
        drain(&mut s);
        assert_eq!(s.list_len(), 0);
        audit(&s);
    }

    #[test]
    fn clear_resets_everything() {
        let mut s = TopicStore::new(Limits {
            topic_cap: 1,
            ..big()
        });
        stored(s.insert(msg("a", b"1")));
        assert_eq!(s.insert(msg("b", b"1")), Insert::TopicDropped);
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        assert_eq!(s.shown().len(), 1);
        sent(&mut s, 7, "a", b"x");
        s.set_list_filter(ListFilter {
            text: "a".into(),
            ..ListFilter::default()
        });
        s.set_paused(true);
        let old = RowId(s.next_row - 1);
        s.clear();
        assert_eq!(s.stats(), StoreStats::default());
        assert!(s.shown().is_empty());
        assert_eq!(s.find("a"), None);
        assert!(!s.is_paused());
        assert_eq!(s.list_len(), 0);
        assert!(!s.set_send_status(7, SendStatus::Sent));
        assert_eq!(stored(s.insert(msg("z", b"1"))), NodeId::raw(0));
        assert_eq!(
            s.insert(msg("q", b"1")),
            Insert::TopicDropped,
            "limits survive clear"
        );
        // The filter survives. A row id is never reused.
        assert_eq!(s.list_filter().text, "a");
        assert!(s.next_row > old.0 + 1);
        assert_eq!(s.list_index_of(old), None);
        audit(&s);
    }

    #[test]
    fn bad_limits_are_fixed() {
        let mut s = TopicStore::new(Limits {
            latest_payload_max: 0,
            topic_cap: 0,
            budget: 0,
            node_budget: 0,
            history_len: 0,
            history_payload_max: 0,
            list_len: 0,
        });
        assert_eq!(s.limits, big());
        stored(s.insert(msg("a", b"1")));
        let small = root_cost("a") - 1;
        let mut s = TopicStore::new(Limits {
            budget: small,
            node_budget: small + 5000,
            ..big()
        });
        assert_eq!(s.limits.node_budget, small);
        assert_eq!(s.insert(msg("a", b"1")), Insert::TopicDropped);
        let s = TopicStore::new(Limits {
            topic_cap: usize::MAX,
            ..big()
        });
        assert_eq!(s.limits.topic_cap, u32::MAX as usize);
    }

    #[test]
    fn many_messages_many_topics() {
        let mut s = TopicStore::new(big());
        for i in 0..100_000u32 {
            let t = i % 10_000;
            let topic = format!("site{}/line{}/dev{}", t % 10, (t / 10) % 10, t / 100);
            stored(s.insert(msg(&topic, &i.to_le_bytes())));
        }
        let st = s.stats();
        assert_eq!(st.messages, 100_000);
        assert_eq!(st.topics, 10 + 100 + 10_000);
        assert_eq!(st.list_rows, 10_000);
        assert_eq!(st.list_drops, 0, "the cap is not a memory drop");
        let site = s.find("site0").expect("site0");
        assert_eq!(s.node(site).subtree_msgs, 10_000);
        assert_eq!(s.node(site).subtree_topics, 1000);
        s.set_expanded(site, true);
        assert_eq!(s.shown().len(), 10 + 10);
        audit(&s);
    }

    #[test]
    fn too_deep_topic_is_dropped() {
        let mut st = TopicStore::new(Limits::default());
        let deep = vec!["a"; MAX_TOPIC_LEVELS + 1].join("/");
        assert_eq!(st.insert(msg(&deep, b"x")), Insert::TopicDropped);
        assert_eq!(st.stats().topic_drops, 1);
        let ok = vec!["a"; MAX_TOPIC_LEVELS].join("/");
        assert!(matches!(st.insert(msg(&ok, b"x")), Insert::Stored(_)));
        assert!(st.get(NodeId::raw(u32::MAX)).is_none());
        audit(&st);
    }

    fn mid_limits() -> Limits {
        Limits {
            topic_cap: 10_000,
            budget: 4 * 1024 * 1024,
            node_budget: 2 * 1024 * 1024,
            ..big()
        }
    }

    /// Adds small values (no eviction runs) until the used bytes reach `target`.
    fn fill_tiny(st: &mut TopicStore, target: usize) {
        let mut i = 0;
        while st.stats().used_bytes < target && i < 20_000 {
            st.insert(msg(&format!("t/{i}"), &[0u8; 600]));
            i += 1;
        }
    }

    /// Runs `work` until it has nothing to do.
    fn settle(s: &mut TopicStore) {
        while s.work(Instant::now() + Duration::from_secs(5)) {}
    }

    #[test]
    fn a_big_message_is_stored_at_once_and_work_evicts_in_a_batch() {
        let limits = mid_limits();
        let mut st = TopicStore::new(limits);
        fill_tiny(&mut st, limits.budget - 64 * 1024);
        assert!(!st.has_work());
        let big = vec![1u8; 400 * 1024];
        let drops = st.stats().drops;
        // The insert does no eviction. The message fits below the hard ceiling.
        assert!(matches!(st.insert(msg("big", &big)), Insert::Stored(_)));
        assert_eq!(st.stats().drops, drops);
        let over = st.stats().used_bytes;
        assert!(over > limits.budget && over <= st.hard_limit(), "{over}");
        assert!(st.has_work());
        settle(&mut st);
        let used = st.stats().used_bytes;
        assert!(used <= limits.budget - limits.budget / 10, "{used}");
        assert!(!st.has_work());
        let id = st.find("big").expect("node");
        assert_eq!(st.node(id).latest.expect("value").payload.len(), big.len());
        audit(&st);
    }

    #[test]
    fn an_insert_above_the_hard_ceiling_is_dropped() {
        let limits = mid_limits();
        let mut st = TopicStore::new(limits);
        let big = vec![1u8; 256 * 1024];
        let mut stored = 0;
        let mut first_drop = None;
        for i in 0..12 {
            match st.insert(msg(&format!("big/{i}"), &big)) {
                Insert::Stored(_) => stored += 1,
                Insert::Dropped => {
                    first_drop.get_or_insert(i);
                }
                other => panic!("{other:?}"),
            }
            assert!(st.stats().used_bytes <= st.hard_limit());
        }
        assert!(
            stored >= 5 && first_drop.is_some(),
            "{stored} {first_drop:?}"
        );
        assert!(st.stats().drops > 0);
        settle(&mut st);
        assert!(st.stats().used_bytes <= limits.budget);
        // After the batch there is room again.
        assert!(matches!(st.insert(msg("big/x", &big)), Insert::Stored(_)));
        audit(&st);
    }

    #[test]
    fn failed_replacement_keeps_the_old_value() {
        let limits = mid_limits();
        let mut st = TopicStore::new(limits);
        st.insert(msg("first", b"old value"));
        let target = st.hard_limit() - 64 * 1024;
        fill_tiny(&mut st, target);
        // Above the hard ceiling: the replacement is dropped and the old value stays.
        let big = vec![1u8; 1024 * 1024];
        assert_eq!(st.insert(msg("first", &big)), Insert::Dropped);
        let id = st.find("first").expect("node");
        let old = st.node(id).latest.expect("value");
        assert_eq!(&old.payload[..], b"old value");
        assert!(!old.truncated);
        assert!(st.stats().used_bytes <= st.hard_limit());
        audit(&st);
    }

    #[test]
    fn same_time_and_size_have_own_identity() {
        let mut s = TopicStore::new(big());
        let id = stored(s.insert(msg("t", b"aa")));
        let first = s.node(id).latest_seq;
        s.insert(msg("t", b"bb"));
        // Same time, same size, other payload: other identity.
        assert_ne!(s.node(id).latest_seq, first);
        let h: Vec<_> = s
            .history_seq(id)
            .map(|(q, m)| (q, m.payload.clone()))
            .collect();
        assert_eq!(h.len(), 2);
        assert_ne!(h[0].0, h[1].0);
        let (q, p) = &h[1];
        assert_eq!(&p[..], b"aa");
        let found = s.history_seq(id).find(|(x, _)| x == q).expect("entry");
        assert_eq!(&found.1.payload[..], b"aa");
        // The newest entry is the latest value.
        assert_eq!(h[0].0, s.node(id).latest_seq);
        // The list row of a message has the same identity.
        let mut rows: Vec<u64> = (0..s.list_len())
            .filter_map(|i| match s.list_row(i)? {
                RowView::Message { seq, .. } => Some(seq),
                _ => None,
            })
            .collect();
        rows.sort_unstable();
        assert_eq!(rows, [h[1].0, h[0].0]);
        // The store gives the latest value a new identity when it empties it.
        let before = s.node(id).latest_seq;
        assert!(s.evict_latest());
        assert_ne!(s.node(id).latest_seq, before);
        // Emptied latest values share one empty props `Arc`.
        let id2 = stored(s.insert(msg("u", b"dd")));
        assert!(s.evict_latest());
        let pa = Arc::clone(&s.node(id).latest.as_ref().expect("a").props);
        let pb = Arc::clone(&s.node(id2).latest.as_ref().expect("b").props);
        assert!(Arc::ptr_eq(&pa, &pb));
        // The identity does not come back after a clear.
        s.clear();
        let id = stored(s.insert(msg("t", b"cc")));
        assert!(
            s.history_seq(id)
                .all(|(x, _)| h.iter().all(|(y, _)| x != *y))
        );
    }

    #[test]
    fn history_ring_and_truncation() {
        let mut s = TopicStore::new(Limits {
            history_len: 3,
            history_payload_max: 4,
            ..big()
        });
        let id = stored(s.insert(msg("t", b"0")));
        for i in 1..5u8 {
            s.insert(msg("t", &[b'0' + i]));
        }
        let h: Vec<_> = s.history(id).map(|m| m.payload[0]).collect();
        assert_eq!(h, [b'4', b'3', b'2'], "newest first, three entries");
        let rev: Vec<_> = s.history(id).rev().map(|m| m.payload[0]).collect();
        assert_eq!(rev, [b'2', b'3', b'4']);
        assert_eq!(s.stats().history_bytes, 3 * (HIST_OVERHEAD + 1));

        // A long payload is truncated in the history (a copy), not in the latest value.
        let long = Bytes::from_static(b"0123456789");
        s.insert(incoming("t", long.clone(), MsgProps::default()));
        let first = s.history(id).next().expect("newest");
        assert_eq!(&first.payload[..], b"0123");
        assert!(first.truncated);
        assert_eq!(first.original_size, 10);
        assert_ne!(first.payload.as_ptr(), long.as_ptr());
        let latest = s.node(id).latest.expect("latest");
        assert_eq!(latest.payload.as_ptr(), long.as_ptr(), "latest shares");
        assert!(!latest.truncated);
        // A payload at the limit is shared.
        let exact = Bytes::from_static(b"abcd");
        s.insert(incoming("t", exact.clone(), MsgProps::default()));
        let first = s.history(id).next().expect("newest");
        assert!(!first.truncated);
        assert_eq!(first.payload.as_ptr(), exact.as_ptr());
        assert_eq!(s.history(NodeId::raw(99)).count(), 0);
        audit(&s);
    }

    #[test]
    fn list_is_newest_first_and_capped() {
        let mut s = TopicStore::new(Limits {
            list_len: 5,
            ..big()
        });
        let mut ids = Vec::new();
        for i in 0..8u8 {
            stored(s.insert(msg("t", &[i])));
            ids.push(RowId(u64::from(i)));
        }
        assert_eq!(s.list_len(), 5);
        assert_eq!(payload_of(&s, 0), [7]);
        assert_eq!(payload_of(&s, 4), [3]);
        assert!(s.list_row(5).is_none());
        assert_eq!(s.list_index_of(ids[7]), Some(0));
        assert_eq!(s.list_index_of(ids[3]), Some(4));
        assert_eq!(s.list_index_of(ids[2]), None, "removed by the cap");
        assert_eq!(s.stats().list_rows, 5);
        assert_eq!(s.stats().list_drops, 0);
        // History is not capped by the list.
        let id = s.find("t").expect("t");
        assert_eq!(s.history(id).count(), 8);

        // A marker lives in the same list.
        let m = s.mark_reconnected(SystemTime::UNIX_EPOCH).expect("marker");
        assert!(matches!(s.list_row(0), Some(RowView::Reconnected { id, .. }) if id == m));
        assert_eq!(s.list_len(), 5);
        assert_eq!(s.list_index_of(m), Some(0));
        match s.list_row(1).expect("row") {
            RowView::Message {
                node,
                topic,
                direction,
                status,
                ..
            } => {
                assert_eq!(
                    (node, topic, direction),
                    (Some(id), "t", Direction::Received)
                );
                assert!(status.is_none());
            }
            other => panic!("{other:?}"),
        }
        audit(&s);
    }

    #[test]
    fn sent_rows_and_status() {
        let mut s = TopicStore::new(Limits {
            list_len: 3,
            ..big()
        });
        let t = stored(s.insert(msg("a/b", b"in")));
        let Insert::Recorded(r1) = sent(&mut s, 1, "a/b", b"out1") else {
            panic!("recorded")
        };
        let Insert::Recorded(_) = sent(&mut s, 2, "new/topic", b"out2") else {
            panic!("recorded")
        };
        // A sent message does not touch the tree, the latest value or the history.
        assert_eq!(s.find("new/topic"), None);
        assert_eq!(s.stats().topics, 2);
        assert_eq!(s.stats().messages, 1);
        assert_eq!(s.history(t).count(), 1);
        assert_eq!(&s.node(t).latest.expect("latest").payload[..], b"in");

        match s.list_row(1).expect("row") {
            RowView::Message {
                id,
                node,
                topic,
                direction,
                status,
                msg,
                seq,
            } => {
                assert_eq!(seq, 0, "a sent row has no identity");
                assert_eq!((id, node, direction), (r1, Some(t), Direction::Sent));
                assert_eq!(status, Some(&SendStatus::Sending));
                assert_eq!(topic.as_ptr(), s.node(t).topic.as_ptr(), "topic is shared");
                assert_eq!(msg.qos, Qos::AtLeastOnce);
            }
            other => panic!("{other:?}"),
        }
        match s.list_row(0).expect("row") {
            RowView::Message { node, topic, .. } => assert_eq!((node, topic), (None, "new/topic")),
            other => panic!("{other:?}"),
        }
        let status_of = |s: &TopicStore, i| match s.list_row(i).expect("row") {
            RowView::Message { status, .. } => status.cloned(),
            other => panic!("{other:?}"),
        };
        assert!(s.set_send_status(2, SendStatus::Acknowledged));
        assert_eq!(status_of(&s, 0), Some(SendStatus::Acknowledged));
        assert!(s.set_send_status(1, SendStatus::Rejected("é".repeat(400))));
        match status_of(&s, 1) {
            Some(SendStatus::Rejected(t)) => assert!(t.len() <= STATUS_MAX && t.starts_with('é')),
            other => panic!("{other:?}"),
        }
        assert!(!s.set_send_status(99, SendStatus::Sent), "unknown op");
        audit(&s);

        // The cap removes the oldest row (the received one), then the first sent row. The
        // op map follows.
        sent(&mut s, 3, "x", b"");
        assert_eq!(s.list_len(), 3);
        assert!(s.set_send_status(1, SendStatus::TimedOut));
        sent(&mut s, 4, "x", b"");
        assert!(
            !s.set_send_status(1, SendStatus::LostOnDisconnect),
            "row removed"
        );
        assert_eq!(s.list_index_of(r1), None);
        assert!(s.set_send_status(2, SendStatus::Sent));
        assert_eq!(s.ops.len(), 3);
        // A repeated op_id points to the newest row.
        sent(&mut s, 3, "x", b"");
        assert_eq!(s.ops.get(&3), Some(&RowId(s.next_row - 1)));
        audit(&s);

        // Rows and the op map go with the memory budget too.
        let mut t = TopicStore::new(Limits {
            budget: 4 * (ROW_OVERHEAD + SENT_EXTRA + 3 + ARC_OVERHEAD),
            ..big()
        });
        for op in 0..20 {
            assert!(matches!(sent(&mut t, op, "abc", b""), Insert::Recorded(_)));
            settle(&mut t);
            audit(&t);
        }
        let rows = t.stats().list_rows;
        assert!((3..=4).contains(&rows), "{rows}");
        assert!(t.stats().list_drops >= 16);
        assert_eq!(t.ops.len(), rows);
        // A sent message that cannot fit is dropped.
        let huge = vec![0u8; t.limits.budget];
        assert_eq!(sent(&mut t, 99, "abc", &huge), Insert::Dropped);
        assert_eq!(t.stats().drops, 1);
    }

    #[test]
    fn list_filter_matching() {
        let mut s = TopicStore::new(big());
        let mut late = vec![b'x'; 1100];
        late.extend_from_slice(b"NEEDLE");
        let mut early = vec![b'x'; 1000];
        early.extend_from_slice(b"needle");
        s.insert(msg("factory/line1/temp", b"{\"V\":21}"));
        s.insert(msg("home/door", b"closed"));
        s.insert(msg("$SYS/broker", b"up"));
        s.insert(msg("n/late", &late));
        s.insert(msg("n/early", &early));
        s.insert(msg("n/unicode", "Ünï".as_bytes()));
        s.mark_reconnected(SystemTime::UNIX_EPOCH);
        sent(&mut s, 1, "factory/cmd", b"stop");
        let count = |s: &mut TopicStore, f: ListFilter| {
            s.set_list_filter(f);
            drain(s);
            s.list_len()
        };
        let text = |t: &str| ListFilter {
            text: t.into(),
            ..ListFilter::default()
        };
        assert_eq!(count(&mut s, ListFilter::default()), 8);
        assert_eq!(
            count(&mut s, text("FACTORY")),
            3,
            "topic, case-insensitive, marker"
        );
        assert_eq!(
            count(&mut s, text("\"v\"")),
            2,
            "payload text, and the marker"
        );
        assert_eq!(
            count(&mut s, text("needle")),
            2,
            "first KiB only (late is out)"
        );
        assert_eq!(count(&mut s, text("ÜNÏ")), 2, "non-ASCII is case-folded");
        assert_eq!(count(&mut s, text("zzz")), 1, "only the marker");
        let dir = |d| ListFilter {
            direction: d,
            ..ListFilter::default()
        };
        assert_eq!(count(&mut s, dir(DirectionFilter::Sent)), 2);
        assert_eq!(count(&mut s, dir(DirectionFilter::Received)), 7);
        let only = |f: &str| ListFilter {
            show_only: Some(f.into()),
            ..ListFilter::default()
        };
        assert_eq!(count(&mut s, only("factory/#")), 3);
        assert_eq!(count(&mut s, only("#")), 7, "# does not match $SYS");
        assert_eq!(count(&mut s, only("+/door")), 2);
        assert_eq!(
            count(&mut s, only("a/#/b")),
            1,
            "invalid filter matches nothing"
        );
        let g = s.filter_generation();
        s.set_list_filter(only("a/#/b"));
        assert_eq!(s.filter_generation(), g, "same filter, no change");
        audit(&s);
    }

    #[test]
    fn list_filter_is_incremental_and_equals_recompute() {
        fn run(limits: Limits, seed: u64, steps: usize) -> StoreStats {
            const TOPICS: [&str; 9] = [
                "a/b",
                "a/c",
                "x/y/z",
                "temp/room1",
                "temp/room2",
                "$SYS/up",
                "a",
                "Temp/Room3",
                "b",
            ];
            let words: [&[u8]; 5] = [b"", b"hello", b"TEMP=21", b"{\"v\":1}", "é".as_bytes()];
            let long = [vec![b'q'; 1500], b"needle".to_vec()].concat();
            let texts = ["", "a", "TEMP", "needle", "É", "zzz", "room"];
            let subs = [None, Some("a/#"), Some("+/b"), Some("temp/+"), Some("#")];
            let dirs = [
                DirectionFilter::All,
                DirectionFilter::Received,
                DirectionFilter::Sent,
            ];
            let mut s = TopicStore::new(limits);
            let mut rng = Rng(seed);
            let mut op = 0;
            for step in 0..steps {
                match rng.below(100) {
                    0..=59 => {
                        let p: &[u8] = if rng.below(9) == 0 {
                            &long
                        } else {
                            words[rng.below(words.len())]
                        };
                        s.insert(msg(TOPICS[rng.below(TOPICS.len())], p));
                    }
                    60..=66 => {
                        op += 1;
                        sent(
                            &mut s,
                            op,
                            TOPICS[rng.below(TOPICS.len())],
                            words[rng.below(5)],
                        );
                    }
                    67..=68 => {
                        s.mark_reconnected(SystemTime::UNIX_EPOCH);
                    }
                    69..=77 => s.set_list_filter(ListFilter {
                        text: texts[rng.below(texts.len())].into(),
                        direction: dirs[rng.below(3)],
                        show_only: subs[rng.below(subs.len())].map(String::from),
                        ..Default::default()
                    }),
                    _ => {
                        // One step with a deadline in the past: the rebuild stays unfinished.
                        s.work(Instant::now());
                    }
                }
                audit(&s);
                if step % 25 == 0 {
                    drain(&mut s);
                    assert!(!s.has_work());
                    let want = naive_ids(&s, &s.lf.filter.clone());
                    assert_eq!(view_ids(&s), want, "step {step}");
                    for (i, id) in want.iter().enumerate() {
                        assert_eq!(s.list_index_of(RowId(*id)), Some(i));
                    }
                }
            }
            s.stats()
        }
        let roomy = Limits {
            list_len: 300,
            history_len: 5,
            ..big()
        };
        let st = run(roomy, 0x9E37_79B9_7F4A_7C15, 4000);
        assert_eq!(st.list_rows, 300);
        // Tight memory: rows leave because of the budget.
        let tight = Limits {
            list_len: 100,
            history_len: 4,
            budget: 40_000,
            node_budget: 20_000,
            ..big()
        };
        let st = run(tight, 0x1234_5678_9ABC_DEF1, 4000);
        assert!(st.list_drops > 0);
    }

    #[test]
    fn a_rebuild_with_a_past_deadline_converges() {
        let mut s = TopicStore::new(big());
        for i in 0..3000 {
            s.insert(msg(&format!("t/{}", i % 40), format!("v{i}").as_bytes()));
        }
        s.set_list_filter(ListFilter {
            text: "v29".into(),
            ..ListFilter::default()
        });
        assert!(s.has_work());
        let before = s.list_len();
        assert!(s.work(Instant::now()), "one step is not enough");
        assert!(s.list_len() >= before, "the view grows");
        // Rows arrive and leave while the rebuild runs.
        for i in 0..200 {
            s.insert(msg("t/new", format!("v29{i}").as_bytes()));
            s.work(Instant::now());
        }
        let calls = drain(&mut s);
        assert!(calls >= 1);
        assert_eq!(view_ids(&s), naive_ids(&s, &s.lf.filter.clone()));
        audit(&s);
        // A generous deadline finishes in one call.
        s.set_list_filter(ListFilter {
            text: "v1".into(),
            ..ListFilter::default()
        });
        assert!(!s.work(Instant::now() + Duration::from_secs(30)));
        assert_eq!(view_ids(&s), naive_ids(&s, &s.lf.filter.clone()));
    }

    #[test]
    fn tree_filter_keeps_ancestors_and_opens_them() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for t in [
            "factory/line1/temp",
            "factory/line1/speed",
            "factory/line2/temp",
            "home/garage/door",
            "home/temp",
            "other",
        ] {
            s.insert(msg(t, b"1"));
        }
        s.set_tree_filter(TreeFilter {
            text: "TEMP".into(),
            ..TreeFilter::default()
        });
        drain(&mut s);
        assert_eq!(
            row_paths(&mut s),
            [
                "factory",
                "factory/line1",
                "factory/line1/temp",
                "factory/line2",
                "factory/line2/temp",
                "home",
                "home/temp"
            ]
        );
        let f = s.find("factory").expect("factory");
        let l1t = s.find("factory/line1/temp").expect("temp");
        assert!(s.node(f).expanded && s.node(f).has_children);
        assert!(!s.node(l1t).expanded && !s.node(l1t).has_children);
        // New nodes: a match shows at once, others do not.
        s.insert(msg("home/garage/temperature", b"1"));
        s.insert(msg("home/garage/light", b"1"));
        assert!(row_paths(&mut s).contains(&"home/garage/temperature".to_string()));
        assert!(!row_paths(&mut s).contains(&"home/garage/light".to_string()));
        assert!(!row_paths(&mut s).contains(&"home/garage/door".to_string()));
        audit(&s);

        // Show only: a subscription match. `factory/#` matches the whole subtree.
        s.set_tree_filter(TreeFilter {
            text: String::new(),
            show_only: Some("factory/+/temp".into()),
            ..Default::default()
        });
        drain(&mut s);
        assert_eq!(
            row_paths(&mut s),
            [
                "factory",
                "factory/line1",
                "factory/line1/temp",
                "factory/line2",
                "factory/line2/temp",
            ]
        );
        // Both filters together.
        s.set_tree_filter(TreeFilter {
            text: "line2".into(),
            show_only: Some("factory/#".into()),
            ..Default::default()
        });
        drain(&mut s);
        assert_eq!(
            row_paths(&mut s),
            ["factory", "factory/line2", "factory/line2/temp"]
        );
        audit(&s);

        // No filter: the expansion flags rule again.
        s.set_tree_filter(TreeFilter::default());
        assert!(!s.has_work());
        assert_eq!(row_paths(&mut s), ["factory", "home", "other"]);
        assert!(!s.node(f).expanded);
        audit(&s);
    }

    #[test]
    fn tree_filter_rebuild_is_resumable() {
        let mut s = TopicStore::new(big());
        for i in 0..700 {
            s.insert(msg(&format!("g{}/n{}", i % 7, i), b"1"));
        }
        s.set_tree_filter(TreeFilter {
            text: "n6".into(),
            ..TreeFilter::default()
        });
        assert!(s.work(Instant::now()), "700 nodes need more than one step");
        let partial = s.shown().len();
        // A node that arrives during the rebuild is covered.
        s.insert(msg("g1/n6-late", b"1"));
        s.insert(msg("g1/other", b"1"));
        audit(&s);
        drain(&mut s);
        assert!(s.shown().len() > partial);
        let paths = row_paths(&mut s);
        assert!(paths.contains(&"g1/n6-late".to_string()));
        assert!(!paths.contains(&"g1/other".to_string()));
        audit(&s);
        // A filter change restarts the rebuild.
        s.set_tree_filter(TreeFilter {
            text: "other".into(),
            ..TreeFilter::default()
        });
        s.work(Instant::now());
        s.set_tree_filter(TreeFilter {
            text: "n69".into(),
            ..TreeFilter::default()
        });
        drain(&mut s);
        audit(&s);
        assert!(
            row_paths(&mut s)
                .iter()
                .all(|p| p.contains("n69") || !p.contains('/'))
        );
    }

    #[test]
    fn pause_freezes_the_list() {
        let mut s = TopicStore::new(big());
        for i in 0..20u8 {
            s.insert(msg(&format!("t/{}", i % 3), &[i]));
        }
        let before = view_ids(&s);
        s.set_paused(true);
        assert!(s.is_paused());
        assert_eq!(view_ids(&s), before);
        assert_eq!(s.paused_new(), 0);
        for i in 20..30u8 {
            s.insert(msg("t/0", &[i]));
        }
        sent(&mut s, 1, "t/0", b"s");
        sent(&mut s, 2, "u", b"s");
        s.mark_reconnected(SystemTime::UNIX_EPOCH);
        assert!(matches!(s.insert(msg("deep", b"d")), Insert::Stored(_)));
        assert_eq!(view_ids(&s), before, "frozen while rows arrive");
        assert_eq!(s.list_len(), 20);
        assert_eq!(s.paused_new(), 10 + 2 + 1, "markers are not counted");
        for (i, id) in before.iter().enumerate() {
            assert_eq!(s.list_index_of(RowId(*id)), Some(i));
        }
        assert_eq!(payload_of(&s, 0), [19]);
        // A status change shows in the frozen list.
        assert!(s.set_send_status(1, SendStatus::Sent));
        audit(&s);
        s.set_paused(false);
        assert_eq!(s.list_len(), 20 + 10 + 2 + 1 + 1);
        assert!(matches!(s.list_row(1), Some(RowView::Reconnected { .. })));
        assert_eq!(s.stats().list_rows, s.list_len());
        audit(&s);
    }

    #[test]
    fn pause_shows_removed_rows_and_one_marker() {
        let n = root_cost("a");
        // The extra room is the copy of the latest value that the pause keeps.
        let mut s = TopicStore::new(Limits {
            budget: n + 3 * per_msg(200) + FROZEN_OVERHEAD + 200,
            node_budget: 4 * n,
            ..big()
        });
        for i in 0..3u8 {
            stored(s.insert(msg("a", &[i; 200])));
            settle(&mut s);
        }
        let frozen = view_ids(&s);
        assert_eq!(frozen.len(), 3);
        s.set_paused(true);
        drain(&mut s);
        let mut dropped = 0;
        for i in 0..6u8 {
            if s.insert(msg("a", &[10 + i; 200])) == Insert::Dropped {
                dropped += 1;
            }
            settle(&mut s);
            audit(&s);
        }
        assert_eq!(dropped, 0);
        assert_eq!(s.paused_new(), 6, "removed messages still count");
        assert!(s.stats().list_drops > 0);
        // Layout: present rows, one marker, then the removed rows (newest removed first).
        let ids = view_ids(&s);
        let marker = ids.iter().position(|id| *id == u64::MAX).expect("marker");
        assert_eq!(ids.iter().filter(|id| **id == u64::MAX).count(), 1);
        assert_eq!(
            ids.len(),
            frozen.len() + 1,
            "the frozen rows keep their place"
        );
        assert_eq!(
            &ids[..marker],
            &frozen[..marker],
            "present rows did not move"
        );
        assert_eq!(
            &ids[marker + 1..],
            &frozen[marker..],
            "removed rows keep their ids"
        );
        for (i, id) in ids.iter().enumerate() {
            if *id != u64::MAX {
                assert_eq!(s.list_index_of(RowId(*id)), Some(i));
            }
        }
        assert!(matches!(s.list_row(marker), Some(RowView::RemovedMarker)));
        if let Some(RowView::Removed { .. }) = s.list_row(ids.len() - 1) {
        } else {
            panic!("the oldest frozen row is removed");
        }
        s.set_paused(false);
        assert_eq!(view_ids(&s).len(), s.stats().list_rows);
        assert!(!view_ids(&s).contains(&u64::MAX));
        audit(&s);
    }

    #[test]
    fn a_sent_row_keeps_its_status_when_a_filter_hides_it() {
        let mut s = TopicStore::new(big());
        let Insert::Recorded(id) = sent(&mut s, 1, "a/1", b"x") else {
            panic!("a sent row");
        };
        assert_eq!(s.row_send_status(id), Some(&SendStatus::Sending));
        s.set_list_filter(ListFilter {
            show_only: Some("b/#".into()),
            ..ListFilter::default()
        });
        drain(&mut s);
        assert_eq!(s.list_index_of(id), None, "the filter hides the row");
        assert_eq!(s.row_send_status(id), Some(&SendStatus::Sending));
        // The result changes while the row is hidden.
        assert!(s.set_send_status(1, SendStatus::Acknowledged));
        assert_eq!(s.row_send_status(id), Some(&SendStatus::Acknowledged));
        // A received row has no send status.
        let Insert::Stored(_) = s.insert(msg("b/1", b"x")) else {
            panic!("stored");
        };
        assert_eq!(s.row_send_status(RowId(u64::MAX)), None);
    }

    #[test]
    fn watched_new_counts_while_not_paused_and_only_matching_rows() {
        let mut s = TopicStore::new(big());
        s.insert(msg("a/1", b"x"));
        assert_eq!(s.watched_new(), 0);
        s.watch_new(true);
        s.insert(msg("a/2", b"x"));
        sent(&mut s, 1, "b/1", b"x");
        s.mark_reconnected(std::time::SystemTime::now());
        assert_eq!(s.watched_new(), 2, "received and sent; no markers");
        assert_eq!(s.paused_new(), 0, "the pause counter is separate");
        // A filter change starts again.
        s.set_list_filter(ListFilter {
            show_only: Some("a/#".into()),
            ..ListFilter::default()
        });
        assert_eq!(s.watched_new(), 0);
        drain(&mut s);
        s.insert(msg("a/3", b"x"));
        s.insert(msg("b/2", b"x"));
        assert_eq!(s.watched_new(), 1, "only the rows that match the filter");
        // Off, and on again, set the count to 0.
        s.watch_new(false);
        s.insert(msg("a/4", b"x"));
        assert_eq!(s.watched_new(), 0);
        s.watch_new(true);
        assert_eq!(s.watched_new(), 0);
    }

    #[test]
    fn paused_new_counts_only_matching_rows() {
        let mut s = TopicStore::new(big());
        s.insert(msg("a/1", b"x"));
        s.insert(msg("b/1", b"x"));
        s.set_list_filter(ListFilter {
            show_only: Some("a/#".into()),
            ..ListFilter::default()
        });
        drain(&mut s);
        s.set_paused(true);
        s.insert(msg("a/2", b"x"));
        s.insert(msg("b/2", b"x"));
        sent(&mut s, 1, "a/3", b"x");
        sent(&mut s, 2, "b/3", b"x");
        assert_eq!(s.paused_new(), 2);
        assert_eq!(s.list_len(), 1);
        // A filter change starts again from now. The view takes the rows that exist now.
        s.set_list_filter(ListFilter {
            show_only: Some("b/#".into()),
            ..ListFilter::default()
        });
        assert_eq!(s.paused_new(), 0);
        drain(&mut s);
        assert_eq!(s.list_len(), 3, "b/1, b/2, b/3");
        s.insert(msg("b/4", b"x"));
        s.insert(msg("a/4", b"x"));
        assert_eq!((s.paused_new(), s.list_len()), (1, 3));
        // The same filter again changes nothing.
        s.set_list_filter(ListFilter {
            show_only: Some("b/#".into()),
            ..ListFilter::default()
        });
        assert_eq!(s.paused_new(), 1);
        // A tree filter change restarts too.
        s.set_tree_filter(TreeFilter {
            text: "b".into(),
            ..TreeFilter::default()
        });
        assert_eq!(s.paused_new(), 0);
        audit(&s);
        s.set_paused(false);
        s.set_paused(true);
        assert_eq!(s.paused_new(), 0, "a new pause starts at 0");
        audit(&s);
    }

    #[test]
    fn pause_snapshot_of_the_tree() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for t in ["a/b", "a/c", "z"] {
            s.insert(msg(t, b"first value"));
        }
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        let live = row_paths(&mut s);
        assert_eq!(live, ["a", "a/b", "a/c", "z"]);
        let used = s.stats().used_bytes;
        s.set_paused(true);
        assert!(s.has_work(), "pause only starts the snapshot");
        assert_eq!(row_paths(&mut s), live, "until then the tree is live");
        drain(&mut s);
        assert!(s.stats().used_bytes > used, "the snapshot is charged");
        let ab = s.find("a/b").expect("a/b");
        s.insert(msg("a/b", b"second"));
        s.insert(msg("a/new", b"x"));
        s.insert(msg("q", b"x"));
        assert_eq!(row_paths(&mut s), live, "rows are frozen");
        let n = s.node(ab);
        assert_eq!((n.msg_count, n.preview), (1, Some("first value")));
        assert_eq!(
            &n.latest.expect("latest").payload[..],
            b"first value",
            "latest is the one of the pause"
        );
        assert_eq!(s.node(a).subtree_msgs, 2);
        audit(&s);
        // The user expands a node: the snapshot is taken again, with new counts. The cutoff stays
        // at the pause, so the topics made after it (a/new, q, z/deep) do not show.
        let z = s.find("z").expect("z");
        s.insert(msg("z/deep", b"x"));
        s.set_expanded(z, true);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), live);
        assert_eq!(s.node(ab).msg_count, 1, "the count of the pause");
        assert!(!s.node(z).has_children, "z/deep is newer than the pause");
        audit(&s);
        s.set_paused(false);
        assert!(s.node(z).has_children, "a chevron after Resume");
        assert_eq!(s.stats().used_bytes, {
            let _ = s.shown();
            s.stats().used_bytes
        });
        assert!(s.node(ab).preview.is_none());
        assert_eq!(s.node(ab).msg_count, 2);
        assert_eq!(s.snap_bytes, 0);
        audit(&s);
    }

    #[test]
    fn fresh_marks_the_topic_and_its_parents_only() {
        let at = |t: &str, tick: u32| Incoming {
            fresh_tick: tick,
            ..msg(t, b"x")
        };
        let mut s = TopicStore::new(big());
        for t in ["a/b/c", "a/b/d", "a/b/c/e"] {
            s.insert(at(t, 4));
        }
        s.insert(at("a/b/c", 10));
        let f = |s: &TopicStore, t: &str| s.node(s.find(t).expect("topic")).fresh;
        assert_eq!(
            ["a", "a/b", "a/b/c"].map(|t| f(&s, t)),
            [10, 10, 10],
            "the topic and its parents"
        );
        assert_eq!(f(&s, "a/b/d"), 4, "a sibling keeps its tick");
        assert_eq!(f(&s, "a/b/c/e"), 4, "a child keeps its tick");
        // An older tick (a message that waited in the queue) never lowers the value.
        s.insert(at("a/b/d", 6));
        assert_eq!((f(&s, "a/b"), f(&s, "a/b/d")), (10, 6));
        // The paused snapshot copies the tick with the counts.
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        s.set_expanded(s.find("a/b").expect("a/b"), true);
        s.set_paused(true);
        drain(&mut s);
        s.shown(); // the render publishes the snapshot
        s.insert(at("a/b/d", 20));
        assert_eq!(f(&s, "a/b/d"), 6, "frozen with the counts");
        assert_eq!(f(&s, "a"), 10);
        s.set_paused(false);
        assert_eq!(f(&s, "a/b/d"), 20);
    }

    #[test]
    fn snapshot_is_bounded_by_the_budget() {
        // Many visible rows and a small budget: the snapshot has fewer rows. It never exceeds
        // the budget.
        let mut s = TopicStore::new(Limits {
            budget: 400_000,
            node_budget: 300_000,
            ..big()
        });
        for i in 0..600 {
            s.insert(msg(&format!("t{i:04}"), b"x"));
            audit(&s);
        }
        s.set_paused(true);
        drain(&mut s);
        audit(&s);
        assert!(s.shown().len() <= 600);
        assert!(s.stats().used_bytes <= 400_000);
    }

    #[test]
    fn subscription_colours() {
        let mut s = TopicStore::new(big());
        let t = stored(s.insert(msg("factory/line1/temp", b"1")));
        let sys = stored(s.insert(msg("$SYS/up", b"1")));
        let other = stored(s.insert(msg("home/door", b"1")));
        assert_eq!(s.colour_of(t), None, "no subscriptions");
        s.set_subscriptions(vec!["secret/#".into(), "factory/#".into(), "#".into()]);
        assert_eq!(s.colour_of(t), Some(1), "first match wins");
        assert_eq!(s.colour_of(t), Some(1), "cached");
        assert_eq!(s.colour_of(other), Some(2));
        assert_eq!(s.colour_of(sys), None, "# does not match $SYS");
        assert_eq!(s.colour_of(NodeId::raw(999)), None);
        s.set_subscriptions(vec!["#".into(), "factory/#".into(), "$SYS/#".into()]);
        assert_eq!(s.colour_of(t), Some(0));
        assert_eq!(s.colour_of(sys), Some(2));
        assert_eq!(s.colour_of_topic("x/y"), Some(0));
        assert_eq!(s.colour_of_topic("$x"), None);
        s.set_subscriptions(vec!["a/b#".into()]);
        assert_eq!(s.colour_of(t), None, "an invalid filter matches nothing");
    }

    #[test]
    fn colours_equal_brute_force_on_random_filters() {
        let words = ["a", "b", "c", "", "$SYS", "+", "#"];
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let level = |rng: &mut Rng, wild: bool| {
            let n = if wild { words.len() } else { 5 };
            words[rng.below(n)]
        };
        let mut s = TopicStore::new(big());
        let mut topics = Vec::new();
        for _ in 0..300 {
            let depth = 1 + rng.below(4);
            let t: Vec<_> = (0..depth).map(|_| level(&mut rng, false)).collect();
            topics.push(t.join("/"));
        }
        let ids: Vec<_> = topics
            .iter()
            .map(|t| stored(s.insert(msg(t, b"x"))))
            .collect();
        let mut some = 0;
        for round in 0..40 {
            let filters: Vec<String> = (0..1 + rng.below(30))
                .map(|_| {
                    let depth = 1 + rng.below(4);
                    let f: Vec<_> = (0..depth).map(|_| level(&mut rng, true)).collect();
                    let f = f.join("/");
                    match rng.below(6) {
                        0 => format!("$share/g/{f}"),
                        1 => format!("{f}+"),
                        _ => f,
                    }
                })
                .collect();
            s.set_subscriptions(filters.clone());
            for (id, t) in ids.iter().zip(&topics) {
                let want = filters.iter().position(|f| topic::matches(f, t));
                assert_eq!(s.colour_of(*id), want, "round {round}: {t} in {filters:?}");
                assert_eq!(s.colour_of_topic(t), want);
                some += usize::from(want.is_some());
            }
        }
        assert!(some > 500, "weak test data: {some}");
        // The same list again keeps the cache (no new revision).
        let rev = s.sub_rev;
        s.set_subscriptions(s.subs.raw.clone());
        assert_eq!(s.sub_rev, rev);
    }

    const ORDERS: [TreeSort; 4] = [
        TreeSort::NewAtTop,
        TreeSort::NewAtBottom,
        TreeSort::NameAsc,
        TreeSort::NameDesc,
    ];

    /// The paths of the children of `parent`, in the order `order`.
    fn child_paths(s: &TopicStore, order: TreeSort, parent: Option<NodeId>) -> Vec<String> {
        s.children_in(order, parent).map(|id| s.path(id)).collect()
    }

    /// `row_index` finds each row of each order, and gives `None` for a hidden or a removed node.
    #[test]
    fn row_index_finds_the_rows_in_every_order() {
        for order in ORDERS {
            let mut s = TopicStore::new(big());
            s.set_tree_sort(order);
            for t in ["b/y", "a/z", "a/b", "c", "b/x", "a/y"] {
                s.insert(msg(t, b"x"));
            }
            for p in ["a", "b"] {
                let id = s.find(p).expect("node");
                s.set_expanded(id, true);
            }
            let rows = s.shown().to_vec();
            assert_eq!(rows.len(), 8, "{order:?}: rows");
            for (i, id) in rows.iter().enumerate() {
                assert_eq!(s.row_index(*id), Some(i), "{order:?}");
            }
            let hidden = s.find("a/y").expect("node");
            let a = s.find("a").expect("node");
            s.set_expanded(a, false);
            assert_eq!(s.shown().len(), 5, "{order:?}: collapsed");
            assert_eq!(s.row_index(hidden), None, "{order:?}: hidden");
            assert!(s.row_index(a).is_some(), "{order:?}: a");
        }
    }

    /// Rows in each order, written by hand (not computed by the store). The topics, in the order
    /// of arrival: b/y, a/z, a/b, c, b/x, a/y. So the roots are b, a, c (oldest first), the
    /// children of a are z, b, y, and the children of b are y, x.
    #[test]
    fn static_orders_give_the_hand_written_rows() {
        // Per order: the roots, all open, a closed, after the removal of a/b, after a/n (it takes
        // the slot of a/b), and with the filter "y".
        type Case = (TreeSort, [&'static [&'static str]; 6]);
        let cases: [Case; 4] = [
            (
                TreeSort::NameAsc,
                [
                    &["a", "b", "c"],
                    &["a", "a/b", "a/y", "a/z", "b", "b/x", "b/y", "c"],
                    &["a", "b", "b/x", "b/y", "c"],
                    &["a", "a/y", "a/z", "b", "b/x", "b/y", "c"],
                    &["a", "a/n", "a/y", "a/z", "b", "b/x", "b/y", "c"],
                    &["a", "a/y", "b", "b/y"],
                ],
            ),
            (
                TreeSort::NameDesc,
                [
                    &["c", "b", "a"],
                    &["c", "b", "b/y", "b/x", "a", "a/z", "a/y", "a/b"],
                    &["c", "b", "b/y", "b/x", "a"],
                    &["c", "b", "b/y", "b/x", "a", "a/z", "a/y"],
                    &["c", "b", "b/y", "b/x", "a", "a/z", "a/y", "a/n"],
                    &["b", "b/y", "a", "a/y"],
                ],
            ),
            (
                TreeSort::NewAtBottom,
                [
                    &["b", "a", "c"],
                    &["b", "b/y", "b/x", "a", "a/z", "a/b", "a/y", "c"],
                    &["b", "b/y", "b/x", "a", "c"],
                    &["b", "b/y", "b/x", "a", "a/z", "a/y", "c"],
                    &["b", "b/y", "b/x", "a", "a/z", "a/y", "a/n", "c"],
                    &["b", "b/y", "a", "a/y"],
                ],
            ),
            (
                TreeSort::NewAtTop,
                [
                    &["c", "a", "b"],
                    &["c", "a", "a/y", "a/b", "a/z", "b", "b/x", "b/y"],
                    &["c", "a", "b", "b/x", "b/y"],
                    &["c", "a", "a/y", "a/z", "b", "b/x", "b/y"],
                    &["c", "a", "a/n", "a/y", "a/z", "b", "b/x", "b/y"],
                    &["a", "a/y", "b", "b/y"],
                ],
            ),
        ];
        for (order, [roots, open, closed, removed, reused, filtered]) in cases {
            let mut s = TopicStore::new(big());
            s.set_tree_sort(order);
            for t in ["b/y", "a/z", "a/b", "c", "b/x", "a/y"] {
                s.insert(msg(t, b"x"));
            }
            let check = |s: &mut TopicStore, want: &[&str], what: &str| {
                s.begin_batch();
                assert_eq!(row_paths(s), want, "{order:?}: {what}");
                let rebuilt = s.rebuild_rows();
                assert_eq!(s.shown(), &rebuilt[..], "{order:?}: {what}");
                audit(s);
            };
            // Every step up to the filter changes the rows with splices only.
            check(&mut s, roots, "roots");
            let walks = s.walks;
            let (a, b) = (s.find("a").expect("a"), s.find("b").expect("b"));
            s.set_expanded(b, true);
            s.set_expanded(a, true);
            check(&mut s, open, "expanded");
            s.set_expanded(a, false);
            check(&mut s, closed, "a collapsed");
            s.set_expanded(a, true);
            check(&mut s, open, "a expanded again");
            let ab = s.find("a/b").expect("a/b");
            s.remove_leaf(ab);
            check(&mut s, removed, "a/b removed");
            let n = stored(s.insert(msg("a/n", b"x")));
            assert_eq!(n.idx, ab.idx, "the slot of a/b is reused");
            check(&mut s, reused, "slot reuse");
            assert_eq!(
                s.walks, walks,
                "{order:?}: no rebuild walk before the filter"
            );
            s.set_tree_filter(TreeFilter {
                text: "y".into(),
                show_only: None,
                ..Default::default()
            });
            drain(&mut s);
            check(&mut s, filtered, "filter");
        }
    }

    /// The values of a node that a reader sees: counts, latest payload, identity, `fresh` and the
    /// identities of the history.
    #[allow(clippy::type_complexity)]
    fn seen(s: &TopicStore, t: &str) -> ((u64, u64, u32, u32), Vec<u8>, u64, Vec<u64>) {
        let id = s.find(t).expect("topic");
        let n = s.node(id);
        (
            (n.msg_count, n.subtree_msgs, n.subtree_topics, n.fresh),
            n.latest.map(|m| m.payload.to_vec()).unwrap_or_default(),
            n.latest_seq,
            s.history_seq(id).map(|(q, _)| q).collect(),
        )
    }

    fn ticked(topic: &str, payload: &[u8], tick: u32) -> Incoming {
        Incoming {
            fresh_tick: tick,
            ..msg(topic, payload)
        }
    }

    #[test]
    fn paused_values_stay_at_the_pause_until_resume() {
        let mut s = TopicStore::new(big());
        for (t, p, tick) in [
            ("a/b", "1", 1),
            ("a/b", "2", 2),
            ("a/c", "3", 3),
            ("a", "4", 4),
        ] {
            s.insert(ticked(t, p.as_bytes(), tick));
        }
        let topics = ["a", "a/b", "a/c"];
        s.set_paused(true);
        let used = s.used();
        let before: Vec<_> = topics.iter().map(|t| seen(&s, t)).collect();
        // New messages: on a topic, below a topic, on a new topic, on a parent.
        for (t, p) in [
            ("a/b", "5"),
            ("a/b/x", "6"),
            ("a/c", "7"),
            ("a", "8"),
            ("z", "9"),
        ] {
            s.insert(ticked(t, p.as_bytes(), 9));
        }
        let after: Vec<_> = topics.iter().map(|t| seen(&s, t)).collect();
        assert_eq!(before, after, "the details and the counts do not move");
        assert!(s.used() > used, "the copies and the new data are charged");
        audit(&s);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a"], "z is new");
        audit(&s);
        s.set_paused(false);
        assert!(s.frozen.is_empty() && s.frozen_bytes == 0);
        let live = seen(&s, "a/b");
        assert_eq!(live.0, (3, 4, 1, 9), "live again");
        assert_eq!(live.1, b"5");
        assert_eq!(s.history_seq(s.find("a/b").expect("a/b")).count(), 3);
        audit(&s);
    }

    #[test]
    fn paused_expand_shows_the_counts_and_previews_of_the_pause() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for t in ["a/b", "a/c"] {
            s.insert(msg(t, b"old"));
        }
        s.set_paused(true);
        drain(&mut s);
        s.insert(msg("a/b", b"newer"));
        s.insert(msg("a/b", b"newest"));
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a", "a/b", "a/c"]);
        let b = s.find("a/b").expect("a/b");
        let n = s.node(b);
        assert_eq!((n.msg_count, n.subtree_msgs), (1, 1));
        assert_eq!(n.preview, Some("old"));
        assert_eq!(s.node(a).subtree_msgs, 2);
        // A collapse and an expand rebuild the snapshot again, with the same values.
        s.set_expanded(a, false);
        drain(&mut s);
        s.set_expanded(a, true);
        drain(&mut s);
        let n = s.node(b);
        assert_eq!((n.msg_count, n.preview), (1, Some("old")));
        audit(&s);
    }

    #[test]
    fn paused_history_overflow_keeps_the_latest_of_the_pause() {
        let mut s = TopicStore::new(Limits {
            history_len: 3,
            ..big()
        });
        for p in ["1", "2"] {
            s.insert(msg("t", p.as_bytes()));
        }
        s.set_paused(true);
        let before = seen(&s, "t");
        for i in 0..10 {
            s.insert(msg("t", format!("n{i}").as_bytes()));
        }
        let after = seen(&s, "t");
        assert_eq!(
            (after.0, &after.1, after.2),
            (before.0, &before.1, before.2)
        );
        assert!(after.3.iter().all(|q| before.3.contains(q)), "no new entry");
        audit(&s);
        s.set_paused(false);
        assert_eq!(seen(&s, "t").1, b"n9");
    }

    #[test]
    fn paused_memory_eviction_keeps_the_latest_of_the_pause() {
        let mut s = TopicStore::new(big());
        s.insert(msg("t", b"payload"));
        s.set_paused(true);
        s.insert(msg("other", b"x"));
        let used = s.used();
        // Only the value after the pause goes. The eviction lowers the memory.
        assert!(s.evict_latest());
        assert!(s.used() < used);
        assert!(!s.evict_latest(), "the value of the pause stays");
        assert_eq!(seen(&s, "t").1, b"payload");
        assert_eq!(seen(&s, "t").0.0, 1);
        audit(&s);
        // A replaced value is held by its copy, and is not evictable.
        s.insert(msg("t", b"newer"));
        assert!(s.evict_latest());
        assert_eq!(seen(&s, "t").1, b"payload");
        audit(&s);
        s.set_paused(false);
        assert_eq!(seen(&s, "t").1, b"");
    }

    #[test]
    fn clear_while_paused_drops_the_pause_values() {
        let mut s = TopicStore::new(big());
        s.insert(msg("t", b"1"));
        s.set_paused(true);
        s.insert(msg("t", b"2"));
        assert_eq!(s.frozen.len(), 1);
        drop(s.take_messages());
        assert!(s.frozen.is_empty() && s.frozen_bytes == 0);
        assert!(s.is_paused());
        audit(&s);
    }

    #[test]
    fn arrival_lists_survive_removals_and_slot_reuse() {
        let mut s = TopicStore::new(big());
        for t in ["x", "y", "z"] {
            s.insert(msg(t, b"1"));
        }
        let forward = |s: &TopicStore| child_paths(s, TreeSort::NewAtBottom, None);
        let backward = |s: &TopicStore| child_paths(s, TreeSort::NewAtTop, None);
        assert_eq!(forward(&s), ["x", "y", "z"]);
        assert_eq!(backward(&s), ["z", "y", "x"]);
        // The middle one goes, and a new topic takes its slot: it is the newest.
        let y = s.find("y").expect("y");
        s.remove_leaf(y);
        let w = stored(s.insert(msg("w", b"1")));
        assert_eq!(w.idx, y.idx);
        assert_eq!(forward(&s), ["x", "z", "w"]);
        assert_eq!(backward(&s), ["w", "z", "x"]);
        audit(&s);
        // The head and the tail go.
        for t in ["x", "w"] {
            s.remove_leaf(s.find(t).expect("topic"));
            audit(&s);
        }
        assert_eq!(forward(&s), ["z"]);
        assert_eq!(backward(&s), ["z"]);
        s.remove_leaf(s.find("z").expect("z"));
        assert!(forward(&s).is_empty() && backward(&s).is_empty());
        assert_eq!((s.root_head, s.root_tail), (NIL, NIL));
        // The children of a parent have their own list, and `born` of an inner level is the
        // sequence of the message that made it.
        s.insert(msg("p/a", b"1"));
        s.insert(msg("p/b", b"1"));
        s.insert(msg("q/c", b"1"));
        let (p, q) = (s.find("p").expect("p"), s.find("q").expect("q"));
        assert_eq!(
            child_paths(&s, TreeSort::NewAtBottom, Some(p)),
            ["p/a", "p/b"]
        );
        assert_eq!(child_paths(&s, TreeSort::NewAtTop, Some(p)), ["p/b", "p/a"]);
        let born = |id: NodeId| s.nodes[id.ix()].born;
        assert_eq!(born(p), born(s.find("p/a").expect("p/a")));
        assert!(born(p) < born(q));
        audit(&s);
    }

    /// The Tree after Pause, in each order: the snapshot skips the topics that were made after
    /// the pause, also in a reused slot, and an ancestor does not show for a newer match. The
    /// new topics are in the store while the snapshot walk runs.
    #[test]
    fn paused_snapshot_skips_topics_born_after_the_pause() {
        let want: [(TreeSort, &[&str]); 4] = [
            (TreeSort::NameAsc, &["a", "a/1", "a/2", "b", "c"]),
            (TreeSort::NameDesc, &["c", "b", "a", "a/2", "a/1"]),
            (TreeSort::NewAtBottom, &["b", "a", "a/2", "a/1", "c"]),
            (TreeSort::NewAtTop, &["c", "a", "a/1", "a/2", "b"]),
        ];
        for (order, rows) in want {
            let mut s = TopicStore::new(big());
            s.set_tree_sort(order);
            for t in ["tmp", "b", "a/2", "a/1", "c"] {
                s.insert(msg(t, b"1"));
            }
            s.remove_leaf(s.find("tmp").expect("tmp"));
            let a = s.find("a").expect("a");
            s.set_expanded(a, true);
            s.set_paused(true);
            for t in ["tmp2", "a/3", "d"] {
                s.insert(msg(t, b"2"));
            }
            let tmp2 = s.find("tmp2").expect("tmp2");
            assert_eq!(tmp2.idx, 0, "tmp2 reuses the slot of tmp");
            drain(&mut s);
            assert_eq!(row_paths(&mut s), rows, "{order:?}");
            assert!(s.get(tmp2).is_some(), "the node is live");
            audit(&s);
        }

        // With a tree filter: 100 topics make the scan longer than one work step.
        let filtered: [(TreeSort, &[&str]); 4] = [
            (TreeSort::NameAsc, &["p", "p/q1", "q"]),
            (TreeSort::NameDesc, &["q", "p", "p/q1"]),
            (TreeSort::NewAtBottom, &["q", "p", "p/q1"]),
            (TreeSort::NewAtTop, &["p", "p/q1", "q"]),
        ];
        let filter = || TreeFilter {
            text: "q".into(),
            show_only: None,
            ..Default::default()
        };
        for (order, rows) in filtered {
            let base = |s: &mut TopicStore| {
                s.set_tree_sort(order);
                for t in ["r/s", "q", "p/q1"] {
                    s.insert(msg(t, b"1"));
                }
                for i in 0..100 {
                    s.insert(msg(&format!("f{i}"), b"1"));
                }
            };
            // The scan is complete at the pause; newer matches arrive before the walk runs.
            let mut s = TopicStore::new(big());
            base(&mut s);
            s.set_tree_filter(filter());
            drain(&mut s);
            s.set_paused(true);
            for t in ["p/q3", "r/q2", "q/new"] {
                s.insert(msg(t, b"2"));
            }
            drain(&mut s);
            assert_eq!(row_paths(&mut s), rows, "{order:?}: complete scan");
            let (p, q) = (s.find("p").expect("p"), s.find("q").expect("q"));
            assert!(s.get(p).is_some_and(|v| v.has_children && v.expanded));
            assert!(
                s.get(q).is_some_and(|v| !v.has_children),
                "{order:?}: q/new"
            );
            audit(&s);
            // After Resume the live view has them all.
            s.set_paused(false);
            let mut live = row_paths(&mut s);
            live.sort();
            assert_eq!(live, ["p", "p/q1", "p/q3", "q", "q/new", "r", "r/q2"]);
            assert!(s.get(q).is_some_and(|v| v.has_children));

            // The pause comes in the middle of the scan.
            let mut s = TopicStore::new(big());
            base(&mut s);
            s.set_tree_filter(filter());
            assert!(s.work(Instant::now()), "the scan is not complete");
            s.set_paused(true);
            for t in ["p/q3", "r/q2", "q/new"] {
                s.insert(msg(t, b"2"));
            }
            drain(&mut s);
            assert_eq!(row_paths(&mut s), rows, "{order:?}: pause mid-scan");
            audit(&s);

            // The filter is set while paused; the new matches arrive before the scan runs.
            let mut s = TopicStore::new(big());
            base(&mut s);
            s.set_paused(true);
            drain(&mut s);
            for t in ["p/q3", "r/q2", "q/new"] {
                s.insert(msg(t, b"2"));
            }
            s.set_tree_filter(filter());
            drain(&mut s);
            assert_eq!(row_paths(&mut s), rows, "{order:?}: filter while paused");
            audit(&s);
        }
    }

    #[test]
    fn a_self_matching_parent_loses_its_chevron_when_its_last_child_goes() {
        let mut s = TopicStore::new(big());
        s.insert(msg("p", b"1"));
        s.insert(msg("p/c", b"1"));
        s.insert(msg("o/p", b"1"));
        s.set_tree_filter(TreeFilter {
            text: "p".into(),
            show_only: None,
            ..Default::default()
        });
        drain(&mut s);
        s.shown(); // the render publishes the scan
        let p = s.find("p").expect("p");
        assert!(s.get(p).is_some_and(|v| v.has_children && v.expanded));
        assert_eq!(s.shown().len(), 4, "o, o/p, p, p/c");
        s.remove_leaf(s.find("p/c").expect("p/c"));
        let p = s.find("p").expect("p");
        let v = s.get(p).expect("p stays");
        assert!(!v.has_children && !v.expanded, "no chevron");
        assert_eq!(row_paths(&mut s).len(), 3, "o, o/p, p");
        assert!(row_paths(&mut s).contains(&"p".to_string()));
        audit(&s);
    }

    #[test]
    fn a_sort_change_waits_for_resume_and_clear_keeps_it() {
        let mut s = TopicStore::new(big());
        for t in ["b", "a", "c"] {
            s.insert(msg(t, b"1"));
        }
        assert_eq!(s.tree_sort(), TreeSort::NewAtTop);
        assert_eq!(row_paths(&mut s), ["c", "a", "b"]);
        s.set_tree_sort(TreeSort::NameAsc);
        assert_eq!(row_paths(&mut s), ["a", "b", "c"], "one rebuild walk");
        s.set_paused(true);
        drain(&mut s);
        s.set_tree_sort(TreeSort::NameDesc);
        assert_eq!(s.tree_sort(), TreeSort::NameAsc);
        assert_eq!(s.pending_tree_sort(), Some(TreeSort::NameDesc));
        assert_eq!(row_paths(&mut s), ["a", "b", "c"], "the frozen tree stays");
        // Choosing the active order again cancels the wait.
        s.set_tree_sort(TreeSort::NameAsc);
        assert_eq!(s.pending_tree_sort(), None);
        s.set_tree_sort(TreeSort::NewAtBottom);
        drop(s.take_messages());
        assert_eq!(s.tree_sort(), TreeSort::NameAsc, "Clear keeps the order");
        assert_eq!(s.pending_tree_sort(), Some(TreeSort::NewAtBottom));
        s.set_paused(false);
        assert_eq!(s.pending_tree_sort(), None);
        for t in ["b", "a", "c"] {
            s.insert(msg(t, b"1"));
        }
        assert_eq!(row_paths(&mut s), ["b", "a", "c"]);
        // A profile switch ends the pause: the waiting order applies.
        s.set_paused(true);
        s.set_tree_sort(TreeSort::NameDesc);
        drop(s.take());
        assert_eq!(s.tree_sort(), TreeSort::NameDesc);
        assert!(!s.is_paused() && s.pending_tree_sort().is_none());
    }

    #[test]
    fn a_batch_of_new_root_topics_at_the_top_rebuilds_once() {
        let mut s = TopicStore::new(many_nodes());
        for i in 0..5_000 {
            s.insert(msg(&format!("old{i}"), b"1"));
        }
        assert_eq!(s.shown().len(), 5_000);
        // 1 000 new topics: each one goes to the top and moves all the rows.
        s.begin_batch();
        let (walks, t0) = (s.walks, Instant::now());
        for i in 0..1_000 {
            s.insert(msg(&format!("new{i}"), b"1"));
        }
        let rows = s.shown().len();
        eprintln!("1000 new root topics at the top: {:?}", t0.elapsed());
        assert_eq!(rows, 6_000);
        assert_eq!(s.walks, walks + 1, "one rebuild, not 1000 memmoves");
        assert_eq!(row_paths(&mut s)[0], "new999");
        let rebuilt = s.rebuild_rows();
        assert_eq!(s.shown(), &rebuilt[..]);
        // A short batch that fits (the shift is below the row count) splices.
        s.set_tree_sort(TreeSort::NewAtBottom);
        s.shown();
        s.begin_batch();
        let walks = s.walks;
        for i in 0..100 {
            s.insert(msg(&format!("late{i}"), b"1"));
        }
        s.shown();
        assert_eq!(s.walks, walks, "splices only");
        audit(&s);
    }

    #[test]
    fn the_new_fields_are_charged_for_free_and_spare_slots() {
        // The node grew by at most the bytes that the store charges for them.
        assert!(
            size_of::<Node>() <= 248 + NODE_NEW_BYTES,
            "{}",
            size_of::<Node>()
        );
        eprintln!("size_of::<Node>() = {}", size_of::<Node>());
        let mut s = TopicStore::new(big());
        for i in 0..100 {
            s.insert(msg(&format!("t{i}"), b"1"));
        }
        let cap = s.nodes.capacity();
        assert!(cap >= 100);
        while let Some(&id) = s.touch.values().next() {
            s.remove_leaf(id);
        }
        assert_eq!(s.stats().topics, 0);
        assert_eq!(s.nodes.capacity(), cap, "the arena keeps its capacity");
        // Only the list rows and the slots are left in the charge.
        assert_eq!(s.stats().used_bytes, s.list_bytes + cap * NODE_NEW_BYTES);
        audit(&s);
        // Growth is part of the admission: a tight budget never goes above the hard ceiling.
        let n = root_cost("t0000");
        let mut t = TopicStore::new(Limits {
            budget: 300 * (n + per_msg(1)),
            node_budget: 400 * n,
            ..big()
        });
        for i in 0..1_000 {
            t.insert(msg(&format!("t{i:04}"), b"1"));
            audit(&t);
        }
        assert!(t.stats().drops > 0, "the ceiling was reached");
        assert!(t.stats().used_bytes <= t.hard_limit());
    }

    /// Random inserts, removals, expands, collapses, sort changes and filters, in all four
    /// orders. The spliced rows must equal a full rebuild (`audit` checks it and the arrival
    /// lists too).
    #[test]
    fn spliced_rows_equal_a_full_rebuild() {
        let words = ["a", "b", "c", "", "B", "ab", "z", "$SYS"];
        for (round, order) in ORDERS.into_iter().enumerate() {
            let mut rng = Rng(0x1234_5678_9ABC_DEF1 + round as u64);
            let mut s = TopicStore::new(big());
            s.set_tree_sort(order);
            for step in 0..4_000 {
                if rng.below(2) == 0 {
                    s.begin_batch();
                }
                match rng.below(14) {
                    0..=4 => {
                        let depth = 1 + rng.below(5);
                        let t: Vec<_> = (0..depth).map(|_| words[rng.below(words.len())]).collect();
                        s.insert(msg(&t.join("/"), b"x"));
                    }
                    5..=8 if s.stats().topics > 0 => {
                        // Any slot, with its generation: also a reused one.
                        let id = s.id_at(rng.below(s.nodes.len()));
                        let open = rng.below(3) != 0;
                        if let Some(id) = id {
                            s.set_expanded(id, open);
                        }
                    }
                    10 | 11 if !s.touch.is_empty() => {
                        let id = s.touch.values().nth(rng.below(s.touch.len())).copied();
                        s.remove_leaf(id.expect("a leaf"));
                    }
                    12 if step % 5 == 0 => s.set_tree_sort(ORDERS[rng.below(4)]),
                    _ if step % 7 == 0 => {
                        let text = ["", "a", "b/c", "z"][rng.below(4)];
                        s.set_tree_filter(TreeFilter {
                            text: text.into(),
                            show_only: None,
                            ..Default::default()
                        });
                        while s.work(Instant::now() + Duration::from_millis(50)) {}
                    }
                    _ => {}
                }
                let expect = s.rebuild_rows();
                let live = s.live_rows().to_vec();
                assert_eq!(live, expect, "{order:?} step {step}");
                if step % 500 == 0 {
                    audit(&s);
                }
            }
            audit(&s);
        }
    }

    #[test]
    #[ignore = "local tier: pure perf test (asserts a time)"]
    fn rows_splice_is_fast_with_100k_visible_nodes() {
        for order in ORDERS {
            let mut s = TopicStore::new(many_nodes());
            s.set_tree_sort(order);
            for r in 0..10u32 {
                let id = stored(s.insert(msg(&format!("r{r}/x"), b"1")));
                s.set_expanded(s.parent(id).expect("root"), true);
            }
            // Shuffled order, so the inserts land all over the rows.
            let shuffled = |i: u32| i.wrapping_mul(2_654_435_761) % 100_000;
            for i in 0..100_000u32 {
                let k = shuffled(i);
                s.insert(msg(&format!("r{}/{k:06}_{i}", k % 10), b"1"));
            }
            assert!(s.shown().len() > 90_000, "{}", s.shown().len());
            let full = s.rebuild_rows();
            assert_eq!(s.shown(), &full[..]);
            // Each insert and each removal is one batch, as at a low message rate. The
            // measure is the call itself: the splice happens there, not in `rows()`.
            let (mut ins, mut del, mut ids) = (Vec::new(), Vec::new(), Vec::new());
            for i in 0..1_000u32 {
                let k = shuffled(i + 7);
                let m = msg(&format!("r{}/{k:06}_n{i}", k % 10), b"1");
                s.begin_batch();
                let a = Instant::now();
                let id = stored(s.insert(m));
                ins.push(a.elapsed());
                ids.push(id);
            }
            assert!(!s.rows_dirty, "{order:?}: single inserts splice");
            for id in ids {
                s.begin_batch();
                let a = Instant::now();
                s.remove_leaf(id);
                del.push(a.elapsed());
            }
            assert!(!s.rows_dirty, "{order:?}: single removals splice");
            let full = s.rebuild_rows();
            assert_eq!(s.shown(), &full[..]);
            // An expand or collapse of a big node splices once.
            let r0 = s.find("r0").expect("root");
            let mut toggle = Duration::ZERO;
            for open in [false, true] {
                s.begin_batch();
                let a = Instant::now();
                s.set_expanded(r0, open);
                toggle += a.elapsed();
                assert!(!s.rows_dirty, "{order:?}: the toggle splices");
            }
            let full = s.rebuild_rows();
            assert_eq!(s.shown(), &full[..]);
            // One OS pause on a shared runner can make the worst sample slow, so the test checks
            // the 99th percentile. A rebuild of all rows takes about 10 ms at this size.
            let mut report = Vec::new();
            for (what, mut v) in [("insert", ins), ("removal", del)] {
                v.sort_unstable();
                let (avg, p99, worst) = (
                    v.iter().sum::<Duration>() / v.len() as u32,
                    v[v.len() * 99 / 100],
                    v[v.len() - 1],
                );
                eprintln!("{order:?} {what}: avg {avg:?}, p99 {p99:?}, worst {worst:?}");
                report.push(p99);
            }
            eprintln!("{order:?} toggle of 10k rows {toggle:?}");
            assert!(
                report.iter().all(|p| *p < Duration::from_millis(5)),
                "{report:?}"
            );
        }
    }

    #[test]
    fn take_returns_the_old_store() {
        fn is_send<T: Send>() {}
        is_send::<TopicStore>();
        let mut s = TopicStore::new(big());
        s.set_subscriptions(vec!["a/#".into()]);
        let id = stored(s.insert(msg("a/b", b"1")));
        let old = s.take();
        assert_eq!(old.stats().topics, 2);
        assert_eq!(old.node(id).msg_count, 1);
        assert_eq!(s.stats().topics, 0);
        let again = stored(s.insert(msg("a/b", b"1")));
        assert_eq!(s.colour_of(again), Some(0), "subscriptions stay");
        audit(&s);
    }

    /// A long run with ever-new topics and small limits. The memory never goes above the hard
    /// ceiling, `work` brings it back to the budget, new topics keep coming in, and old idle
    /// leaves go away.
    fn long_run(messages: u64, topics: u64, tree_filter: bool) {
        let limits = Limits {
            latest_payload_max: 1024,
            topic_cap: 20_000,
            budget: 9 * 512 * 1024,
            node_budget: 3 * 1024 * 1024,
            history_len: 4,
            history_payload_max: 256,
            list_len: 1_000,
        };
        let topic = |k: u64| format!("site{}/line{}/dev{k}", k % 50, (k / 50) % 100);
        let mut s = TopicStore::new(limits);
        if tree_filter {
            s.set_tree_filter(TreeFilter {
                text: "dev7".into(),
                show_only: None,
                ..Default::default()
            });
        }
        let first = stored(s.insert(msg(&topic(0), b"first")));
        let payload = [7u8; 48];
        let (mut worst_work, mut work_time, mut max_used, mut max_nodes) =
            (Duration::ZERO, Duration::ZERO, 0, 0);
        let t0 = Instant::now();
        for i in 1..messages {
            s.insert(msg(&topic(i % topics), &payload));
            max_used = max_used.max(s.stats().used_bytes);
            assert!(max_used <= s.hard_limit(), "over the ceiling at {i}");
            if i % 100 == 0 {
                // One frame: the work, then the view.
                let a = Instant::now();
                while s.work(a + Duration::from_secs(10)) {}
                let took = a.elapsed();
                worst_work = worst_work.max(took);
                work_time += took;
                let st = s.stats();
                assert!(
                    st.used_bytes <= limits.budget,
                    "above the budget after work at {i}"
                );
                max_nodes = max_nodes.max(st.topics);
                if i % 20_000 == 0 {
                    if let Some(id) = s.find(&format!("site{}", i / 20_000 % 50)) {
                        s.set_expanded(id, true);
                    }
                    let n = s.shown().len();
                    assert!(tree_filter || n > 0);
                }
            }
            if i % 100_000 == 0 {
                settle(&mut s);
                audit(&s);
            }
        }
        let total = t0.elapsed();
        settle(&mut s);
        audit(&s);
        let st = s.stats();
        assert_eq!(st.topic_drops, 0, "new topics are always accepted");
        assert_eq!(st.drops, 0);
        assert!(max_nodes <= limits.topic_cap);
        assert!(s.find(&topic(0)).is_none(), "an old idle leaf is gone");
        assert!(s.find(&topic((messages - 1) % topics)).is_some());
        // The stale id is safe, also if its slot has a new node now.
        assert!(s.get(first).is_none());
        assert_eq!(s.path(first), "");
        assert_eq!(s.parent(first), None);
        assert_eq!(s.history(first).count(), 0);
        assert_eq!(s.colour_of(first), None);
        assert!(!s.has_retained(first));
        eprintln!(
            "long run: {messages} messages, {topics} topics: {:?} total ({} ns per insert incl. work), \
             work {work_time:?} (worst call {worst_work:?}), max used {} KiB (budget {} KiB, \
             ceiling {} KiB), nodes at the end {}, max {max_nodes}",
            total,
            total.as_nanos() as u64 / messages,
            max_used / 1024,
            limits.budget / 1024,
            s.hard_limit() / 1024,
            st.topics
        );
    }

    #[test]
    #[cfg_attr(feature = "broker-tests", ignore = "local tier: long run")]
    fn long_run_with_ever_new_topics() {
        long_run(200_000, 100_000, false);
    }

    #[test]
    #[cfg_attr(feature = "broker-tests", ignore = "local tier: long run")]
    fn long_run_with_a_tree_filter() {
        long_run(100_000, 50_000, true);
    }

    /// The full run: 2 million messages over 1 million topics. Run it with
    /// `cargo test --release -p navigator-core --lib long_run_two_million -- --ignored --nocapture`.
    #[test]
    #[ignore = "slow in a debug build"]
    fn long_run_two_million_messages() {
        long_run(2_000_000, 1_000_000, false);
    }

    #[test]
    fn idle_leaves_go_in_order_and_parents_follow() {
        let limits = Limits {
            topic_cap: 20,
            budget: 64 * 1024 * 1024,
            node_budget: 64 * 1024 * 1024,
            ..big()
        };
        let mut s = TopicStore::new(limits);
        // A tree filter is on: the flags of the ancestors must follow the removals (`audit`).
        s.set_tree_filter(TreeFilter {
            text: "leaf".into(),
            show_only: None,
            ..Default::default()
        });
        let keep = stored(s.insert(msg("keep/x", b"1")));
        s.set_expanded(s.find("keep").expect("root"), true);
        let parent_msg = stored(s.insert(msg("p", b"own message")));
        for i in 0..30 {
            // Each topic has a pure structure parent "g{i}" that must go with its leaf.
            s.insert(msg(&format!("g{i}/leaf"), b"1"));
            // The oldest leaf is "keep/x". Touch it, so it is the newest.
            s.insert(msg("keep/x", b"2"));
            // "p" gets a child, and loses it again: it is a leaf with its own message.
            if i == 5 {
                s.insert(msg("p/child", b"c"));
            }
            settle(&mut s);
            assert!(s.stats().topics <= 20);
            audit(&s);
        }
        assert_eq!(s.stats().topic_drops, 0);
        assert!(s.get(keep).is_some(), "a recently used leaf stays");
        assert!(
            s.find("g0").is_none() && s.find("g0/leaf").is_none(),
            "no empty parent stays"
        );
        assert!(s.find("g29/leaf").is_some());
        assert!(s.get(parent_msg).is_none() || s.find("p/child").is_none());
        // The list rows of a removed node keep their topic and lose the node.
        let n = s.list_len();
        let mut no_node = 0;
        for i in 0..n {
            if let Some(RowView::Message { node, topic, .. }) = s.list_row(i)
                && topic.starts_with("g0/")
            {
                assert_eq!(node, None);
                no_node += 1;
            }
        }
        assert_eq!(no_node, 1);
        // Counts of the ancestors follow.
        assert_eq!(s.node(s.find("keep").expect("keep")).subtree_topics, 1);
        // A leaf that is open is not removed.
        s.set_expanded(s.find("g29/leaf").expect("leaf"), true);
        for i in 30..60 {
            s.insert(msg(&format!("g{i}/leaf"), b"1"));
            settle(&mut s);
        }
        assert!(s.find("g29/leaf").is_some(), "an open node stays");
        audit(&s);
    }

    #[test]
    fn nodes_are_not_removed_while_paused() {
        let limits = Limits {
            topic_cap: 20,
            ..big()
        };
        let mut s = TopicStore::new(limits);
        s.set_paused(true);
        for i in 0..40 {
            s.insert(msg(&format!("t/{i}"), b"1"));
            settle(&mut s);
        }
        assert_eq!(
            s.stats().topics,
            20,
            "full: no removal, new topics are dropped"
        );
        assert!(s.stats().topic_drops > 0);
        s.set_paused(false);
        settle(&mut s);
        assert!(s.stats().topics <= 18);
        s.insert(msg("t/new", b"1"));
        audit(&s);
    }

    #[test]
    fn budget_limits_and_live_changes() {
        assert_eq!(Limits::default(), Limits::with_budget(BUDGET_DEFAULT));
        assert_eq!(Limits::default().budget, 128 * 1024 * 1024);
        assert_eq!(Limits::with_budget(0).budget, BUDGET_MIN);
        assert_eq!(Limits::with_budget(usize::MAX).budget, BUDGET_MAX);
        assert_eq!(BUDGET_MAX, 2_147_483_648);
        let l = Limits::with_budget(512 * 1024 * 1024);
        assert_eq!((l.budget, l.node_budget), (512 << 20, 128 << 20));
        assert_eq!(l.list_len, Limits::default().list_len);

        let mut s = TopicStore::new(Limits::default());
        let payload = Bytes::from(vec![5u8; 100 * 1024]);
        for i in 0..480 {
            let m = incoming(&format!("big/{i}"), payload.clone(), MsgProps::default());
            assert!(matches!(s.insert(m), Insert::Stored(_)));
        }
        settle(&mut s);
        let before = s.stats();
        assert!(before.used_bytes > 100 << 20 && before.used_bytes <= s.budget());
        // Raising the budget needs no work.
        assert_eq!(s.set_budget(1 << 30), 1 << 30);
        assert!(!s.has_work());
        assert_eq!(s.stats().used_bytes, before.used_bytes);
        assert_eq!(s.hard_limit(), (1usize << 30) + (1 << 28));
        // Lowering evicts nothing at once. `work` does it, in slices.
        assert_eq!(s.set_budget(0), BUDGET_MIN, "clamped");
        assert_eq!(s.stats().used_bytes, before.used_bytes);
        assert!(s.has_work());
        let (mut calls, mut worst) = (0, Duration::ZERO);
        loop {
            let a = Instant::now();
            let more = s.work(a); // the deadline has passed: one round
            worst = worst.max(a.elapsed());
            calls += 1;
            if !more {
                break;
            }
        }
        assert!(calls > 1, "the eviction is sliced: {calls}");
        assert!(worst < Duration::from_millis(50), "{worst:?}");
        assert!(s.stats().used_bytes <= BUDGET_MIN);
        audit(&s);
    }

    #[test]
    fn accounting_under_a_mix_of_operations() {
        let limits = Limits {
            latest_payload_max: 4096,
            topic_cap: 300,
            budget: 160_000,
            node_budget: 80_000,
            history_len: 6,
            history_payload_max: 512,
            list_len: 80,
        };
        let mut s = TopicStore::new(limits);
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        let mut op = 0;
        for i in 0..6000 {
            match rng.below(100) {
                0..=64 => {
                    let t = rng.below(120);
                    let len = [0, 1, 40, 700, 5000][rng.below(5)];
                    s.insert(retained_msg(
                        &format!("s{}/d{t}", t % 5),
                        &vec![b'a' + (t % 20) as u8; len],
                        rng.below(3) == 0,
                        [None, Some(5)][rng.below(2)],
                    ));
                    if rng.below(50) == 0 {
                        s.expire_retained(SystemTime::now());
                    }
                }
                65..=74 => {
                    op += 1;
                    let len = [0, 10, 3000][rng.below(3)];
                    sent(
                        &mut s,
                        op,
                        &format!("s{}/d1", rng.below(5)),
                        &vec![b's'; len],
                    );
                    if rng.below(2) == 0 {
                        s.set_send_status(op, SendStatus::Rejected("no".into()));
                    }
                }
                75..=79 => {
                    s.mark_reconnected(SystemTime::UNIX_EPOCH);
                }
                80..=84 => s.set_paused(!s.is_paused()),
                85..=89 => s.set_list_filter(ListFilter {
                    text: ["", "a", "s1"][rng.below(3)].into(),
                    direction: [DirectionFilter::All, DirectionFilter::Sent][rng.below(2)],
                    show_only: [None, Some("s1/#".to_string())][rng.below(2)].clone(),
                    retained_only: rng.below(2) == 0,
                }),
                90..=92 => s.set_tree_filter(TreeFilter {
                    text: ["", "d1", "s3"][rng.below(3)].into(),
                    show_only: None,
                    retained_only: rng.below(2) == 0,
                }),
                93..=95 => {
                    s.work(Instant::now());
                }
                96..=97 => {
                    let ids = s.shown().to_vec();
                    if let Some(id) = ids.get(rng.below(ids.len().max(1))) {
                        s.set_expanded(*id, rng.below(2) == 0);
                    }
                }
                _ if i % 7 == 0 => s.clear(),
                _ => {}
            }
            assert!(
                s.stats().used_bytes <= s.hard_limit(),
                "over the ceiling at {i}"
            );
            if i % 20 == 0 {
                audit(&s);
            }
        }
        audit(&s);
        s.clear();
        assert_eq!(s.stats(), StoreStats::default());
        audit(&s);
    }

    #[test]
    fn pause_with_100k_visible_nodes_runs_in_bounded_slices() {
        let mut s = TopicStore::new(many_nodes());
        for i in 0..100_000u32 {
            stored(s.insert(msg(&format!("r/{i}"), b"x")));
        }
        let r = s.find("r").expect("r");
        s.set_expanded(r, true);
        assert_eq!(s.shown().len(), 100_001);
        s.set_paused(true);
        // The call only records the cutoff and starts the job.
        assert!(s.snap_rows.is_empty() && s.has_work());
        assert_eq!(
            s.shown().len(),
            100_001,
            "live rows until the snapshot is done"
        );
        let (mut calls, mut seen) = (0, 0);
        while s.work(Instant::now()) {
            calls += 1;
            let n = s.snap_rows.len();
            assert!(n - seen <= SNAP_CHUNK, "a slice handles at most one chunk");
            seen = n;
            if calls % 10 == 0 {
                // Nodes that arrive during the job are not in the snapshot.
                s.insert(msg(&format!("late/{calls}"), b"x"));
            }
        }
        assert!(calls >= SNAPSHOT_MAX_ROWS / SNAP_CHUNK, "{calls} slices");
        assert_eq!(s.shown().len(), SNAPSHOT_MAX_ROWS, "the cap stays");
        let rows = s.shown().to_vec();
        assert!(rows.iter().all(|id| !s.path(*id).starts_with("late")));
        assert_eq!(s.node(rows[5]).preview, Some("x"));
        audit(&s);
        s.set_paused(false);
        drain(&mut s); // the list is above its live cap
        assert!(s.snap_bytes == 0 && s.snap_job.is_none());
        audit(&s);
    }

    #[test]
    fn a_snapshot_restart_and_unpause_stop_the_job() {
        let mut s = TopicStore::new(big());
        for i in 0..1000 {
            s.insert(msg(&format!("t{i}"), b"x"));
        }
        s.set_paused(true);
        assert!(s.work(Instant::now()));
        s.set_paused(false);
        assert!(!s.has_work());
        s.set_paused(true);
        s.insert(msg("new", b"x"));
        drain(&mut s);
        assert_eq!(s.shown().len(), 1000, "no node from after the pause");
        audit(&s);
    }

    #[test]
    fn text_filter_uses_unicode_lowercase_on_every_path() {
        // The Kelvin sign lowercases to ASCII k. U+0130 lowercases to i and a combining dot.
        let mut s = TopicStore::new(big());
        s.insert(msg("a/\u{212A}", b"1"));
        s.insert(msg("b", "\u{130}x".as_bytes()));
        s.insert(msg("c/k", b"plain"));
        s.insert(msg("d", b"none"));
        for text in ["k", "K", "i", "I", "\u{212A}", "x"] {
            let f = ListFilter {
                text: text.into(),
                ..ListFilter::default()
            };
            // Full recompute.
            s.set_list_filter(f.clone());
            drain(&mut s);
            assert_eq!(view_ids(&s), naive_ids(&s, &f), "recompute {text:?}");
            // Incremental path: the new rows match the same way.
            s.insert(msg("e/\u{212A}", b"2"));
            s.insert(msg("f", "\u{130}".as_bytes()));
            assert_eq!(view_ids(&s), naive_ids(&s, &f), "incremental {text:?}");
            let t = TreeFilter {
                text: text.into(),
                ..TreeFilter::default()
            };
            s.set_tree_filter(t.clone());
            drain(&mut s);
            let want: Vec<String> = (0..s.nodes.len())
                .map(|i| s.nodes[i].topic.to_string())
                .filter(|p| naive_tree(&t, p, false))
                .collect();
            let shown = row_paths(&mut s);
            for p in &want {
                assert!(
                    shown
                        .iter()
                        .any(|x| x == p || x.len() < p.len() && p.starts_with(x.as_str())),
                    "tree {text:?} shows {p}"
                );
            }
            audit(&s);
        }
        let k = ListFilter {
            text: "k".into(),
            ..ListFilter::default()
        };
        s.set_list_filter(k);
        drain(&mut s);
        assert!(s.list_len() >= 4, "Kelvin and plain k match");
    }

    #[test]
    fn row_evicted_tells_removed_rows() {
        let mut s = TopicStore::new(Limits {
            list_len: 5,
            ..big()
        });
        for i in 0..8u8 {
            s.insert(msg("t", &[i]));
        }
        assert!(s.row_evicted(RowId(0)) && s.row_evicted(RowId(2)));
        assert!(!s.row_evicted(RowId(3)) && !s.row_evicted(RowId(7)));
        assert!(!s.row_evicted(RowId(8)), "not issued yet");
        s.set_list_filter(ListFilter {
            text: "zzz".into(),
            ..ListFilter::default()
        });
        drain(&mut s);
        assert_eq!(s.list_len(), 0);
        assert!(
            !s.row_evicted(RowId(5)),
            "hidden by the filter, not removed"
        );
        s.clear();
        assert!(s.row_evicted(RowId(5)));
    }

    /// 100k topics and 10k list rows. The filter rebuilds run in slices. There is no timing
    /// assert: run `cargo test --release -- --ignored --nocapture perf` to see the numbers.
    #[test]
    #[ignore = "local tier: pure perf test (prints times, no assert)"]
    fn perf_sanity_with_100k_topics_and_10k_rows() {
        let mut s = TopicStore::new(many_nodes());
        let t0 = Instant::now();
        for i in 0..100_000u32 {
            let topic = format!("site{}/line{}/dev{i}", i % 10, (i / 10) % 100);
            let payload = format!("{{\"v\":{i},\"unit\":\"C\"}}");
            stored(s.insert(msg(&topic, payload.as_bytes())));
        }
        let fill = t0.elapsed();
        assert_eq!(s.stats().topics, 100_000 + 10 + 1000);
        assert_eq!(s.list_len(), 10_000);

        let slices = |s: &mut TopicStore| {
            let t = Instant::now();
            let (mut n, mut worst) = (0, Duration::ZERO);
            loop {
                let a = Instant::now();
                let more = s.work(a + Duration::from_millis(4));
                worst = worst.max(a.elapsed());
                n += 1;
                if !more {
                    break;
                }
            }
            (n, worst, t.elapsed())
        };
        s.set_list_filter(ListFilter {
            text: "dev9999".into(),
            ..ListFilter::default()
        });
        let (n, worst, total) = slices(&mut s);
        let list_text = s.list_len();
        assert_eq!(view_ids(&s), naive_ids(&s, &s.lf.filter.clone()));
        s.set_list_filter(ListFilter {
            text: "\"v\":4242".into(),
            show_only: Some("site2/+/+".into()),
            direction: DirectionFilter::Received,
            ..ListFilter::default()
        });
        let (n2, worst2, total2) = slices(&mut s);
        assert_eq!(view_ids(&s), naive_ids(&s, &s.lf.filter.clone()));
        s.set_tree_filter(TreeFilter {
            text: "line42/dev4".into(),
            ..TreeFilter::default()
        });
        let (n3, worst3, total3) = slices(&mut s);
        let t = Instant::now();
        let rows = s.shown().len();
        let rows_time = t.elapsed();
        assert!(rows > 0);
        s.set_tree_filter(TreeFilter {
            show_only: Some("site3/#".into()),
            ..TreeFilter::default()
        });
        slices(&mut s);
        let t = Instant::now();
        let rows3 = s.shown().len();
        let rows3_time = t.elapsed();
        assert_eq!(rows3, 1 + 100 + 10_000, "site3, its lines, its devices");
        let t = Instant::now();
        s.set_paused(true);
        let pause_time = t.elapsed();
        drain(&mut s);
        // The worst case: every node is visible, so the snapshot has the most rows.
        s.set_paused(false);
        s.set_tree_filter(TreeFilter {
            show_only: Some("+/#".into()),
            ..TreeFilter::default()
        });
        slices(&mut s);
        let t = Instant::now();
        s.set_paused(true);
        let pause_max_time = t.elapsed();
        drain(&mut s);
        assert_eq!(s.shown().len(), SNAPSHOT_MAX_ROWS);
        audit(&s);
        println!(
            "perf: fill {fill:?}; list text: {n} slices, worst {worst:?}, total {total:?}, {list_text} rows; \
             list 3 filters: {n2} slices, worst {worst2:?}, total {total2:?}; tree: {n3} slices, \
             worst {worst3:?}, total {total3:?}, rows() {rows_time:?} ({rows} rows); site3 rows() \
             {rows3_time:?}; pause {pause_time:?} (10k rows), {pause_max_time:?} (cap)"
        );
    }

    /// A long eviction batch must not starve the filter rebuild, and the rebuild must not starve
    /// eviction. Calls with a past deadline stand for frames with time for one round only.
    #[test]
    fn an_eviction_batch_does_not_starve_the_tree_filter_rebuild() {
        let mut s = TopicStore::new(Limits {
            budget: 4 * 1024 * 1024,
            ..big()
        });
        let payload = vec![b'x'; 1000];
        for i in 0..3000 {
            s.insert(msg(&format!("g{}/n{i}", i % 10), b"1"));
        }
        let mut i = 0;
        while !s.mem_pending() {
            s.insert(msg(&format!("c/{}", i % 100), &payload));
            i += 1;
        }
        s.set_tree_filter(TreeFilter {
            text: "n29".into(),
            ..TreeFilter::default()
        });
        let before = s.hist_order.len();
        s.work(Instant::now());
        assert!(s.tree_cursor > 0, "the rebuild is starved");
        assert!(s.hist_order.len() < before, "eviction is starved");
        assert!(s.mem_pending(), "the eviction batch must still run");
        audit(&s);
    }

    /// At the node watermark, node eviction is always due. A call must still advance the
    /// tree filter rebuild, and it must still evict.
    #[test]
    fn node_eviction_at_the_watermark_does_not_starve_the_tree_filter_rebuild() {
        let mut s = TopicStore::new(Limits {
            topic_cap: 100,
            ..big()
        });
        let mut i = 0;
        while !s.nodes_pending() {
            s.insert(msg(&format!("t{i}"), b"1"));
            i += 1;
        }
        s.set_tree_filter(TreeFilter {
            text: "t1".into(),
            ..TreeFilter::default()
        });
        let nodes = s.live_nodes;
        s.work(Instant::now());
        assert!(s.tree_cursor > 0, "the rebuild is starved");
        assert!(s.live_nodes < nodes, "node eviction is starved");
        audit(&s);
    }

    /// One `work` round removes at most `WORK_CHUNK` items. Eviction in a full store is slow (cold
    /// memory), so a long round would break the frame budget.
    #[test]
    fn one_eviction_round_is_one_small_chunk() {
        let mut s = TopicStore::new(Limits {
            budget: 4 * 1024 * 1024,
            ..big()
        });
        let payload = vec![b'x'; 1000];
        let mut i = 0;
        while !s.mem_pending() {
            s.insert(msg(&format!("c/{}", i % 100), &payload));
            i += 1;
        }
        let before = s.hist_order.len();
        assert!(
            s.work(Instant::now()),
            "eviction is not done after one round"
        );
        let gone = before - s.hist_order.len();
        assert!(
            gone > 0 && gone <= WORK_CHUNK,
            "{gone} entries in one round"
        );
    }

    /// The time of single `work` rounds (one chunk each). There is no timing assert:
    /// run `cargo test --release -- --ignored --nocapture round_costs` to see the numbers.
    #[test]
    #[ignore = "local tier: pure perf test (prints times, no assert)"]
    fn round_costs() {
        let rounds = |s: &mut TopicStore, what: &str| {
            let (mut n, mut worst, mut sum) = (0u32, Duration::ZERO, Duration::ZERO);
            loop {
                let t = Instant::now();
                let more = s.work(Instant::now());
                let d = t.elapsed();
                worst = worst.max(d);
                sum += d;
                n += 1;
                if !more {
                    break;
                }
            }
            println!(
                "round {what}: {n} rounds, worst {worst:?}, mean {:?}",
                sum / n
            );
        };
        let mut s = TopicStore::new(many_nodes());
        for i in 0..100_000u32 {
            let topic = format!("site{}/line{}/dev{i}", i % 10, (i / 10) % 100);
            stored(s.insert(msg(&topic, format!("{{\"v\":{i}}}").as_bytes())));
        }
        s.set_list_filter(ListFilter {
            text: "dev9999".into(),
            ..ListFilter::default()
        });
        rounds(&mut s, "list filter");
        s.set_tree_filter(TreeFilter {
            text: "line42/dev4".into(),
            ..TreeFilter::default()
        });
        rounds(&mut s, "tree filter");
        s.set_tree_filter(TreeFilter {
            show_only: Some("+/#".into()),
            ..TreeFilter::default()
        });
        rounds(&mut s, "tree filter all visible");
        s.set_paused(true);
        rounds(&mut s, "snapshot");
        s.set_paused(false);
        rounds(&mut s, "trim");
        // Eviction at the budget with 1 KB payloads.
        let mut e = TopicStore::new(Limits {
            budget: 32 * 1024 * 1024,
            ..big()
        });
        let payload = vec![b'x'; 1000];
        let mut worst = Duration::ZERO;
        for i in 0..200_000u32 {
            e.insert(msg(&format!("e/{}", i % 5000), &payload));
            if e.mem_pending() {
                let t = Instant::now();
                e.work(Instant::now());
                worst = worst.max(t.elapsed());
            }
        }
        println!("round eviction: worst {worst:?}");
    }

    #[test]
    fn each_message_keeps_the_protocol_that_carried_it() {
        let mut s = TopicStore::new(Limits::default());
        // A reconnect with another protocol each time: V5, V311, V5. Then a sent message.
        for (topic, protocol) in [
            ("t/a", Protocol::V5),
            ("t/b", Protocol::V311),
            ("t/c", Protocol::V5),
        ] {
            let mut m = msg(topic, b"x");
            m.protocol = protocol;
            s.insert(m);
        }
        s.record_sent(
            9,
            "t/d",
            Bytes::from_static(b"x"),
            Qos::AtMostOnce,
            false,
            MsgProps::default(),
            SystemTime::now(),
            Protocol::V311,
        );
        let got: Vec<(String, Protocol)> = (0..s.list_len())
            .map(|i| match s.list_row(i).expect("row") {
                RowView::Message { topic, msg, .. } => (topic.to_owned(), msg.protocol),
                other => panic!("expected a message, got {other:?}"),
            })
            .collect();
        // Newest first.
        assert_eq!(
            got,
            [
                ("t/d".to_owned(), Protocol::V311),
                ("t/c".to_owned(), Protocol::V5),
                ("t/b".to_owned(), Protocol::V311),
                ("t/a".to_owned(), Protocol::V5),
            ]
        );
    }

    fn retained_msg(topic: &str, payload: &[u8], retain: bool, expiry: Option<u32>) -> Incoming {
        Incoming {
            retain,
            props: MsgProps {
                message_expiry: expiry,
                ..MsgProps::default()
            },
            ..msg(topic, payload)
        }
    }

    #[test]
    fn retained_state_follows_the_broker() {
        let mut s = TopicStore::new(big());
        let id = stored(s.insert(retained_msg("t", b"v", true, None)));
        assert!(s.has_retained(id));
        // A live (not retained) update does not change it. The latest message has no flag.
        s.insert(msg("t", b"live"));
        assert!(!s.node(id).latest.expect("latest").retain);
        assert!(s.has_retained(id));
        // A retained message with an empty payload is a delete.
        s.insert(retained_msg("t", b"", true, None));
        assert!(!s.has_retained(id));
        // An empty payload without the flag is not a delete, and it does not set the state.
        s.insert(retained_msg("t", b"x", true, None));
        s.insert(msg("t", b""));
        assert!(s.has_retained(id));
        assert!(!s.has_retained(NodeId::raw(999)));
        let other = stored(s.insert(msg("u", b"v")));
        assert!(!s.has_retained(other));
        s.clear();
        assert!(!s.has_retained(id));
    }

    fn retained_tree() -> TreeFilter {
        TreeFilter {
            retained_only: true,
            ..TreeFilter::default()
        }
    }

    #[test]
    fn retained_only_follows_the_state_of_each_topic() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        s.insert(retained_msg("a/kept", b"v", true, None));
        s.insert(msg("a/live", b"v"));
        s.insert(msg("b", b"v"));
        s.set_tree_filter(retained_tree());
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a", "a/kept"]);
        let kept = s.find("a/kept").expect("node");
        assert!(s.node(kept).retained);
        assert!(!s.node(s.find("a").expect("parent")).retained);
        // A live message changes nothing. A new retained message shows its topic at once.
        s.insert(msg("a/kept", b"live"));
        s.insert(retained_msg("b", b"v", true, None));
        assert_eq!(row_paths(&mut s), ["a", "a/kept", "b"]);
        // Our own acknowledged publish counts, too. It does not need a message back.
        s.record_sent(
            1,
            "a/live",
            Bytes::from_static(b"v"),
            Qos::AtLeastOnce,
            true,
            MsgProps::default(),
            SystemTime::UNIX_EPOCH,
            Protocol::V5,
        );
        assert_eq!(row_paths(&mut s), ["a", "a/kept", "b"]);
        s.set_send_status(1, SendStatus::Acknowledged);
        assert_eq!(row_paths(&mut s), ["a", "a/kept", "a/live", "b"]);
        // A delete removes the match and its parent, after a new scan.
        for t in ["a/kept", "a/live"] {
            s.insert(retained_msg(t, b"", true, None));
        }
        assert!(s.has_work() && !s.node(kept).retained);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["b"]);
        audit(&s);
        // Without the filter a delete asks for no scan.
        s.set_tree_filter(TreeFilter::default());
        row_paths(&mut s);
        s.insert(retained_msg("b", b"", true, None));
        assert!(!s.has_work());
        audit(&s);
    }

    #[test]
    fn a_pause_keeps_the_retained_state_of_the_tree() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        let gone = stored(s.insert(retained_msg("gone", b"v", true, None)));
        let new = stored(s.insert(msg("new", b"v")));
        s.set_paused(true);
        drain(&mut s);
        s.insert(retained_msg("gone", b"", true, None));
        s.insert(retained_msg("new", b"v", true, None));
        assert!(s.node(gone).retained && !s.node(new).retained);
        // The filter of a paused tree uses the state of the pause.
        s.set_tree_filter(retained_tree());
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["gone"]);
        audit(&s);
        s.set_paused(false);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["new"]);
        assert!(!s.node(gone).retained && s.node(new).retained);
        // A delete during a pause waits for Resume.
        s.set_paused(true);
        drain(&mut s);
        s.insert(retained_msg("new", b"", true, None));
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["new"]);
        s.set_paused(false);
        drain(&mut s);
        assert!(row_paths(&mut s).is_empty());
        audit(&s);
    }

    #[test]
    fn expire_retained_ends_the_state_of_an_expired_topic() {
        let t0 = SystemTime::UNIX_EPOCH;
        let at = |secs| t0 + Duration::from_secs(secs);
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        let id = stored(s.insert(retained_msg("t", b"v", true, Some(10))));
        s.insert(retained_msg("u", b"v", true, Some(20)));
        s.insert(retained_msg("v", b"v", true, None));
        s.set_tree_filter(retained_tree());
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["t", "u", "v"]);
        assert_eq!(s.next_retained_expiry(), Some(at(10)));
        s.expire_retained(at(9));
        assert!(s.node(id).retained && !s.has_work());
        // Paused: the view is frozen, so nothing expires and nothing is due.
        s.set_paused(true);
        assert_eq!(s.next_retained_expiry(), None);
        s.expire_retained(at(10));
        assert!(s.node(id).retained);
        s.set_paused(false);
        drain(&mut s);
        s.expire_retained(at(10));
        assert!(!s.node(id).retained);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["u", "v"]);
        // A new retained message without an expiry replaces the time.
        s.insert(retained_msg("u", b"v2", true, None));
        assert_eq!(s.next_retained_expiry(), None);
        audit(&s);
    }

    #[test]
    fn retained_below_returns_only_the_live_retained_descendants() {
        let mut s = TopicStore::new(big());
        for (topic, retain, expiry) in [
            ("site/a", true, None),
            ("site/a/pump/state", true, None),
            ("site/a/pump", true, None),
            ("site/a/live", false, None),
            ("site/a/old", true, Some(1)),
            ("site/ab", true, None),
            ("site/ab/x", true, None),
        ] {
            s.insert(retained_msg(topic, b"v", retain, expiry));
        }
        let later = SystemTime::now() + Duration::from_secs(60);
        let a = s.find("site/a").expect("node");
        // The filter and Pause change the view only. The live state counts.
        s.set_tree_sort(TreeSort::NameAsc);
        s.set_tree_filter(TreeFilter {
            text: "live".into(),
            ..TreeFilter::default()
        });
        drain(&mut s);
        assert!(!row_paths(&mut s).iter().any(|p| p.contains("pump")));
        s.set_paused(true);
        s.insert(retained_msg("site/a/new", b"v", true, None));
        assert!(s.has_live_children(a));
        assert_eq!(
            s.retained_below(a, later),
            ["site/a/new", "site/a/pump", "site/a/pump/state"]
        );
        let leaf = s.find("site/a/live").expect("node");
        assert!(!s.has_live_children(leaf));
        assert!(s.retained_below(leaf, later).is_empty());
    }

    #[test]
    fn a_noted_retained_delete_ends_the_retained_state_without_a_row() {
        let mut s = TopicStore::new(big());
        let id = stored(s.insert(retained_msg("t", b"kept", true, None)));
        let rows = s.list_len();
        s.note_retained_clear(5, "t");
        assert!(s.has_retained(id));
        s.set_send_status(5, SendStatus::Acknowledged);
        assert!(!s.has_retained(id));
        assert_eq!(s.list_len(), rows);
    }

    #[test]
    fn a_new_node_takes_the_state_of_our_own_retained_publish() {
        let mut s = TopicStore::new(big());
        s.record_sent(
            1,
            "own/t",
            Bytes::from_static(b"v"),
            Qos::AtLeastOnce,
            true,
            MsgProps::default(),
            SystemTime::UNIX_EPOCH,
            Protocol::V5,
        );
        s.set_send_status(1, SendStatus::Acknowledged);
        s.set_tree_filter(retained_tree());
        drain(&mut s);
        let id = stored(s.insert(msg("own/t", b"live")));
        assert!(s.node(id).retained);
        assert_eq!(row_paths(&mut s), ["own", "own/t"]);
        audit(&s);
    }

    #[test]
    fn the_retained_only_list_shows_messages_with_the_flag() {
        let mut s = TopicStore::new(big());
        s.insert(retained_msg("t", b"kept", true, None));
        s.insert(msg("t", b"live"));
        s.set_list_filter(ListFilter {
            retained_only: true,
            ..ListFilter::default()
        });
        drain(&mut s);
        assert_eq!(s.list_len(), 1);
        s.insert(msg("t", b"live 2"));
        s.insert(retained_msg("u", b"kept", true, None));
        assert_eq!(s.list_len(), 2);
        audit(&s);
    }

    #[test]
    fn retained_state_expires_on_read() {
        let mut s = TopicStore::new(big());
        let t0 = SystemTime::UNIX_EPOCH;
        let id = stored(s.insert(retained_msg("t", b"v", true, Some(10))));
        assert!(s.has_retained_at(id, t0 + Duration::from_secs(9)));
        assert!(!s.has_retained_at(id, t0 + Duration::from_secs(10)));
        // The interval belongs to the retained message: a live update does not renew it.
        s.insert(msg("t", b"live"));
        assert!(!s.has_retained_at(id, t0 + Duration::from_secs(11)));
        // A new retained message without an interval does not expire.
        s.insert(retained_msg("t", b"v2", true, None));
        assert!(s.has_retained_at(id, t0 + Duration::from_secs(1_000_000)));
    }

    #[test]
    fn our_acknowledged_clear_ends_the_retained_state() {
        let mut s = TopicStore::new(big());
        let id = stored(s.insert(retained_msg("t", b"v", true, None)));
        let clear = |s: &mut TopicStore, op, qos, retain, payload: &'static [u8]| {
            s.record_sent(
                op,
                "t",
                Bytes::from_static(payload),
                qos,
                retain,
                MsgProps::default(),
                SystemTime::UNIX_EPOCH,
                Protocol::V5,
            );
        };
        // Sending is not enough. A normal publish and a non-retained empty one do not clear.
        clear(&mut s, 1, Qos::AtLeastOnce, true, b"");
        assert!(s.has_retained(id));
        clear(&mut s, 2, Qos::AtLeastOnce, true, b"x");
        s.set_send_status(2, SendStatus::Acknowledged);
        clear(&mut s, 3, Qos::AtLeastOnce, false, b"");
        s.set_send_status(3, SendStatus::Acknowledged);
        s.set_send_status(1, SendStatus::Rejected("no".into()));
        assert!(s.has_retained(id));
        // A rejected delete is over: a late "acknowledged" for it changes nothing.
        s.set_send_status(1, SendStatus::Acknowledged);
        assert!(s.has_retained(id));
        // The acknowledgement of our own retained delete clears it.
        clear(&mut s, 5, Qos::AtLeastOnce, true, b"");
        s.set_send_status(5, SendStatus::Acknowledged);
        assert!(!s.has_retained(id));
        // QoS 0 has no acknowledgement: "Sent" is the end.
        s.insert(retained_msg("t", b"v", true, None));
        clear(&mut s, 4, Qos::AtMostOnce, true, b"");
        s.set_send_status(4, SendStatus::Sent);
        assert!(!s.has_retained(id));
    }

    #[test]
    fn the_clear_completes_after_its_list_row_was_evicted() {
        let mut s = TopicStore::new(Limits {
            list_len: 3,
            ..big()
        });
        let id = stored(s.insert(retained_msg("t", b"v", true, None)));
        s.record_sent(
            1,
            "t",
            Bytes::new(),
            Qos::AtLeastOnce,
            true,
            MsgProps::default(),
            SystemTime::UNIX_EPOCH,
            Protocol::V5,
        );
        // "Sent" is not the end of a QoS 1 delete.
        s.set_send_status(1, SendStatus::Sent);
        assert!(s.has_retained(id));
        // New rows push the sent row out of the list. Its op id is gone.
        for i in 0..10 {
            s.insert(msg(&format!("x/{i}"), b"1"));
        }
        assert!(!s.set_send_status(1, SendStatus::Acknowledged), "no row");
        assert!(!s.has_retained(id), "the late acknowledgement still clears");
        // The pending list is bounded: the oldest delete is forgotten.
        let id = stored(s.insert(retained_msg("t", b"v", true, None)));
        for op in 100..100 + MAX_PENDING_RETAINED as u64 + 1 {
            s.record_sent(
                op,
                "t",
                Bytes::new(),
                Qos::AtLeastOnce,
                true,
                MsgProps::default(),
                SystemTime::UNIX_EPOCH,
                Protocol::V5,
            );
        }
        assert_eq!(s.pending_retained.len(), MAX_PENDING_RETAINED);
        s.set_send_status(100, SendStatus::Acknowledged);
        assert!(s.has_retained(id), "the oldest delete was dropped");
        s.set_send_status(101, SendStatus::Acknowledged);
        assert!(!s.has_retained(id));
    }

    #[test]
    fn take_messages_keeps_our_open_retained_publishes_and_the_pause() {
        let mut s = TopicStore::new(big());
        let sent = |s: &mut TopicStore, op, topic: &str| {
            s.record_sent(
                op,
                topic,
                Bytes::from_static(b"v"),
                Qos::AtLeastOnce,
                true,
                MsgProps::default(),
                SystemTime::UNIX_EPOCH,
                Protocol::V5,
            );
        };
        sent(&mut s, 1, "done");
        s.set_send_status(1, SendStatus::Acknowledged);
        sent(&mut s, 2, "open");
        s.insert(msg("a/b", b"1"));
        s.set_paused(true);
        let epoch = s.epoch();
        drop(s.take_messages());
        assert_eq!(s.epoch(), epoch + 1);
        assert_eq!((s.stats().topics, s.stats().list_rows), (0, 0));
        // The pause stays, and it is empty at once: no snapshot job, and a new topic stays hidden.
        assert!(s.is_paused() && !s.has_work());
        s.insert(msg("c/d", b"1"));
        assert!(s.shown().is_empty() && s.list_len() == 0);
        // Another client can have cleared it since, so a new message brings no mark back.
        assert!(!s.has_retained_topic("done"));
        let id = stored(s.insert(msg("done", b"live")));
        assert!(!s.has_retained(id));
        // The record of the publish that is still open survives, and its result comes later.
        s.set_send_status(2, SendStatus::Acknowledged);
        assert!(s.has_retained_topic("open"));
        // `take` and `clear` forget it, too.
        drop(s.take());
        assert!(!s.has_retained_topic("open") && !s.is_paused());
    }

    #[test]
    fn a_broker_retained_message_replaces_our_own_record() {
        let mut s = TopicStore::new(big());
        let t0 = SystemTime::UNIX_EPOCH;
        // We publish a retained message without expiry, and the broker acknowledges it.
        s.record_sent(
            1,
            "r/t",
            Bytes::from_static(b"ours"),
            Qos::AtLeastOnce,
            true,
            MsgProps::default(),
            t0,
            Protocol::V5,
        );
        s.set_send_status(1, SendStatus::Acknowledged);
        assert!(s.has_retained_topic("r/t"));
        // Then the broker sends a newer retained value that expires after 5 s.
        let m = retained_msg("r/t", b"theirs", true, Some(5));
        let at = m.received_at;
        s.insert(m);
        assert!(s.has_retained_topic_at("r/t", at + Duration::from_secs(4)));
        // When that value expires, the broker holds nothing; our older record must not count.
        assert!(!s.has_retained_topic_at("r/t", at + Duration::from_secs(6)));
    }

    #[test]
    fn our_own_retained_publish_is_known_without_a_node() {
        let mut s = TopicStore::new(big());
        let t0 = SystemTime::UNIX_EPOCH;
        let send = |s: &mut TopicStore, op, qos, payload: &'static [u8], expiry: Option<u32>| {
            s.record_sent(
                op,
                "out/t",
                Bytes::from_static(payload),
                qos,
                true,
                MsgProps {
                    message_expiry: expiry,
                    ..MsgProps::default()
                },
                t0,
                Protocol::V5,
            );
        };
        assert!(s.find("out/t").is_none() && !s.has_retained_topic("out/t"));
        // Not yet: the publish is only sent.
        send(&mut s, 1, Qos::AtLeastOnce, b"v", Some(10));
        s.set_send_status(1, SendStatus::Sent);
        assert!(!s.has_retained_topic_at("out/t", t0));
        s.set_send_status(1, SendStatus::Acknowledged);
        assert!(s.has_retained_topic_at("out/t", t0 + Duration::from_secs(9)));
        assert!(!s.has_retained_topic_at("out/t", t0 + Duration::from_secs(10)));
        // A rejected publish changes nothing.
        send(&mut s, 2, Qos::AtLeastOnce, b"w", None);
        s.set_send_status(2, SendStatus::Rejected("no".into()));
        assert!(!s.has_retained_topic_at("out/t", t0 + Duration::from_secs(11)));
        // QoS 0 counts at "Sent". An empty retained publish ends it.
        send(&mut s, 3, Qos::AtMostOnce, b"x", None);
        s.set_send_status(3, SendStatus::Sent);
        assert!(s.has_retained_topic("out/t"));
        send(&mut s, 4, Qos::AtLeastOnce, b"", None);
        s.set_send_status(4, SendStatus::Acknowledged);
        assert!(!s.has_retained_topic("out/t"));
        // An incoming retained delete ends it, too.
        send(&mut s, 5, Qos::AtMostOnce, b"y", None);
        s.set_send_status(5, SendStatus::Sent);
        s.insert(retained_msg("out/t", b"", true, None));
        assert!(!s.has_retained_topic("out/t"));
        // With a node, the node state counts.
        let id = stored(s.insert(retained_msg("in/t", b"v", true, None)));
        assert!(s.has_retained_topic("in/t") && s.has_retained(id));
        // The map is bounded.
        for i in 0..MAX_SENT_RETAINED + 5 {
            let op = 1000 + i as u64;
            s.record_sent(
                op,
                &format!("many/{i}"),
                Bytes::from_static(b"v"),
                Qos::AtMostOnce,
                true,
                MsgProps::default(),
                t0,
                Protocol::V5,
            );
            s.set_send_status(op, SendStatus::Sent);
        }
        assert_eq!(s.sent_retained.by_topic.len(), MAX_SENT_RETAINED);
        assert_eq!(s.sent_retained.order.len(), MAX_SENT_RETAINED);
        assert!(!s.has_retained_topic("many/0") && s.has_retained_topic("many/1028"));
    }

    /// A store with `n` root topics `t00`.. and the topic `a/x` under an open `a`, and the match
    /// `zz/late` made last, so a scan finds it at the end.
    fn late_match_store(n: usize) -> TopicStore {
        let mut s = TopicStore::new(big());
        s.insert(msg("a/x", b"1"));
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        for i in 0..n {
            s.insert(msg(&format!("t{i:02}"), b"1"));
        }
        s.insert(msg("zz/late", b"1"));
        s.shown();
        s
    }

    fn filter(text: &str) -> TreeFilter {
        TreeFilter {
            text: text.into(),
            show_only: None,
            ..Default::default()
        }
    }

    #[test]
    fn a_filter_edit_with_a_late_match_keeps_the_tree_until_it_publishes() {
        let mut s = late_match_store(100);
        let before = s.rows().to_vec();
        let a = s.find("a").expect("a");
        assert!(s.get(a).is_some_and(|v| v.has_children && v.expanded));
        s.set_tree_filter(filter("late"));
        assert!(s.has_work() && !s.pending_publish());
        // The scan has 3 rounds or more. Nothing changes on screen while it runs.
        let mut rounds = 0;
        while s.scan == Scan::Run {
            assert_eq!(s.shown(), &before[..], "no empty or partial tree");
            assert!(s.get(a).is_some_and(|v| v.has_children && v.expanded));
            s.work(Instant::now());
            rounds += 1;
        }
        assert!(rounds >= 3);
        // The scan is complete, but only the render publishes it: rows(), get() keep the old view.
        assert!(s.pending_publish() && !s.has_work());
        assert_eq!(s.rows(), &before[..]);
        assert!(s.get(a).is_some_and(|v| v.has_children && v.expanded));
        assert_eq!(row_paths(&mut s), ["zz", "zz/late"]);
        assert!(s.get(a).is_some_and(|v| !v.has_children), "a is hidden now");
        // The filter is cleared: the published view returns in one render.
        s.set_tree_filter(filter(""));
        assert_eq!(s.rows().len(), 2, "until the render");
        assert_eq!(s.shown(), &before[..]);
        audit(&s);
    }

    #[test]
    fn a_new_filter_text_during_a_scan_never_publishes_the_old_result() {
        let mut s = late_match_store(100);
        // The result of filter A is complete, and no render has published it.
        s.set_tree_filter(filter("t0"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Done);
        // Filter B replaces it: the render shows only B, never A.
        s.set_tree_filter(filter("late"));
        assert_eq!(s.scan, Scan::Run);
        assert!(s.scan_rev == s.tree_rev);
        assert_eq!(
            s.shown().len(),
            103,
            "A is not published, the old view stays"
        );
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["zz", "zz/late"]);
        // A new text in the middle of a scan: the half result of A goes.
        s.set_tree_filter(filter("t1"));
        s.work(Instant::now());
        s.set_tree_filter(filter("x"));
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a", "a/x"]);
        audit(&s);
    }

    #[test]
    fn input_paths_never_publish_a_pending_change() {
        let mut s = late_match_store(5);
        let before = s.rows().to_vec();
        s.set_tree_sort(TreeSort::NameAsc); // a rebuild is pending
        s.set_tree_filter(filter("t0"));
        drain(&mut s); // a filter result is pending
        for _ in 0..3 {
            assert_eq!(s.rows(), &before[..]);
        }
        assert!(s.pending_publish());
        assert_eq!(s.publish().len(), 5, "t00 to t04 match, sorted by name");
        assert!(!s.pending_publish());
    }

    #[test]
    fn an_eviction_of_the_only_filter_match_removes_its_parent_in_the_same_render() {
        let mut s = TopicStore::new(big());
        for t in ["p", "p/q", "o", "o/n"] {
            s.insert(msg(t, b"1"));
        }
        s.set_tree_filter(filter("q"));
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["p", "p/q"]);
        let old = s.find("p/q").expect("p/q");
        // `p` has a message of its own, so it survives the removal of its child.
        s.remove_leaf(old);
        assert!(s.find("p").is_some());
        assert!(s.rows().contains(&old), "the render has not run yet");
        let rows = s.shown().to_vec();
        assert!(
            rows.is_empty(),
            "the parent left in the same render: {rows:?}"
        );
        assert!(!s.pending_publish());
        // A new topic in the reused slot never brings the dead id back.
        s.insert(msg("p/q2", b"1"));
        s.insert(msg("q3", b"1"));
        let rows = s.shown().to_vec();
        assert!(!rows.contains(&old));
        assert!(rows.iter().all(|id| s.get(*id).is_some()), "no blank row");
        assert_eq!(row_paths(&mut s), ["q3", "p", "p/q2"]);
        audit(&s);
    }

    #[test]
    fn an_eviction_leaves_no_blank_row_also_when_a_rebuild_waits() {
        let mut s = TopicStore::new(big());
        s.insert(msg("keep", b"1"));
        s.insert(msg("gone", b"1"));
        s.shown();
        // 30 new root topics: the shift count asks for one rebuild, and it waits (no merge yet).
        for i in 0..30 {
            s.insert(msg(&format!("n{i:02}"), b"1"));
        }
        assert!(s.walk_held());
        let gone = s.find("gone").expect("gone");
        s.remove_leaf(gone);
        // No message follows. The render drops the dead id with one removal pass.
        let rows = s.publish().to_vec();
        assert!(!rows.contains(&gone));
        assert!(rows.iter().all(|id| s.get(*id).is_some()), "no blank row");
        assert!(s.walk_held(), "the rebuild still waits for its reserve");
        assert_eq!(s.shown().len(), 31, "keep and the 30 new ones");
        audit(&s);
    }

    #[test]
    fn a_walk_waits_for_a_merge_that_reserved_its_time() {
        let mut s = TopicStore::new(big());
        s.shown();
        assert_eq!(s.walk_bound(), None);
        for i in 0..20 {
            s.insert(msg(&format!("n{i:02}"), b"1"));
        }
        s.walk_ns = 1_000_000; // 1 ms for each node: a bound of 20 ms
        assert!(s.walk_held() && s.pending_publish());
        assert_eq!(s.walk_bound(), Some(Duration::from_millis(20)));
        assert!(s.publish().len() < 20, "the render does not walk");
        // The next allocation reserves the time. Then the render walks, and measures.
        s.begin_batch();
        assert!(!s.walk_held() && s.walk_bound().is_some());
        assert_eq!(s.publish().len(), 20);
        assert_eq!(s.walk_bound(), None);
        assert!(s.walk_ns < 1_000_000, "measured: {} ns", s.walk_ns);
        // A user action never waits: an expansion that moves more rows than there are rows.
        for i in 0..20 {
            s.insert(msg(&format!("a/{i:02}"), b"1"));
        }
        s.begin_batch();
        s.shown();
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        assert!(!s.walk_held());
        assert_eq!(s.publish().len(), 41);
    }

    #[test]
    fn an_expansion_while_paused_keeps_the_old_snapshot_until_the_new_one_is_complete() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..40 {
            s.insert(msg(&format!("t{i:02}/x"), b"1"));
        }
        s.set_paused(true);
        drain(&mut s);
        let old = s.shown().to_vec();
        assert_eq!(old.len(), 40);
        let t00 = s.find("t00").expect("t00");
        s.insert(msg("live/new", b"1")); // made after the pause
        s.set_expanded(t00, true); // the live rows change at once, the frozen ones do not
        assert!(s.has_work());
        assert_eq!(s.shown(), &old[..], "no live rows");
        assert!(s.get(t00).is_some_and(|v| v.has_children && !v.expanded));
        s.work(Instant::now()); // one step: the new snapshot is partial
        assert!(s.has_work());
        assert_eq!(s.shown(), &old[..]);
        assert!(s.get(t00).is_some_and(|v| !v.expanded), "the old chevron");
        drain(&mut s);
        assert_eq!(s.rows(), &old[..], "complete, but not published yet");
        // The render publishes the rows and the chevron together.
        assert_eq!(s.publish().len(), 41);
        assert!(s.get(t00).is_some_and(|v| v.has_children && v.expanded));
        assert!(
            row_paths(&mut s).iter().all(|p| p != "live"),
            "newer than the pause"
        );
        // Two expansions between two steps are one restart.
        let t01 = s.find("t01").expect("t01");
        let t02 = s.find("t02").expect("t02");
        s.set_expanded(t01, true);
        s.set_expanded(t02, true);
        drain(&mut s);
        assert_eq!(s.shown().len(), 43);
        audit(&s);
    }

    #[test]
    fn a_filter_typed_while_a_paused_snapshot_builds_never_shows_the_old_filter() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..40 {
            s.insert(msg(&format!("a{i:02}"), b"1"));
            s.insert(msg(&format!("b{i:02}"), b"1"));
        }
        s.set_paused(true);
        drain(&mut s);
        assert_eq!(s.shown().len(), 80);
        // Filter A: its scan is complete and its snapshot starts, but is not complete.
        s.set_tree_filter(filter("a"));
        while s.scan == Scan::Run {
            s.work(Instant::now());
            assert_eq!(s.shown().len(), 80, "the old snapshot stays");
        }
        assert!(s.snap_job.is_some());
        s.work(Instant::now());
        assert_eq!(s.shown().len(), 80);
        // Filter B replaces it before the snapshot of A is complete.
        s.set_tree_filter(filter("b"));
        assert!(s.snap_job.is_none() && !s.new_ready, "the job of A is gone");
        while s.has_work() {
            s.work(Instant::now());
            let paths = row_paths(&mut s);
            assert!(
                paths.len() == 80 || paths.iter().all(|p| p.starts_with('b')),
                "never the snapshot of A"
            );
        }
        assert_eq!(row_paths(&mut s).len(), 40);
        assert!(row_paths(&mut s).iter().all(|p| p.starts_with('b')));
        // The chevrons and flags are the ones of B.
        assert!(s.pub_filtered && s.tf.filter.text == "b");
        audit(&s);
    }

    #[test]
    fn a_paused_restart_that_cannot_reserve_memory_ends_and_keeps_the_old_snapshot() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..20 {
            s.insert(msg(&format!("t{i:02}/x"), b"1"));
        }
        s.set_paused(true);
        drain(&mut s);
        let old = s.shown().to_vec();
        let t00 = s.find("t00").expect("t00");
        // The nodes cannot go while paused, and the budget cannot take a second snapshot.
        s.limits.budget = 1;
        s.set_expanded(t00, true);
        drain(&mut s);
        assert!(!s.has_work(), "the restart ended: the work flag is clear");
        assert!(s.snap_parked && s.snap_job.is_none() && !s.new_ready);
        assert_eq!((s.new_bytes, s.new_rows.len()), (0, 0));
        assert_eq!(s.shown(), &old[..], "the old snapshot stays");
        assert!(s.get(t00).is_some_and(|v| !v.expanded));
        // A new request does not retry. A budget change does.
        let t01 = s.find("t01").expect("t01");
        s.set_expanded(t01, true);
        assert!(!s.has_work());
        s.set_budget(BUDGET_DEFAULT);
        assert!(s.has_work() && !s.snap_parked);
        drain(&mut s);
        assert_eq!(s.shown().len(), 22);
        audit(&s);
    }

    #[test]
    fn a_parked_filter_scan_is_not_work_and_retries_on_a_budget_change_and_on_resume() {
        let mut s = late_match_store(20);
        let before = s.rows().to_vec();
        s.limits.budget = 1; // nothing is left to evict, so the second flag buffer cannot fit
        s.set_tree_filter(filter("late"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Parked);
        assert!(!s.scan_alloc && s.scan_flags.capacity() == 0);
        assert!(!s.has_work(), "parked scan outside has_work");
        assert_eq!(s.shown(), &before[..], "the published filter stays");
        s.set_budget(BUDGET_DEFAULT);
        assert_eq!(s.scan, Scan::Run);
        // A topic before the buffer exists is covered by the scan.
        s.insert(msg("zz/late2", b"1"));
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["zz", "zz/late2", "zz/late"]);
        // Resume retries too.
        s.limits.budget = 1;
        s.set_tree_filter(filter("x"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Parked);
        s.set_paused(true);
        s.set_paused(false);
        assert_eq!(s.scan, Scan::Run);
        s.limits.budget = BUDGET_DEFAULT;
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a", "a/x"]);
        audit(&s);
    }

    #[test]
    fn a_published_snapshot_holds_no_walk_and_no_pending_publish() {
        let mut s = TopicStore::new(big());
        s.insert(msg("a", b"1"));
        s.shown();
        s.set_paused(true);
        drain(&mut s);
        s.publish();
        assert!(s.snap_pub);
        // New topics move the shift count, but the frozen Tree never walks the rows.
        for i in 0..30 {
            s.insert(msg(&format!("n{i:02}"), b"1"));
        }
        assert!(!s.walk_held() && s.walk_bound().is_none());
        s.begin_batch();
        assert!(!s.walk_held() && s.walk_bound().is_none());
        s.publish();
        assert!(!s.pending_publish(), "a render changes nothing");
        assert_eq!(s.publish().len(), 1, "the topics of the pause stay hidden");
        // Resume rebuilds the rows.
        s.set_paused(false);
        assert_eq!(s.shown().len(), 31);
        audit(&s);
    }

    #[test]
    fn a_removal_that_trips_the_shift_count_leaves_no_blank_row() {
        let mut s = TopicStore::new(big());
        for n in ["a", "b", "c"] {
            s.insert(msg(n, b"1"));
        }
        s.shown();
        // The newest topics are at the top. The second removal moves too many rows.
        for n in ["c", "b"] {
            let id = s.find(n).expect("topic");
            s.remove_leaf(id);
        }
        assert!(s.walk_held());
        let rows = s.publish().to_vec();
        assert!(rows.iter().all(|id| s.get(*id).is_some()), "no blank row");
        assert_eq!(rows.len(), 1);
        audit(&s);
    }

    #[test]
    fn a_pause_with_a_parked_filter_scan_freezes_the_tree() {
        let mut s = late_match_store(20);
        let before = s.rows().to_vec();
        s.limits.budget = 1;
        s.set_tree_filter(filter("late"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Parked);
        // The snapshot needs room, the parked scan does not: only the room comes back here.
        s.limits.budget = BUDGET_DEFAULT;
        s.set_paused(true);
        assert!(s.has_work(), "the snapshot of the published view starts");
        s.insert(msg("after", b"1"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Parked);
        assert_eq!(s.publish(), &before[..], "the published view, frozen");
        assert!(s.snap_pub);
        s.insert(msg("after2", b"1"));
        assert_eq!(s.publish(), &before[..], "no topic after the pause shows");
        s.set_paused(false);
        s.set_budget(BUDGET_DEFAULT);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["zz", "zz/late"]);
        audit(&s);
    }

    #[test]
    fn a_published_scan_charges_the_capacity_of_its_flags() {
        let mut s = late_match_store(60);
        for i in 0..50 {
            let id = s.find(&format!("t{i:02}")).expect("topic");
            s.remove_leaf(id);
        }
        s.set_tree_filter(filter("late"));
        drain(&mut s);
        s.shown();
        assert!(s.pub_filtered && s.scan_flags.capacity() == 0);
        assert!(s.tree_flags.capacity() >= s.nodes.capacity());
        // The audit sums the charges: the buffer counts by capacity, once.
        audit(&s);
        // A growth of the arena charges the buffer too (admission and reserve).
        for i in 0..200 {
            s.insert(msg(&format!("g{i}"), b"1"));
        }
        assert_eq!(s.tree_flags.capacity(), s.nodes.capacity());
        audit(&s);
    }

    #[test]
    fn a_paused_expansion_shows_when_the_filter_scan_parks() {
        let mut s = late_match_store(20);
        let a = s.find("a").expect("a");
        s.set_expanded(a, false);
        s.shown();
        s.set_paused(true);
        drain(&mut s);
        s.publish();
        assert!(s.snap_pub);
        s.set_tree_filter(filter("x"));
        s.set_expanded(a, true); // the walk waits for the end of the scan
        s.limits.budget = 1;
        while s.scan == Scan::Run {
            s.work(Instant::now()); // the reserve of the scan fails after the evictions
        }
        assert_eq!(s.scan, Scan::Parked);
        s.snap_parked = false; // this test has no room for the snapshot at the park
        s.limits.budget = BUDGET_DEFAULT;
        drain(&mut s);
        s.publish();
        assert!(s.get(a).is_some_and(|v| v.expanded), "the click shows");
        let rows = s.publish().to_vec();
        assert!(rows.iter().any(|id| s.path(*id) == "a/x"));
        audit(&s);
    }

    #[test]
    fn a_due_eviction_asks_for_the_time_of_a_removal_pass() {
        let mut s = TopicStore::new(big());
        s.insert(msg("a", b"1"));
        s.shown();
        assert!(s.sweep_bound().is_none());
        s.set_budget(BUDGET_MIN);
        s.limits.budget = 1; // the memory is above the budget: eviction is due
        assert!(s.sweep_bound().is_some_and(|d| d > Duration::ZERO));
        s.set_paused(true);
        drain(&mut s);
        s.publish();
        assert!(s.sweep_bound().is_none(), "a frozen Tree has no pass");
    }

    #[test]
    fn the_first_flags_of_an_active_filter_on_an_empty_tree_are_charged() {
        let mut s = TopicStore::new(big());
        s.set_tree_filter(filter("x"));
        drain(&mut s);
        s.shown();
        assert!(s.pub_filtered && s.tree_flags.capacity() == 0);
        s.insert(msg("x", b"1"));
        assert_eq!(s.tree_flags.capacity(), s.nodes.capacity());
        audit(&s);
    }

    #[test]
    fn a_waiting_removal_pass_keeps_its_bound() {
        let mut s = TopicStore::new(big());
        s.insert(msg("a", b"1"));
        s.insert(msg("b", b"1"));
        s.shown();
        assert!(s.sweep_bound().is_none());
        s.rows_stale = true;
        assert!(s.sweep_bound().is_some());
    }

    // -----------------------------------------------------------------------------------------
    // Recency orders (P3a)
    // -----------------------------------------------------------------------------------------

    const RECENT: [TreeSort; 2] = [TreeSort::RecentFirst, TreeSort::RecentLast];

    /// A recency step in the next allocation: it reserves the walk, and the render runs it.
    fn step(s: &mut TopicStore) {
        s.begin_batch();
        s.set_step_reserved(true);
        s.publish_step(true);
    }

    /// A store in a recency order with `a` (open, with `a/x` and `a/y`), `b` and `c`, all
    /// published. The newest topic is `c`.
    fn recent_store(order: TreeSort) -> TopicStore {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(order);
        for t in ["a/x", "a/y", "b", "c"] {
            s.insert(msg(t, b"1"));
        }
        let a = s.find("a").expect("a");
        s.set_expanded(a, true);
        s.shown();
        step(&mut s);
        s.set_tree_shown(true);
        s
    }

    #[test]
    fn a_message_moves_its_topic_and_each_parent_to_the_front() {
        let mut s = TopicStore::new(big());
        for t in ["a/x/1", "a/y", "b", "c"] {
            s.insert(msg(t, b"1"));
        }
        let first = |s: &TopicStore, p: Option<NodeId>| child_paths(s, TreeSort::RecentFirst, p);
        let last = |s: &TopicStore, p: Option<NodeId>| child_paths(s, TreeSort::RecentLast, p);
        assert_eq!(first(&s, None), ["c", "b", "a"]);
        assert_eq!(last(&s, None), ["a", "b", "c"]);
        let (a, ax) = (s.find("a").expect("a"), s.find("a/x").expect("a/x"));
        assert_eq!(first(&s, Some(a)), ["a/y", "a/x"]);
        s.insert(msg("a/x/1", b"2"));
        assert_eq!(first(&s, None), ["a", "c", "b"], "the parent level moved");
        assert_eq!(first(&s, Some(a)), ["a/x", "a/y"], "the middle level moved");
        assert_eq!(last(&s, Some(a)), ["a/y", "a/x"]);
        assert_eq!(first(&s, Some(ax)), ["a/x/1"]);
        audit(&s);
    }

    #[test]
    fn order_dirty_follows_real_changes_of_visible_rows() {
        for order in RECENT {
            let mut s = recent_store(order);
            assert!(!s.order_dirty());
            // The topic is first already (the newest is `c`): no change, no step.
            s.insert(msg("c", b"2"));
            assert!(!s.order_dirty(), "{order:?}: already first");
            // A move in an open parent, and a move of a root, change visible rows.
            s.insert(msg("b", b"2"));
            assert!(s.order_dirty(), "{order:?}: a root moved");
            step(&mut s);
            assert!(!s.order_dirty(), "{order:?}: the step clears it");
            s.insert(msg("a/x", b"2"));
            assert!(s.order_dirty(), "{order:?}: a child of an open parent");
            step(&mut s);
            // A collapsed parent hides its children: a move below it changes no row.
            let a = s.find("a").expect("a");
            s.set_expanded(a, false);
            s.insert(msg("a/y", b"2"));
            assert!(!s.order_dirty(), "{order:?}: collapsed");
            // A new topic asks for a step; so does a message that moves its root.
            s.insert(msg("d", b"1"));
            assert!(s.order_dirty(), "{order:?}: new topic");
            audit(&s);
        }
    }

    #[test]
    fn a_step_gives_the_recency_order_and_keeps_the_rows_capacity() {
        for (order, want) in [
            (
                TreeSort::RecentFirst,
                ["b", "a", "a/x", "a/y", "d", "c"].map(String::from),
            ),
            (
                TreeSort::RecentLast,
                ["c", "d", "a", "a/y", "a/x", "b"].map(String::from),
            ),
        ] {
            let mut s = recent_store(order);
            s.insert(msg("d", b"1"));
            s.insert(msg("a/y", b"1"));
            s.insert(msg("a/x", b"1"));
            s.insert(msg("a", b"1"));
            s.insert(msg("b", b"1"));
            // The rows do not change without the step: no new topic, no new order.
            let before = row_paths(&mut s);
            assert!(!before.contains(&"d".to_string()), "{order:?}: no splice");
            assert_eq!(s.publish().len(), before.len());
            let cap = s.rows.capacity();
            assert!(cap >= want.len());
            let ptr = s.rows.as_ptr();
            s.begin_batch();
            s.set_step_reserved(true);
            let got: Vec<_> = s
                .publish_step(true)
                .to_vec()
                .into_iter()
                .map(|id| s.path(id))
                .collect();
            assert_eq!(got, want, "{order:?}");
            assert_eq!((s.rows.capacity(), s.rows.as_ptr()), (cap, ptr), "in place");
            assert!(!s.order_dirty());
            assert_eq!(s.rows, s.rebuild_rows());
            audit(&s);
        }
    }

    #[test]
    fn an_expansion_in_a_recency_order_equals_a_rebuild_and_keeps_the_other_rows() {
        let mut s = recent_store(TreeSort::RecentFirst);
        // The live order changes; the published rows wait for the step.
        s.insert(msg("b/p", b"1"));
        s.insert(msg("b/q", b"1"));
        s.insert(msg("a/y", b"1"));
        let published = row_paths(&mut s);
        assert_eq!(published, ["c", "b", "a", "a/y", "a/x"].map(String::from));
        let b = s.find("b").expect("b");
        s.set_expanded(b, true);
        // The children of `b` are in their live order, and the other rows keep their order.
        assert_eq!(
            row_paths(&mut s),
            ["c", "b", "b/q", "b/p", "a", "a/y", "a/x"].map(String::from)
        );
        s.set_expanded(b, false);
        assert_eq!(row_paths(&mut s), published);
        // With nothing pending, an expansion gives the rebuild.
        step(&mut s);
        s.set_expanded(b, true);
        assert_eq!(s.rows, s.rebuild_rows());
        audit(&s);
    }

    #[test]
    fn an_evicted_visible_row_leaves_at_once_without_a_later_message() {
        for order in RECENT {
            let mut s = recent_store(order);
            let before = row_paths(&mut s);
            s.remove_leaf(s.find("b").expect("b"));
            // The next render, with no step and no message: no blank row.
            let rows = s.publish().to_vec();
            assert_eq!(rows.len(), before.len() - 1, "{order:?}");
            assert!(rows.iter().all(|id| s.live(*id).is_some()), "{order:?}");
            // The rows below it stay in their order.
            let mut want = before.clone();
            want.retain(|p| p != "b");
            assert_eq!(row_paths(&mut s), want, "{order:?}");
            assert!(s.order_dirty(), "{order:?}: the step follows");
            step(&mut s);
            assert_eq!(s.rows, s.rebuild_rows());
            assert!(!s.order_dirty());
            // A reused slot at the same index is a new topic with no row.
            let new = stored(s.insert(msg("z", b"1")));
            assert!(s.rows.iter().all(|id| *id != new));
            audit(&s);
        }
    }

    #[test]
    fn a_gated_step_is_not_work_and_its_walk_is_reserved_only_when_allowed() {
        let mut s = recent_store(TreeSort::RecentFirst);
        s.insert(msg("b", b"2"));
        assert!(s.order_dirty());
        assert!(!s.has_work(), "a gated step is not work");
        assert!(s.walk_bound().is_none());
        assert!(s.walk_bound_with(false).is_none());
        assert!(
            s.walk_bound_with(true).is_some(),
            "an allowed step is a walk"
        );
        // `step_ok = false` changes nothing.
        let rows = s.rows.clone();
        s.publish_step(false);
        assert_eq!(s.rows, rows);
        assert!(s.order_dirty());
        step(&mut s);
        assert!(s.walk_bound_with(true).is_none());
        // The cost limit is 50 walks.
        assert_eq!(s.step_gap(), s.last_walk() * 50);
        // A static order has no step.
        s.set_tree_sort(TreeSort::NameAsc);
        s.shown();
        s.insert(msg("b", b"3"));
        assert!(!s.order_dirty() && s.walk_bound_with(true).is_none());
    }

    #[test]
    fn a_step_never_runs_paused_and_a_sort_change_clears_it() {
        let mut s = recent_store(TreeSort::RecentFirst);
        s.insert(msg("b", b"2"));
        s.set_paused(true);
        drain(&mut s);
        step(&mut s);
        assert!(s.order_dirty(), "paused");
        s.set_paused(false);
        s.shown();
        assert!(!s.order_dirty(), "Resume rebuilds");
    }

    #[test]
    fn pause_in_a_recency_order_keeps_the_order_on_screen() {
        for order in RECENT {
            let mut s = recent_store(order);
            let on_screen = row_paths(&mut s);
            // The live order changes (not yet stepped), then the pause.
            s.insert(msg("a", b"2"));
            s.insert(msg("b", b"2"));
            s.set_paused(true);
            // The order of the pause: the live order, before the first message after it.
            let at_pause = child_paths(&s, order, None);
            s.insert(msg("c", b"2"));
            s.insert(msg("new", b"1"));
            drain(&mut s);
            assert_eq!(row_paths(&mut s), on_screen, "{order:?}");
            assert_eq!(s.snap.len(), on_screen.len());
            // The counts are the ones of the pause.
            let c = s.find("c").expect("c");
            assert_eq!(s.get(c).expect("c").msg_count, 1);
            // An expansion while paused takes the order of the pause. "c" got a message after
            // the pause, and it keeps its place. "new" does not show.
            let a = s.find("a").expect("a");
            s.set_expanded(a, false);
            drain(&mut s);
            assert_eq!(row_paths(&mut s), at_pause, "{order:?}");
            assert_ne!(
                child_paths(&s, order, None).first(),
                at_pause.first(),
                "the live order moved, so the test means something"
            );
            // An eviction while the snapshot builds leaves no dead id in it.
            s.set_paused(false);
            s.shown();
            audit(&s);
        }
    }

    /// The filter decides before the cap: a match beyond the cap of its level shows.
    #[test]
    fn a_paused_recency_level_applies_the_filter_before_the_cap() {
        for (order, match_first) in [(TreeSort::RecentFirst, true), (TreeSort::RecentLast, false)] {
            let mut s = TopicStore::new(big());
            s.set_tree_sort(order);
            let mut names: Vec<String> = (0..30).map(|i| format!("n{i}")).collect();
            // RecentFirst cuts the oldest, RecentLast cuts the newest.
            names.insert(if match_first { 0 } else { 30 }, "match".into());
            for t in &names {
                s.insert(msg(t, b"1"));
            }
            s.set_tree_filter(TreeFilter {
                text: "match".into(),
                show_only: None,
                ..Default::default()
            });
            drain(&mut s);
            s.shown();
            s.set_paused(true);
            drain(&mut s);
            let ids = s.snap_order(5);
            let paths: Vec<_> = ids.iter().map(|id| s.path(*id)).collect();
            assert_eq!(paths, ["match"], "{order:?}");
            assert_eq!(row_paths(&mut s), ["match"], "{order:?}");
        }
    }

    /// Time of one snapshot order of a level with 100 000 siblings (release build:
    /// `cargo test --release -p navigator-core --lib -- --ignored --nocapture a_recency_snapshot`).
    #[test]
    #[ignore = "local tier: a timing measure"]
    fn a_recency_snapshot_level_costs_one_frame_for_100k_siblings() {
        let mut s = TopicStore::new(many_nodes());
        s.set_tree_sort(TreeSort::RecentFirst);
        for i in 0..100_000 {
            s.insert(msg(&format!("t{i}"), b"1"));
        }
        s.set_paused(true);
        let best_of_5 = |s: &TopicStore| {
            let mut best = Duration::MAX;
            for _ in 0..5 {
                let t = Instant::now();
                let ids = s.snap_order(SNAPSHOT_MAX_ROWS);
                best = best.min(t.elapsed());
                assert_eq!(ids.len(), SNAPSHOT_MAX_ROWS);
            }
            best
        };
        eprintln!(
            "snap_order, 100000 siblings, no change: best of 5 = {:?}",
            best_of_5(&s)
        );
        // Half of the siblings get a message after the pause: each has a frozen entry.
        for i in (0..100_000).step_by(2) {
            s.insert(msg(&format!("t{i}"), b"2"));
        }
        assert_eq!(s.frozen.len(), 50_000);
        eprintln!(
            "snap_order, 50000 with entries: best of 5 = {:?}",
            best_of_5(&s)
        );
    }

    #[test]
    fn a_pause_with_no_published_rows_walks_the_live_lists() {
        // The Messages view: the Tree never published.
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::RecentFirst);
        for t in ["a", "b", "c"] {
            s.insert(msg(t, b"1"));
        }
        assert!(s.rows.is_empty());
        s.set_paused(true);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["c", "b", "a"].map(String::from));
    }

    #[test]
    fn pause_takes_a_window_of_the_published_rows_around_the_view() {
        let mut s = TopicStore::new(many_nodes());
        s.set_tree_sort(TreeSort::RecentFirst);
        for i in 0..SNAPSHOT_MAX_ROWS * 3 {
            s.insert(msg(&format!("t{i:06}"), b"1"));
        }
        s.shown();
        step(&mut s);
        s.set_tree_shown(true);
        let rows = s.rows.clone();
        assert_eq!(rows.len(), SNAPSHOT_MAX_ROWS * 3);
        s.set_view_top(SNAPSHOT_MAX_ROWS * 2);
        s.set_paused(true);
        drain(&mut s);
        let first = SNAPSHOT_MAX_ROWS * 2 - SNAPSHOT_MAX_ROWS / 2;
        assert_eq!(s.shown(), &rows[first..first + SNAPSHOT_MAX_ROWS]);
        // The charge of the fixed order goes when the job ends.
        assert_eq!(s.new_bytes, 0);
        s.set_paused(false);
        s.set_view_top(0);
        s.shown();
        s.set_paused(true);
        drain(&mut s);
        assert_eq!(s.shown(), &rows[..SNAPSHOT_MAX_ROWS]);
        audit(&s);
    }

    #[test]
    fn recency_lists_survive_removals_and_slot_reuse() {
        let mut s = TopicStore::new(big());
        for t in ["x", "y", "z"] {
            s.insert(msg(t, b"1"));
        }
        let first = |s: &TopicStore| child_paths(s, TreeSort::RecentFirst, None);
        let last = |s: &TopicStore| child_paths(s, TreeSort::RecentLast, None);
        assert_eq!(first(&s), ["z", "y", "x"]);
        s.insert(msg("x", b"2"));
        assert_eq!(first(&s), ["x", "z", "y"]);
        // The middle one goes, and a new topic takes its slot: it is the newest.
        let z = s.find("z").expect("z");
        s.remove_leaf(z);
        let w = stored(s.insert(msg("w", b"1")));
        assert_eq!(w.idx, z.idx);
        assert_eq!(first(&s), ["w", "x", "y"]);
        assert_eq!(last(&s), ["y", "x", "w"]);
        audit(&s);
        // The head and the tail go.
        for t in ["w", "y"] {
            s.remove_leaf(s.find(t).expect("topic"));
            audit(&s);
        }
        assert_eq!((first(&s), last(&s)), (vec!["x".into()], vec!["x".into()]));
        s.remove_leaf(s.find("x").expect("x"));
        assert!(first(&s).is_empty() && last(&s).is_empty());
        assert_eq!((s.root_rhead, s.root_rtail), (NIL, NIL));
        // A parent that goes with its last child leaves no link behind.
        s.insert(msg("p/a", b"1"));
        s.insert(msg("q", b"1"));
        s.remove_leaf(s.find("p/a").expect("p/a"));
        assert_eq!(first(&s), ["q"]);
        audit(&s);
    }

    #[test]
    fn the_recency_fields_are_part_of_the_charge() {
        // Two lists: born and rseq, and prev, next, head, tail for each list.
        assert_eq!(NODE_NEW_BYTES, 2 * 8 + 8 * 4);
        let mut s = TopicStore::new(big());
        for i in 0..50 {
            s.insert(msg(&format!("t{i}/x"), b"1"));
        }
        let cap = s.nodes.capacity();
        let live = s.live_nodes;
        assert_eq!(s.slack_bytes(), (cap - live) * NODE_NEW_BYTES);
        while let Some(&id) = s.touch.values().next() {
            s.remove_leaf(id);
        }
        assert_eq!(s.stats().used_bytes, s.list_bytes + cap * NODE_NEW_BYTES);
    }

    /// Random inserts, removals, expansions, sorts and steps keep the lists whole, and a step
    /// always equals a rebuild.
    #[test]
    fn random_operations_keep_the_recency_lists_and_the_step_equal_to_a_rebuild() {
        let mut rng = Rng(0xA5A5_1234_9876_4321);
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::RecentFirst);
        for round in 0..3000 {
            let topic = format!("{}/{}/{}", rng.below(4), rng.below(4), rng.below(3));
            match rng.below(10) {
                0..=5 => {
                    s.insert(msg(&topic, b"1"));
                }
                6 => {
                    if let Some(id) = s.find(&topic) {
                        s.set_expanded(id, rng.below(2) == 0);
                    }
                }
                7 => {
                    if let Some(&id) = s.touch.values().nth(rng.below(8)) {
                        s.remove_leaf(id);
                    }
                }
                8 => s.set_tree_sort(RECENT[rng.below(2)]),
                _ => {
                    s.begin_batch();
                    step(&mut s);
                    assert_eq!(s.rows, s.rebuild_rows(), "round {round}");
                }
            }
            audit(&s);
        }
    }

    /// The walk of a step, with 100 000 visible rows, and with the 200 000-node cap and a
    /// sparse filter. The 4 ms target is a release number: the bound here is for a debug build
    /// on a shared runner.
    #[test]
    #[ignore = "local tier: pure perf test (asserts a time)"]
    fn the_step_walk_time_at_100k_rows_and_at_the_node_cap() {
        let limits = || Limits {
            topic_cap: 200_000,
            ..many_nodes()
        };
        let mut s = TopicStore::new(limits());
        s.set_tree_sort(TreeSort::RecentFirst);
        for r in 0..10u32 {
            s.insert(msg(&format!("r{r}/x"), b"1"));
            s.set_expanded(s.find(&format!("r{r}")).expect("root"), true);
        }
        for i in 0..100_000u32 {
            s.insert(msg(&format!("r{}/{i:06}", i % 10), b"1"));
        }
        s.shown();
        step(&mut s);
        assert!(s.rows.len() > 100_000, "{}", s.rows.len());
        let mut best = Duration::MAX;
        for k in 0..5u32 {
            s.insert(msg(&format!("r{}/{k:06}", k % 10), b"2"));
            assert!(s.order_dirty());
            step(&mut s);
            best = best.min(s.last_walk());
        }
        eprintln!(
            "step walk, {} visible rows: {best:?} ({:?} per node), gap {:?}",
            s.rows.len(),
            best / s.rows.len() as u32,
            s.step_gap()
        );
        assert!(best < Duration::from_millis(400), "{best:?}");
        assert_eq!(s.last_walk_visited(), s.live_nodes);
        assert_eq!(s.rows, s.rebuild_rows());

        // Near the node cap (200 000; the eviction starts at 95 %), with a filter that shows 10
        // topics: the walk visits the siblings too.
        let mut s = TopicStore::new(limits());
        s.set_tree_sort(TreeSort::RecentFirst);
        for i in 0..189_900u32 {
            s.insert(msg(&format!("r{}/{i:06}", i % 4), b"1"));
        }
        // A match under every root, so the walk opens every root and visits all the siblings.
        for i in 0..10u32 {
            s.insert(msg(&format!("r{}/needle{i}", i % 4), b"1"));
        }
        s.set_tree_filter(filter("needle"));
        drain(&mut s);
        s.shown();
        step(&mut s);
        assert!(s.live_nodes >= 189_900, "{}", s.live_nodes);
        assert_eq!(s.rows.len(), 14, "4 roots and 10 matches");
        let mut best = Duration::MAX;
        for i in 0..5u32 {
            s.insert(msg(&format!("r{}/needle{i}", i % 4), b"2"));
            assert!(s.order_dirty());
            step(&mut s);
            best = best.min(s.last_walk());
            assert_eq!(
                s.last_walk_visited(),
                s.live_nodes,
                "the walk visits every node"
            );
        }
        eprintln!(
            "step walk, {} nodes visited, {} visible rows: {best:?}",
            s.last_walk_visited(),
            s.rows.len()
        );
        assert!(best < Duration::from_millis(400), "{best:?}");
        assert_eq!(s.rows, s.rebuild_rows());
    }

    #[test]
    fn a_filter_match_in_a_recency_order_waits_for_the_step() {
        let mut s = recent_store(TreeSort::RecentFirst);
        s.set_tree_filter(filter("x"));
        drain(&mut s);
        // The user's filter change rebuilds at once, with no step.
        assert_eq!(row_paths(&mut s), ["a", "a/x"].map(String::from));
        // A new match is automatic: it waits for the step.
        s.insert(msg("a/x2", b"1"));
        s.insert(msg("b/x", b"1"));
        assert!(s.order_dirty());
        assert!(!s.rows_dirty);
        s.publish();
        assert_eq!(s.rows.len(), 2);
        step(&mut s);
        assert_eq!(s.rows, s.rebuild_rows());
        assert!(s.rows.len() >= 3);
        audit(&s);
    }

    #[test]
    fn a_step_that_becomes_due_in_an_allocation_waits_for_the_next_one() {
        let mut s = recent_store(TreeSort::RecentFirst);
        s.begin_batch(); // the allocation starts with a clean order: it reserves no walk
        s.insert(msg("b", b"2"));
        assert!(s.order_dirty() && s.step_waiting());
        let rows = s.rows.clone();
        s.publish_step(true);
        assert_eq!(s.rows, rows, "no step without a reservation");
        // The removal pass stays available while the step waits.
        s.remove_leaf(s.find("c").expect("c"));
        let rows = s.publish_step(true).to_vec();
        assert!(rows.iter().all(|id| s.live(*id).is_some()) && rows.len() == 4);
        assert!(s.order_dirty());
        // An allocation that keeps no time free does not reserve it either.
        s.begin_batch();
        s.set_step_reserved(false);
        s.publish_step(true);
        assert!(s.order_dirty() && s.step_waiting());
        // The next allocation reserves it.
        s.begin_batch();
        s.set_step_reserved(true);
        assert!(!s.step_waiting() && s.walk_bound_with(true).is_some());
        s.publish_step(true);
        assert_eq!(s.rows, s.rebuild_rows());
        assert!(!s.order_dirty() && !s.step_waiting());
    }

    #[test]
    fn pause_binds_the_rows_and_the_flags_of_one_filter() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::RecentFirst);
        s.insert(msg("a", b"1"));
        s.insert(msg("b", b"1"));
        s.set_tree_filter(filter("a"));
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["a"]);
        s.set_tree_shown(true);
        // Filter B has scanned, and render has not published it yet.
        s.set_tree_filter(filter("b"));
        drain(&mut s);
        assert_eq!(s.scan, Scan::Done);
        s.set_paused(true);
        drain(&mut s);
        // Pause freezes what is on screen. The result of the scan comes with its own walk.
        assert_eq!(row_paths(&mut s), ["a"]);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["b"]);
        audit(&s);
    }

    #[test]
    fn pause_keeps_the_rows_of_a_pending_sort_change_and_walks_without_a_painted_tree() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        s.insert(msg("alpha", b"1"));
        s.insert(msg("zeta", b"1"));
        assert_eq!(row_paths(&mut s), ["alpha", "zeta"]);
        s.set_tree_shown(true);
        // A sort change waits for its walk: the rows on screen are the name order.
        s.set_tree_sort(TreeSort::RecentFirst);
        assert!(s.rows_dirty);
        s.set_paused(true);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), ["alpha", "zeta"]);
        s.set_paused(false);
        s.shown();
        // Clear in the Messages view: the new store has no painted Tree, and its rows are
        // empty, though topics arrive.
        s.set_tree_shown(false);
        let _old = s.take_messages();
        assert!(!s.rows_dirty && s.rows.is_empty());
        s.insert(msg("p", b"1"));
        s.insert(msg("q", b"1"));
        s.set_paused(true);
        drain(&mut s);
        assert_eq!(
            row_paths(&mut s),
            ["p", "q"]
                .map(String::from)
                .iter()
                .rev()
                .cloned()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_collapse_after_an_eviction_and_a_slot_reuse_leaves_no_child() {
        let mut s = recent_store(TreeSort::RecentFirst);
        assert_eq!(
            row_paths(&mut s),
            ["c", "b", "a", "a/y", "a/x"].map(String::from)
        );
        // The first child goes, and a new root takes its slot.
        let y = s.find("a/y").expect("a/y");
        s.remove_leaf(y);
        let z = stored(s.insert(msg("z", b"1")));
        assert_eq!(z.idx, y.idx);
        let a = s.find("a").expect("a");
        s.set_expanded(a, false);
        s.publish_step(false);
        assert_eq!(row_paths(&mut s), ["c", "b", "a"].map(String::from));
        audit(&s);
    }

    #[test]
    fn the_fixed_order_of_a_snapshot_stays_below_the_hard_ceiling() {
        let mut s = TopicStore::new(mid_limits());
        s.set_tree_sort(TreeSort::RecentFirst);
        let mut i = 0;
        while matches!(
            s.insert(msg(&format!("t/{i}"), &[0u8; 600])),
            Insert::Stored(_)
        ) {
            i += 1;
        }
        s.shown();
        s.set_tree_shown(true);
        let room = s.hard_limit() - s.used();
        assert!(room < 80_000, "{room}");
        s.set_paused(true);
        assert!(s.used() <= s.hard_limit(), "right after Pause");
        while s.work(Instant::now()) {
            assert!(s.used() <= s.hard_limit(), "during the job");
        }
        assert!(s.used() <= s.hard_limit());
        s.shown();
        s.set_paused(false);
        assert_eq!(s.new_bytes, 0);
    }

    #[test]
    fn the_first_paused_snapshot_holds_its_rows_and_queues_the_filter_result_behind_it() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..40 {
            s.insert(msg(&format!("t{i:02}"), b"1"));
        }
        let on_screen = row_paths(&mut s);
        s.set_tree_shown(true);
        s.set_tree_sort(TreeSort::RecentFirst); // pending: the rows on screen are the name order
        s.set_paused(true);
        // The first step copies the ids and the snapshot is not complete. A render in between
        // keeps the painted rows.
        s.work(Instant::now());
        assert!(s.snap_job.is_some());
        s.begin_batch();
        assert_eq!(s.publish().len(), 40);
        assert_eq!(row_paths(&mut s), on_screen);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), on_screen);
        // A scan that completes while the first snapshot builds waits behind it: publication of
        // the first snapshot queues work, which the render reports through `has_work`.
        let mut t = TopicStore::new(big());
        t.set_tree_sort(TreeSort::RecentFirst);
        t.insert(msg("a", b"1"));
        t.insert(msg("b", b"1"));
        t.set_tree_filter(filter("a"));
        drain(&mut t);
        t.shown();
        t.set_tree_shown(true);
        t.set_tree_filter(filter("b"));
        t.set_paused(true);
        t.work(Instant::now()); // the first job copies the ids; the scan is not done
        while t.scan == Scan::Run {
            t.work(Instant::now());
        }
        // The first job goes on; the finished scan queued its restart behind it.
        drain(&mut t);
        assert!(!t.has_work());
        t.begin_batch();
        t.publish();
        assert!(t.has_work(), "the publication queued the next snapshot");
        drain(&mut t);
        assert_eq!(row_paths(&mut t), ["b"]);
        audit(&t);
    }

    #[test]
    fn a_restart_that_cannot_reserve_an_id_parks_and_keeps_the_snapshot() {
        let mut s = TopicStore::new(mid_limits());
        s.set_tree_sort(TreeSort::RecentFirst);
        for i in 0..5 {
            s.insert(msg(&format!("t{i}"), b"1"));
        }
        s.shown();
        s.set_tree_shown(true);
        s.set_paused(true);
        drain(&mut s);
        s.shown();
        let kept = s.snap_rows.clone();
        assert_eq!(kept.len(), 5);
        // A lower limit leaves no room for an id: the restart parks.
        s.limits.budget = 1;
        let a = s.find("t0").expect("t0");
        s.set_expanded(a, true);
        drain(&mut s);
        assert!(s.snap_parked && s.snap_job.is_none());
        s.shown();
        assert_eq!(s.snap_rows, kept, "the published snapshot stays");
        assert!(s.snap_pub);
    }

    #[test]
    fn replacing_a_snapshot_job_releases_its_id_charge() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::RecentFirst);
        for i in 0..50 {
            s.insert(msg(&format!("t{i}"), b"1"));
        }
        s.shown();
        s.set_paused(true);
        s.work(Instant::now());
        assert!(s.snap_job.as_ref().is_some_and(|j| j.fixed_charge > 0));
        let held = s.new_bytes;
        assert!(held > 0);
        s.reset_snapshot_walk();
        assert!(s.new_bytes < held, "the charge went with the old job");
    }

    #[test]
    fn first_row_of_stops_at_the_first_candidate() {
        let mut s = recent_store(TreeSort::RecentFirst);
        let rows = s.rows.clone();
        let ids = [rows[0], rows[3], rows[1]];
        assert_eq!(s.first_row_of(&ids), Some((0, 0)));
        assert_eq!(s.first_row_of(&[rows[3], rows[1]]), Some((0, 3)));
        s.remove_leaf(s.find("b").expect("b"));
        assert_eq!(s.first_row_of(&[rows[1], rows[2]]), Some((1, 2)));
    }

    /// A store in name order with 40 topics on screen, then a pending recency sort.
    fn pending_sort_store() -> (TopicStore, Vec<String>) {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..40 {
            s.insert(msg(&format!("t{i:02}"), b"1"));
        }
        let on_screen = row_paths(&mut s);
        s.set_tree_shown(true);
        s.set_tree_sort(TreeSort::RecentFirst);
        (s, on_screen)
    }

    #[test]
    fn a_parked_first_snapshot_keeps_the_pin_and_the_range_until_a_budget_change() {
        let (mut s, on_screen) = pending_sort_store();
        let budget = s.limits.budget;
        s.limits.budget = 1; // no room for one id
        s.set_paused(true);
        drain(&mut s);
        assert!(s.snap_parked && !s.snap_pub);
        // The pending sort must not rebuild the paused rows.
        s.begin_batch();
        assert_eq!(s.publish().to_vec(), s.rows);
        assert_eq!(row_paths(&mut s), on_screen);
        s.set_budget(budget);
        drain(&mut s);
        assert_eq!(row_paths(&mut s), on_screen, "from the saved range");
        assert!(!s.pinned());
    }

    #[test]
    fn a_filter_change_during_the_first_snapshot_keeps_the_pin() {
        let (mut s, on_screen) = pending_sort_store();
        s.set_paused(true);
        s.work(Instant::now());
        assert!(s.snap_job.is_some());
        s.set_tree_filter(filter("t1"));
        s.begin_batch();
        assert_eq!(
            row_paths(&mut s),
            on_screen,
            "the old filter, the old order"
        );
        let mut guard = 0;
        while (s.has_work() || s.pending_publish()) && guard < 1000 {
            drain(&mut s);
            s.shown();
            guard += 1;
        }
        let want: Vec<String> = (10..20).rev().map(|i| format!("t{i}")).collect();
        assert_eq!(row_paths(&mut s), want);
        assert!(!s.pinned());
        audit(&s);
    }

    #[test]
    fn an_expansion_while_pinned_runs_one_more_snapshot_after_the_first() {
        let mut s = TopicStore::new(big());
        s.set_tree_sort(TreeSort::NameAsc);
        for i in 0..40 {
            s.insert(msg(&format!("t{i:02}"), b"1"));
        }
        s.insert(msg("t05/child", b"1"));
        let on_screen = row_paths(&mut s);
        s.set_tree_shown(true);
        s.set_tree_sort(TreeSort::RecentFirst);
        s.set_paused(true);
        s.work(Instant::now());
        let t5 = s.find("t05").expect("t05");
        s.set_expanded(t5, true);
        s.begin_batch();
        assert_eq!(
            row_paths(&mut s),
            on_screen,
            "the pinned rows do not change"
        );
        let mut guard = 0;
        while (s.has_work() || s.pending_publish()) && guard < 1000 {
            drain(&mut s);
            s.shown();
            guard += 1;
        }
        let rows = row_paths(&mut s);
        assert_eq!(rows.len(), on_screen.len() + 1);
        assert!(rows.contains(&"t05/child".to_string()));
        assert!(!s.pinned() && !s.restart_after);
    }
}
