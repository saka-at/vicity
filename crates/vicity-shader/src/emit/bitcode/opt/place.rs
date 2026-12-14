//! [`PLACE`]: copies of one computation that the console's compiler left under each side of a
//! branch, and that a join then takes, computed once above the branch. Its jump threading
//! copies a path's arithmetic into every path (one compute program of the title has some 4,000
//! blocks, a few hundred loop exits back to a dozen headers, and the same index arithmetic again
//! under each branch). The console keeps each copy's inputs in registers of its own; translated,
//! the host's compiler holds the inputs of both copies across every block in between, runs out
//! of scalar registers, then of vector registers, and spills.
//!
//! Three steps, then the module's own merges:
//! - Up: each pure instruction goes to the lowest block that computes one of its operands (the
//!   earliest place it can be), if that block is in the same innermost loop. Equal instructions
//!   of sibling branches then stand in one block.
//! - Sets: the instructions that went up to one block with one operation of the same operands
//!   (an operand read through the first of its own set) are a set. A set is wanted if a join
//!   takes two of its instructions (from two sides), or a wanted set reads it. A wanted set of
//!   two or more stays together if each operand of it that is an instruction did not go up
//!   (and is no join: a set that reads one stays apart) or is one of a set that stays
//!   together, and the lowest block of those operands' places is above the old block of each
//!   of its instructions and in the same innermost loop. It then stands in that block, after
//!   what was there, for [`super::REUSE`] to make it one value (the join's operands are then
//!   one value and it folds). Every other instruction goes back to its block, in its old
//!   order: a module where no set stays together is left as it was.
//! - Down: the value a set became goes to the lowest block, on the way from the common
//!   dominator of its uses up to where it is, that is in the fewest loops, and into no loop it
//!   was not in.
//!
//! Exact: an instruction moved is one whose result is a function of its operands alone (no
//! memory, no lanes, no trap: integer and float arithmetic but integer division and remainder
//! and shifts by anything but a constant below the width, compares, selects, casts but float
//! to integer, field reads, and the DXIL math operations of one lane), so it gives the same
//! value wherever it is computed from the same operand values. Every place it goes is below the
//! final places of all its operands and above the final places of every use (a join's value
//! counts as a use at the end of the block it comes from, a branch's condition at the end of
//! its block): a set stays together only in a block above each of its instructions' old blocks
//! and below its operands', and its readers that stay together go to the lowest of their
//! operands' blocks, at or below it; Down moves a value only towards the common dominator of
//! its uses. On any run, after the last time such a place P was passed before a use, no
//! operand is computed again before that use. An operand computed in P itself comes before the
//! instruction there. One computed in a block D strictly above P: P is then not above D, so
//! some path from the entry reaches D without passing P, and with the run from D on it would
//! reach the use without passing P, which P being above the use rules out. So the use reads the
//! same function of the operand values the instruction read before; that those are the values
//! they were follows in the order the instructions read each other, from the joins and the
//! instructions that do not move (in loops too: no operand of an earlier round can be read). An
//! instruction run on a path it did not run on before computes a value nothing there reads.
//!
//! Operands of the operations that read other lanes (quad and wave operations but the
//! first-lane read, derivatives, samples with implicit derivatives, calls not known) are not
//! moved, so that those operations read them as computed where they were. What a lane that
//! runs such an operation reads of another lane that runs it is exact by the argument above,
//! moved or not. What a lane out of EXEC there holds (`quad_lanes` reads such lanes where it
//! must) DXIL leaves to the host, here as before: a join an operation of other lanes reads may
//! still fold to one value computed above, as [`super::REUSE`] makes an operand one with an
//! equal value above it without this bit. Not moving those operands is not what makes the
//! result exact: it keeps what the host gives such lanes closer to what it gave before.

use super::{Effect, Module, Tree};
use crate::emit::bitcode::{Bin, Cast, Op, Term, V, for_each_operand};

/// Nothing (a block outside every loop, a value not placed).
const NONE: usize = usize::MAX;

/// The loops of a module's reached blocks (natural loops; the module is reducible).
struct Loops {
    /// Per block: the header of the innermost loop it is in.
    inner: Vec<usize>,
    /// Per header: the header of the loop around it.
    parent: Vec<usize>,
    /// Per block: how many loops it is in.
    depth: Vec<u32>,
}

impl Loops {
    /// Whether the loop with header `h` holds block `b`.
    fn holds(&self, h: usize, b: usize) -> bool {
        let mut at = self.inner[b];
        while at != NONE {
            if at == h {
                return true;
            }
            at = self.parent[at];
        }
        false
    }

    /// Whether every loop block `to` is in holds block `from`.
    fn within(&self, to: usize, from: usize) -> bool {
        self.inner[to] == NONE || self.holds(self.inner[to], from)
    }
}

/// The dominator tree's parent links, depths and walks.
struct Doms {
    idom: Vec<usize>,
    depth: Vec<u32>,
}

impl Doms {
    fn new(tree: &Tree, n: usize) -> Self {
        let mut idom = vec![NONE; n];
        let mut depth = vec![0u32; n];
        if let Some(&root) = tree.order.first() {
            idom[root] = root;
        }
        for &b in &tree.order {
            for &c in &tree.children[b] {
                idom[c] = b;
                depth[c] = depth[b] + 1;
            }
        }
        Doms { idom, depth }
    }

    /// The lowest block above both `a` and `b` (both reached).
    fn common(&self, mut a: usize, mut b: usize) -> usize {
        while a != b {
            if self.depth[a] >= self.depth[b] {
                a = self.idom[a];
            } else {
                b = self.idom[b];
            }
        }
        a
    }

    /// Whether `a` is above `b` or is `b` (both reached).
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        while self.depth[b] > self.depth[a] {
            b = self.idom[b];
        }
        a == b
    }
}

