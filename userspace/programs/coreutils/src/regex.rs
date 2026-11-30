//! POSIX basic and extended regular expressions (POSIX.1-2017 XBD 9.3, 9.4),
//! shared by grep and sed. A pattern compiles to a small program that a
//! backtracking machine runs on an explicit heap stack, so a long line cannot
//! exhaust the call stack. Without back-references every (instruction,
//! position) pair is tried at most once, which bounds the work by the program
//! length times the line length.
//!
//! Matching is leftmost, preferring the greedy choice at each repetition and
//! the first branch of an alternation (not POSIX leftmost-longest).

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

/// Capture 0 is the whole match, 1 to 9 are the groups.
pub type Captures = [Option<(usize, usize)>; 10];

#[derive(Clone, Copy, Default)]
pub struct Options {
    pub extended: bool,
    /// Patterns are literal strings.
    pub fixed: bool,
    pub ignore_case: bool,
    /// The match must not touch a letter, digit or underscore on either side.
    pub whole_word: bool,
    pub whole_line: bool,
}

const UNBOUNDED: usize = usize::MAX;
/// RE_DUP_MAX (POSIX.1-2017 <limits.h>).
const REPETITION_LIMIT: usize = 255;
const PROGRAM_LIMIT: usize = 1 << 16;
/// Largest visited bitmap, in bits, before the matcher stops memoizing.
const MEMO_LIMIT_BITS: usize = 1 << 25;
const UNSET: usize = usize::MAX;
/// Slots 0 to 19 hold group starts and ends; loop marks follow.
const CAPTURE_SLOTS: usize = 20;

#[derive(Clone)]
enum Leaf {
    Byte(u8),
    Any,
    /// Inclusive byte ranges and whether the set is negated.
    Set(Vec<(u8, u8)>, bool),
    LineStart,
    LineEnd,
    NotAfterWord,
    NotBeforeWord,
    BackReference(usize),
}

enum Node {
    Leaf(Leaf),
    Group(usize, Box<Node>),
    Concat(Vec<Node>),
    Alternate(Vec<Node>),
    Repeat(Box<Node>, usize, usize),
}

enum Instruction {
    Leaf(Leaf),
    Save(usize),
    /// Try the first target, backtrack to the second.
    Split(usize, usize),
    Jump(usize),
    /// Fail when the loop iteration whose start is in this slot matched nothing.
    Progress(usize),
    Match,
}

enum Frame {
    Try(usize, usize),
    Restore(usize, usize),
}

pub struct Regex {
    program: Vec<Instruction>,
    slot_count: usize,
    ignore_case: bool,
    has_back_references: bool,
}

