//! The order a plan's steps may run in, and which of them may start now (F66).
//!
//! A step waits for the steps named in its `after` list and for the named resources it needs
//! (`gpu`, `db`, `build`, ...). A resource has a capacity: 1 makes it an exclusive lock, more makes
//! it a counted one. Nothing here starts anything. [`Dag::ready`] says which steps the caller may
//! launch, and [`Dag::waves`] previews a whole run as waves of steps that could run side by side.
//! The order is deterministic: ties are broken by the order the steps were declared in.
//!
//! Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
//! r-spring/entomatical, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
//! its LICENSE file): src/plan.ts (the `after` cycle check of
//! validatePlanFile) and src/workflow.ts (named resource claims and slots).
//! Changed: written in Rust as a standalone scheduler; the depth-first cycle walk became Kahn's
//! algorithm with a declaration-order heap, resources gained counted capacities, and the ready set
//! and dry-run waves are computed here instead of by the board's run loop.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::fmt;

/// One step to schedule: its id, the ids it waits for, and the resources it needs. A resource
/// named twice needs two units of it.
#[derive(Clone, Debug, Default)]
pub struct Task {
    pub id: String,
    pub after: Vec<String>,
    pub needs: Vec<String>,
}

/// Why a set of steps cannot be scheduled.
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
            Error::Unknown { task, dep } => {
                write!(f, "Step \"{task}\" waits for \"{dep}\", which is not a step of this plan.")
            }
            Error::Cycle(path) => {
                write!(f, "Steps wait for each other in a circle: {}.", path.join(" -> "))
            }
            Error::UnknownResource { task, resource } => {
                write!(f, "Step \"{task}\" needs resource \"{resource}\", which has no capacity.")
            }
            Error::OverCapacity { task, resource, need, capacity } => write!(
                f,
                "Step \"{task}\" needs {need} of resource \"{resource}\", which has only {capacity}, so it could never start."
            ),
        }
    }
}

impl std::error::Error for Error {}

/// Why a step whose dependencies are done is not in the launch list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait<'a> {
    /// A resource it needs is held up to its capacity.
    Resource(&'a str),
    /// Every running slot is taken.
    Slots,
}

/// What may start now. `launch` is in deterministic order and fits together: launching all of it
/// at once stays within every capacity and the slot limit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ready<'a> {
    pub launch: Vec<&'a str>,
    pub waiting: Vec<(&'a str, Wait<'a>)>,
}

/// A checked, acyclic set of steps.
#[derive(Clone, Debug)]
pub struct Dag {
    ids: Vec<String>,
    /// Indices into `ids`, sorted by id, for lookups by name.
    by_id: Vec<usize>,
    after: Vec<Vec<usize>>,
    needs: Vec<Vec<(usize, u32)>>,
    resources: Vec<String>,
    capacity: Vec<u32>,
    order: Vec<usize>,
}

fn find(names: &[String], sorted: &[usize], name: &str) -> Option<usize> {
    sorted.binary_search_by(|&i| names[i].as_str().cmp(name)).ok().map(|at| sorted[at])
}