impl Module {
    fn loops(&self, tree: &Tree, doms: &Doms) -> Loops {
        let n = self.blocks.len();
        let mut inner = vec![NONE; n];
        let mut parent = vec![NONE; n];
        let mut seen = vec![usize::MAX; n];
        // Inner headers first: a header is below the headers of the loops around it.
        for &h in tree.order.iter().rev() {
            let latches: Vec<usize> =
                tree.preds[h].iter().copied().filter(|&p| doms.dominates(h, p)).collect();
            if latches.is_empty() {
                continue;
            }
            let mut stack = latches;
            seen[h] = h;
            if inner[h] == NONE {
                inner[h] = h;
            }
            while let Some(b) = stack.pop() {
                if seen[b] == h {
                    continue;
                }
                seen[b] = h;
                if inner[b] == NONE {
                    inner[b] = h;
                } else {
                    // A block of an inner loop: that loop, or the outermost one known
                    // around it, is in this one.
                    let mut top = inner[b];
                    while parent[top] != NONE {
                        top = parent[top];
                    }
                    if top != h {
                        parent[top] = h;
                    }
                }
                stack.extend(tree.preds[b].iter().copied());
            }
        }
        let mut depth = vec![0u32; n];
        for &b in &tree.order {
            let mut at = inner[b];
            while at != NONE {
                depth[b] += 1;
                at = parent[at];
            }
        }
        Loops { inner, parent, depth }
    }

    /// Whether instruction `i` may be computed anywhere its operands are: see the module
    /// comment.
    fn movable(&self, effects: &[Effect], i: u32) -> bool {
        let inst = &self.insts[i as usize];
        match &inst.op {
            Op::Bin(op, _, count) => match op {
                Bin::UDiv | Bin::URem => false,
                // Signed division, or a float one (`fdiv`, no trap).
                Bin::SDiv => self.int_bits(inst.ty).is_none(),
                Bin::Shl | Bin::LShr | Bin::AShr => matches!(
                    (self.int_bits(inst.ty), self.int_k(*count)),
                    (Some(w), Some((_, k))) if k < u64::from(w)
                ),
                _ => true,
            },
            Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Cast(c, _) => !matches!(c, Cast::FpToUi | Cast::FpToSi),
            Op::Call(f, args) => {
                effects[*f as usize] == Effect::Pure && self.one_lane_math(*f, args)
            }
            _ => false,
        }
    }

    /// A DXIL math operation of one lane: the unary, binary, tertiary and dot operations
    /// but the derivatives and the division, and the f16 conversions.
    fn one_lane_math(&self, f: u32, args: &[V]) -> bool {
        let Some(name) = self.funcs[f as usize].name.strip_prefix("dx.op.") else {
            return false;
        };
        let family = name.split('.').next().unwrap_or(name);
        let opcode = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
        matches!(
            family,
            "unary"
                | "binary"
                | "tertiary"
                | "quaternary"
                | "dot2"
                | "dot3"
                | "dot4"
                | "legacyF16ToF32"
                | "legacyF32ToF16"
        ) && matches!(opcode, Some(6..=42 | 44..=56 | 130 | 131))
    }

    /// Whether a call reads its operands in its own lane alone (else they stay where they
    /// are, see the module comment).
    fn reads_own_lane(&self, f: u32, args: &[V]) -> bool {
        let Some(name) = self.funcs[f as usize].name.strip_prefix("dx.op.") else {
            return false;
        };
        self.one_lane_math(f, args)
            || matches!(
                name.split('.').next().unwrap_or(name),
                "bufferLoad"
                    | "bufferStore"
                    | "rawBufferLoad"
                    | "rawBufferStore"
                    | "textureLoad"
                    | "textureStore"
                    | "sampleLevel"
                    | "sampleCmpLevelZero"
                    | "textureGather"
                    | "textureGatherCmp"
                    | "cbufferLoadLegacy"
                    | "createHandleFromHeap"
                    | "createHandleFromBinding"
                    | "annotateHandle"
                    | "atomicBinOp"
                    | "atomicCompareExchange"
                    | "waveReadLaneFirst"
                    | "storeOutput"
                    | "bufferUpdateCounter"
                    | "getDimensions"
            )
    }