impl Regex {
    /// A basic regular expression. The error describes what is wrong.
    pub fn compile(pattern: &[u8], ignore_case: bool) -> Result<Regex, &'static str> {
        Regex::compile_with(&[pattern], Options { ignore_case, ..Options::default() })
    }

    /// A regex matching any of `patterns`.
    pub fn compile_with(patterns: &[&[u8]], options: Options) -> Result<Regex, &'static str> {
        let mut has_back_references = false;
        let mut branches: Vec<Node> = Vec::new();
        for pattern in patterns {
            let mut node = if options.fixed {
                Node::Concat(pattern.iter().map(|&byte| Node::Leaf(Leaf::Byte(byte))).collect())
            } else {
                let mut parser = Parser { pattern, position: 0, extended: options.extended, group_count: 0, has_back_references: false };
                let node = parser.alternation(false)?;
                has_back_references |= parser.has_back_references;
                node
            };
            if options.whole_word {
                node = Node::Concat(vec![Node::Leaf(Leaf::NotAfterWord), node, Node::Leaf(Leaf::NotBeforeWord)]);
            }
            if options.whole_line {
                node = Node::Concat(vec![Node::Leaf(Leaf::LineStart), node, Node::Leaf(Leaf::LineEnd)]);
            }
            branches.push(node);
        }
        let root = if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alternate(branches) };
        let mut compiler = Compiler { program: Vec::new(), slot_count: CAPTURE_SLOTS };
        compiler.emit(&root)?;
        compiler.program.push(Instruction::Match);
        Ok(Regex { program: compiler.program, slot_count: compiler.slot_count, ignore_case: options.ignore_case, has_back_references })
    }

    /// Leftmost match starting at or after `start`.
    pub fn find_at(&self, text: &[u8], start: usize) -> Option<Captures> {
        let width = text.len() + 1;
        let memoize = !self.has_back_references && self.program.len().saturating_mul(width) <= MEMO_LIMIT_BITS;
        let mut visited = if memoize { vec![0u64; (self.program.len() * width).div_ceil(64)] } else { Vec::new() };
        // Every failed attempt pops its Restore frames, so the slots are unset again for the next start.
        let mut slots = vec![UNSET; self.slot_count];
        let mut stack: Vec<Frame> = Vec::new();
        for begin in start..=text.len() {
            stack.push(Frame::Try(0, begin));
            while let Some(frame) = stack.pop() {
                let (mut pc, mut position) = match frame {
                    Frame::Restore(slot, value) => {
                        slots[slot] = value;
                        continue;
                    }
                    Frame::Try(pc, position) => (pc, position),
                };
                loop {
                    if memoize {
                        let bit = pc * width + position;
                        if visited[bit / 64] & (1 << (bit % 64)) != 0 {
                            break;
                        }
                        visited[bit / 64] |= 1 << (bit % 64);
                    }
                    match &self.program[pc] {
                        Instruction::Match => {
                            let mut captures: Captures = [None; 10];
                            captures[0] = Some((begin, position));
                            for (index, capture) in captures.iter_mut().enumerate().skip(1) {
                                let (group_start, group_end) = (slots[2 * index], slots[2 * index + 1]);
                                if group_start != UNSET && group_end != UNSET {
                                    *capture = Some((group_start, group_end));
                                }
                            }
                            return Some(captures);
                        }
                        Instruction::Leaf(leaf) => match self.step(leaf, text, position, &slots) {
                            Some(next) => {
                                position = next;
                                pc += 1;
                            }
                            None => break,
                        },
                        Instruction::Save(slot) => {
                            stack.push(Frame::Restore(*slot, slots[*slot]));
                            slots[*slot] = position;
                            pc += 1;
                        }
                        Instruction::Split(first, second) => {
                            stack.push(Frame::Try(*second, position));
                            pc = *first;
                        }
                        Instruction::Jump(target) => pc = *target,
                        // With memoization a revisited state already fails, which stops empty loops.
                        Instruction::Progress(slot) => {
                            if !memoize && slots[*slot] == position {
                                break;
                            }
                            pc += 1;
                        }
                    }
                }
            }
        }
        None
    }

    /// The position after `leaf` matches at `position`.
    fn step(&self, leaf: &Leaf, text: &[u8], position: usize, slots: &[usize]) -> Option<usize> {
        let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
        let matched = match leaf {
            Leaf::LineStart => position == 0,
            Leaf::LineEnd => position == text.len(),
            Leaf::NotAfterWord => position == 0 || !is_word(text[position - 1]),
            Leaf::NotBeforeWord => text.get(position).map_or(true, |&byte| !is_word(byte)),
            Leaf::BackReference(index) => {
                let (group_start, group_end) = (slots[2 * index], slots[2 * index + 1]);
                if group_start == UNSET || group_end == UNSET || group_start > group_end {
                    return None;
                }
                let (captured, rest) = (&text[group_start..group_end], &text[position..]);
                let same = rest.len() >= captured.len()
                    && if self.ignore_case { rest[..captured.len()].eq_ignore_ascii_case(captured) } else { rest.starts_with(captured) };
                return same.then_some(position + captured.len());
            }
            _ => return self.byte_matches(leaf, *text.get(position)?).then_some(position + 1),
        };
        matched.then_some(position)
    }

    fn byte_matches(&self, leaf: &Leaf, byte: u8) -> bool {
        let matches = |candidate: u8| match leaf {
            Leaf::Byte(expected) => candidate == *expected,
            Leaf::Any => true,
            Leaf::Set(ranges, negated) => ranges.iter().any(|&(low, high)| (low..=high).contains(&candidate)) != *negated,
            _ => false,
        };
        if self.ignore_case && !matches!(leaf, Leaf::Set(_, true)) {
            matches(byte.to_ascii_lowercase()) || matches(byte.to_ascii_uppercase())
        } else if self.ignore_case {
            matches(byte.to_ascii_lowercase()) && matches(byte.to_ascii_uppercase())
        } else {
            matches(byte)
        }
    }
}

struct Compiler {
    program: Vec<Instruction>,
    slot_count: usize,
}

