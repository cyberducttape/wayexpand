use std::collections::HashMap;

/// Sentinel for a node that ends no trigger.
const NO_VALUE: u32 = u32::MAX;

/// Failure to represent the supplied trigger collection in matcher indices.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum MatcherBuildError {
    #[error("matcher has more than {maximum} triggers")]
    TooManyTriggers { maximum: usize },
    #[error("matcher tries have more than {maximum} nodes or edges")]
    TooManyNodes { maximum: usize },
}

/// A node or edge position, checked to fit the arena's `u32` indices.
fn arena_index(index: usize) -> Result<u32, MatcherBuildError> {
    u32::try_from(index).map_err(|_| MatcherBuildError::TooManyNodes {
        maximum: u32::MAX as usize,
    })
}

fn trigger_index(index: usize) -> Result<u32, MatcherBuildError> {
    u32::try_from(index)
        .ok()
        .filter(|&index| index != NO_VALUE)
        .ok_or(MatcherBuildError::TooManyTriggers {
            maximum: NO_VALUE as usize,
        })
}

/// Suffix and prefix tries over the configured triggers.
///
/// Each trie is an arena: nodes refer to a contiguous, character-sorted run
/// of edges, so a step is a binary search over one small slice instead of a
/// per-node `HashMap`. The structure is built once and never mutated.
#[derive(Debug, Clone)]
pub struct Matcher {
    root: Trie,
    /// Prefix trie; a node's value is the trigger that ends there.
    forward: Trie,
    /// Longest trigger in scalar values: the most `find_suffix` can consume.
    max_trigger_chars: usize,
    trigger_count: usize,
}

/// Which triggers may match in the current context (for example the focused
/// window's application), precomputed for one [`Matcher`] so per-keystroke
/// queries stay a trie walk. Continuation queries ignore triggers that are
/// not eligible, and [`Matcher::find_suffix_where`] falls back to a shorter
/// eligible trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleTriggers {
    triggers: Vec<bool>,
    /// Whether any eligible trigger ends at or below each prefix-trie node.
    forward_nodes: Vec<bool>,
}

impl EligibleTriggers {
    /// Whether trigger `index` may match.
    pub fn allows(&self, index: usize) -> bool {
        self.triggers.get(index).copied().unwrap_or(false)
    }
}