    /// The block each instruction of a reached block is in.
    fn blocks_of(&self, tree: &Tree) -> Vec<usize> {
        let mut at = vec![NONE; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                at[i as usize] = b;
            }
        }
        at
    }

    /// Per instruction, whether it must stay where it is: an operand of an operation that
    /// reads other lanes.
    fn pinned(&self, tree: &Tree) -> Vec<bool> {
        let mut stays = vec![false; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && !self.reads_own_lane(*f, args)
                {
                    for &v in args {
                        if let V::Inst(d) = v {
                            stays[d as usize] = true;
                        }
                    }
                }
            }
        }
        stays
    }

    /// Up: see the module comment. Returns whether an instruction moved.
    fn place_up(&mut self, tree: &Tree, doms: &Doms, loops: &Loops) -> bool {
        let effects = self.effects();
        let stays = self.pinned(tree);
        let mut at = self.blocks_of(tree);
        let mut moved = false;
        for &b in &tree.order[1..] {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                let mut to = NONE;
                let mut ok = !stays[i as usize] && self.movable(&effects, i);
                if ok {
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if let V::Inst(d) = v {
                            let db = at[d as usize];
                            if db == NONE {
                                ok = false;
                            } else if to == NONE || doms.depth[db] > doms.depth[to] {
                                to = db;
                            }
                        }
                    });
                }
                if ok && to != NONE && to != b && loops.inner[to] == loops.inner[b] {
                    // After everything there: its operands and what came up before it.
                    self.blocks[to].body.push(i);
                    at[i as usize] = to;
                    moved = true;
                } else {
                    kept.push(i);
                }
            }
            self.blocks[b].body = kept;
        }
        moved
    }

    /// Up, the sets, and every instruction of no set that stays together back where it was:
    /// see the module comment. Returns, per instruction, whether it is in a set that stays
    /// together (none: no set does, and the module is as it was).
    pub(super) fn place_merged(&mut self) -> Option<Vec<bool>> {
        if self.blocks.len() < 2 {
            return None;
        }
        let n = self.insts.len();
        let tree = self.dominator_tree();
        let doms = Doms::new(&tree, self.blocks.len());
        let loops = self.loops(&tree, &doms);
        let (mut was_in, mut was_at) = (vec![NONE; n], vec![0usize; n]);
        for &b in &tree.order {
            for (k, &i) in self.blocks[b].body.iter().enumerate() {
                (was_in[i as usize], was_at[i as usize]) = (b, k);
            }
        }
        if !self.place_up(&tree, &doms, &loops) {
            return None;
        }
        // The sets: the instructions that went up to one block, with one operation of the
        // same operands, each operand read through the first instruction of its own set.
        let key = |m: &Module, i: u32, first: &[u32]| {
            let inst = &m.insts[i as usize];
            let of = |v: V| match v {
                V::Inst(d) => V::Inst(first[d as usize]),
                v => v,
            };
            let (tag, sub, args): (u8, u32, Vec<V>) = match &inst.op {
                Op::Bin(op, a, b) => (0, *op as u32, vec![of(*a), of(*b)]),
                Op::Cast(c, v) => (1, *c as u32, vec![of(*v)]),
                Op::Cmp(p, a, b) => (2, u32::from(*p), vec![of(*a), of(*b)]),
                Op::Select(c, t, f) => (3, 0, vec![of(*c), of(*t), of(*f)]),
                Op::Extract(v, k) => (4, *k, vec![of(*v)]),
                Op::Call(f, args) => (5, *f, args.iter().map(|&a| of(a)).collect()),
                // Not moved (`movable`): a set of its own.
                _ => (6, i, Vec::new()),
            };
            (inst.ty, tag, sub, args)
        };
        let mut first: Vec<u32> = (0..n as u32).collect();
        let mut set_of = vec![usize::MAX; n];
        let mut sets: Vec<Vec<u32>> = Vec::new();
        let mut known = std::collections::HashMap::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if was_in[i as usize] == b {
                    continue;
                }
                let s = *known.entry((b, key(self, i, &first))).or_insert_with(|| {
                    sets.push(Vec::new());
                    sets.len() - 1
                });
                first[i as usize] = sets[s].first().copied().unwrap_or(i);
                sets[s].push(i);
                set_of[i as usize] = s;
            }
        }
        // The sets a join takes two or more instructions of, and what they read, transitively.
        let mut wanted = vec![false; sets.len()];
        let mut work = Vec::new();
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                let Op::Phi(incoming) = &self.insts[p as usize].op else { continue };
                let mut met: Vec<(usize, u32)> = incoming
                    .iter()
                    .filter_map(|&(v, _)| match v {
                        V::Inst(d) if set_of[d as usize] != usize::MAX => {
                            Some((set_of[d as usize], d))
                        }
                        _ => None,
                    })
                    .collect();
                met.sort_unstable();
                met.dedup();
                for w in met.windows(2) {
                    if w[0].0 == w[1].0 && !wanted[w[0].0] {
                        wanted[w[0].0] = true;
                        work.push(w[0].0);
                    }
                }
            }
        }
        while let Some(s) = work.pop() {
            for &j in &sets[s] {
                for_each_operand(&self.insts[j as usize].op, |v| {
                    if let V::Inst(d) = v {
                        let t = set_of[d as usize];
                        if t != usize::MAX && !wanted[t] {
                            wanted[t] = true;
                            work.push(t);
                        }
                    }
                });
            }
        }
        // Where each set that stays together goes: the lowest block of its operands' final
        // places, if that is above each of its instructions' blocks and in the same innermost
        // loop, and its operands each did not go up (and are no join) or are in a set that stays
        // together.
        let mut fin = was_in.clone();
        let mut keep = vec![false; sets.len()];
        let mut done = vec![false; sets.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let s = set_of[i as usize];
                if s == usize::MAX || done[s] {
                    continue;
                }
                // Its operands come before it: their sets are decided.
                done[s] = true;
                if sets[s].len() < 2 || !wanted[s] {
                    continue;
                }
                let mut ok = true;
                for &j in &sets[s] {
                    for_each_operand(&self.insts[j as usize].op, |v| {
                        if let V::Inst(d) = v {
                            let t = set_of[d as usize];
                            ok &= t == usize::MAX || keep[t];
                        }
                    });
                }
                let mut to = NONE;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(d) = v {
                        let db = fin[d as usize];
                        if db == NONE {
                            ok = false;
                        } else if to == NONE || doms.depth[db] > doms.depth[to] {
                            to = db;
                        }
                    }
                });
                ok &= to != NONE;
                for &j in &sets[s] {
                    let w = was_in[j as usize];
                    ok = ok && doms.dominates(to, w) && loops.inner[to] == loops.inner[w];
                }
                if ok {
                    keep[s] = true;
                    for &j in &sets[s] {
                        fin[j as usize] = to;
                    }
                }
            }
        }
        let any = keep.contains(&true);
        // Each block: its own instructions in their old order, then those of the sets that come
        // to it, in the order they stand now (operands first).
        let mut mine: Vec<Vec<(usize, u32)>> = vec![Vec::new(); self.blocks.len()];
        let mut come: Vec<Vec<u32>> = vec![Vec::new(); self.blocks.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let (w, f) = (was_in[i as usize], fin[i as usize]);
                if f == w {
                    mine[w].push((was_at[i as usize], i));
                } else {
                    come[f].push(i);
                }
            }
        }
        for &b in &tree.order {
            mine[b].sort_unstable();
            let body = mine[b].iter().map(|&(_, i)| i).chain(come[b].iter().copied()).collect();
            self.blocks[b].body = body;
        }
        if !any {
            return None;
        }
        let mut together = vec![false; n];
        for (s, set) in sets.iter().enumerate() {
            for &j in set {
                together[j as usize] = keep[s];
            }
        }
        Some(together)
    }

    /// Down, of the instructions `only` names: see the module comment. Returns whether one
    /// moved.
    pub(super) fn place_down(&mut self, only: &[bool]) -> bool {
        let n = self.blocks.len();
        let effects = self.effects();
        let tree = self.dominator_tree();
        let doms = Doms::new(&tree, n);
        let loops = self.loops(&tree, &doms);
        let stays = self.pinned(&tree);
        let mut at = self.blocks_of(&tree);
        // Per instruction: the instructions that read it, and the blocks that read it at
        // their end (a join's value from that block, a branch's condition).
        let mut readers: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        let mut ends: Vec<Vec<usize>> = vec![Vec::new(); self.insts.len()];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for &(v, from) in incoming {
                        if let V::Inst(d) = v {
                            ends[d as usize].push(from);
                        }
                    }
                }
            }
            for &i in &self.blocks[b].body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(d) = v {
                        readers[d as usize].push(i);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = self.blocks[b].term {
                ends[c as usize].push(b);
            }
        }
        // Per block: what came down to it, the last first.
        let mut front: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut moved = false;
        // Blocks from the bottom, instructions from the end: every reader has its new place
        // before what it reads looks for its own.
        for &b in tree.order.iter().rev() {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for &i in body.iter().rev() {
                let mut low = NONE;
                let mut ok = only.get(i as usize).copied().unwrap_or(false)
                    && !stays[i as usize]
                    && self.movable(&effects, i);
                if ok {
                    let read_in = readers[i as usize].iter().map(|&r| at[r as usize]);
                    for u in ends[i as usize].iter().copied().chain(read_in) {
                        // A use in a block nothing reaches (a join's value from one).
                        if u >= n || doms.idom[u] == NONE {
                            ok = false;
                            break;
                        }
                        low = if low == NONE { u } else { doms.common(low, u) };
                    }
                }
                if !ok || low == NONE || low == b || !doms.dominates(b, low) {
                    kept.push(i);
                    continue;
                }
                // From there up to the old place: the lowest block in the fewest loops, of
                // those in no loop the old place is not in (the old place is one).
                let (mut best, mut fewest) = (NONE, u32::MAX);
                let mut walk = low;
                while walk != b {
                    if loops.within(walk, b) && loops.depth[walk] < fewest {
                        (best, fewest) = (walk, loops.depth[walk]);
                    }
                    walk = doms.idom[walk];
                }
                if best == NONE || loops.depth[b] < fewest {
                    best = b;
                }
                if best == b {
                    kept.push(i);
                    continue;
                }
                // That block is done: first there, before its readers and before what came
                // down to it before.
                front[best].push(i);
                at[i as usize] = best;
                moved = true;
            }
            kept.reverse();
            self.blocks[b].body = kept;
        }
        for (b, came) in front.into_iter().enumerate() {
            if !came.is_empty() {
                let rest = std::mem::take(&mut self.blocks[b].body);
                self.blocks[b].body = came.into_iter().rev().chain(rest).collect();
            }
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ALL, PLACE};
    use super::*;
    use crate::emit::bitcode::{Attr, Ty, pred};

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

    /// Kinds of instruction [`Gen::one`] makes.
    const KINDS: usize = 19;

    /// A module of random structured code (branches whose sides start with the same
    /// instructions and joins that take them, loops with early exits), of 32-bit integers that
    /// [`Module::run`] runs.
    struct Gen {
        m: Module,
        rng: Rng,
        i8t: Ty,
        i32t: Ty,
        f_load: V,
        f_store: V,
        f_bin: V,
        f_wave: V,
        f_deriv: V,
        f_quad: V,
        h_srv: V,
        h_uav: V,
        /// Per loop being made: its exit and the early exits to it (block, value).
        loops: Vec<(usize, Vec<(usize, V)>)>,
        blocks_left: u32,
    }

    impl Gen {
        fn new(seed: u64) -> Self {
            let mut m = Module::default();
            let void = m.void();
            let i1t = m.int(1);
            let i8t = m.int(8);
            let i32t = m.int(32);
            let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let ptr_i8 = m.ptr(i8t);
            let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
            let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
            let main_ty = m.func_ty(void, vec![]);
            m.ptr(main_ty);
            m.function("main", main_ty, None, true);
            let def = |m: &mut Module, name: &str, ret: Ty, params: Vec<Ty>, attr: Attr| {
                let ty = m.func_ty(ret, params);
                m.ptr(ty);
                m.function(name, ty, Some(attr), false)
            };
            let (pure, reads, writes) = (Attr::ReadNone, Attr::ReadOnly, Attr::NoUnwind);
            let bind_args = vec![i32t, bind_ty, i32t, i1t];
            let f_bind = def(&mut m, "dx.op.createHandleFromBinding", handle_ty, bind_args, pure);
            let ann_args = vec![i32t, handle_ty, props_ty];
            let f_ann = def(&mut m, "dx.op.annotateHandle", handle_ty, ann_args, pure);
            let load_args = vec![i32t, handle_ty, i32t, i32t, i8t, i32t];
            let f_load = def(&mut m, "dx.op.rawBufferLoad.i32", res_ret, load_args, reads);
            let store_args = vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t];
            let f_store = def(&mut m, "dx.op.rawBufferStore.i32", void, store_args, writes);
            let f_bin = def(&mut m, "dx.op.binary.i32", i32t, vec![i32t, i32t, i32t], pure);
            let f_wave = def(&mut m, "dx.op.waveReadLaneFirst.i32", i32t, vec![i32t, i32t], reads);
            // A derivative's shape (opcode 83): pure, and it reads the lanes of its quad.
            let f_deriv = def(&mut m, "dx.op.unary.i32", i32t, vec![i32t, i32t], pure);
            // Opcode 122: another lane of the quad's value.
            let quad_args = vec![i32t, i32t, i32t];
            let f_quad = def(&mut m, "dx.op.quadReadLaneAt.i32", i32t, quad_args, writes);
            let entry = m.new_block();
            let (c0, c1) = (m.i32(0), m.i32(1));
            let space = m.i32(0);
            let (srv, uav) = (m.i8(0), m.i8(1));
            let bind_srv = m.aggregate(bind_ty, &[c0, c0, space, srv]);
            let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav]);
            let k11 = m.i32(11);
            let props = m.aggregate(props_ty, &[k11, c0]);
            let (op_bind, op_ann) = (m.i32(217), m.i32(216));
            let no = m.bool(false);
            let raw = m.call(entry, f_bind, vec![op_bind, bind_srv, c0, no]);
            let h_srv = m.call(entry, f_ann, vec![op_ann, raw, props]);
            let raw = m.call(entry, f_bind, vec![op_bind, bind_uav, c1, no]);
            let h_uav = m.call(entry, f_ann, vec![op_ann, raw, props]);
            Gen {
                m,
                rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
                i8t,
                i32t,
                f_load,
                f_store,
                f_bin,
                f_wave,
                f_deriv,
                f_quad,
                h_srv,
                h_uav,
                loops: Vec::new(),
                blocks_left: 60,
            }
        }

        fn block(&mut self) -> usize {
            self.blocks_left = self.blocks_left.saturating_sub(1);
            self.m.new_block()
        }

        fn pick(&mut self, scope: &[V]) -> V {
            scope[self.rng.below(scope.len())]
        }

        fn load(&mut self, b: usize, index: V, field: u32) -> V {
            let (op, undef) = (self.m.i32(139), self.m.undef(self.i32t));
            let (mask, align) = (self.m.i8(15), self.m.i32(4));
            let r = self.m.call(b, self.f_load, vec![op, self.h_srv, index, undef, mask, align]);
            self.m.extract(b, r, field)
        }

        fn store(&mut self, b: usize, index: V, v: [V; 4]) {
            let (op, undef) = (self.m.i32(140), self.m.undef(self.i32t));
            let (mask, align) = (self.m.i8(15), self.m.i32(4));
            let args = vec![op, self.h_uav, index, undef, v[0], v[1], v[2], v[3], mask, align];
            self.m.call(b, self.f_store, args);
        }

        /// A read of other lanes' `u`: a derivative (`quad` false) or another lane of the
        /// quad's.
        fn reader(&mut self, b: usize, quad: bool, u: V) -> V {
            if quad {
                let (op, lane) = (self.m.i32(122), self.m.i32(2));
                self.m.call(b, self.f_quad, vec![op, u, lane])
            } else {
                let op = self.m.i32(83);
                self.m.call(b, self.f_deriv, vec![op, u])
            }
        }

        /// One instruction of kind `kind` (below [`KINDS`]) of `a` and `c`.
        fn one(&mut self, b: usize, kind: usize, a: V, c: V) -> V {
            let r = self.rng.below(60);
            let m = &mut self.m;
            match kind {
                0 => m.bin(b, Bin::Add, a, c),
                1 => m.bin(b, Bin::Sub, a, c),
                2 => m.bin(b, Bin::Mul, a, c),
                3 => m.bin(b, Bin::And, a, c),
                4 => m.bin(b, Bin::Or, a, c),
                5 => m.bin(b, Bin::Xor, a, c),
                6 => m.bin(b, Bin::UDiv, a, c),
                7 => m.bin(b, Bin::URem, a, c),
                8 => m.bin(b, Bin::SDiv, a, c),
                9 => {
                    let k = m.i32(3);
                    m.bin(b, Bin::Shl, a, k)
                }
                10 => m.bin(b, Bin::LShr, a, c),
                11 => {
                    let k = m.i32(7);
                    m.bin(b, Bin::AShr, a, k)
                }
                12 => {
                    let p = [pred::EQ, pred::NE, pred::IULT, pred::IUGE, pred::SLT][r % 5];
                    let t = m.cmp(b, p, a, c);
                    m.select(b, t, a, c)
                }
                13 => {
                    let t = m.cast(b, Cast::Trunc, a, self.i8t);
                    let op = if r.is_multiple_of(2) { Cast::ZExt } else { Cast::SExt };
                    m.cast(b, op, t, self.i32t)
                }
                14 => {
                    let op = m.i32(39 + (r % 2) as u32);
                    m.call(b, self.f_bin, vec![op, a, c])
                }
                15 => self.load(b, a, (r % 4) as u32),
                16 => {
                    let op = m.i32(118);
                    m.call(b, self.f_wave, vec![op, a])
                }
                17 => self.reader(b, false, a),
                _ => self.reader(b, true, a),
            }
        }

        fn straight(&mut self, b: usize, scope: &mut Vec<V>, n: usize) {
            for _ in 0..n {
                let (a, c) = (self.pick(scope), self.pick(scope));
                let kind = self.rng.below(KINDS);
                let v = self.one(b, kind, a, c);
                scope.push(v);
            }
            if self.rng.below(3) == 0 {
                let v = [self.pick(scope), self.pick(scope), self.pick(scope), self.pick(scope)];
                let at = self.pick(scope);
                self.store(b, at, v);
            }
        }

        fn cond(&mut self, b: usize, scope: &[V]) -> V {
            let (a, c) = (self.pick(scope), self.pick(scope));
            let preds = [pred::EQ, pred::NE, pred::IULT, pred::IUGE, pred::SLT, pred::SGE];
            let p = preds[self.rng.below(6)];
            self.m.cmp(b, p, a, c)
        }

        /// Code from block `b` on, `depth` levels of branches and loops deep; returns the block
        /// it ends in (without its terminator).
        fn region(&mut self, mut b: usize, scope: &mut Vec<V>, depth: u32) -> usize {
            for _ in 0..1 + self.rng.below(4) {
                let what = if depth == 0 || self.blocks_left < 6 { 0 } else { self.rng.below(7) };
                match what {
                    0 | 1 => {
                        let n = 1 + self.rng.below(5);
                        self.straight(b, scope, n);
                    }
                    2 | 3 => b = self.branch(b, scope, depth, what == 2),
                    4 | 5 => b = self.repeat(b, scope, depth),
                    _ => match self.loops.last().map(|l| l.0) {
                        Some(exit) => {
                            let c = self.cond(b, scope);
                            let rest = self.block();
                            let v = self.pick(scope);
                            self.loops.last_mut().unwrap().1.push((b, v));
                            self.m.terminate(b, Term::CondBr(c, exit, rest));
                            b = rest;
                        }
                        None => self.straight(b, scope, 2),
                    },
                }
            }
            b
        }

        /// A branch, with or without its other side, both sides starting with the same few
        /// instructions (as the console compiler's copies of one path leave them), and a join
        /// that takes most pairs of those copies, and other values.
        fn branch(&mut self, b: usize, scope: &mut Vec<V>, depth: u32, both: bool) -> usize {
            let c = self.cond(b, scope);
            let t = self.block();
            let e = if both { self.block() } else { usize::MAX };
            let j = self.block();
            self.m.terminate(b, Term::CondBr(c, t, if both { e } else { j }));
            let same: Vec<(usize, V, V)> = (0..self.rng.below(4))
                .map(|_| (self.rng.below(KINDS), self.pick(scope), self.pick(scope)))
                .collect();
            let base = scope.len();
            let side = |g: &mut Gen, at: usize| {
                let mut s = scope.clone();
                for &(kind, x, y) in &same {
                    let v = g.one(at, kind, x, y);
                    s.push(v);
                }
                let end = g.region(at, &mut s, depth - 1);
                g.m.terminate(end, Term::Br(j));
                (end, s)
            };
            let (t_end, st) = side(self, t);
            let (e_end, se) = if both { side(self, e) } else { (b, scope.clone()) };
            if both {
                let mut took = Vec::new();
                let copies = st[base..base + same.len()].iter().zip(&se[base..]);
                for (&x, &y) in copies {
                    if self.rng.below(4) != 0 {
                        let p = self.m.phi(j, self.i32t);
                        self.m.set_phi(p, vec![(x, t_end), (y, e_end)]);
                        took.push(p);
                    }
                }
                // Often read, so that the join and the copies live.
                let n = took.len();
                if n > 0 && self.rng.below(2) == 0 {
                    let at = self.pick(scope);
                    self.store(j, at, [took[0], took[1 % n], took[2 % n], took[3 % n]]);
                }
                scope.extend(took);
            }
            for _ in 0..1 + self.rng.below(3) {
                let p = self.m.phi(j, self.i32t);
                let (x, y) = (self.pick(&st), self.pick(&se));
                self.m.set_phi(p, vec![(x, t_end), (y, e_end)]);
                scope.push(p);
            }
            j
        }

        /// A loop of one to three rounds, values carried round it, early exits from within.
        fn repeat(&mut self, b: usize, scope: &mut Vec<V>, depth: u32) -> usize {
            let h = self.block();
            let body = self.block();
            let exit = self.block();
            self.m.terminate(b, Term::Br(h));
            let round = self.m.phi(h, self.i32t);
            let carried: Vec<(V, V)> = (0..1 + self.rng.below(3))
                .map(|_| (self.m.phi(h, self.i32t), self.pick(scope)))
                .collect();
            let mut hs = scope.clone();
            hs.push(round);
            hs.extend(carried.iter().map(|c| c.0));
            let n = self.rng.below(3);
            self.straight(h, &mut hs, n);
            let rounds = self.m.i32(1 + self.rng.below(3) as u32);
            let go = self.m.cmp(h, pred::IULT, round, rounds);
            self.m.terminate(h, Term::CondBr(go, body, exit));
            self.loops.push((exit, Vec::new()));
            let mut bs = hs.clone();
            let latch = self.region(body, &mut bs, depth - 1);
            let (_, early) = self.loops.pop().unwrap();
            let one = self.m.i32(1);
            let next = self.m.bin(latch, Bin::Add, round, one);
            self.m.terminate(latch, Term::Br(h));
            let zero = self.m.i32(0);
            self.m.set_phi(round, vec![(zero, b), (next, latch)]);
            for &(p, init) in &carried {
                let again = self.pick(&bs);
                self.m.set_phi(p, vec![(init, b), (again, latch)]);
            }
            *scope = hs;
            if !early.is_empty() {
                let p = self.m.phi(exit, self.i32t);
                let from_h = self.pick(scope);
                let early = early.into_iter().map(|(blk, v)| (v, blk));
                let incoming = std::iter::once((from_h, h)).chain(early).collect();
                self.m.set_phi(p, incoming);
                scope.push(p);
            }
            exit
        }
    }

    fn random_module(seed: u64) -> Module {
        let mut g = Gen::new(seed);
        let mut scope = vec![g.m.i32(0), g.m.i32(1), g.m.i32(5)];
        for k in 0..4 {
            let at = g.m.i32(k * 4);
            let v = g.load(0, at, k);
            scope.push(v);
        }
        let depth = 2 + (seed % 3) as u32;
        let end = g.region(0, &mut scope, depth);
        let v = [g.pick(&scope), g.pick(&scope), g.pick(&scope), g.pick(&scope)];
        let at = g.m.i32(64);
        g.store(end, at, v);
        g.m.terminate(end, Term::Ret);
        g.m
    }

    /// What a call answers when run: the same for the same arguments.
    fn answer(name: &str, args: &[u64]) -> Vec<u64> {
        let hash = |k: u64| {
            let h = args.iter().fold(k ^ 0xcbf2_9ce4_8422_2325, |h, &x| {
                (h ^ x).wrapping_mul(0x100_0000_01b3)
            });
            h >> 7
        };
        match name {
            "dx.op.rawBufferLoad.i32" => (0..5).map(hash).collect(),
            "dx.op.binary.i32" if args[0] == 39 => vec![args[1].max(args[2])],
            "dx.op.binary.i32" => vec![args[1].min(args[2])],
            "dx.op.waveReadLaneFirst.i32" => vec![args[1]],
            _ => vec![hash(9)],
        }
    }

    /// The stores a run makes, and whether it returned.
    fn stores(m: &Module) -> (Vec<Vec<u64>>, bool) {
        let run = m.run(200_000, &mut answer);
        let s = run.calls.into_iter().filter(|(n, _)| n.starts_with("dx.op.rawBufferStore"));
        let s = s.map(|(_, a)| a).collect();
        (s, run.returned)
    }

    /// Every operand of every reached instruction is computed above it: before it in its
    /// block or in a block above (a join's value at the end of the block it comes from, a
    /// branch's condition at the end of its block), and no instruction is in two places.
    fn check_ssa(m: &Module) -> Result<(), String> {
        let tree = m.dominator_tree();
        let doms = Doms::new(&tree, m.blocks.len());
        let mut pos = vec![(NONE, 0usize); m.insts.len()];
        for &b in &tree.order {
            for (k, &i) in m.blocks[b].phis.iter().chain(&m.blocks[b].body).enumerate() {
                if pos[i as usize].0 != NONE {
                    let was = pos[i as usize].0;
                    return Err(format!("instruction {i} is in blocks {was} and {b}"));
                }
                pos[i as usize] = (b, k);
            }
        }
        let above = |d: u32, b: usize, k: usize| {
            let (db, dk) = pos[d as usize];
            db != NONE && if db == b { dk < k } else { doms.dominates(db, b) }
        };
        for &b in &tree.order {
            for (k, &i) in m.blocks[b].phis.iter().chain(&m.blocks[b].body).enumerate() {
                let mut bad = None;
                if let Op::Phi(incoming) = &m.insts[i as usize].op {
                    for &(v, from) in incoming {
                        if let V::Inst(d) = v
                            && doms.idom[from] != NONE
                            && !above(d, from, usize::MAX)
                        {
                            bad = Some(d);
                        }
                    }
                } else {
                    for_each_operand(&m.insts[i as usize].op, |v| {
                        if let V::Inst(d) = v
                            && !above(d, b, k)
                        {
                            bad = Some(d);
                        }
                    });
                }
                if let Some(d) = bad {
                    return Err(format!("instruction {i} of block {b} reads {d}, not above it"));
                }
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = m.blocks[b].term
                && !above(c, b, usize::MAX)
            {
                return Err(format!("the branch of block {b} reads {c}, not above it"));
            }
        }
        Ok(())
    }

    /// `m` optimised with `passes`, and checked.
    fn optimised(mut m: Module, passes: u32, seed: u64) -> Module {
        m.optimise(passes);
        let what = if passes & PLACE != 0 { "placed" } else { "plain" };
        check_ssa(&m).unwrap_or_else(|e| panic!("seed {seed}, {what}: {e}"));
        m.check_edges().unwrap_or_else(|e| panic!("seed {seed}, {what}: {e}"));
        m
    }

    /// What `m` is written as.
    fn written(mut m: Module) -> Vec<u8> {
        m.single_latches();
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
        bytes
    }

    #[test]
    fn placed_modules_store_the_same_values() {
        let mut changed = 0;
        for seed in 0..400u64 {
            let raw = random_module(seed);
            let (want, returned) = stores(&raw);
            assert!(returned, "seed {seed}: the random module does not return");
            let plain = optimised(random_module(seed), ALL, seed);
            let placed = optimised(random_module(seed), ALL | PLACE, seed);
            assert_eq!(stores(&plain), (want.clone(), true), "seed {seed}, plain");
            assert_eq!(stores(&placed), (want, true), "seed {seed}, placed");
            changed += usize::from(written(plain) != written(placed));
        }
        eprintln!("placement changed {changed} of 400 modules");
        // The modules are ones placement changes.
        assert!(changed >= 40, "placement changed {changed} of 400 modules");
    }

    /// The block of the reached instruction `v`.
    fn block_of(m: &Module, v: V) -> usize {
        let V::Inst(i) = v else { panic!("{v:?} is no instruction") };
        let tree = m.dominator_tree();
        m.blocks_of(&tree)[i as usize]
    }

    /// The block of each reached instruction of operation `op`.
    fn blocks_with(m: &Module, op: Bin) -> Vec<usize> {
        let tree = m.dominator_tree();
        let mut at = Vec::new();
        for &b in &tree.order {
            for &i in &m.blocks[b].body {
                if matches!(&m.insts[i as usize].op, Op::Bin(o, ..) if *o == op) {
                    at.push(b);
                }
            }
        }
        at
    }

    /// The reached instructions of operation `op`.
    fn count(m: &Module, op: Bin) -> usize {
        blocks_with(m, op).len()
    }

    /// Entry `a`, `b` (two loads) and a branch on `a < b` to two new blocks.
    fn two_ways() -> (Gen, V, V, usize, usize) {
        let mut g = Gen::new(1);
        let (c0, c4) = (g.m.i32(0), g.m.i32(4));
        let a = g.load(0, c0, 0);
        let b = g.load(0, c4, 1);
        let lt = g.m.cmp(0, pred::IULT, a, b);
        let (t, e) = (g.m.new_block(), g.m.new_block());
        g.m.terminate(0, Term::CondBr(lt, t, e));
        (g, a, b, t, e)
    }

    /// Both sides of [`two_ways`] go on to a new block, which takes, for each of `pairs` (one
    /// to four), its value from the first side or from the second, and stores them.
    fn join(g: &mut Gen, t: usize, e: usize, pairs: &[(V, V)]) {
        let j = g.m.new_block();
        g.m.terminate(t, Term::Br(j));
        g.m.terminate(e, Term::Br(j));
        let mut took = Vec::new();
        for &(x, y) in pairs {
            let p = g.m.phi(j, g.i32t);
            g.m.set_phi(p, vec![(x, t), (y, e)]);
            took.push(p);
        }
        let n = took.len();
        assert!((1..=4).contains(&n));
        let at = g.m.i32(32);
        g.store(j, at, [took[0], took[1 % n], took[2 % n], took[3 % n]]);
        g.m.terminate(j, Term::Ret);
    }

    #[test]
    fn copies_a_join_takes_are_computed_once_above() {
        let build = || {
            let (mut g, a, b, t, e) = two_ways();
            let k5 = g.m.i32(5);
            let mut sums = Vec::new();
            for side in [t, e] {
                let x = g.m.bin(side, Bin::Mul, a, b);
                sums.push(g.m.bin(side, Bin::Add, x, k5));
            }
            g.store(t, b, [a, b, a, b]);
            join(&mut g, t, e, &[(sums[0], sums[1])]);
            g.m
        };
        let want = stores(&build());
        let plain = optimised(build(), ALL, 0);
        let placed = optimised(build(), ALL | PLACE, 0);
        assert_eq!((count(&plain, Bin::Mul), count(&plain, Bin::Add)), (2, 2));
        assert_eq!((count(&placed, Bin::Mul), count(&placed, Bin::Add)), (1, 1));
        assert_eq!(stores(&plain), want);
        assert_eq!(stores(&placed), want);
    }

    #[test]
    fn copies_no_join_takes_stay_apart() {
        let build = || {
            let (mut g, a, b, t, e) = two_ways();
            let k5 = g.m.i32(5);
            for side in [t, e] {
                let x = g.m.bin(side, Bin::Mul, a, b);
                let y = g.m.bin(side, Bin::Add, x, k5);
                g.store(side, a, [y, x, y, x]);
            }
            // The join takes a value of each side that is no copy of the other's.
            let (u, w) = (g.m.bin(t, Bin::Sub, a, b), g.m.bin(e, Bin::Sub, b, a));
            join(&mut g, t, e, &[(u, w)]);
            g.m
        };
        let plain = optimised(build(), ALL, 0);
        let placed = optimised(build(), ALL | PLACE, 0);
        assert_eq!((count(&placed, Bin::Mul), count(&placed, Bin::Add)), (2, 2));
        assert_eq!(stores(&placed), stores(&plain));
        assert!(written(plain) == written(placed), "placement changed the module");
    }

    #[test]
    fn division_and_variable_shifts_stay_under_their_branch() {
        let build = || {
            let (mut g, a, b, t, e) = two_ways();
            let k3 = g.m.i32(3);
            let mut sides = Vec::new();
            for side in [t, e] {
                let q = g.m.bin(side, Bin::UDiv, a, b);
                let r = g.m.bin(side, Bin::LShr, a, b);
                let s = g.m.bin(side, Bin::Shl, a, k3);
                sides.push([q, r, s]);
            }
            let pairs: Vec<(V, V)> = (0..3).map(|k| (sides[0][k], sides[1][k])).collect();
            join(&mut g, t, e, &pairs);
            g.m
        };
        let want = stores(&build());
        let m = optimised(build(), ALL | PLACE, 0);
        assert_eq!((count(&m, Bin::UDiv), count(&m, Bin::LShr), count(&m, Bin::Shl)), (2, 2, 1));
        assert_eq!(stores(&m), want);
    }

    /// A value other lanes read (a derivative of it, `quad` false, or another lane of the
    /// quad's) under one side, and its copy under the other, which a join takes: the value
    /// stays where it was, and so its copy does.
    fn other_lanes_read(quad: bool) {
        let build = || {
            let (mut g, a, b, t, e) = two_ways();
            let u = g.m.bin(t, Bin::Mul, a, b);
            let r = g.reader(t, quad, u);
            g.store(t, b, [r, r, r, r]);
            let w = g.m.bin(e, Bin::Mul, a, b);
            join(&mut g, t, e, &[(u, w)]);
            (g.m, [u, w], [t, e])
        };
        let want = stores(&build().0);
        let (m, [u, w], [t, e]) = build();
        let m = optimised(m, ALL | PLACE, 0);
        assert_eq!(block_of(&m, u), t, "what other lanes read moved");
        assert_eq!(block_of(&m, w), e);
        assert_eq!(count(&m, Bin::Mul), 2);
        assert_eq!(stores(&m), want);
    }

    #[test]
    fn what_a_derivative_reads_stays_where_it_was() {
        other_lanes_read(false);
    }

    #[test]
    fn what_other_lanes_of_the_quad_read_stays_where_it_was() {
        other_lanes_read(true);
    }

    #[test]
    fn copies_in_a_loop_are_computed_once_in_it_and_no_higher() {
        let build = || {
            let mut g = Gen::new(2);
            let (c0, c4) = (g.m.i32(0), g.m.i32(4));
            let a = g.load(0, c0, 0);
            let b = g.load(0, c4, 1);
            let (h, body, exit) = (g.m.new_block(), g.m.new_block(), g.m.new_block());
            let (t, e, j) = (g.m.new_block(), g.m.new_block(), g.m.new_block());
            g.m.terminate(0, Term::Br(h));
            let round = g.m.phi(h, g.i32t);
            let k3 = g.m.i32(3);
            let go = g.m.cmp(h, pred::IULT, round, k3);
            g.m.terminate(h, Term::CondBr(go, body, exit));
            // A value of the round (a load: it does not go up).
            let v = g.load(body, round, 2);
            let c = g.m.cmp(body, pred::IULT, v, b);
            g.m.terminate(body, Term::CondBr(c, t, e));
            // Of values from outside the loop alone: they stay in the loop, under each side.
            // Of the round's value: once, in the loop.
            let (mut outer, mut inner) = (Vec::new(), Vec::new());
            for side in [t, e] {
                outer.push(g.m.bin(side, Bin::Mul, a, b));
                inner.push(g.m.bin(side, Bin::Xor, v, a));
                g.m.terminate(side, Term::Br(j));
            }
            let mut took = Vec::new();
            for pair in [&outer, &inner] {
                let p = g.m.phi(j, g.i32t);
                g.m.set_phi(p, vec![(pair[0], t), (pair[1], e)]);
                took.push(p);
            }
            g.store(j, round, [took[0], took[1], took[0], took[1]]);
            let one = g.m.i32(1);
            let next = g.m.bin(j, Bin::Add, round, one);
            g.m.terminate(j, Term::Br(h));
            g.m.set_phi(round, vec![(c0, 0), (next, j)]);
            g.store(exit, c0, [a, b, a, b]);
            g.m.terminate(exit, Term::Ret);
            (g.m, outer[0], t, j)
        };
        let want = stores(&build().0);
        let plain = optimised(build().0, ALL, 0);
        let (m, x, t, j) = build();
        let m = optimised(m, ALL | PLACE, 0);
        assert_eq!((count(&plain, Bin::Mul), count(&plain, Bin::Xor)), (2, 2));
        assert_eq!((count(&m, Bin::Mul), count(&m, Bin::Xor)), (2, 1));
        assert_eq!(block_of(&m, x), t);
        // Down to its reader, in the loop.
        assert_eq!(blocks_with(&m, Bin::Xor), [j]);
        assert_eq!(stores(&m), want);
    }
}
