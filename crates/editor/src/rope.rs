//! Balanced chunked B-tree rope buffer with O(log N) line, byte, Unicode char,
//! and UTF-16 code-unit coordinate conversions.

use std::fmt;
use std::ops::{Add, AddAssign, Range};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MAX_LEAF_BYTES: usize = 256;
const MAX_CHILDREN: usize = 8;

/// LSP-compatible UTF-16 line/character position (0-based).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Utf16Position {
    pub line: usize,
    pub character: usize,
}

impl Utf16Position {
    pub const fn new(line: usize, character: usize) -> Self {
        Self { line, character }
    }
}

/// Aggregate text metrics stored on every rope node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSummary {
    pub bytes: usize,
    pub chars: usize,
    pub utf16: usize,
    pub newlines: usize,
}

impl TextSummary {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        let mut chars = 0usize;
        let mut utf16 = 0usize;
        let mut newlines = 0usize;
        for ch in text.chars() {
            chars += 1;
            utf16 += ch.len_utf16();
            if ch == '\n' {
                newlines += 1;
            }
        }
        Self {
            bytes: text.len(),
            chars,
            utf16,
            newlines,
        }
    }
}

impl Add for TextSummary {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        Self {
            bytes: self.bytes + rhs.bytes,
            chars: self.chars + rhs.chars,
            utf16: self.utf16 + rhs.utf16,
            newlines: self.newlines + rhs.newlines,
        }
    }
}

impl AddAssign for TextSummary {
    fn add_assign(&mut self, rhs: Self) {
        self.bytes += rhs.bytes;
        self.chars += rhs.chars;
        self.utf16 += rhs.utf16;
        self.newlines += rhs.newlines;
    }
}

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        text: String,
        summary: TextSummary,
    },
    Internal {
        children: Vec<Node>,
        summary: TextSummary,
        height: usize,
    },
}

impl Node {
    fn empty() -> Self {
        Self::Leaf {
            text: String::new(),
            summary: TextSummary::default(),
        }
    }

    fn leaf(text: String) -> Self {
        let summary = TextSummary::from_str(&text);
        Self::Leaf { text, summary }
    }

    fn internal(children: Vec<Node>) -> Self {
        debug_assert!(!children.is_empty());
        if children.len() == 1 {
            return children.into_iter().next().unwrap();
        }
        let child_height = children[0].height();
        let mut summary = TextSummary::default();
        for c in &children {
            debug_assert_eq!(c.height(), child_height);
            summary += c.summary();
        }
        Self::Internal {
            children,
            summary,
            height: child_height + 1,
        }
    }

    fn summary(&self) -> TextSummary {
        match self {
            Node::Leaf { summary, .. } | Node::Internal { summary, .. } => *summary,
        }
    }

    fn height(&self) -> usize {
        match self {
            Node::Leaf { .. } => 0,
            Node::Internal { height, .. } => *height,
        }
    }

    fn is_empty(&self) -> bool {
        self.summary().bytes == 0
    }

    fn from_str(text: &str) -> Self {
        if text.is_empty() {
            return Self::empty();
        }
        let mut leaves = Vec::new();
        let mut start = 0usize;
        while start < text.len() {
            let remaining = text.len() - start;
            let end = if remaining <= MAX_LEAF_BYTES {
                text.len()
            } else {
                let mut candidate = start + MAX_LEAF_BYTES;
                while candidate > start && !text.is_char_boundary(candidate) {
                    candidate -= 1;
                }
                // Prefer splitting right after a newline in the upper half of the chunk.
                let mut half = (start + MAX_LEAF_BYTES / 2).min(candidate);
                while half < candidate && !text.is_char_boundary(half) {
                    half += 1;
                }
                let split_at = if half < candidate {
                    text[half..candidate]
                        .rfind('\n')
                        .map(|rel| half + rel + 1)
                        .unwrap_or(candidate)
                } else {
                    candidate
                };
                if split_at == start {
                    // Fallback: advance by at least one full UTF-8 character.
                    let ch = text[start..].chars().next().unwrap();
                    start + ch.len_utf8()
                } else {
                    split_at
                }
            };
            leaves.push(Node::leaf(text[start..end].to_string()));
            start = end;
        }
        Self::from_uniform_level(leaves)
    }

