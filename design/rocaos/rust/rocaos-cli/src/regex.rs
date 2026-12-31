//! A byte regex engine on `std` alone: a Thompson NFA run as a Pike VM, so that matching takes
//! `O(pattern × line)` time whatever the pattern is, and a fixed-string search.
//!
//! Matching is by bytes, as `git grep` does in the C locale: `.` is one byte and case folding is
//! ASCII only. A non-ASCII character of the pattern stands for its whole UTF-8 sequence.

use std::time::Instant;

use crate::{Error, Result};

const MAX_PATTERN: usize = 4096;
/// Instructions of a compiled pattern, which bounds the work per byte.
const MAX_PROGRAM: usize = 5000;
const MAX_REPEAT: u32 = 1000;
const MAX_NESTING: usize = 100;

/// A set of bytes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Set([u64; 4]);

impl Set {
    fn has(&self, b: u8) -> bool {
        self.0[usize::from(b >> 6)] >> (b & 63) & 1 != 0
    }
    fn add(&mut self, b: u8) {
        self.0[usize::from(b >> 6)] |= 1 << (b & 63);
    }
    fn range(&mut self, lo: u8, hi: u8) {
        (lo..=hi).for_each(|b| self.add(b));
    }
    fn union(&mut self, other: &Set) {
        self.0.iter_mut().zip(other.0).for_each(|(a, b)| *a |= b);
    }
    fn negate(&mut self) {
        self.0.iter_mut().for_each(|a| *a = !*a);
    }
    /// Adds the other case of every ASCII letter.
    fn fold(&mut self) {
        for b in b'a'..=b'z' {
            if self.has(b) || self.has(b - 32) {
                self.add(b);
                self.add(b - 32);
            }
        }
    }
    fn of(test: impl Fn(u8) -> bool) -> Set {
        let mut set = Set::default();
        (0..=255u8).filter(|&b| test(b)).for_each(|b| set.add(b));
        set
    }
}

#[derive(Clone, Copy)]
enum Assert {
    Start,
    End,
    Boundary,
    NotBoundary,
}

enum Node {
    Set(Set),
    Assert(Assert),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Node>, u32, Option<u32>),
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

/// `\d`, `\w`, `\s` and their negations.
fn perl_class(c: u8) -> Option<Set> {
    let mut set = match c.to_ascii_lowercase() {
        b'd' => Set::of(|b| b.is_ascii_digit()),
        b'w' => Set::of(is_word),
        b's' => Set::of(is_space),
        _ => return None,
    };
    if c.is_ascii_uppercase() {
        set.negate();
    }
    Some(set)
}

fn posix_class(name: &str) -> Option<Set> {
    let test: fn(u8) -> bool = match name {
        "alnum" => |b| b.is_ascii_alphanumeric(),
        "alpha" => |b| b.is_ascii_alphabetic(),
        "blank" => |b| b == b' ' || b == b'\t',
        "cntrl" => |b| b.is_ascii_control(),
        "digit" => |b| b.is_ascii_digit(),
        "graph" => |b| b.is_ascii_graphic(),
        "lower" => |b| b.is_ascii_lowercase(),
        "print" => |b| b.is_ascii_graphic() || b == b' ',
        "punct" => |b| b.is_ascii_punctuation(),
        "space" => is_space,
        "upper" => |b| b.is_ascii_uppercase(),
        "word" => is_word,
        "xdigit" => |b| b.is_ascii_hexdigit(),
        _ => return None,
    };
    Some(Set::of(test))
}

fn bad(why: &str) -> Error {
    Error::usage(format!("bad pattern: {why}"))
}

/// What an escape or a class member stands for.
enum Item {
    Byte(u8),
    Char(char),
    Set(Set),
}

