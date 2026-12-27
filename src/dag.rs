//! Deterministic plan-step DAG scheduler with counted resource capacities (F66).
//!
//! Adapted from r-spring/entomatical (rev 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL v3):
//! `src/plan.ts` (`after` cycle check) and `src/workflow.ts` (resource claims/slots). Rewritten
//! in Rust using Kahn's algorithm with a declaration-order heap, [`Dag::ready`], and [`Dag::waves`].
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::fmt;

#[derive(Clone, Debug, Default)]
pub struct Task { pub id: String, pub after: Vec<String>, pub needs: Vec<String> }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Duplicate(String),
    SelfWait(String),
    Unknown { task: String, dep: String },
    Cycle(Vec<String>),
    UnknownResource { task: String, resource: String },
    OverCapacity { task: String, resource: String, need: u32, capacity: u32 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Duplicate(id) => write!(f, "Step \"{id}\" is listed twice."),
            Error::SelfWait(id) => write!(f, "Step \"{id}\" waits for itself."),
            Error::Unknown { task, dep } => write!(f, "Step \"{task}\" waits for \"{dep}\", which is not a step of this plan."),
            Error::Cycle(path) => write!(f, "Steps wait for each other in a circle: {}.", path.join(" -> ")),
            Error::UnknownResource { task, resource } => write!(f, "Step \"{task}\" needs resource \"{resource}\", which has no capacity."),
            Error::OverCapacity { task, resource, need, capacity } => write!(
                f, "Step \"{task}\" needs {need} of resource \"{resource}\", which has only {capacity}, so it could never start."
            ),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait<'a> { Resource(&'a str), Slots }

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ready<'a> { pub launch: Vec<&'a str>, pub waiting: Vec<(&'a str, Wait<'a>)> }

#[derive(Clone, Debug)]
pub struct Dag {
    ids: Vec<String>,
    by_id: HashMap<String, usize>,
    after: Vec<Vec<usize>>,
    needs: Vec<Vec<(usize, u32)>>,
    resources: Vec<String>,
    capacity: Vec<u32>,
    order: Vec<usize>,
}

impl Dag {
    /// Checks the steps and orders them deterministically by dependency then declaration order.
    pub fn new(tasks: &[Task], capacities: &BTreeMap<String, u32>) -> Result<Self, Error> {
        let n = tasks.len();
        let (mut ids, mut by_id) = (Vec::with_capacity(n), HashMap::with_capacity(n));
        for (i, t) in tasks.iter().enumerate() {
            if by_id.insert(t.id.clone(), i).is_some() { return Err(Error::Duplicate(t.id.clone())); }
            ids.push(t.id.clone());
        }
        let resources: Vec<String> = capacities.keys().cloned().collect();
        let capacity: Vec<u32> = capacities.values().copied().collect();
        let (mut after, mut needs, mut dependents) = (Vec::with_capacity(n), Vec::with_capacity(n), vec![Vec::new(); n]);
        for (ti, t) in tasks.iter().enumerate() {
            let mut deps = Vec::with_capacity(t.after.len());
            for d in &t.after {
                if d == &t.id { return Err(Error::SelfWait(t.id.clone())); }
                let &i = by_id.get(d).ok_or_else(|| Error::Unknown { task: t.id.clone(), dep: d.clone() })?;
                if !deps.contains(&i) { deps.push(i); dependents[i].push(ti); }
            }
            let mut held: Vec<(usize, u32)> = Vec::new();
            for r in &t.needs {
                let at = resources.binary_search(r).map_err(|_| Error::UnknownResource { task: t.id.clone(), resource: r.clone() })?;
                match held.iter_mut().find(|(idx, _)| *idx == at) {
                    Some((_, count)) => *count = count.saturating_add(1),
                    None => held.push((at, 1)),
                }
            }
            for &(at, need) in &held {
                if need > capacity[at] {
                    return Err(Error::OverCapacity { task: t.id.clone(), resource: resources[at].clone(), need, capacity: capacity[at] });
                }
            }
            after.push(deps);
            needs.push(held);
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
        Ok(Dag { ids, by_id, after, needs, resources, capacity, order })
    }

    pub fn len(&self) -> usize { self.ids.len() }
    pub fn is_empty(&self) -> bool { self.ids.is_empty() }
    pub fn order(&self) -> Vec<&str> { self.order.iter().map(|&i| self.ids[i].as_str()).collect() }

    /// Which steps may start now given `done`, `running`, external `held` locks, and `slots`.
    pub fn ready(&self, done: &[&str], running: &[&str], held: &BTreeMap<String, u32>, slots: usize) -> Ready<'_> {
        let (mut finished, mut busy) = (vec![false; self.ids.len()], vec![false; self.ids.len()]);
        for &d in done { if let Some(&i) = self.by_id.get(d) { finished[i] = true; } }
        let mut used: Vec<u32> = self.resources.iter().map(|r| held.get(r).copied().unwrap_or(0)).collect();
        let mut running_slots = 0usize;
        for &r in running {
            match self.by_id.get(r) {
                Some(&i) if busy[i] => continue,
                Some(&i) => {
                    busy[i] = true;
                    for &(at, count) in &self.needs[i] { used[at] = used[at].saturating_add(count); }
                    running_slots += 1;
                }
                None => running_slots += 1,
            }
        }
        let (launch, waiting) = self.admit_indices(&finished, &busy, &mut used, slots.saturating_sub(running_slots));
        Ready {
            launch: launch.into_iter().map(|i| self.ids[i].as_str()).collect(),
            waiting: waiting.into_iter().map(|(i, w)| (self.ids[i].as_str(), w)).collect(),
        }
    }

    fn admit_indices(&self, finished: &[bool], busy: &[bool], used: &mut [u32], mut free: usize) -> (Vec<usize>, Vec<(usize, Wait<'_>)>) {
        let (mut launch, mut waiting) = (Vec::new(), Vec::new());
        let mut reserved = vec![false; self.resources.len()];
        for &i in &self.order {
            if finished[i] || busy[i] || !self.after[i].iter().all(|&d| finished[d]) { continue; }
            let short = self.needs[i].iter().copied()
                .find(|&(at, need)| reserved[at] || used[at].checked_add(need).is_none_or(|sum| sum > self.capacity[at]));
            if let Some((at, _)) = short {
                for &(r, need) in &self.needs[i] {
                    if need > 1 && used[r].checked_add(need).is_none_or(|sum| sum > self.capacity[r]) {
                        reserved[r] = true;
                    }
                }
                waiting.push((i, Wait::Resource(self.resources[at].as_str())));
            } else if free == 0 {
                waiting.push((i, Wait::Slots));
            } else {
                for &(at, count) in &self.needs[i] { used[at] += count; }
                free -= 1;
                launch.push(i);
            }
        }
        (launch, waiting)
    }

    /// Dry-run waves assuming equal step duration, at most `slots.max(1)` concurrent steps.
    pub fn waves(&self, slots: usize) -> Vec<Vec<&str>> {
        let (mut finished, busy) = (vec![false; self.ids.len()], vec![false; self.ids.len()]);
        let (mut left, mut out) = (self.ids.len(), Vec::new());
        while left > 0 {
            let mut used = vec![0u32; self.resources.len()];
            let (wave, _) = self.admit_indices(&finished, &busy, &mut used, slots.max(1));
            if wave.is_empty() { break; }
            for &i in &wave { finished[i] = true; }
            left -= wave.len();
            out.push(wave.into_iter().map(|i| self.ids[i].as_str()).collect());
        }
        out
    }
}