    fn from_uniform_level(mut nodes: Vec<Node>) -> Self {
        if nodes.is_empty() {
            return Self::empty();
        }
        while nodes.len() > 1 {
            let mut parents = Vec::with_capacity(nodes.len().div_ceil(MAX_CHILDREN));
            let mut iter = nodes.into_iter().peekable();
            while iter.peek().is_some() {
                let mut group = Vec::with_capacity(MAX_CHILDREN);
                for _ in 0..MAX_CHILDREN {
                    if let Some(n) = iter.next() {
                        group.push(n);
                    } else {
                        break;
                    }
                }
                parents.push(group);
            }
            // Prevent a trailing 1-child internal node by rebalancing with its left sibling.
            if parents.len() >= 2 && parents.last().is_some_and(|g| g.len() == 1) {
                let last = parents.pop().unwrap();
                let prev = parents.last_mut().unwrap();
                let mut combined = std::mem::take(prev);
                combined.extend(last);
                let mid = combined.len() / 2;
                let right = combined.split_off(mid);
                *prev = combined;
                parents.push(right);
            }
            nodes = parents.into_iter().map(Node::internal).collect();
        }
        nodes.into_iter().next().unwrap()
    }

    fn concat(left: Node, right: Node) -> Node {
        if left.is_empty() {
            return right;
        }
        if right.is_empty() {
            return left;
        }
        let (a, opt_b) = Self::merge_nodes(left, right);
        match opt_b {
            Some(b) => Node::internal(vec![a, b]),
            None => a,
        }
    }

    /// Merges two non-empty nodes and returns 1 or 2 nodes of height `max(left.height, right.height)`.
    fn merge_nodes(left: Node, right: Node) -> (Node, Option<Node>) {
        match left.height().cmp(&right.height()) {
            std::cmp::Ordering::Equal => match (left, right) {
                (
                    Node::Leaf {
                        mut text,
                        summary: ls,
                    },
                    Node::Leaf {
                        text: rtext,
                        summary: rs,
                    },
                ) => {
                    if ls.bytes + rs.bytes <= MAX_LEAF_BYTES {
                        text.push_str(&rtext);
                        (
                            Node::Leaf {
                                text,
                                summary: ls + rs,
                            },
                            None,
                        )
                    } else {
                        (
                            Node::Leaf { text, summary: ls },
                            Some(Node::Leaf {
                                text: rtext,
                                summary: rs,
                            }),
                        )
                    }
                }
                (
                    Node::Internal {
                        children: mut lc, ..
                    },
                    Node::Internal {
                        children: mut rc, ..
                    },
                ) => {
                    // Coalesce adjacent small leaves at the seam to avoid leaf fragmentation.
                    let can_coalesce_seam = matches!(
                        (lc.last(), rc.first()),
                        (Some(Node::Leaf { summary: a, .. }), Some(Node::Leaf { summary: b, .. }))
                        if a.bytes + b.bytes <= MAX_LEAF_BYTES
                    );
                    if can_coalesce_seam {
                        let a = lc.pop().unwrap();
                        let b = rc.remove(0);
                        let (merged, extra) = Self::merge_nodes(a, b);
                        lc.push(merged);
                        if let Some(e) = extra {
                            lc.push(e);
                        }
                    }
                    lc.append(&mut rc);
                    Self::pack_internal(lc)
                }
                _ => unreachable!("nodes of equal height must have matching variants"),
            },
            std::cmp::Ordering::Greater => {
                let Node::Internal { mut children, .. } = left else {
                    unreachable!("node with height > 0 must be internal");
                };
                let last = children.pop().unwrap();
                let (a, opt_b) = Self::merge_nodes(last, right);
                children.push(a);
                if let Some(b) = opt_b {
                    children.push(b);
                }
                Self::pack_internal(children)
            }
            std::cmp::Ordering::Less => {
                let Node::Internal { mut children, .. } = right else {
                    unreachable!("node with height > 0 must be internal");
                };
                let first = children.remove(0);
                let (a, opt_b) = Self::merge_nodes(left, first);
                let mut combined = Vec::with_capacity(children.len() + 2);
                combined.push(a);
                if let Some(b) = opt_b {
                    combined.push(b);
                }
                combined.append(&mut children);
                Self::pack_internal(combined)
            }
        }
    }

    fn pack_internal(mut children: Vec<Node>) -> (Node, Option<Node>) {
        if children.len() <= MAX_CHILDREN {
            (Node::internal(children), None)
        } else {
            let mid = children.len() / 2;
            let right_children = children.split_off(mid);
            (
                Node::internal(children),
                Some(Node::internal(right_children)),
            )
        }
    }