struct Parser<'a> {
    rest: &'a str,
    fold: bool,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.next();
        }
        found
    }

    fn set(&self, mut set: Set) -> Node {
        if self.fold {
            set.fold();
        }
        Node::Set(set)
    }

    fn byte(&self, b: u8) -> Node {
        let mut set = Set::default();
        set.add(b);
        self.set(set)
    }

    /// The bytes of `c`, one after the other.
    fn char(&self, c: char) -> Node {
        let mut buffer = [0; 4];
        let mut bytes: Vec<Node> =
            c.encode_utf8(&mut buffer).bytes().map(|b| self.byte(b)).collect();
        if bytes.len() == 1 {
            bytes.pop().expect("one byte")
        } else {
            Node::Concat(bytes)
        }
    }

    fn alternation(&mut self) -> Result<Node> {
        let mut branches = vec![self.concat()?];
        while self.eat('|') {
            branches.push(self.concat()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().expect("one branch")
        } else {
            Node::Alt(branches)
        })
    }

    fn concat(&mut self) -> Result<Node> {
        let mut parts = Vec::new();
        while !matches!(self.peek(), None | Some('|' | ')')) {
            let atom = self.atom()?;
            parts.push(self.quantified(atom)?);
        }
        Ok(Node::Concat(parts))
    }

    /// `{m}`, `{m,}`, `{,n}` or `{m,n}` at the start of what is left; consumed if it is one.
    fn bounds(&mut self) -> Result<Option<(u32, Option<u32>)>> {
        let Some(body) = self.rest.strip_prefix('{') else { return Ok(None) };
        let Some(end) = body.find('}') else { return Ok(None) };
        let inner = &body[..end];
        let (low, high) = match inner.split_once(',') {
            Some((low, high)) => (low, Some(high)),
            None => (inner, None),
        };
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !digits(low) || !high.is_none_or(digits) || inner == "," || inner.is_empty() {
            // Not a quantifier: an ordinary `{`.
            return Ok(None);
        }
        let number = |s: &str| {
            s.parse::<u32>()
                .ok()
                .filter(|&n| n <= MAX_REPEAT)
                .ok_or_else(|| bad("repetition count above 1000"))
        };
        let min = if low.is_empty() { 0 } else { number(low)? };
        let max = match high {
            None => Some(min),
            Some("") => None,
            Some(high) => Some(number(high)?),
        };
        if max.is_some_and(|max| max < min) {
            return Err(bad("repetition bounds out of order"));
        }
        self.rest = &body[end + 1..];
        Ok(Some((min, max)))
    }

    fn quantifier(&mut self) -> Result<Option<(u32, Option<u32>)>> {
        Ok(if self.eat('*') {
            Some((0, None))
        } else if self.eat('+') {
            Some((1, None))
        } else if self.eat('?') {
            Some((0, Some(1)))
        } else {
            self.bounds()?
        })
    }

    fn quantified(&mut self, atom: Node) -> Result<Node> {
        let Some((min, max)) = self.quantifier()? else { return Ok(atom) };
        if matches!(atom, Node::Assert(_)) {
            return Err(bad("an anchor cannot be repeated"));
        }
        // A lazy `?` changes which text matches, not whether a line does.
        self.eat('?');
        if self.quantifier()?.is_some() {
            return Err(bad("repeated quantifier"));
        }
        Ok(Node::Repeat(Box::new(atom), min, max))
    }

    fn atom(&mut self) -> Result<Node> {
        let c = self.next().ok_or_else(|| bad("unexpected end"))?;
        Ok(match c {
            '.' => Node::Set(Set::of(|_| true)),
            '^' => Node::Assert(Assert::Start),
            '$' => Node::Assert(Assert::End),
            '[' => self.class()?,
            '(' => {
                self.depth += 1;
                if self.depth > MAX_NESTING {
                    return Err(bad("groups nested too deeply"));
                }
                if self.peek() == Some('?') {
                    self.rest =
                        self.rest.strip_prefix("?:").ok_or_else(|| bad("unsupported group"))?;
                }
                let inner = self.alternation()?;
                if !self.eat(')') {
                    return Err(bad("missing )"));
                }
                self.depth -= 1;
                inner
            }
            '*' | '+' | '?' => return Err(bad("nothing to repeat")),
            '\\' => match self.peek() {
                Some('b') => {
                    self.next();
                    Node::Assert(Assert::Boundary)
                }
                Some('B') => {
                    self.next();
                    Node::Assert(Assert::NotBoundary)
                }
                _ => match self.escape()? {
                    Item::Byte(b) => self.byte(b),
                    Item::Char(c) => self.char(c),
                    Item::Set(set) => self.set(set),
                },
            },
            c => self.char(c),
        })
    }

    /// What follows a `\`.
    fn escape(&mut self) -> Result<Item> {
        let c = self.next().ok_or_else(|| bad("trailing \\"))?;
        if c.is_ascii() {
            if let Some(set) = perl_class(c as u8) {
                return Ok(Item::Set(set));
            }
        }
        Ok(match c {
            'n' => Item::Byte(b'\n'),
            't' => Item::Byte(b'\t'),
            'r' => Item::Byte(b'\r'),
            'f' => Item::Byte(0x0c),
            'v' => Item::Byte(0x0b),
            'x' => {
                let hex = self
                    .rest
                    .get(..2)
                    .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| bad("\\x takes two hex digits"))?;
                let b = u8::from_str_radix(hex, 16).map_err(|_| bad("\\x takes two hex digits"))?;
                self.rest = &self.rest[2..];
                Item::Byte(b)
            }
            c if c.is_ascii_alphanumeric() => return Err(bad("unknown escape")),
            c => Item::Char(c),
        })
    }

    /// The rest of `[...]`. Non-ASCII characters are alternatives to the bytes of the set.
    fn class(&mut self) -> Result<Node> {
        let negated = self.eat('^');
        let mut set = Set::default();
        let mut chars = Vec::new();
        let mut first = true;
        loop {
            if !first && self.eat(']') {
                break;
            }
            first = false;
            if let Some(body) = self.rest.strip_prefix("[:") {
                if let Some(end) = body.find(":]") {
                    let class =
                        posix_class(&body[..end]).ok_or_else(|| bad("unknown [:class:]"))?;
                    set.union(&class);
                    self.rest = &body[end + 2..];
                    continue;
                }
            }
            let low = self.member()?;
            let is_range = self.rest.starts_with('-') && !self.rest.starts_with("-]");
            if !is_range {
                match low {
                    Item::Byte(b) => set.add(b),
                    Item::Char(c) if c.is_ascii() => set.add(c as u8),
                    Item::Char(c) => chars.push(c),
                    Item::Set(other) => set.union(&other),
                }
                continue;
            }
            self.next();
            let bound = |item: Item| match item {
                Item::Byte(b) => Ok(b),
                Item::Char(c) if c.is_ascii() => Ok(c as u8),
                _ => Err(bad("a range takes ASCII characters or \\x bytes")),
            };
            let (low, high) = (bound(low)?, bound(self.member()?)?);
            if high < low {
                return Err(bad("range out of order"));
            }
            set.range(low, high);
        }
        if self.fold {
            set.fold();
        }
        if negated {
            if !chars.is_empty() {
                return Err(bad("[^...] takes ASCII characters or \\x bytes"));
            }
            set.negate();
        }
        if chars.is_empty() {
            return Ok(Node::Set(set));
        }
        let mut branches: Vec<Node> = chars.into_iter().map(|c| self.char(c)).collect();
        branches.push(Node::Set(set));
        Ok(Node::Alt(branches))
    }

    fn member(&mut self) -> Result<Item> {
        match self.next().ok_or_else(|| bad("missing ]"))? {
            '\\' => self.escape(),
            c => Ok(Item::Char(c)),
        }
    }
}