impl Compiler {
    fn emit(&mut self, node: &Node) -> Result<(), &'static str> {
        if self.program.len() > PROGRAM_LIMIT {
            return Err("regular expression too big");
        }
        match node {
            Node::Leaf(leaf) => self.program.push(Instruction::Leaf(leaf.clone())),
            Node::Group(index, inner) => {
                // Groups past the ninth only group.
                let capturing = *index <= 9;
                if capturing {
                    self.program.push(Instruction::Save(2 * index));
                }
                self.emit(inner)?;
                if capturing {
                    self.program.push(Instruction::Save(2 * index + 1));
                }
            }
            Node::Concat(items) => {
                for item in items {
                    self.emit(item)?;
                }
            }
            Node::Alternate(branches) => {
                let mut jumps: Vec<usize> = Vec::new();
                for (index, branch) in branches.iter().enumerate() {
                    if index + 1 == branches.len() {
                        self.emit(branch)?;
                        break;
                    }
                    let split = self.program.len();
                    self.program.push(Instruction::Split(split + 1, 0));
                    self.emit(branch)?;
                    jumps.push(self.program.len());
                    self.program.push(Instruction::Jump(0));
                    self.program[split] = Instruction::Split(split + 1, self.program.len());
                }
                let end = self.program.len();
                for jump in jumps {
                    self.program[jump] = Instruction::Jump(end);
                }
            }
            Node::Repeat(inner, minimum, maximum) => {
                for _ in 0..*minimum {
                    self.emit(inner)?;
                }
                if *maximum == UNBOUNDED {
                    let mark = self.slot_count;
                    self.slot_count += 1;
                    let split = self.program.len();
                    self.program.push(Instruction::Split(split + 1, 0));
                    self.program.push(Instruction::Save(mark));
                    self.emit(inner)?;
                    self.program.push(Instruction::Progress(mark));
                    self.program.push(Instruction::Jump(split));
                    self.program[split] = Instruction::Split(split + 1, self.program.len());
                } else {
                    let mut splits: Vec<usize> = Vec::new();
                    for _ in *minimum..*maximum {
                        splits.push(self.program.len());
                        self.program.push(Instruction::Split(self.program.len() + 1, 0));
                        self.emit(inner)?;
                    }
                    let end = self.program.len();
                    for split in splits {
                        self.program[split] = Instruction::Split(split + 1, end);
                    }
                }
            }
        }
        Ok(())
    }
}

struct Parser<'a> {
    pattern: &'a [u8],
    position: usize,
    extended: bool,
    group_count: usize,
    has_back_references: bool,
}

impl Parser<'_> {
    fn rest(&self) -> &[u8] {
        &self.pattern[self.position..]
    }

    fn operator_length(&self) -> usize {
        if self.extended { 1 } else { 2 }
    }

    fn at_alternation(&self) -> bool {
        self.rest().starts_with(if self.extended { b"|" } else { b"\\|" })
    }

    fn at_group_end(&self) -> bool {
        self.rest().starts_with(if self.extended { b")" } else { b"\\)" })
    }

    fn alternation(&mut self, in_group: bool) -> Result<Node, &'static str> {
        let mut branches = vec![self.sequence(in_group)?];
        while self.at_alternation() {
            self.position += self.operator_length();
            branches.push(self.sequence(in_group)?);
        }
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alternate(branches) })
    }

    fn sequence(&mut self, in_group: bool) -> Result<Node, &'static str> {
        let mut items: Vec<Node> = Vec::new();
        while self.position < self.pattern.len() && !self.at_alternation() {
            if self.at_group_end() {
                if in_group {
                    break;
                }
                // An unmatched ")" in an extended expression is an ordinary character.
                if !self.extended {
                    return Err("unmatched \\) in regular expression");
                }
            }
            let mut atom = self.atom(items.is_empty())?;
            // A quantifier right after "^" is an ordinary character.
            if !matches!(atom, Node::Leaf(Leaf::LineStart)) {
                while let Some((minimum, maximum)) = self.quantifier()? {
                    atom = Node::Repeat(Box::new(atom), minimum, maximum);
                }
            }
            items.push(atom);
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { Node::Concat(items) })
    }

    /// A quantifier that reaches here had nothing to repeat and is an ordinary character.
    fn atom(&mut self, at_sequence_start: bool) -> Result<Node, &'static str> {
        let byte = self.pattern[self.position];
        self.position += 1;
        let leaf = match byte {
            b'.' => Leaf::Any,
            b'[' => parse_bracket(self.pattern, &mut self.position)?,
            b'^' if self.extended || at_sequence_start => Leaf::LineStart,
            b'$' if self.extended || self.position == self.pattern.len() || self.at_group_end() || self.at_alternation() => Leaf::LineEnd,
            b'(' if self.extended => return self.group(),
            b'\\' => {
                let escaped = *self.pattern.get(self.position).ok_or("trailing backslash in regular expression")?;
                self.position += 1;
                match escaped {
                    b'(' if !self.extended => return self.group(),
                    b'{' if !self.extended => return Err("\\{ with nothing to repeat in regular expression"),
                    b'1'..=b'9' => {
                        let index = (escaped - b'0') as usize;
                        if index > self.group_count {
                            return Err("invalid back reference in regular expression");
                        }
                        self.has_back_references = true;
                        Leaf::BackReference(index)
                    }
                    b'n' => Leaf::Byte(b'\n'),
                    other => Leaf::Byte(other),
                }
            }
            other => Leaf::Byte(other),
        };
        Ok(Node::Leaf(leaf))
    }

    /// `position` is just past the opening "(" or "\(".
    fn group(&mut self) -> Result<Node, &'static str> {
        self.group_count += 1;
        let index = self.group_count;
        let inner = self.alternation(true)?;
        if !self.at_group_end() {
            return Err("unmatched ( in regular expression");
        }
        self.position += self.operator_length();
        Ok(Node::Group(index, Box::new(inner)))
    }

    /// "*", "\{m,n\}", and the GNU "\+" "\?" in basic syntax; "* + ? {m,n}" in extended.
    fn quantifier(&mut self) -> Result<Option<(usize, usize)>, &'static str> {
        let rest = self.rest();
        let (bounds, length) = match (rest.first(), rest.get(1)) {
            (Some(b'*'), _) => ((0, UNBOUNDED), 1),
            (Some(b'+'), _) if self.extended => ((1, UNBOUNDED), 1),
            (Some(b'?'), _) if self.extended => ((0, 1), 1),
            // An extended "{" that does not start an interval is an ordinary character.
            (Some(b'{'), _) if self.extended => match parse_interval(&rest[1..], b"}") {
                Some((bounds, length)) => (bounds, 1 + length),
                None => return Ok(None),
            },
            (Some(b'\\'), Some(b'+')) if !self.extended => ((1, UNBOUNDED), 2),
            (Some(b'\\'), Some(b'?')) if !self.extended => ((0, 1), 2),
            (Some(b'\\'), Some(b'{')) if !self.extended => {
                let (bounds, length) = parse_interval(&rest[2..], b"\\}").ok_or("invalid \\{ \\} interval in regular expression")?;
                (bounds, 2 + length)
            }
            _ => return Ok(None),
        };
        self.position += length;
        Ok(Some(bounds))
    }
}