    /// Splits the node at `byte_idx`, which must lie on a UTF-8 character boundary.
    fn split_at_byte(self, byte_idx: usize) -> (Node, Node) {
        if byte_idx == 0 {
            return (Node::empty(), self);
        }
        if byte_idx >= self.summary().bytes {
            return (self, Node::empty());
        }
        match self {
            Node::Leaf { text, .. } => {
                let left = Node::leaf(text[..byte_idx].to_string());
                let right = Node::leaf(text[byte_idx..].to_string());
                (left, right)
            }
            Node::Internal { children, .. } => {
                let mut left_nodes = Vec::new();
                let mut right_nodes = Vec::new();
                let mut mid_left: Option<Node> = None;
                let mut mid_right: Option<Node> = None;
                let mut offset = 0usize;
                let mut split_done = false;

                for child in children {
                    let cbytes = child.summary().bytes;
                    if split_done {
                        right_nodes.push(child);
                    } else if offset + cbytes <= byte_idx {
                        offset += cbytes;
                        left_nodes.push(child);
                        if offset == byte_idx {
                            split_done = true;
                        }
                    } else if offset == byte_idx {
                        right_nodes.push(child);
                        split_done = true;
                    } else {
                        let (cl, cr) = child.split_at_byte(byte_idx - offset);
                        mid_left = Some(cl);
                        mid_right = Some(cr);
                        split_done = true;
                    }
                }

                let mut left = Self::from_uniform_level(left_nodes);
                if let Some(cl) = mid_left {
                    left = Node::concat(left, cl);
                }
                let mut right = Self::from_uniform_level(right_nodes);
                if let Some(cr) = mid_right {
                    right = Node::concat(cr, right);
                }
                (left, right)
            }
        }
    }

    fn collect_slice(&self, start: usize, end: usize, out: &mut String) {
        if start >= end || start >= self.summary().bytes {
            return;
        }
        let end = end.min(self.summary().bytes);
        match self {
            Node::Leaf { text, .. } => {
                out.push_str(&text[start..end]);
            }
            Node::Internal { children, .. } => {
                let mut offset = 0usize;
                for child in children {
                    let cbytes = child.summary().bytes;
                    let cend = offset + cbytes;
                    if cend > start && offset < end {
                        let local_start = start.saturating_sub(offset);
                        let local_end = (end - offset).min(cbytes);
                        child.collect_slice(local_start, local_end, out);
                    }
                    offset = cend;
                    if offset >= end {
                        break;
                    }
                }
            }
        }
    }

    fn is_char_boundary(&self, byte_idx: usize) -> bool {
        if byte_idx == 0 || byte_idx == self.summary().bytes {
            return true;
        }
        if byte_idx > self.summary().bytes {
            return false;
        }
        match self {
            Node::Leaf { text, .. } => text.is_char_boundary(byte_idx),
            Node::Internal { children, .. } => {
                let mut rem = byte_idx;
                for child in children {
                    let cbytes = child.summary().bytes;
                    if rem < cbytes {
                        return child.is_char_boundary(rem);
                    }
                    if rem == cbytes {
                        return true;
                    }
                    rem -= cbytes;
                }
                false
            }
        }
    }

    fn snap_to_char_boundary(&self, byte_idx: usize) -> usize {
        if byte_idx == 0 {
            return 0;
        }
        if byte_idx >= self.summary().bytes {
            return self.summary().bytes;
        }
        match self {
            Node::Leaf { text, .. } => {
                let mut idx = byte_idx;
                while idx > 0 && !text.is_char_boundary(idx) {
                    idx -= 1;
                }
                idx
            }
            Node::Internal { children, .. } => {
                let mut acc = 0usize;
                let mut rem = byte_idx;
                for child in children {
                    let cbytes = child.summary().bytes;
                    if rem < cbytes {
                        return acc + child.snap_to_char_boundary(rem);
                    }
                    if rem == cbytes {
                        return acc + cbytes;
                    }
                    acc += cbytes;
                    rem -= cbytes;
                }
                acc
            }
        }
    }