enum Inst {
    Byte(Set),
    /// Continue at both.
    Split(usize, usize),
    Jump(usize),
    Assert(Assert),
    Match,
}

struct Compiler {
    program: Vec<Inst>,
    /// Bounds the work of expanding repetitions, also of those that emit nothing.
    visits: usize,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Result<usize> {
        if self.program.len() >= MAX_PROGRAM {
            return Err(bad("too large once repetitions are expanded"));
        }
        self.program.push(inst);
        Ok(self.program.len() - 1)
    }

    fn emit(&mut self, node: &Node) -> Result<()> {
        self.visits += 1;
        if self.visits > 4 * MAX_PROGRAM {
            return Err(bad("too large once repetitions are expanded"));
        }
        match node {
            Node::Set(set) => {
                self.push(Inst::Byte(*set))?;
            }
            Node::Assert(a) => {
                self.push(Inst::Assert(*a))?;
            }
            Node::Concat(parts) => {
                for part in parts {
                    self.emit(part)?;
                }
            }
            Node::Alt(branches) => {
                let mut ends = Vec::new();
                for (i, branch) in branches.iter().enumerate() {
                    if i + 1 == branches.len() {
                        self.emit(branch)?;
                        break;
                    }
                    let split = self.push(Inst::Jump(0))?;
                    self.emit(branch)?;
                    ends.push(self.push(Inst::Jump(0))?);
                    self.program[split] = Inst::Split(split + 1, self.program.len());
                }
                let end = self.program.len();
                ends.into_iter().for_each(|at| self.program[at] = Inst::Jump(end));
            }
            Node::Repeat(sub, min, max) => {
                for _ in 0..*min {
                    self.emit(sub)?;
                }
                match max {
                    None => {
                        let split = self.push(Inst::Jump(0))?;
                        self.emit(sub)?;
                        self.push(Inst::Jump(split))?;
                        self.program[split] = Inst::Split(split + 1, self.program.len());
                    }
                    Some(max) => {
                        let mut splits = Vec::new();
                        for _ in *min..*max {
                            splits.push(self.push(Inst::Jump(0))?);
                            self.emit(sub)?;
                        }
                        let end = self.program.len();
                        for at in splits {
                            self.program[at] = Inst::Split(at + 1, end);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The deadline of a search passed.
#[derive(Debug, PartialEq, Eq)]
pub struct TimedOut;

enum Engine {
    /// A Horspool search for `needle`, compared through `fold`.
    Fixed { needle: Vec<u8>, skip: Box<[usize; 256]>, fold: bool },
    Nfa {
        program: Vec<Inst>,
        /// The bytes a match can start with, if it cannot be empty.
        first: Option<Set>,
    },
}

/// A compiled pattern, matched against one line at a time.
pub struct Matcher(Engine);

/// The threads of one position: instruction and start of the match.
struct Threads {
    list: Vec<(usize, usize)>,
    seen: Vec<u64>,
}

/// Follows the empty moves from `pc` at position `at`. The first thread to reach an instruction
/// keeps it, and threads are added in the order of their starts.
fn follow(
    program: &[Inst],
    threads: &mut Threads,
    stack: &mut Vec<usize>,
    generation: u64,
    pc: usize,
    start: usize,
    line: &[u8],
    at: usize,
) {
    stack.push(pc);
    while let Some(pc) = stack.pop() {
        if threads.seen[pc] == generation {
            continue;
        }
        threads.seen[pc] = generation;
        match program[pc] {
            Inst::Jump(to) => stack.push(to),
            Inst::Split(a, b) => stack.extend([b, a]),
            Inst::Assert(assert) => {
                let boundary = || {
                    (at > 0 && is_word(line[at - 1])) != line.get(at).is_some_and(|&b| is_word(b))
                };
                let holds = match assert {
                    Assert::Start => at == 0,
                    Assert::End => at == line.len(),
                    Assert::Boundary => boundary(),
                    Assert::NotBoundary => !boundary(),
                };
                if holds {
                    stack.push(pc + 1);
                }
            }
            Inst::Byte(_) | Inst::Match => threads.list.push((pc, start)),
        }
    }
}

/// The bytes that the program can consume first; `None` if it can match nothing at all.
fn first_bytes(program: &[Inst]) -> Option<Set> {
    let mut set = Set::default();
    let mut seen = vec![false; program.len()];
    let mut stack = vec![0];
    while let Some(pc) = stack.pop() {
        if std::mem::replace(&mut seen[pc], true) {
            continue;
        }
        match &program[pc] {
            Inst::Byte(s) => set.union(s),
            Inst::Jump(to) => stack.push(*to),
            Inst::Split(a, b) => stack.extend([*a, *b]),
            // Taken to hold, which can only add bytes.
            Inst::Assert(_) => stack.push(pc + 1),
            Inst::Match => return None,
        }
    }
    Some(set)
}

fn late(deadline: Option<Instant>) -> std::result::Result<(), TimedOut> {
    match deadline {
        Some(d) if Instant::now() >= d => Err(TimedOut),
        _ => Ok(()),
    }
}

impl Matcher {
    pub fn new(pattern: &str, fixed: bool, ignore_case: bool) -> Result<Matcher> {
        if pattern.len() > MAX_PATTERN {
            return Err(bad("longer than 4096 bytes"));
        }
        if fixed {
            let needle: Vec<u8> = pattern
                .bytes()
                .map(|b| if ignore_case { b.to_ascii_lowercase() } else { b })
                .collect();
            let n = needle.len();
            let mut skip = Box::new([n.max(1); 256]);
            for (i, &b) in needle.iter().enumerate().take(n.saturating_sub(1)) {
                skip[usize::from(b)] = n - 1 - i;
            }
            return Ok(Matcher(Engine::Fixed { needle, skip, fold: ignore_case }));
        }
        let mut parser = Parser { rest: pattern, fold: ignore_case, depth: 0 };
        let node = parser.alternation()?;
        if !parser.rest.is_empty() {
            return Err(bad("unmatched )"));
        }
        let mut compiler = Compiler { program: Vec::new(), visits: 0 };
        compiler.emit(&node)?;
        compiler.push(Inst::Match)?;
        let first = first_bytes(&compiler.program);
        Ok(Matcher(Engine::Nfa { program: compiler.program, first }))
    }

    pub fn is_match(&self, line: &[u8]) -> bool {
        self.search(line, 0, true, None).is_ok_and(|m| m.is_some())
    }

    /// As [`Matcher::is_match`], giving up after `deadline`.
    pub fn matches_by(
        &self,
        line: &[u8],
        deadline: Option<Instant>,
    ) -> std::result::Result<bool, TimedOut> {
        Ok(self.search(line, 0, true, deadline)?.is_some())
    }

    /// The leftmost-longest match starting at `from` or later, as `(start, end)`.
    pub fn find(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        self.find_by(line, from, None).ok().flatten()
    }

    /// As [`Matcher::find`], giving up after `deadline`.
    pub fn find_by(
        &self,
        line: &[u8],
        from: usize,
        deadline: Option<Instant>,
    ) -> std::result::Result<Option<(usize, usize)>, TimedOut> {
        self.search(line, from, false, deadline)
    }

    /// With `any`, stops at the first match seen instead of looking for the leftmost-longest.
    fn search(
        &self,
        line: &[u8],
        from: usize,
        any: bool,
        deadline: Option<Instant>,
    ) -> std::result::Result<Option<(usize, usize)>, TimedOut> {
        late(deadline)?;
        if from > line.len() {
            return Ok(None);
        }
        let (program, first) = match &self.0 {
            Engine::Fixed { needle, skip, fold } => {
                let at = |b: u8| if *fold { b.to_ascii_lowercase() } else { b };
                let n = needle.len();
                if n == 0 {
                    return Ok(Some((from, from)));
                }
                let mut i = from;
                while i + n <= line.len() {
                    if line[i..i + n].iter().zip(needle).all(|(&a, &b)| at(a) == b) {
                        return Ok(Some((i, i + n)));
                    }
                    i += skip[usize::from(at(line[i + n - 1]))];
                }
                return Ok(None);
            }
            Engine::Nfa { program, first } => (program, first),
        };
        // Most lines hold no byte a match could start with: nothing is set up for those.
        if first.as_ref().is_some_and(|f| !line[from..].iter().any(|&b| f.has(b))) {
            return Ok(None);
        }
        let threads = || Threads { list: Vec::new(), seen: vec![0; program.len()] };
        let (mut now, mut next) = (threads(), threads());
        let mut stack = Vec::new();
        let mut best: Option<(usize, usize)> = None;
        let (mut at, mut generation, mut steps) = (from, 1u64, 0u32);
        loop {
            if best.is_none() {
                if let (true, Some(first)) = (now.list.is_empty(), first) {
                    let Some(skip) = line[at..].iter().position(|&b| first.has(b)) else { break };
                    if skip > 0 {
                        at += skip;
                        generation += 1;
                    }
                }
                follow(program, &mut now, &mut stack, generation, 0, at, line, at);
            }
            if best.is_some() && now.list.is_empty() {
                break;
            }
            steps = steps.wrapping_add(1);
            if steps % 1024 == 0 {
                late(deadline)?;
            }
            generation += 1;
            for &(pc, start) in &now.list {
                match &program[pc] {
                    Inst::Match => {
                        if best.is_none_or(|(s, e)| start < s || (start == s && at > e)) {
                            best = Some((start, at));
                        }
                        if any {
                            return Ok(best);
                        }
                    }
                    Inst::Byte(set) => {
                        // A thread that starts after the best match cannot beat it.
                        let useful = best.is_none_or(|(s, _)| start <= s);
                        if useful && line.get(at).is_some_and(|&b| set.has(b)) {
                            let pc = pc + 1;
                            follow(
                                program, &mut next, &mut stack, generation, pc, start, line, at + 1,
                            );
                        }
                    }
                    _ => {}
                }
            }
            if at == line.len() {
                break;
            }
            now.list.clear();
            std::mem::swap(&mut now, &mut next);
            at += 1;
        }
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pattern: &str, line: &str) -> Option<(usize, usize)> {
        Matcher::new(pattern, false, false).unwrap().find(line.as_bytes(), 0)
    }

    #[test]
    fn syntax_and_leftmost_longest() {
        for (pattern, line, found) in [
            ("abc", "xxabcx", Some((2, 5))),
            ("a|ab|abc", "abcd", Some((0, 3))),
            ("b+", "abbbc", Some((1, 4))),
            ("^a.c$", "abc", Some((0, 3))),
            ("^b", "ab", None),
            ("a$", "ab", None),
            ("", "ab", Some((0, 0))),
            ("x*", "ab", Some((0, 0))),
            ("$", "ab", Some((2, 2))),
            (r"\d+\s\w+", "n 42 x_1!", Some((2, 8))),
            (r"\D\W\S", "a b", Some((0, 3))),
            (r"\bcat\b", "concat cat", Some((7, 10))),
            (r"\Bcat", "cat concat", Some((7, 10))),
            (r"\x41\.\[", "zA.[", Some((1, 4))),
            ("[a-c]+[^a-c]", "zzabcad", Some((2, 7))),
            ("[]a-]+", "x]-a]", Some((1, 5))),
            ("[[:digit:][:space:]]+", "a 1 2b", Some((1, 5))),
            (r"[\d_]+", "ab1_2", Some((2, 5))),
            ("(ab){2,3}", "ababababab", Some((0, 6))),
            ("a{2}", "a aa", Some((2, 4))),
            ("a{2,}", "aaaa", Some((0, 4))),
            ("a{,2}b", "aaab", Some((1, 4))),
            ("a{x}", "a{x}", Some((0, 4))),
            ("(?:a|)b*?c", "abbc", Some((0, 4))),
            ("é+", "xééy", Some((1, 5))),
            ("[éa]+", "xaéa", Some((1, 5))),
            ("(a*)*b", "aaab", Some((0, 4))),
        ] {
            assert_eq!(find(pattern, line), found, "{pattern:?} in {line:?}");
        }
    }

    #[test]
    fn case_folding_and_fixed_strings() {
        let m = Matcher::new("[^a]B", false, true).unwrap();
        assert!(m.is_match(b"xb") && !m.is_match(b"Ab"));
        let m = Matcher::new("A.b*", true, true).unwrap();
        assert_eq!(m.find(b"xxa.B*a.b*", 0), Some((2, 6)));
        assert_eq!(m.find(b"xxa.B*a.b*", 3), Some((6, 10)));
        assert!(!m.is_match(b"axbbb"));
        assert!(Matcher::new("", true, false).unwrap().is_match(b""));
    }

    #[test]
    fn refuses_what_it_cannot_run() {
        for bad in [
            "(", ")", "[a", "*a", "a**", "^*", r"a\", r"\q", r"\x4", "a{3,2}", "a{1001}",
            "(a{1000}){1000}", "((){1000}){1000}", "[z-a]", "[^é]", "(?=a)",
        ] {
            assert!(Matcher::new(bad, false, false).is_err(), "{bad}");
        }
        assert!(Matcher::new(&"(".repeat(4000), false, false).is_err());
    }

    #[test]
    fn no_catastrophic_backtracking() {
        let line = vec![b'a'; 20_000];
        for pattern in ["(a+)+b", "(a|a)*b", "(a|aa)+$x", "a?{1,30}b"] {
            let Ok(m) = Matcher::new(pattern, false, false) else { continue };
            assert!(!m.is_match(&line), "{pattern}");
        }
        let past = Matcher::new("(a+)+b", false, false).unwrap();
        assert_eq!(past.matches_by(&line, Some(Instant::now())), Err(TimedOut));
    }
}