impl Dag {
    /// Checks the steps and orders them. Every resource a step needs must have a capacity of at
    /// least what the step needs.
    pub fn new(tasks: &[Task], capacities: &BTreeMap<String, u32>) -> Result<Self, Error> {
        let n = tasks.len();
        let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let mut by_id: Vec<usize> = (0..n).collect();
        by_id.sort_by(|&a, &b| ids[a].cmp(&ids[b]));
        if let Some(w) = by_id.windows(2).find(|w| ids[w[0]] == ids[w[1]]) {
            return Err(Error::Duplicate(ids[w[1]].clone()));
        }
        let resources: Vec<String> = capacities.keys().cloned().collect();
        let capacity: Vec<u32> = capacities.values().copied().collect();
        let mut after = Vec::with_capacity(n);
        let mut needs = Vec::with_capacity(n);
        for t in tasks {
            let mut deps = Vec::with_capacity(t.after.len());
            for d in &t.after {
                if *d == t.id {
                    return Err(Error::SelfWait(t.id.clone()));
                }
                let i = find(&ids, &by_id, d)
                    .ok_or_else(|| Error::Unknown { task: t.id.clone(), dep: d.clone() })?;
                if !deps.contains(&i) {
                    deps.push(i);
                }
            }
            let mut held: Vec<(usize, u32)> = Vec::new();
            for r in &t.needs {
                let at = resources.binary_search(r).map_err(|_| Error::UnknownResource {
                    task: t.id.clone(),
                    resource: r.clone(),
                })?;
                match held.iter_mut().find(|(idx, _)| *idx == at) {
                    Some((_, count)) => *count = count.saturating_add(1),
                    None => held.push((at, 1)),
                }
            }
            for &(at, need) in &held {
                if need > capacity[at] {
                    return Err(Error::OverCapacity {
                        task: t.id.clone(),
                        resource: resources[at].clone(),
                        need,
                        capacity: capacity[at],
                    });
                }
            }
            after.push(deps);
            needs.push(held);
        }
        // Kahn's algorithm. The heap hands out the lowest declared index first.
        let mut indeg: Vec<usize> = after.iter().map(Vec::len).collect();
        let mut dependents = vec![Vec::new(); n];
        for (t, deps) in after.iter().enumerate() {
            for &d in deps {
                dependents[d].push(t);
            }
        }
        let mut heap: BinaryHeap<Reverse<usize>> =
            (0..n).filter(|&i| indeg[i] == 0).map(Reverse).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(Reverse(i)) = heap.pop() {
            order.push(i);
            for &t in &dependents[i] {
                indeg[t] -= 1;
                if indeg[t] == 0 {
                    heap.push(Reverse(t));
                }
            }
        }
        if order.len() < n {
            // Every step left over waits for another step left over, so following `after` edges
            // from the lowest one must come back around.
            let start = (0..n).find(|&i| indeg[i] > 0).unwrap_or(0);
            let mut trail = vec![start];
            let mut at = start;
            loop {
                at = after[at].iter().copied().find(|&d| indeg[d] > 0).unwrap_or(start);
                if let Some(pos) = trail.iter().position(|&x| x == at) {
                    let mut path: Vec<String> = trail[pos..].iter().map(|&i| ids[i].clone()).collect();
                    path.push(ids[at].clone());
                    // Show it in the direction the work flows: dependency first.
                    path.reverse();
                    return Err(Error::Cycle(path));
                }
                trail.push(at);
            }
        }
        Ok(Dag { ids, by_id, after, needs, resources, capacity, order })
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Every step, dependencies before the steps that wait for them.
    pub fn order(&self) -> Vec<&str> {
        self.order.iter().map(|&i| self.ids[i].as_str()).collect()
    }

    fn index(&self, id: &str) -> Option<usize> {
        find(&self.ids, &self.by_id, id)
    }

    /// Which steps may start now. `done` and `running` name steps; `held` is units of resources
    /// held outside these steps (another run, a manual lock); `slots` is how many steps may run at
    /// once, counting those already running. Unknown names in `done` are ignored; every name in
    /// `running` takes a slot.
    pub fn ready(
        &self,
        done: &[&str],
        running: &[&str],
        held: &BTreeMap<String, u32>,
        slots: usize,
    ) -> Ready<'_> {
        let n = self.ids.len();
        let mut finished = vec![false; n];
        let mut busy = vec![false; n];
        for d in done {
            if let Some(i) = self.index(d) {
                finished[i] = true;
            }
        }
        let mut used: Vec<u32> = self
            .resources
            .iter()
            .map(|r| held.get(r).copied().unwrap_or(0))
            .collect();
        let mut running_slots = 0usize;
        for r in running {
            match self.index(r) {
                Some(i) if busy[i] => continue,
                Some(i) => {
                    busy[i] = true;
                    for &(at, count) in &self.needs[i] {
                        used[at] = used[at].saturating_add(count);
                    }
                    running_slots += 1;
                }
                None => running_slots += 1,
            }
        }
        let free = slots.saturating_sub(running_slots);
        self.admit(&finished, &busy, &mut used, free)
    }

    fn admit(&self, finished: &[bool], busy: &[bool], used: &mut [u32], mut free: usize) -> Ready<'_> {
        let mut out = Ready::default();
        for &i in &self.order {
            if finished[i] || busy[i] || !self.after[i].iter().all(|&d| finished[d]) {
                continue;
            }
            let id = self.ids[i].as_str();
            let short = self.needs[i]
                .iter()
                .copied()
                .find(|&(at, need)| used[at].saturating_add(need) > self.capacity[at]);
            if let Some((at, _)) = short {
                out.waiting.push((id, Wait::Resource(self.resources[at].as_str())));
            } else if free == 0 {
                out.waiting.push((id, Wait::Slots));
            } else {
                for &(at, count) in &self.needs[i] {
                    used[at] += count;
                }
                free -= 1;
                out.launch.push(id);
            }
        }
        out
    }

    /// A dry run: the waves the whole plan would run in if every step took the same time, with at
    /// most `slots` steps at once (at least 1) and every resource free at the start.
    pub fn waves(&self, slots: usize) -> Vec<Vec<&str>> {
        let n = self.ids.len();
        let mut finished = vec![false; n];
        let busy = vec![false; n];
        let mut left = n;
        let mut out = Vec::new();
        while left > 0 {
            let mut used = vec![0u32; self.resources.len()];
            let wave = self.admit(&finished, &busy, &mut used, slots.max(1)).launch;
            if wave.is_empty() {
                break; // Cannot happen for a checked Dag; guards against looping forever.
            }
            for id in &wave {
                if let Some(i) = self.index(id) {
                    finished[i] = true;
                }
            }
            left -= wave.len();
            out.push(wave);
        }
        out
    }
}