    fn line_to_byte(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        if line > self.summary().newlines {
            return self.summary().bytes;
        }
        let mut target_nl = line - 1;
        let mut byte_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    for (idx, b) in text.as_bytes().iter().enumerate() {
                        if *b == b'\n' {
                            if target_nl == 0 {
                                return byte_acc + idx + 1;
                            }
                            target_nl -= 1;
                        }
                    }
                    return byte_acc + text.len();
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if target_nl < s.newlines {
                            next = Some(child);
                            break;
                        }
                        byte_acc += s.bytes;
                        target_nl -= s.newlines;
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return byte_acc,
                    }
                }
            }
        }
    }

    fn byte_to_line(&self, byte_idx: usize) -> usize {
        let mut rem = byte_idx.min(self.summary().bytes);
        let mut nl_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    nl_acc += text.as_bytes()[..rem]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count();
                    return nl_acc;
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            next = Some(child);
                            break;
                        }
                        nl_acc += s.newlines;
                        rem -= s.bytes;
                        if rem == 0 {
                            return nl_acc;
                        }
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return nl_acc,
                    }
                }
            }
        }
    }

    fn byte_to_char(&self, byte_idx: usize) -> usize {
        let mut rem = self.snap_to_char_boundary(byte_idx);
        let mut char_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    return char_acc + text[..rem].chars().count();
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            next = Some(child);
                            break;
                        }
                        char_acc += s.chars;
                        rem -= s.bytes;
                        if rem == 0 {
                            return char_acc;
                        }
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return char_acc,
                    }
                }
            }
        }
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        if char_idx >= self.summary().chars {
            return self.summary().bytes;
        }
        let mut rem = char_idx;
        let mut byte_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    for (idx, _) in text.char_indices() {
                        if rem == 0 {
                            return byte_acc + idx;
                        }
                        rem -= 1;
                    }
                    return byte_acc + text.len();
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if rem < s.chars {
                            next = Some(child);
                            break;
                        }
                        byte_acc += s.bytes;
                        rem -= s.chars;
                        if rem == 0 {
                            return byte_acc;
                        }
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return byte_acc,
                    }
                }
            }
        }
    }

    fn byte_to_utf16(&self, byte_idx: usize) -> usize {
        let mut rem = self.snap_to_char_boundary(byte_idx);
        let mut u16_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    let add: usize = text[..rem].chars().map(char::len_utf16).sum();
                    return u16_acc + add;
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            next = Some(child);
                            break;
                        }
                        u16_acc += s.utf16;
                        rem -= s.bytes;
                        if rem == 0 {
                            return u16_acc;
                        }
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return u16_acc,
                    }
                }
            }
        }
    }

    fn utf16_to_byte(&self, utf16_idx: usize) -> usize {
        if utf16_idx >= self.summary().utf16 {
            return self.summary().bytes;
        }
        let mut rem = utf16_idx;
        let mut byte_acc = 0usize;
        let mut cur = self;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    let mut acc = 0usize;
                    for (idx, ch) in text.char_indices() {
                        if acc >= rem {
                            return byte_acc + idx;
                        }
                        let len = ch.len_utf16();
                        if acc + len > rem {
                            // Mid-surrogate-pair: snap safely to start of character.
                            return byte_acc + idx;
                        }
                        acc += len;
                    }
                    return byte_acc + text.len();
                }
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for child in children {
                        let s = child.summary();
                        if rem < s.utf16 {
                            next = Some(child);
                            break;
                        }
                        byte_acc += s.bytes;
                        rem -= s.utf16;
                        if rem == 0 {
                            return byte_acc;
                        }
                    }
                    match next {
                        Some(c) => cur = c,
                        None => return byte_acc,
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn assert_invariants(&self, is_root: bool) {
        match self {
            Node::Leaf { text, summary } => {
                assert_eq!(*summary, TextSummary::from_str(text));
                if !is_root {
                    assert!(!text.is_empty(), "non-root leaf must not be empty");
                }
                assert!(
                    text.len() <= MAX_LEAF_BYTES + 4,
                    "leaf exceeded max bytes: {}",
                    text.len()
                );
            }
            Node::Internal {
                children,
                summary,
                height,
            } => {
                assert!(
                    children.len() >= 2 && children.len() <= MAX_CHILDREN,
                    "internal node has invalid child count: {}",
                    children.len()
                );
                let mut acc = TextSummary::default();
                for c in children {
                    assert_eq!(c.height() + 1, *height, "unbalanced child height");
                    c.assert_invariants(false);
                    acc += c.summary();
                }
                assert_eq!(*summary, acc, "internal node summary mismatch");
            }
        }
    }
}

/// Balanced chunked B-tree text buffer supporting O(log N) edits and coordinate queries.
#[derive(Debug, Clone)]
pub struct RopeBuffer {
    root: Node,
}

