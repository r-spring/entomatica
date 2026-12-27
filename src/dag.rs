//! Deterministic order of a plan's steps (F66).
//!
//! Adapted from r-spring/entomatical (rev 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL v3):
//! `src/plan.ts` (`after` cycle check) and `src/workflow.ts` (slots). Rewritten in Rust
//! using Kahn's algorithm with a declaration-order heap and [`Dag::waves`].
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;

#[derive(Clone, Debug, Default)]
pub struct Task { pub id: String, pub after: Vec<String> }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Duplicate(String),
    SelfWait(String),
    Unknown { task: String, dep: String },
    Cycle(Vec<String>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Duplicate(id) => write!(f, "Step \"{id}\" is listed twice."),
            Error::SelfWait(id) => write!(f, "Step \"{id}\" waits for itself."),
            Error::Unknown { task, dep } => write!(f, "Step \"{task}\" waits for \"{dep}\", which is not a step of this plan."),
            Error::Cycle(path) => write!(f, "Steps wait for each other in a circle: {}.", path.join(" -> ")),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Debug)]
pub struct Dag {
    ids: Vec<String>,
    after: Vec<Vec<usize>>,
    order: Vec<usize>,
}

impl Dag {
    /// Checks the steps and orders them deterministically by dependency then declaration order.
    pub fn new(tasks: &[Task]) -> Result<Self, Error> {
        let n = tasks.len();
        let (mut ids, mut by_id) = (Vec::with_capacity(n), HashMap::with_capacity(n));
        for (i, t) in tasks.iter().enumerate() {
            if by_id.insert(t.id.clone(), i).is_some() { return Err(Error::Duplicate(t.id.clone())); }
            ids.push(t.id.clone());
        }
        let (mut after, mut dependents) = (Vec::with_capacity(n), vec![Vec::new(); n]);
        for (ti, t) in tasks.iter().enumerate() {
            let mut deps = Vec::with_capacity(t.after.len());
            for d in &t.after {
                if d == &t.id { return Err(Error::SelfWait(t.id.clone())); }
                let &i = by_id.get(d).ok_or_else(|| Error::Unknown { task: t.id.clone(), dep: d.clone() })?;
                if !deps.contains(&i) { deps.push(i); dependents[i].push(ti); }
            }
            after.push(deps);
        }
        let mut indeg: Vec<usize> = after.iter().map(Vec::len).collect();
        let mut heap: BinaryHeap<Reverse<usize>> = (0..n).filter(|&i| indeg[i] == 0).map(Reverse).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(Reverse(i)) = heap.pop() {
            order.push(i);
            for &t in &dependents[i] {
                indeg[t] -= 1;
                if indeg[t] == 0 { heap.push(Reverse(t)); }
            }
        }
        if order.len() < n {
            let start = (0..n).find(|&i| indeg[i] > 0).unwrap_or(0);
            let (mut trail, mut at) = (vec![start], start);
            loop {
                at = after[at].iter().copied().find(|&d| indeg[d] > 0).unwrap_or(start);
                if let Some(pos) = trail.iter().position(|&x| x == at) {
                    let mut path: Vec<String> = trail[pos..].iter().map(|&i| ids[i].clone()).collect();
                    path.push(ids[at].clone());
                    path.reverse();
                    return Err(Error::Cycle(path));
                }
                trail.push(at);
            }
        }
        Ok(Dag { ids, after, order })
    }

    pub fn len(&self) -> usize { self.ids.len() }
    pub fn is_empty(&self) -> bool { self.ids.is_empty() }
    pub fn order(&self) -> Vec<&str> { self.order.iter().map(|&i| self.ids[i].as_str()).collect() }

    /// Dry-run waves assuming equal step duration, at most `slots.max(1)` concurrent steps.
    pub fn waves(&self, slots: usize) -> Vec<Vec<&str>> {
        let (mut finished, mut left, mut out) = (vec![false; self.ids.len()], self.ids.len(), Vec::new());
        while left > 0 {
            let wave: Vec<usize> = self.order.iter().copied()
                .filter(|&i| !finished[i] && self.after[i].iter().all(|&d| finished[d])).take(slots.max(1)).collect();
            for &i in &wave { finished[i] = true; }
            left -= wave.len();
            out.push(wave.into_iter().map(|i| self.ids[i].as_str()).collect());
        }
        out
    }
}