/// Parse "m", "m," or "m,n" and the closing `close`; returns the bounds and the bytes used.
fn parse_interval(text: &[u8], close: &[u8]) -> Option<((usize, usize), usize)> {
    let mut position = 0;
    let read_number = |position: &mut usize| {
        let start = *position;
        while text.get(*position).map_or(false, |byte| byte.is_ascii_digit()) {
            *position += 1;
        }
        core::str::from_utf8(&text[start..*position]).ok().and_then(|digits| digits.parse::<usize>().ok())
    };
    let minimum = read_number(&mut position)?;
    let maximum = if text.get(position) == Some(&b',') {
        position += 1;
        read_number(&mut position).unwrap_or(UNBOUNDED)
    } else {
        minimum
    };
    let valid = text[position..].starts_with(close)
        && minimum <= maximum
        && minimum <= REPETITION_LIMIT
        && (maximum == UNBOUNDED || maximum <= REPETITION_LIMIT);
    valid.then_some(((minimum, maximum), position + close.len()))
}

/// Parse a bracket expression; `position` is just past the opening "[".
fn parse_bracket(pattern: &[u8], position: &mut usize) -> Result<Leaf, &'static str> {
    let negated = pattern.get(*position) == Some(&b'^');
    if negated {
        *position += 1;
    }
    let first_member = *position;
    let mut ranges: Vec<(u8, u8)> = Vec::new();
    loop {
        let low = *pattern.get(*position).ok_or("unterminated [ in regular expression")?;
        if low == b']' && *position > first_member {
            *position += 1;
            return Ok(Leaf::Set(ranges, negated));
        }
        if pattern[*position..].starts_with(b"[:") {
            let name_start = *position + 2;
            let name_length = pattern[name_start..]
                .windows(2)
                .position(|window| window == b":]")
                .ok_or("unterminated [: in regular expression")?;
            let class: &[(u8, u8)] = match &pattern[name_start..name_start + name_length] {
                b"alpha" => &[(b'a', b'z'), (b'A', b'Z')],
                b"digit" => &[(b'0', b'9')],
                b"alnum" => &[(b'a', b'z'), (b'A', b'Z'), (b'0', b'9')],
                b"upper" => &[(b'A', b'Z')],
                b"lower" => &[(b'a', b'z')],
                b"space" => &[(b'\t', b'\r'), (b' ', b' ')],
                b"blank" => &[(b'\t', b'\t'), (b' ', b' ')],
                b"punct" => &[(b'!', b'/'), (b':', b'@'), (b'[', b'`'), (b'{', b'~')],
                b"xdigit" => &[(b'0', b'9'), (b'a', b'f'), (b'A', b'F')],
                _ => return Err("unknown character class in regular expression"),
            };
            ranges.extend_from_slice(class);
            *position = name_start + name_length + 2;
            continue;
        }
        match (pattern.get(*position + 1), pattern.get(*position + 2)) {
            (Some(b'-'), Some(&high)) if high != b']' => {
                ranges.push((low, high));
                *position += 3;
            }
            _ => {
                ranges.push((low, low));
                *position += 1;
            }
        }
    }
}