impl Default for RopeBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl RopeBuffer {
    pub fn new() -> Self {
        Self {
            root: Node::empty(),
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        Self {
            root: Node::from_str(text),
        }
    }

    pub fn summary(&self) -> TextSummary {
        self.root.summary()
    }

    pub fn len_bytes(&self) -> usize {
        self.root.summary().bytes
    }

    pub fn len_chars(&self) -> usize {
        self.root.summary().chars
    }

    pub fn len_utf16(&self) -> usize {
        self.root.summary().utf16
    }

    pub fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }

    /// Number of lines in the buffer (always >= 1; an empty buffer has 1 empty line).
    pub fn line_count(&self) -> usize {
        self.root.summary().newlines + 1
    }

    /// Tree height for diagnostics/benchmarks.
    pub fn tree_height(&self) -> usize {
        self.root.height()
    }

    pub fn is_char_boundary(&self, byte_offset: usize) -> bool {
        self.root.is_char_boundary(byte_offset)
    }

    pub fn snap_to_char_boundary(&self, byte_offset: usize) -> usize {
        self.root.snap_to_char_boundary(byte_offset)
    }

    /// Byte offset of the start of 0-based `line` (clamped to `len_bytes()`).
    pub fn line_to_byte(&self, line: usize) -> usize {
        self.root.line_to_byte(line)
    }

    /// 0-based line index containing `byte_offset`.
    pub fn byte_to_line(&self, byte_offset: usize) -> usize {
        self.root.byte_to_line(byte_offset)
    }

    /// Converts a byte offset to `(line, char_column)`, both 0-based.
    pub fn byte_to_line_col(&self, byte_offset: usize) -> (usize, usize) {
        let clamped = self.snap_to_char_boundary(byte_offset);
        let line = self.byte_to_line(clamped);
        let line_start = self.line_to_byte(line);
        let col = self.byte_to_char(clamped) - self.byte_to_char(line_start);
        (line, col)
    }

    /// Converts 0-based `(line, char_column)` to a byte offset, clamped to line content bounds.
    pub fn line_col_to_byte(&self, line: usize, col_chars: usize) -> usize {
        let clamped_line = line.min(self.line_count().saturating_sub(1));
        let range = self.line_byte_range(clamped_line);
        let start_char = self.byte_to_char(range.start);
        let end_char = self.byte_to_char(range.end);
        let target_char = (start_char + col_chars).min(end_char);
        self.char_to_byte(target_char)
    }

    pub fn byte_to_char(&self, byte_offset: usize) -> usize {
        self.root.byte_to_char(byte_offset)
    }

    pub fn char_to_byte(&self, char_offset: usize) -> usize {
        self.root.char_to_byte(char_offset)
    }

    pub fn byte_to_utf16(&self, byte_offset: usize) -> usize {
        self.root.byte_to_utf16(byte_offset)
    }

    pub fn utf16_to_byte(&self, utf16_offset: usize) -> usize {
        self.root.utf16_to_byte(utf16_offset)
    }

    /// Converts a byte offset to an LSP 0-based UTF-16 `(line, character)` position.
    pub fn byte_to_utf16_pos(&self, byte_offset: usize) -> Utf16Position {
        let clamped = self.snap_to_char_boundary(byte_offset);
        let line = self.byte_to_line(clamped);
        let line_start = self.line_to_byte(line);
        let character = self.byte_to_utf16(clamped) - self.byte_to_utf16(line_start);
        Utf16Position { line, character }
    }

    /// Converts an LSP 0-based UTF-16 position to a valid UTF-8 byte offset.
    pub fn utf16_pos_to_byte(&self, pos: Utf16Position) -> usize {
        let clamped_line = pos.line.min(self.line_count().saturating_sub(1));
        let range = self.line_byte_range(clamped_line);
        let start_u16 = self.byte_to_utf16(range.start);
        let end_u16 = self.byte_to_utf16(range.end);
        let target_u16 = (start_u16 + pos.character).min(end_u16);
        self.utf16_to_byte(target_u16)
    }

    /// Byte range of 0-based `line` excluding trailing `\n` / `\r\n`.
    pub fn line_byte_range(&self, line: usize) -> Range<usize> {
        if line >= self.line_count() {
            let end = self.len_bytes();
            return end..end;
        }
        let start = self.line_to_byte(line);
        let mut end = if line + 1 < self.line_count() {
            self.line_to_byte(line + 1)
        } else {
            self.len_bytes()
        };
        if end > start && self.slice(end - 1..end) == "\n" {
            end -= 1;
            if end > start && self.slice(end - 1..end) == "\r" {
                end -= 1;
            }
        }
        start..end
    }