impl Default for Matcher {
    fn default() -> Self {
        let empty = Trie {
            nodes: vec![Node {
                first_edge: 0,
                edge_count: 0,
                value: NO_VALUE,
            }],
            edges: Vec::new(),
        };
        Self {
            root: empty.clone(),
            forward: empty,
            max_trigger_chars: 0,
            trigger_count: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Trie {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

#[derive(Debug, Clone, Copy)]
struct Node {
    first_edge: u32,
    edge_count: u32,
    value: u32,
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    character: char,
    target: u32,
}

/// Mutable trie used only while inserting; frozen into a [`Trie`].
struct TrieBuilder {
    /// Unsorted build-time edges. The frozen trie remains a compact arena;
    /// hashing avoids repeated shifts at high-fanout nodes.
    children: HashMap<(usize, char), usize>,
    values: Vec<u32>,
}

impl TrieBuilder {
    fn new() -> Self {
        Self {
            children: HashMap::new(),
            values: vec![NO_VALUE],
        }
    }

    fn insert(&mut self, characters: impl Iterator<Item = char>, value: u32) {
        let mut node = 0usize;
        for character in characters {
            if let Some(&target) = self.children.get(&(node, character)) {
                node = target;
            } else {
                let target = self.values.len();
                self.values.push(NO_VALUE);
                self.children.insert((node, character), target);
                node = target;
            }
        }
        if value != NO_VALUE {
            self.values[node] = value;
        }
    }

    fn freeze(self) -> Result<Trie, MatcherBuildError> {
        let mut sorted_edges: Vec<_> = self
            .children
            .into_iter()
            .map(|((source, character), target)| (source, character, target))
            .collect();
        sorted_edges.sort_unstable_by_key(|&(source, character, _)| (source, character));
        let mut nodes = Vec::with_capacity(self.values.len());
        let mut edges = Vec::with_capacity(sorted_edges.len());
        let mut edge_index = 0;
        for (source, value) in self.values.into_iter().enumerate() {
            let start = edge_index;
            while sorted_edges
                .get(edge_index)
                .is_some_and(|(edge_source, _, _)| *edge_source == source)
            {
                let (_, character, target) = sorted_edges[edge_index];
                edges.push(Edge {
                    character,
                    target: arena_index(target)?,
                });
                edge_index += 1;
            }
            nodes.push(Node {
                first_edge: arena_index(start)?,
                edge_count: arena_index(edge_index - start)?,
                value,
            });
        }
        Ok(Trie { nodes, edges })
    }
}

impl Trie {
    fn edges(&self, node: u32) -> &[Edge] {
        let node = self.nodes[node as usize];
        let start = node.first_edge as usize;
        &self.edges[start..start + node.edge_count as usize]
    }

    fn child(&self, node: u32, character: char) -> Option<u32> {
        let edges = self.edges(node);
        edges
            .binary_search_by_key(&character, |edge| edge.character)
            .ok()
            .map(|position| edges[position].target)
    }
}

impl Matcher {
    /// Construct a matcher from trigger strings.
    ///
    /// Prefer [`Matcher::try_new`] when triggers are not already bounded by
    /// configuration validation. This compatibility constructor is retained
    /// for existing callers and panics if the trigger index space is exceeded.
    #[deprecated(note = "use Matcher::try_new to handle unrepresentable trigger collections")]
    pub fn new<I>(triggers: I) -> Self
    where
        I: IntoIterator<Item = String>,
    {
        Self::try_new(triggers).expect("trigger collection exceeds matcher index capacity")
    }

    pub fn try_new<I, S>(triggers: I) -> Result<Self, MatcherBuildError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut root = TrieBuilder::new();
        let mut forward = TrieBuilder::new();
        let mut max_trigger_chars = 0;
        let mut trigger_count = 0;
        for (index, trigger) in triggers.into_iter().enumerate() {
            let trigger = trigger.as_ref();
            max_trigger_chars = max_trigger_chars.max(trigger.chars().count());
            let index = trigger_index(index)?;
            root.insert(trigger.chars().rev(), index);
            forward.insert(trigger.chars(), index);
            trigger_count += 1;
        }
        Ok(Self {
            root: root.freeze()?,
            forward: forward.freeze()?,
            max_trigger_chars,
            trigger_count,
        })
    }

    /// Length of the longest trigger, in scalar values. `find_suffix` never
    /// reads more characters than this, so callers may bound their input.
    pub fn max_trigger_chars(&self) -> usize {
        self.max_trigger_chars
    }

    /// Walks the forward trie along `trigger`, returning the node it ends on.
    ///
    /// Takes the characters as an iterator so the hot path can walk a slice of
    /// the rolling `VecDeque<char>` buffer directly instead of collecting the
    /// matched suffix into a `String` on every keystroke.
    fn forward_node<I>(&self, trigger: I) -> Option<u32>
    where
        I: IntoIterator<Item = char>,
    {
        let mut node = 0;
        for character in trigger {
            node = self.forward.child(node, character)?;
        }
        Some(node)
    }

    /// Whether `text` is the start of (or all of) some configured trigger.
    pub fn is_trigger_prefix<I>(&self, text: I) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.is_trigger_prefix_where(text, None)
    }

    /// [`Matcher::is_trigger_prefix`], counting only eligible triggers when
    /// `eligible` is given.
    pub fn is_trigger_prefix_where<I>(&self, text: I, eligible: Option<&EligibleTriggers>) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.forward_node(text)
            .is_some_and(|node| Self::node_eligible(eligible, node))
    }

    /// Whether some configured trigger extends `trigger` with `next`.
    pub fn can_continue<I>(&self, trigger: I, next: char) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.can_continue_where(trigger, next, None)
    }

