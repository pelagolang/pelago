//! Automata built while the program is compiled, for `@regex` patterns without lookahead or a budgeted
//! search (see `regexgen`, which writes the tables into the module).
//!
//! * A **forward** automaton finds where the leftmost-first match ends: one table lookup per byte.
//! * A **backward** one, run from that end, finds where the match starts.
//! * A **capture** automaton then reads the groups, for a pattern that is "one-pass": at every point at most
//!   one way forward takes the next byte. Other patterns read their groups with the Pike simulation,
//!   started where the match starts.
//!
//! All three are linear in the text and their size is fixed when the program is compiled. A pattern whose
//! automata would be too large, or that can match the empty string, keeps the Pike simulation.

use std::collections::HashMap;

const CHAR: i64 = 0;
const ANY: i64 = 1;
const CLASS: i64 = 2;
const SPLIT: i64 = 3;
const JMP: i64 = 4;
const SAVE: i64 = 5;
const ASSERT: i64 = 6;
const MATCH: i64 = 7;

/// The most instructions a program may have, states an automaton, and entries its table. They bound the
/// compile time and the size of the generated source.
const MAX_PROGRAM: usize = 2000;
const MAX_STATES: usize = 1000;
/// A row offset and the match bit must fit in 14 bits.
const MAX_ENTRIES: usize = 8000;
/// Capture slots beyond the whole match that fit in one 14-bit mask.
const MAX_SAVES: usize = 14;

/// The instructions of one program, forward or reversed.
pub struct Code<'a> {
    pub op: &'a [i64],
    pub x: &'a [i64],
    pub y: &'a [i64],
    pub ranges: &'a [i64],
    pub classes: &'a [i64],
}

impl Code<'_> {
    fn consumes(&self, pc: usize) -> bool {
        matches!(self.op[pc], CHAR | ANY | CLASS)
    }

    fn accepts(&self, pc: usize, b: u8) -> bool {
        let x = self.x[pc];
        match self.op[pc] {
            CHAR => x == b as i64,
            ANY => x == 1 || b != b'\n',
            CLASS => {
                let at = x as usize * 3;
                let (start, count) = (self.classes[at] as usize, self.classes[at + 1] as usize);
                let inside = (0..count).any(|i| {
                    (self.ranges[start + 2 * i]..=self.ranges[start + 2 * i + 1])
                        .contains(&(b as i64))
                });
                inside != (self.classes[at + 2] == 1)
            }
            _ => false,
        }
    }
}

/// What stands on one side of a position, as far as an assertion can tell.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Side {
    /// The start or the end of the text.
    Edge,
    Newline,
    Word,
    Other,
}

fn side(b: Option<u8>) -> Side {
    match b {
        None => Side::Edge,
        Some(b'\n') => Side::Newline,
        Some(b) if b.is_ascii_alphanumeric() || b == b'_' => Side::Word,
        Some(_) => Side::Other,
    }
}

const SIDES: [Side; 4] = [Side::Edge, Side::Newline, Side::Word, Side::Other];

fn holds(kind: i64, left: Side, right: Side) -> bool {
    match kind {
        0 => left == Side::Edge,
        1 => right == Side::Edge,
        4 => matches!(left, Side::Edge | Side::Newline),
        5 => matches!(right, Side::Edge | Side::Newline),
        _ => ((left == Side::Word) != (right == Side::Word)) == (kind == 2),
    }
}

/// The bytes the program cannot tell apart share a class; the end of the text is one more class.
struct Classes {
    of: [u8; 256],
    /// One byte of every class.
    sample: Vec<u8>,
}

fn byte_classes(codes: &[&Code], asserts: bool) -> Option<Classes> {
    let mut seen: HashMap<Vec<bool>, u8> = HashMap::new();
    let mut of = [0u8; 256];
    let mut sample = Vec::new();
    for b in 0..=255u8 {
        let mut key = Vec::new();
        for c in codes {
            for pc in 0..c.op.len() {
                if c.consumes(pc) {
                    key.push(c.accepts(pc, b));
                }
            }
        }
        if asserts {
            let s = side(Some(b));
            key.push(s == Side::Newline);
            key.push(s == Side::Word);
        }
        let next = sample.len();
        let id = *seen.entry(key).or_insert_with(|| {
            sample.push(b);
            next as u8
        });
        of[b as usize] = id;
        // The end of the text needs a class number below 128 as well.
        if sample.len() > 126 {
            return None;
        }
    }
    Some(Classes { of, sample })
}