    /// Byte range of 0-based `line` including its line ending (if any).
    pub fn line_raw_byte_range(&self, line: usize) -> Range<usize> {
        if line >= self.line_count() {
            let end = self.len_bytes();
            return end..end;
        }
        let start = self.line_to_byte(line);
        let end = if line + 1 < self.line_count() {
            self.line_to_byte(line + 1)
        } else {
            self.len_bytes()
        };
        start..end
    }

    /// Returns the text of 0-based `line` without its trailing `\n` or `\r\n`.
    pub fn line(&self, line: usize) -> String {
        let range = self.line_byte_range(line);
        self.slice(range)
    }

    /// Returns the text of 0-based `line` including any trailing newline.
    pub fn line_with_ending(&self, line: usize) -> String {
        let range = self.line_raw_byte_range(line);
        self.slice(range)
    }

    /// Number of Unicode characters in 0-based `line` (excluding line ending).
    pub fn line_len_chars(&self, line: usize) -> usize {
        let range = self.line_byte_range(line);
        self.byte_to_char(range.end) - self.byte_to_char(range.start)
    }

    /// Extracts a UTF-8 substring over byte `range` (clamped and snapped safely if needed).
    pub fn slice(&self, range: Range<usize>) -> String {
        let start = self.snap_to_char_boundary(range.start.min(self.len_bytes()));
        let end = self.snap_to_char_boundary(range.end.min(self.len_bytes()));
        if start >= end {
            return String::new();
        }
        let mut out = String::with_capacity(end - start);
        self.root.collect_slice(start, end, &mut out);
        out
    }

    /// Inserts `text` at `byte_offset` (must be on a UTF-8 character boundary, `<= len_bytes()`).
    pub fn insert(&mut self, byte_offset: usize, text: &str) {
        assert!(
            byte_offset <= self.len_bytes(),
            "insert offset {byte_offset} out of bounds (len {})",
            self.len_bytes()
        );
        assert!(
            self.is_char_boundary(byte_offset),
            "insert offset {byte_offset} is not a UTF-8 char boundary"
        );
        if text.is_empty() {
            return;
        }
        let root = std::mem::replace(&mut self.root, Node::empty());
        let (left, right) = root.split_at_byte(byte_offset);
        let mid = Node::from_str(text);
        self.root = Node::concat(Node::concat(left, mid), right);
    }

    /// Deletes bytes in `range` (endpoints must be valid UTF-8 character boundaries).
    pub fn delete(&mut self, range: Range<usize>) {
        assert!(
            range.start <= range.end && range.end <= self.len_bytes(),
            "delete range {:?} out of bounds (len {})",
            range,
            self.len_bytes()
        );
        assert!(
            self.is_char_boundary(range.start) && self.is_char_boundary(range.end),
            "delete range {:?} is not on UTF-8 char boundaries",
            range
        );
        if range.start == range.end {
            return;
        }
        let root = std::mem::replace(&mut self.root, Node::empty());
        let (left, rest) = root.split_at_byte(range.start);
        let (_, right) = rest.split_at_byte(range.end - range.start);
        self.root = Node::concat(left, right);
    }

    /// Atomically replaces `range` with `text`.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        self.delete(range.clone());
        self.insert(range.start, text);
    }

    /// Returns the character starting at `byte_offset`, if valid and in bounds.
    pub fn char_at_byte(&self, byte_offset: usize) -> Option<char> {
        if byte_offset >= self.len_bytes() || !self.is_char_boundary(byte_offset) {
            return None;
        }
        let end = (byte_offset + 4).min(self.len_bytes());
        let mut s = String::with_capacity(4);
        // Find next char boundary up to 4 bytes ahead.
        let mut probe = byte_offset + 1;
        while probe < end && !self.is_char_boundary(probe) {
            probe += 1;
        }
        self.root.collect_slice(byte_offset, probe, &mut s);
        s.chars().next()
    }

    /// Byte offset of the previous Unicode character boundary before `byte_offset`.
    ///
    /// A `\r\n` pair counts as one character, so the caret never lands between `\r` and
    /// `\n` and Backspace removes the whole line break.
    pub fn prev_char_boundary(&self, byte_offset: usize) -> usize {
        let pos = self.snap_to_char_boundary(byte_offset);
        if pos == 0 {
            return 0;
        }
        if pos >= 2
            && self.char_at_byte(pos - 1) == Some('\n')
            && self.char_at_byte(pos - 2) == Some('\r')
        {
            return pos - 2;
        }
        let mut p = pos - 1;
        while p > 0 && !self.is_char_boundary(p) {
            p -= 1;
        }
        p
    }

    /// Byte offset of the next Unicode character boundary after `byte_offset`.
    pub fn next_char_boundary(&self, byte_offset: usize) -> usize {
        let len = self.len_bytes();
        let pos = self.snap_to_char_boundary(byte_offset);
        if pos >= len {
            return len;
        }
        if self.char_at_byte(pos) == Some('\r') && self.char_at_byte(pos + 1) == Some('\n') {
            return pos + 2;
        }
        let mut p = pos + 1;
        while p < len && !self.is_char_boundary(p) {
            p += 1;
        }
        p
    }

    #[cfg(test)]
    pub(crate) fn assert_invariants(&self) {
        self.root.assert_invariants(true);
    }
}