    /// [`Matcher::can_continue`], counting only eligible triggers when
    /// `eligible` is given.
    pub fn can_continue_where<I>(
        &self,
        trigger: I,
        next: char,
        eligible: Option<&EligibleTriggers>,
    ) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.forward_node(trigger)
            .and_then(|node| self.forward.child(node, next))
            .is_some_and(|child| Self::node_eligible(eligible, child))
    }

    /// Whether some configured trigger extends `trigger` by any character.
    pub fn has_continuation<I>(&self, trigger: I) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.has_continuation_where(trigger, None)
    }

    /// [`Matcher::has_continuation`], counting only eligible triggers when
    /// `eligible` is given.
    pub fn has_continuation_where<I>(&self, trigger: I, eligible: Option<&EligibleTriggers>) -> bool
    where
        I: IntoIterator<Item = char>,
    {
        self.forward_node(trigger).is_some_and(|node| {
            self.forward
                .edges(node)
                .iter()
                .any(|edge| Self::node_eligible(eligible, edge.target))
        })
    }

    fn node_eligible(eligible: Option<&EligibleTriggers>, node: u32) -> bool {
        eligible.is_none_or(|eligible| {
            eligible
                .forward_nodes
                .get(node as usize)
                .copied()
                .unwrap_or(false)
        })
    }

    /// Precompute which triggers may match: `allowed(index)` for each
    /// trigger index, in configuration order. One pass over the prefix trie,
    /// whose children always follow their parent in the arena.
    pub fn eligible_triggers(&self, allowed: impl Fn(usize) -> bool) -> EligibleTriggers {
        let triggers: Vec<bool> = (0..self.trigger_count).map(allowed).collect();
        let mut forward_nodes = vec![false; self.forward.nodes.len()];
        for node in (0..self.forward.nodes.len()).rev() {
            let value = self.forward.nodes[node].value;
            let ends_eligible = value != NO_VALUE && triggers[value as usize];
            forward_nodes[node] = ends_eligible
                || self
                    .forward
                    .edges(node as u32)
                    .iter()
                    .any(|edge| forward_nodes[edge.target as usize]);
        }
        EligibleTriggers {
            triggers,
            forward_nodes,
        }
    }

    /// Returns the expansion index when the buffer ends in a trigger.
    ///
    /// Takes the buffer's characters in reverse (last-typed character
    /// first) so callers can walk a `VecDeque<char>` directly instead of
    /// materializing the whole buffer into a `String` on every call.
    pub fn find_suffix<I>(&self, chars_rev: I) -> Option<(usize, usize)>
    where
        I: IntoIterator<Item = char>,
    {
        self.find_suffix_where(chars_rev, None)
    }

    /// [`Matcher::find_suffix`] over eligible triggers only, so an ineligible
    /// longer trigger never hides a shorter eligible one.
    pub fn find_suffix_where<I>(
        &self,
        chars_rev: I,
        eligible: Option<&EligibleTriggers>,
    ) -> Option<(usize, usize)>
    where
        I: IntoIterator<Item = char>,
    {
        self.find_suffix_accepting(chars_rev, eligible, |_, _| true)
    }

    /// [`Matcher::find_suffix_where`], keeping only matches `accept` allows,
    /// given the trigger index and the suffix length (for example, only
    /// suffixes that start on a grapheme boundary). The longest accepted
    /// suffix wins.
    pub fn find_suffix_accepting<I>(
        &self,
        chars_rev: I,
        eligible: Option<&EligibleTriggers>,
        mut accept: impl FnMut(usize, usize) -> bool,
    ) -> Option<(usize, usize)>
    where
        I: IntoIterator<Item = char>,
    {
        let mut node = 0;
        let mut length = 0;
        let mut best = None;
        for character in chars_rev {
            let Some(next) = self.root.child(node, character) else {
                break;
            };
            node = next;
            length += 1;
            let value = self.root.nodes[node as usize].value;
            if value != NO_VALUE
                && eligible.is_none_or(|eligible| eligible.allows(value as usize))
                && accept(value as usize, length)
            {
                // Keep walking so `:address` wins over `:a` when both are
                // configured. The old first-match behavior made useful
                // trigger families impossible to express.
                best = Some((value as usize, length));
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::{arena_index, trigger_index, Matcher, MatcherBuildError, NO_VALUE};

    #[test]
    fn trigger_index_rejects_the_reserved_sentinel_without_panicking() {
        assert_eq!(trigger_index(0).unwrap(), 0);
        assert_eq!(trigger_index(NO_VALUE as usize - 1).unwrap(), NO_VALUE - 1);
        assert_eq!(
            trigger_index(NO_VALUE as usize),
            Err(MatcherBuildError::TooManyTriggers {
                maximum: NO_VALUE as usize
            })
        );
    }

    #[test]
    fn arena_indices_beyond_u32_are_errors_not_truncation() {
        assert_eq!(arena_index(u32::MAX as usize).unwrap(), u32::MAX);
        if let Some(beyond) = (u32::MAX as usize).checked_add(1) {
            assert!(matches!(
                arena_index(beyond),
                Err(MatcherBuildError::TooManyNodes { .. })
            ));
        }
    }

    #[test]
    fn finds_only_a_suffix() {
        let matcher = Matcher::try_new(["ab", "xyz"]).unwrap();
        assert_eq!(matcher.find_suffix("prefixab".chars().rev()), Some((0, 2)));
        assert_eq!(matcher.find_suffix("prefixx".chars().rev()), None);
    }

    #[test]
    fn matches_unicode_by_scalar_value() {
        let matcher = Matcher::try_new(["🙂x"]).unwrap();
        assert_eq!(matcher.find_suffix("a🙂x".chars().rev()), Some((0, 2)));
    }

    #[test]
    fn eligibility_limits_continuation_and_longest_match() {
        let matcher = Matcher::try_new([":a", ":address", "ss"]).unwrap();
        // Only ":address" (index 1) is ineligible.
        let eligible = matcher.eligible_triggers(|index| index != 1);
        assert!(!matcher.has_continuation_where(":a".chars(), Some(&eligible)));
        assert!(!matcher.can_continue_where(":a".chars(), 'd', Some(&eligible)));
        assert!(matcher.has_continuation_where(":a".chars(), None));
        // The ineligible longest suffix gives way to the shorter "ss".
        assert_eq!(
            matcher.find_suffix_where(":address".chars().rev(), Some(&eligible)),
            Some((2, 2))
        );
        assert_eq!(matcher.find_suffix(":address".chars().rev()), Some((1, 8)));
        let all = matcher.eligible_triggers(|_| true);
        assert!(matcher.can_continue_where(":a".chars(), 'd', Some(&all)));
    }

    #[test]
    fn continuation_queries_walk_the_forward_trie() {
        let matcher = Matcher::try_new([":a", ":address"]).unwrap();

        assert!(matcher.has_continuation(":a".chars()));
        assert!(matcher.can_continue(":a".chars(), 'd'));
        assert!(!matcher.can_continue(":a".chars(), 'x'));
        // A complete trigger that nothing extends.
        assert!(!matcher.has_continuation(":address".chars()));
        assert!(matcher.is_trigger_prefix(":".chars()));
        assert!(matcher.is_trigger_prefix(":address".chars()));
        assert!(!matcher.is_trigger_prefix(":ax".chars()));
        // A prefix that leaves the trie entirely answers no rather than
        // reporting the root's children.
        assert!(!matcher.has_continuation("nope".chars()));
        assert!(!matcher.can_continue("nope".chars(), 'x'));
    }

    #[test]
    fn continuation_queries_accept_a_buffer_slice_without_allocating() {
        let matcher = Matcher::try_new([":ab"]).unwrap();
        let buffer: std::collections::VecDeque<char> = "xx:a".chars().collect();

        let start = buffer.len() - 2;
        assert!(matcher.can_continue(buffer.iter().skip(start).copied(), 'b'));
        assert!(matcher.has_continuation(buffer.iter().skip(start).copied()));
    }

    #[test]
    fn prefers_the_longest_matching_suffix() {
        let matcher = Matcher::try_new([":a", ":address"]).unwrap();
        assert_eq!(
            matcher.find_suffix("email :address".chars().rev()),
            Some((1, 8))
        );
        assert_eq!(matcher.find_suffix("email :a".chars().rev()), Some((0, 2)));
    }

    #[test]
    fn construction_accepts_borrowed_and_owned_trigger_items() {
        let strings = [String::from(":alpha"), String::from(":beta")];
        let borrowed_strings = Matcher::try_new(strings.iter()).unwrap();
        assert_eq!(
            borrowed_strings.find_suffix("text :alpha".chars().rev()),
            Some((0, 6))
        );

        let borrowed_slices = Matcher::try_new([":gamma", ":delta"]).unwrap();
        assert_eq!(
            borrowed_slices.find_suffix(":delta".chars().rev()),
            Some((1, 6))
        );

        let owned = vec![String::from(":epsilon")];
        let owned_items = Matcher::try_new(owned).unwrap();
        assert_eq!(
            owned_items.find_suffix(":epsilon".chars().rev()),
            Some((0, 8))
        );
    }

    #[test]
    fn empty_matcher_matches_nothing() {
        let matcher = Matcher::default();
        assert_eq!(matcher.find_suffix("abc".chars().rev()), None);
        assert!(!matcher.has_continuation("".chars()));
        assert!(!matcher.can_continue("".chars(), 'a'));
    }

    #[test]
    fn agrees_with_a_naive_scan_over_unicode_triggers() {
        let triggers: Vec<String> = [
            ":a",
            ":ab",
            ":abc",
            "b",
            "日本",
            "語日本",
            "é",
            "e\u{301}",
            "🙂",
            "x🙂y",
            ":Ab",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let matcher = Matcher::try_new(triggers.clone()).unwrap();
        let alphabet: Vec<char> = ":abAxy日本語e\u{301}é🙂".chars().collect();
        // Every buffer up to length 4 over the alphabet.
        let mut buffers = vec![String::new()];
        for _ in 0..4 {
            let next: Vec<String> = buffers
                .iter()
                .flat_map(|buffer| {
                    alphabet
                        .iter()
                        .map(move |character| format!("{buffer}{character}"))
                })
                .collect();
            buffers.extend(next.iter().cloned());
            buffers.dedup();
            if buffers.len() > 30_000 {
                break;
            }
        }
        for buffer in &buffers {
            let expected = triggers
                .iter()
                .enumerate()
                .filter(|(_, trigger)| buffer.ends_with(trigger.as_str()))
                .map(|(index, trigger)| (index, trigger.chars().count()))
                .max_by_key(|&(_, length)| length);
            assert_eq!(
                matcher.find_suffix(buffer.chars().rev()),
                expected,
                "{buffer:?}"
            );
            let has_continuation = triggers.iter().any(|trigger| {
                trigger.len() > buffer.len() && trigger.starts_with(buffer.as_str())
            });
            assert_eq!(
                matcher.has_continuation(buffer.chars()),
                has_continuation,
                "{buffer:?}"
            );
            for &next in &alphabet {
                let extended = format!("{buffer}{next}");
                let can_continue = triggers
                    .iter()
                    .any(|trigger| trigger.starts_with(extended.as_str()));
                assert_eq!(matcher.can_continue(buffer.chars(), next), can_continue);
            }
        }
    }
}