/// The instructions reachable from `seeds` without taking a byte, in priority order: those that take one,
/// and `MATCH`. `assert` says whether an assertion of that kind holds here.
fn closure(code: &Code, seeds: &[usize], assert: impl Fn(i64) -> bool) -> Vec<usize> {
    let mut seen = vec![false; code.op.len()];
    let mut out = Vec::new();
    for &seed in seeds {
        let mut stack = vec![seed];
        while let Some(pc) = stack.pop() {
            if std::mem::replace(&mut seen[pc], true) {
                continue;
            }
            match code.op[pc] {
                JMP => stack.push(code.x[pc] as usize),
                SPLIT => {
                    stack.push(code.y[pc] as usize);
                    stack.push(code.x[pc] as usize);
                }
                SAVE => stack.push(pc + 1),
                ASSERT => {
                    if assert(code.x[pc]) {
                        stack.push(pc + 1);
                    }
                }
                _ => out.push(pc),
            }
        }
    }
    out
}

/// A table of transitions. State 0 is dead. An entry is `next * 2 + matched`, where `matched` says that a
/// match ends (forward) or starts (backward) at the position, given the byte about to be read.
pub struct Dfa {
    pub table: Vec<u32>,
    /// The state to start in, by what stands behind the scan: the edge of the text, a newline, a word
    /// character, anything else.
    pub start: [u32; 4],
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct State {
    pcs: Vec<usize>,
    /// Forward only: a match was found, so no new start is tried.
    matched: bool,
    behind: Side,
}

/// The bytes of a window that are looked at, and the longest match a window filter is built for.
const GRAM: usize = 4;
const MAX_WINDOWED: usize = 64;
/// The most byte sequences followed, and table entries that may stop the window, before a filter is no help.
const MAX_GRAM_STEPS: usize = 40_000;
const MAX_GRAM_ENTRIES: usize = 1000;

/// A filter for patterns whose matches all have between `GRAM + 1` and `MAX_WINDOWED` bytes: a window as long as the
/// shortest match moves over the text, and the last `GRAM` bytes in it say how far it can move without passing
/// the start of a match. Each attempt at a match is bounded by the longest one, so the search stays linear.
pub struct Window {
    /// The length of the shortest match.
    pub length: usize,
    /// By the low three bits of each of the `GRAM` bytes, first byte highest: how far to move (0: try here).
    pub shift: Vec<u32>,
    /// The forward automaton that only finds a match starting where it is run.
    pub anchored: Dfa,
}

fn take_step(code: &Code, set: &[usize]) -> Vec<usize> {
    let seeds: Vec<usize> = set
        .iter()
        .filter(|&&pc| code.consumes(pc))
        .map(|&pc| pc + 1)
        .collect();
    closure(code, &seeds, |_| true)
}

/// The hashes of the byte sequences of length `left` that can be read from `set`.
fn grams(
    code: &Code,
    set: &[usize],
    left: usize,
    hash: usize,
    steps: &mut usize,
    out: &mut Vec<usize>,
) -> Option<()> {
    for &pc in set.iter().filter(|&&pc| code.consumes(pc)) {
        let mut low = [false; 8];
        for b in 0..=255u8 {
            if code.accepts(pc, b) {
                low[(b & 7) as usize] = true;
            }
        }
        let next = closure(code, &[pc + 1], |_| true);
        for (bits, _) in low.iter().enumerate().filter(|(_, &on)| on) {
            *steps += 1;
            if *steps > MAX_GRAM_STEPS {
                return None;
            }
            let hash = hash * 8 + bits;
            if left == 1 {
                out.push(hash);
            } else {
                grams(code, &next, left - 1, hash, steps, out)?;
            }
        }
    }
    Some(())
}

fn window(forward: &Code, classes: &Classes, asserts: bool) -> Option<Window> {
    // The sets of instructions after 0, 1, 2, ... bytes, until no match can go on.
    let mut sets = vec![closure(forward, &[0], |_| true)];
    while !sets[sets.len() - 1].is_empty() {
        if sets.len() > MAX_WINDOWED + 1 {
            return None;
        }
        sets.push(take_step(forward, &sets[sets.len() - 1]));
    }
    let length = sets
        .iter()
        .position(|s| s.iter().any(|&pc| forward.op[pc] == MATCH))?;
    if length <= GRAM {
        return None;
    }
    let most = length - GRAM + 1;
    let mut shift = vec![most as u32; 1 << (3 * GRAM)];
    let mut steps = 0;
    for (offset, set) in sets.iter().enumerate().take(most) {
        let mut found = Vec::new();
        grams(forward, set, GRAM, 0, &mut steps, &mut found)?;
        for hash in found {
            shift[hash] = shift[hash].min((most - 1 - offset) as u32);
        }
    }
    if shift.iter().filter(|&&s| s < most as u32).count() > MAX_GRAM_ENTRIES {
        return None;
    }
    let anchored = determinise(forward, 0, true, true, classes, asserts)?;
    Some(Window {
        length,
        shift,
        anchored,
    })
}

/// Subset construction. Forward: unanchored unless asked, ordered by priority, a match cuts everything after it.
/// Backward: anchored where it starts and every thread kept, so the longest match wins.
fn determinise(
    code: &Code,
    start_pc: usize,
    forward: bool,
    anchored: bool,
    classes: &Classes,
    asserts: bool,
) -> Option<Dfa> {
    let width = classes.sample.len() + 1;
    let dead = State {
        pcs: Vec::new(),
        matched: true,
        behind: Side::Edge,
    };
    let mut ids: HashMap<State, u32> = HashMap::new();
    let mut states = vec![dead.clone()];
    ids.insert(dead, 0);
    let mut intern = |s: State, states: &mut Vec<State>| -> u32 {
        *ids.entry(s.clone()).or_insert_with(|| {
            states.push(s);
            states.len() as u32 - 1
        })
    };
    let mut start = [0u32; 4];
    for (i, behind) in SIDES.iter().enumerate() {
        let behind = if asserts { *behind } else { Side::Edge };
        let s = State {
            pcs: if forward && !anchored {
                Vec::new()
            } else {
                vec![start_pc]
            },
            matched: !forward || anchored,
            behind,
        };
        start[i] = intern(s, &mut states);
    }
    let mut table: Vec<u32> = vec![0; width];
    let mut at = 1;
    while at < states.len() {
        if states.len() > MAX_STATES || states.len() * width > MAX_ENTRIES {
            return None;
        }
        let state = states[at].clone();
        for class in 0..width {
            let byte = classes.sample.get(class).copied();
            let ahead = side(byte);
            let (left, right) = if forward {
                (state.behind, ahead)
            } else {
                (ahead, state.behind)
            };
            let mut seeds = state.pcs.clone();
            if forward && !state.matched {
                seeds.push(start_pc);
            }
            let mut here = false;
            let mut next = Vec::new();
            let mut matched = state.matched;
            for pc in closure(code, &seeds, |k| holds(k, left, right)) {
                if code.op[pc] == MATCH {
                    here = true;
                    matched = true;
                    if forward {
                        break;
                    }
                } else if byte.is_some_and(|b| code.accepts(pc, b)) {
                    next.push(pc + 1);
                }
            }
            if !forward {
                next.sort_unstable();
                matched = true;
            }
            let id = if byte.is_none() || (next.is_empty() && matched) {
                0
            } else {
                let behind = if asserts { ahead } else { Side::Edge };
                intern(
                    State {
                        pcs: next,
                        matched,
                        behind,
                    },
                    &mut states,
                )
            };
            table.push(id * 2 + here as u32);
        }
        at += 1;
    }
    if states.len() * width > MAX_ENTRIES {
        return None;
    }
    // A state from which no match can be reached is as good as dead: the scan stops there.
    let mut live = vec![false; states.len()];
    loop {
        let mut changed = false;
        for s in 1..states.len() {
            if !live[s]
                && table[s * width..(s + 1) * width]
                    .iter()
                    .any(|e| e & 1 == 1 || live[(e >> 1) as usize])
            {
                live[s] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for e in &mut table {
        if !live[(*e >> 1) as usize] {
            *e &= 1;
        }
    }
    for s in &mut start {
        if !live[*s as usize] {
            *s = 0;
        }
    }
    Some(Dfa { table, start })
}

impl Dfa {
    /// The bytes that leave the start state where it is, when they are most of them: the scan passes over a run
    /// of these without following the table.
    pub fn skippable(&self, class_of: &[u8; 256]) -> Option<[bool; 256]> {
        let [edge, newline, word, other] = self.start;
        if edge == 0 || [newline, word, other] != [edge; 3] {
            return None;
        }
        let width = class_of.iter().map(|&c| c as usize).max().unwrap_or(0) + 2;
        let row = &self.table[edge as usize * width..];
        let skip = std::array::from_fn(|b| row[class_of[b] as usize] == edge * 2);
        (skip.iter().filter(|&&s| s).count() >= 192).then_some(skip)
    }
}

/// The capture automaton of a one-pass pattern. Node 0 is the start.
pub struct OnePass {
    /// For every node and byte class: the next node plus one (0: none) and the slots to set before the
    /// byte, bit `k` for slot `k + 2`.
    pub table: Vec<(u32, u32)>,
    /// For every node: the slots to set when the match ends here.
    pub end: Vec<u32>,
}

fn one_pass(code: &Code, classes: &Classes, slots: usize) -> Option<OnePass> {
    if slots - 2 > MAX_SAVES || code.op.contains(&ASSERT) {
        return None;
    }
    let width = classes.sample.len();
    let mut nodes = vec![0usize];
    let mut ids: HashMap<usize, u32> = HashMap::from([(0, 0)]);
    let mut table = Vec::new();
    let mut end = Vec::new();
    let mut at = 0;
    while at < nodes.len() {
        let mut row = vec![(0u32, 0u32); width];
        let mut at_end = 0;
        let mut ended = false;
        let mut seen = vec![false; code.op.len()];
        let mut stack = vec![(nodes[at], 0u32)];
        while let Some((pc, saves)) = stack.pop() {
            if std::mem::replace(&mut seen[pc], true) {
                continue;
            }
            match code.op[pc] {
                JMP => stack.push((code.x[pc] as usize, saves)),
                SPLIT => {
                    stack.push((code.y[pc] as usize, saves));
                    stack.push((code.x[pc] as usize, saves));
                }
                SAVE => {
                    let slot = code.x[pc] as usize;
                    let bit = if slot >= 2 { 1 << (slot - 2) } else { 0 };
                    stack.push((pc + 1, saves | bit));
                }
                MATCH => {
                    if !ended {
                        ended = true;
                        at_end = saves;
                    }
                }
                _ => {
                    for (class, &b) in classes.sample.iter().enumerate() {
                        if !code.accepts(pc, b) {
                            continue;
                        }
                        if row[class].0 != 0 {
                            return None;
                        }
                        let next = *ids.entry(pc + 1).or_insert_with(|| {
                            nodes.push(pc + 1);
                            nodes.len() as u32 - 1
                        });
                        row[class] = (next + 1, saves);
                    }
                }
            }
        }
        table.extend(row);
        end.push(at_end);
        if nodes.len() > MAX_STATES || nodes.len() * width > MAX_ENTRIES {
            return None;
        }
        at += 1;
    }
    Some(OnePass { table, end })
}

/// The automata of one pattern.
pub struct Automata {
    pub class_of: [u8; 256],
    /// Byte classes, the end of the text included.
    pub width: usize,
    pub forward: Dfa,
    pub backward: Dfa,
    pub captures: Option<OnePass>,
    pub window: Option<Window>,
}

/// Builds the automata of `forward` (starting at instruction 0) and `backward`, its reversed program.
/// `None` when the pattern keeps the Pike simulation.
pub fn build(forward: &Code, backward: &Code, slots: usize) -> Option<Automata> {
    if forward.op.len() > MAX_PROGRAM || forward.op.iter().any(|&o| o > MATCH) {
        return None;
    }
    // Matches of the empty string need the rule about where the next one may start.
    if closure(forward, &[0], |_| true)
        .iter()
        .any(|&pc| forward.op[pc] == MATCH)
    {
        return None;
    }
    let asserts = forward.op.contains(&ASSERT);
    let classes = byte_classes(&[forward, backward], asserts)?;
    let fwd = determinise(forward, 0, true, false, &classes, asserts)?;
    let bwd = determinise(backward, 0, false, false, &classes, asserts)?;
    let window = window(forward, &classes, asserts);
    let captures = one_pass(forward, &classes, slots);
    Some(Automata {
        class_of: classes.of,
        width: classes.sample.len() + 1,
        forward: fwd,
        backward: bwd,
        captures,
        window,
    })
}