impl fmt::Display for RopeBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.slice(0..self.len_bytes());
        f.write_str(&s)
    }
}

impl From<&str> for RopeBuffer {
    fn from(value: &str) -> Self {
        Self::from_str(value)
    }
}

impl From<String> for RopeBuffer {
    fn from(value: String) -> Self {
        Self::from_str(&value)
    }
}

impl PartialEq for RopeBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.summary() == other.summary() && self.to_string() == other.to_string()
    }
}

impl Eq for RopeBuffer {}

impl Serialize for RopeBuffer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for RopeBuffer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_str(&s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct XorShift64(u64);

    impl XorShift64 {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn range(&mut self, max_exclusive: usize) -> usize {
            if max_exclusive == 0 {
                0
            } else {
                (self.next() as usize) % max_exclusive
            }
        }
    }

    fn ref_line_to_byte(s: &str, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        let mut seen = 0usize;
        for (idx, b) in s.as_bytes().iter().enumerate() {
            if *b == b'\n' {
                seen += 1;
                if seen == line {
                    return idx + 1;
                }
            }
        }
        s.len()
    }

    fn ref_byte_to_line_col(s: &str, byte: usize) -> (usize, usize) {
        let clamped = byte.min(s.len());
        let line = s.as_bytes()[..clamped]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        let line_start = ref_line_to_byte(s, line);
        let col = s[line_start..clamped].chars().count();
        (line, col)
    }

    fn ref_byte_to_utf16_pos(s: &str, byte: usize) -> Utf16Position {
        let clamped = byte.min(s.len());
        let line = s.as_bytes()[..clamped]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        let line_start = ref_line_to_byte(s, line);
        let character: usize = s[line_start..clamped].chars().map(char::len_utf16).sum();
        Utf16Position { line, character }
    }

    #[test]
    fn basic_utf8_and_utf16_coordinates() {
        let text = "fn main() {\n    // Привет 🦀!\n    let x = \"🚀\";\n}";
        let rope = RopeBuffer::from_str(text);
        rope.assert_invariants();

        assert_eq!(rope.to_string(), text);
        assert_eq!(rope.len_bytes(), text.len());
        assert_eq!(rope.len_chars(), text.chars().count());
        assert_eq!(rope.line_count(), 4);
        assert_eq!(rope.line(0), "fn main() {");
        assert_eq!(rope.line(1), "    // Привет 🦀!");
        assert_eq!(rope.line(2), "    let x = \"🚀\";");
        assert_eq!(rope.line(3), "}");

        // Check UTF-16 position right after crab emoji (surrogate pair = 2 UTF-16 code units).
        let bang_byte = text.find('!').unwrap();
        let u16_pos = rope.byte_to_utf16_pos(bang_byte);
        assert_eq!(u16_pos, ref_byte_to_utf16_pos(text, bang_byte));
        assert_eq!(rope.utf16_pos_to_byte(u16_pos), bang_byte);

        // Mid-surrogate-pair should snap cleanly to the start of the emoji without panicking.
        let crab_byte = text.find('🦀').unwrap();
        let crab_pos = rope.byte_to_utf16_pos(crab_byte);
        let mid_surrogate = Utf16Position::new(crab_pos.line, crab_pos.character + 1);
        assert_eq!(rope.utf16_pos_to_byte(mid_surrogate), crab_byte);
    }

    #[test]
    fn randomized_equivalence_against_string_300_ops() {
        let fragments = [
            "hello ",
            "world\n",
            "Привет, мир!\n",
            "🦀🚀🎉",
            "func Test(t *testing.T) {\n\treturn\n}\n",
            "λ → ∞\n",
            "👨‍👩‍👧‍👦",
            "a",
            "\n",
            "\r\n",
            "0123456789abcdef0123456789abcdef0123456789abcdef",
            "Кириллица и emoji 🔥 в одной строке\n",
        ];

        let mut rng = XorShift64(0xDEADBEEF_CAFEBABE);
        let mut rope = RopeBuffer::new();
        let mut reference = String::new();

        for step in 0..320 {
            let op = rng.range(10);
            if op < 6 || reference.is_empty() {
                // Random insert at valid char boundary.
                let boundaries: Vec<usize> = reference
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(reference.len()))
                    .collect();
                let pos = boundaries[rng.range(boundaries.len())];
                let frag = fragments[rng.range(fragments.len())];
                rope.insert(pos, frag);
                reference.insert_str(pos, frag);
            } else {
                // Random delete between two valid char boundaries.
                let boundaries: Vec<usize> = reference
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(reference.len()))
                    .collect();
                let a = boundaries[rng.range(boundaries.len())];
                let b = boundaries[rng.range(boundaries.len())];
                let (start, end) = if a <= b { (a, b) } else { (b, a) };
                rope.delete(start..end);
                reference.replace_range(start..end, "");
            }

            rope.assert_invariants();
            assert_eq!(rope.to_string(), reference, "mismatch at step {step}");
            assert_eq!(
                rope.len_bytes(),
                reference.len(),
                "bytes mismatch at step {step}"
            );
            assert_eq!(
                rope.len_chars(),
                reference.chars().count(),
                "chars mismatch at step {step}"
            );
            let expected_lines = reference.bytes().filter(|&b| b == b'\n').count() + 1;
            assert_eq!(
                rope.line_count(),
                expected_lines,
                "line count at step {step}"
            );

            // Spot-check coordinate conversions every 10 steps.
            if step % 10 == 0 {
                for line in 0..expected_lines.min(25) {
                    assert_eq!(rope.line_to_byte(line), ref_line_to_byte(&reference, line));
                }
                let boundaries: Vec<usize> = reference
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(reference.len()))
                    .collect();
                for _ in 0..8 {
                    let b = boundaries[rng.range(boundaries.len())];
                    assert_eq!(
                        rope.byte_to_line_col(b),
                        ref_byte_to_line_col(&reference, b)
                    );
                    let u16 = rope.byte_to_utf16_pos(b);
                    assert_eq!(u16, ref_byte_to_utf16_pos(&reference, b));
                    // Round-trip UTF-16 -> byte when not positioned on a line-ending byte.
                    let at_crlf = reference.as_bytes().get(b) == Some(&b'\r')
                        && reference.as_bytes().get(b + 1) == Some(&b'\n');
                    let at_lf = reference.as_bytes().get(b) == Some(&b'\n');
                    if !at_crlf && !at_lf {
                        assert_eq!(rope.utf16_pos_to_byte(u16), b);
                    }
                }
                // Check random slice.
                let a = boundaries[rng.range(boundaries.len())];
                let b = boundaries[rng.range(boundaries.len())];
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                assert_eq!(rope.slice(s..e), &reference[s..e]);
            }
        }
    }

    #[test]
    fn scales_to_ten_thousand_lines_balanced() {
        let mut big = String::with_capacity(400_000);
        for i in 0..10_000 {
            big.push_str(&format!(
                "line {i}: func Handle(ctx context.Context) error {{ return nil }}\n"
            ));
        }
        let mut rope = RopeBuffer::from_str(&big);
        rope.assert_invariants();
        assert_eq!(rope.line_count(), 10_001);
        assert!(
            rope.tree_height() <= 6,
            "tree too tall: {}",
            rope.tree_height()
        );

        let mid_byte = rope.line_to_byte(5_000);
        rope.insert(mid_byte, "// inserted comment\n");
        rope.assert_invariants();
        assert_eq!(rope.line(5_000), "// inserted comment");
        assert!(rope.line(5_001).starts_with("line 5000:"));
    }

    #[test]
    fn from_str_handles_multibyte_cyrillic_straddling_leaf_boundaries() {
        for pad in 0..8 {
            let mut s = " ".repeat(pad);
            for i in 0..400 {
                s.push_str(&format!("// Комментарий на русском языке строка {i} 🚀\n"));
                s.push_str("func Привет(с string) string { return с }\n");
            }
            let rope = RopeBuffer::from_str(&s);
            assert_eq!(rope.to_string(), s);
            assert_eq!(rope.len_bytes(), s.len());
            rope.assert_invariants();
        }
    }
}
