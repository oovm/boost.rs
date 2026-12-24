//! Two-dimensional discrete craft: a bead pattern, a making-state ledger and
//! their evaluation.
//!
//! A bead board is a two-dimensional grid on which a *pattern* says what
//! should be there and a *work* says what actually is. The two are kept apart
//! on purpose: one pattern has many works, each at its own progress, and a
//! finished work can be snapshotted for display without freezing the one on
//! the desk.
//!
//! Cell states are four distinct things and none stands in for another:
//! - a cell where `valid` is false is a **hole** that does not exist;
//! - a valid cell whose `target` is `None` is a **valid empty** cell;
//! - a valid cell whose `target` is `Some(slot)` is a **target** cell;
//! - `placed` holds the **actual** colour slot, or `None` for nothing placed.
//!
//! Colour slots are identities (`SlotDef::id`), not display colours; two
//! slots with the same RGBA are still two colours, so a bead of the wrong
//! identity is counted wrong. Slot `0` and a transparent colour never mean
//! "empty" — only `None` does.
//!
//! Every mutation is a batch transaction: all edits are validated before any
//! cell is written, an expected revision that no longer matches is a
//! [`media_types::Error::stale`] conflict with no partial write, and the
//! returned [`Applied`] record undoes the whole batch back to a byte-identical
//! serialized state.

use std::collections::BTreeMap;

use media_types::Error;
use serde::{Deserialize, Serialize};

/// Colour-slot index into [`Pattern::slots`]. An index, never a colour.
pub type Slot = u16;

/// Upper bound on board cells so a malformed size cannot allocate unbounded.
pub const MAX_CELLS: usize = 1 << 20;

/// One colour slot: its stable identity and an optional display colour.
///
/// The identity decides "same colour"; the RGBA is presentation only and may
/// be changed without touching any pattern or work revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotDef {
    /// Stable identity of this colour, unique and non-empty within a pattern.
    pub id: String,
    /// Display colour; decoupled from the identity.
    #[serde(default)]
    pub rgba: Option<[u8; 4]>,
}

/// A pattern definition: a discrete two-dimensional target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pattern {
    /// Stable pattern identity; works reference it.
    pub id: String,
    /// Revision of this definition; edits to shape or targets bump it.
    pub revision: u32,
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// Row-major mask; `false` is a hole that does not exist.
    pub valid: Vec<bool>,
    /// Row-major target slot per cell; `None` on a valid cell means empty.
    pub target: Vec<Option<Slot>>,
    /// Colour slots, indexed by [`Slot`].
    pub slots: Vec<SlotDef>,
}

impl Pattern {
    /// Builds a validated pattern.
    ///
    /// # Errors
    /// Zero or oversized dimensions, length mismatches, a target on a hole,
    /// a slot index outside the table, or a blank or duplicate slot identity
    /// are [`Error::invalid_input`].
    pub fn new(
        id: impl Into<String>,
        width: u32,
        height: u32,
        valid: Vec<bool>,
        target: Vec<Option<Slot>>,
        slots: Vec<SlotDef>,
    ) -> Result<Self, Error> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(Error::invalid_input("pattern id must be non-empty"));
        }
        let pattern = Self { id, revision: 1, width, height, valid, target, slots };
        pattern.validate()?;
        Ok(pattern)
    }

    /// Number of cells on the board, holes included.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Linear cell index for board coordinates, or `None` when out of bounds.
    #[must_use]
    pub fn index_of(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height).then(|| y as usize * self.width as usize + x as usize)
    }

    /// Board coordinates of a linear cell index.
    #[must_use]
    pub fn coord_of(&self, cell: usize) -> (u32, u32) {
        ((cell % self.width as usize) as u32, (cell / self.width as usize) as u32)
    }

    /// Whether a linear cell exists and is a real peg (`valid`).
    #[must_use]
    pub fn is_valid(&self, cell: usize) -> bool {
        self.valid.get(cell).copied().unwrap_or(false)
    }

    /// Number of target cells (valid cells that call for a bead).
    #[must_use]
    pub fn target_count(&self) -> usize {
        self.target.iter().flatten().count()
    }

    /// Checks every structural invariant; shared by the constructor and by
    /// deserialization callers through [`Pattern::validate`].
    ///
    /// # Errors
    /// See [`Pattern::new`].
    pub fn validate(&self) -> Result<(), Error> {
        if self.id.trim().is_empty() {
            return Err(Error::invalid_input("pattern id must be non-empty"));
        }
        let cells = self.check_shape()?;
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.id.trim().is_empty() {
                return Err(Error::invalid_input(format!("pattern slot {index} needs a non-empty id")));
            }
            if self.slots[..index].iter().any(|earlier| earlier.id == slot.id) {
                return Err(Error::invalid_input(format!("pattern slot `{}` is declared twice", slot.id)));
            }
        }
        for (cell, target) in self.target.iter().enumerate() {
            if target.is_none() {
                continue;
            }
            if !self.valid[cell] {
                return Err(Error::invalid_input(format!("cell {cell} is a hole but carries a target colour")));
            }
            let slot = target.expect("checked above");
            if usize::from(slot) >= self.slots.len() {
                return Err(Error::invalid_input(format!("cell {cell} targets unknown slot {slot}")));
            }
        }
        debug_assert_eq!(cells, self.cell_count());
        Ok(())
    }

    fn check_shape(&self) -> Result<usize, Error> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::invalid_input("pattern dimensions must be positive"));
        }
        let cells = self.cell_count();
        if cells > MAX_CELLS {
            return Err(Error::invalid_input(format!("pattern has {cells} cells, above the {MAX_CELLS} limit")));
        }
        if self.valid.len() != cells || self.target.len() != cells {
            return Err(Error::invalid_input(format!(
                "pattern {}x{} needs {cells} cells, got {} valid and {} target entries",
                self.width,
                self.height,
                self.valid.len(),
                self.target.len()
            )));
        }
        Ok(cells)
    }

    /// Replaces a slot's display colour without changing any revision: the
    /// display is presentation, the slot identity is data.
    ///
    /// # Errors
    /// An index outside the slot table is [`Error::invalid_input`].
    pub fn set_display(&mut self, slot: Slot, rgba: Option<[u8; 4]>) -> Result<(), Error> {
        let entry = self
            .slots
            .get_mut(usize::from(slot))
            .ok_or_else(|| Error::invalid_input(format!("unknown colour slot {slot}")))?;
        entry.rgba = rgba;
        Ok(())
    }

    /// The same pattern turned `quarter_turns` clockwise; the result is a new
    /// definition revision and keeps the pattern identity.
    ///
    /// # Errors
    /// `quarter_turns` above 3 is [`Error::invalid_input`].
    pub fn rotated(&self, quarter_turns: u32) -> Result<Self, Error> {
        if quarter_turns > 3 {
            return Err(Error::invalid_input(format!("rotation {quarter_turns} quarters is more than a full turn")));
        }
        let mut next = self.clone();
        for _ in 0..quarter_turns {
            next = next.turned_clockwise();
        }
        next.revision = self.revision + 1;
        Ok(next)
    }

    fn turned_clockwise(&self) -> Self {
        let (w, h) = (self.width as usize, self.height as usize);
        let (new_w, new_h) = (h, w);
        let mut valid = vec![false; w * h];
        let mut target = vec![None; w * h];
        for y in 0..h {
            for x in 0..w {
                let from = y * w + x;
                let to = x * new_w + (h - 1 - y);
                valid[to] = self.valid[from];
                target[to] = self.target[from];
            }
        }
        Self {
            id: self.id.clone(),
            revision: self.revision,
            width: new_w as u32,
            height: new_h as u32,
            valid,
            target,
            slots: self.slots.clone(),
        }
    }

    /// The same pattern flipped left-to-right (`x`) or top-to-bottom (`y`).
    pub fn flipped(&self, x_axis: bool) -> Self {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut valid = vec![false; w * h];
        let mut target = vec![None; w * h];
        for y in 0..h {
            for x in 0..w {
                let from = y * w + x;
                let (nx, ny) = if x_axis { (w - 1 - x, y) } else { (x, h - 1 - y) };
                let to = ny * w + nx;
                valid[to] = self.valid[from];
                target[to] = self.target[from];
            }
        }
        Self {
            id: self.id.clone(),
            revision: self.revision + 1,
            width: self.width,
            height: self.height,
            valid,
            target,
            slots: self.slots.clone(),
        }
    }
}

/// A frozen copy of a work, for display where the desk copy keeps changing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSnapshot {
    /// Pattern the work referenced.
    pub pattern_id: String,
    /// Pattern revision the work referenced.
    pub pattern_revision: u32,
    /// Work revision that was frozen.
    pub work_revision: u32,
    /// Row-major placed slots at the frozen revision.
    pub placed: Vec<Option<Slot>>,
}

/// What was actually placed on a board, at its own revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    /// Stable work identity; one pattern has many works.
    pub id: String,
    /// Pattern identity this work references.
    pub pattern_id: String,
    /// Pattern revision this work was registered against.
    pub pattern_revision: u32,
    /// Work revision; bumped by every applied batch, restored by undo.
    pub revision: u32,
    /// Row-major actual slot per cell, `None` for nothing placed.
    pub placed: Vec<Option<Slot>>,
}

/// One intended change to a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum WorkEdit {
    /// Put a bead of `slot` on `cell`.
    Place {
        /// Linear cell index.
        cell: usize,
        /// Colour slot placed.
        slot: Slot,
    },
    /// Take whatever is on `cell` off.
    Clear {
        /// Linear cell index.
        cell: usize,
    },
}

/// The undo record of one applied batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    /// Work revision before the batch.
    pub revision_before: u32,
    /// Work revision after the batch.
    pub revision_after: u32,
    /// Cells the batch actually changed and what was on them before.
    pub previous: Vec<(usize, Option<Slot>)>,
}

/// Policy for following a pattern whose revision changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MigrationPolicy {
    /// Refuse when any placed bead falls on a hole or off the new board.
    Reject,
    /// Clear exactly those beads and report them.
    ClearIncompatible,
}

/// What following a new pattern revision did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Migration {
    /// Pattern revision left.
    pub from_pattern_revision: u32,
    /// Pattern revision adopted.
    pub to_pattern_revision: u32,
    /// Cells whose placed bead was cleared as incompatible.
    pub cleared: Vec<usize>,
    /// Work revision before.
    pub revision_before: u32,
    /// Work revision after.
    pub revision_after: u32,
}

/// How one cell compares against its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CellVerdict {
    /// A hole: no peg exists.
    Hole,
    /// Target and placed agree.
    Correct,
    /// Target and placed are different slots (or same RGBA, different slot).
    Wrong,
    /// Targeted but nothing placed.
    Missing,
    /// Not targeted but a bead was placed.
    Extra,
    /// Valid, not targeted, nothing placed.
    Empty,
}

/// One cell in a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellReport {
    /// Linear cell index.
    pub cell: usize,
    /// Board column.
    pub x: u32,
    /// Board row.
    pub y: u32,
    /// Target slot, if any.
    pub target: Option<Slot>,
    /// Placed slot, if any.
    pub placed: Option<Slot>,
    /// Comparison result.
    pub verdict: CellVerdict,
}

/// Evaluation of a work against its pattern. `accuracy_percent` is a float, so
/// the struct compares with `PartialEq` only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkStats {
    /// Target cells: valid cells that call for a bead.
    pub task_cells: usize,
    /// Beads actually placed on valid cells (correct + wrong + extra).
    pub placed: usize,
    /// Target cells holding the right slot identity.
    pub correct: usize,
    /// Target cells holding a different slot identity.
    pub wrong: usize,
    /// Target cells still empty.
    pub missing: usize,
    /// Beads on valid cells that have no target.
    pub extra: usize,
    /// Beads placed per slot, ascending by slot; includes wrong and extra.
    pub used: Vec<(Slot, usize)>,
    /// `correct / task_cells` as a percentage, or `None` when there is no
    /// task (zero targets): an empty pattern has no accuracy to divide.
    pub accuracy_percent: Option<f64>,
}

impl Work {
    /// A fresh, empty work bound to a pattern revision.
    ///
    /// # Errors
    /// The pattern must pass [`Pattern::validate`], the id non-empty.
    pub fn empty(id: impl Into<String>, pattern: &Pattern) -> Result<Self, Error> {
        pattern.validate()?;
        let id = id.into();
        if id.trim().is_empty() {
            return Err(Error::invalid_input("work id must be non-empty"));
        }
        Ok(Self {
            id,
            pattern_id: pattern.id.clone(),
            pattern_revision: pattern.revision,
            revision: 1,
            placed: vec![None; pattern.cell_count()],
        })
    }

    /// Checks that this work is reading the same pattern revision it was
    /// registered against and has a cell for every board cell.
    ///
    /// # Errors
    /// A different pattern identity or revision is [`Error::stale`]; a wrong
    /// cell count is [`Error::invalid_input`].
    pub fn bind(&self, pattern: &Pattern) -> Result<(), Error> {
        pattern.validate()?;
        if self.pattern_id != pattern.id {
            return Err(Error::stale(format!(
                "work `{}` belongs to pattern `{}`, not `{}`",
                self.id, self.pattern_id, pattern.id
            )));
        }
        if self.pattern_revision != pattern.revision {
            return Err(Error::stale(format!(
                "work `{}` follows pattern `{}` revision {}, which is now revision {}",
                self.id, pattern.id, self.pattern_revision, pattern.revision
            )));
        }
        if self.placed.len() != pattern.cell_count() {
            return Err(Error::invalid_input(format!(
                "work `{}` has {} cells, pattern has {}",
                self.id,
                self.placed.len(),
                pattern.cell_count()
            )));
        }
        for (cell, slot) in self.placed.iter().enumerate() {
            if !pattern.valid[cell] && slot.is_some() {
                return Err(Error::invalid_input(format!("work `{}` has a bead on hole {cell}", self.id)));
            }
            if let Some(slot) = slot {
                if usize::from(*slot) >= pattern.slots.len() {
                    return Err(Error::invalid_input(format!("work `{}` cell {cell} holds unknown slot {slot}", self.id)));
                }
            }
        }
        Ok(())
    }

    /// Applies a batch of edits atomically.
    ///
    /// Every edit is validated before any cell is written: a hole cell, a
    /// cell past the board, an unknown slot or a stale `expected_revision`
    /// (or a work bound to another pattern revision) fails with nothing
    /// written. A cell touched several times in the batch keeps the value it
    /// had before the batch in the undo record, so undo is one step.
    ///
    /// # Errors
    /// Stale revision or pattern revision: [`Error::stale`]; invalid edit:
    /// [`Error::invalid_input`].
    pub fn apply(&mut self, pattern: &Pattern, expected_revision: u32, edits: &[WorkEdit]) -> Result<Applied, Error> {
        self.bind(pattern)?;
        if expected_revision != self.revision {
            return Err(Error::stale(format!(
                "work `{}` is at revision {}, not {expected_revision}",
                self.id, self.revision
            )));
        }
        let mut staged = self.placed.clone();
        let mut previous: BTreeMap<usize, Option<Slot>> = BTreeMap::new();
        for (index, edit) in edits.iter().enumerate() {
            let cell = match *edit {
                WorkEdit::Place { cell, slot } => {
                    self.check_cell(pattern, cell, index)?;
                    if usize::from(slot) >= pattern.slots.len() {
                        return Err(Error::invalid_input(format!("edit {index}: unknown colour slot {slot}")));
                    }
                    staged[cell] = Some(slot);
                    cell
                }
                WorkEdit::Clear { cell } => {
                    self.check_cell(pattern, cell, index)?;
                    staged[cell] = None;
                    cell
                }
            };
            previous.entry(cell).or_insert(self.placed[cell]);
        }
        let revision_before = self.revision;
        self.placed = staged;
        self.revision += 1;
        Ok(Applied {
            revision_before,
            revision_after: self.revision,
            previous: previous.into_iter().collect(),
        })
    }

    fn check_cell(&self, pattern: &Pattern, cell: usize, edit: usize) -> Result<(), Error> {
        let Some(&valid) = pattern.valid.get(cell) else {
            return Err(Error::invalid_input(format!(
                "edit {edit}: cell {cell} is outside the {}x{} board",
                pattern.width, pattern.height
            )));
        };
        if !valid {
            return Err(Error::invalid_input(format!("edit {edit}: cell {cell} is a hole with no peg")));
        }
        Ok(())
    }

    /// Reverts one applied batch, restoring the exact previous cell values
    /// and revision.
    ///
    /// # Errors
    /// If the work has moved past `applied.revision_after` the batch cannot be
    /// undone directly: [`Error::stale`], nothing written.
    pub fn undo(&mut self, pattern: &Pattern, applied: &Applied) -> Result<(), Error> {
        self.bind(pattern)?;
        if self.revision != applied.revision_after {
            return Err(Error::stale(format!(
                "work `{}` is at revision {}, cannot undo a batch applied at {}",
                self.id, self.revision, applied.revision_after
            )));
        }
        for (cell, slot) in &applied.previous {
            self.placed[*cell] = *slot;
        }
        self.revision = applied.revision_before;
        Ok(())
    }

    /// Freezes the current state; later edits do not touch the snapshot.
    #[must_use]
    pub fn snapshot(&self) -> WorkSnapshot {
        WorkSnapshot {
            pattern_id: self.pattern_id.clone(),
            pattern_revision: self.pattern_revision,
            work_revision: self.revision,
            placed: self.placed.clone(),
        }
    }

    /// Follows a newer revision of the same pattern.
    ///
    /// The board may have been resized, re-targeted or had pegs removed. A
    /// placed bead that lands off the board or on a hole is a collision: with
    /// [`MigrationPolicy::Reject`] nothing changes and the conflict names how
    /// many beads collide; with [`MigrationPolicy::ClearIncompatible`] exactly
    /// those beads are removed and reported. Nothing is ever truncated
    /// silently.
    ///
    /// # Errors
    /// A different pattern identity or an unchanged revision is
    /// [`Error::invalid_input`]; a refused collision is [`Error::stale`].
    pub fn follow(&mut self, new_pattern: &Pattern, policy: MigrationPolicy) -> Result<Migration, Error> {
        new_pattern.validate()?;
        if self.pattern_id != new_pattern.id {
            return Err(Error::invalid_input(format!(
                "work `{}` follows pattern `{}`, cannot follow `{}`",
                self.id, self.pattern_id, new_pattern.id
            )));
        }
        if self.pattern_revision == new_pattern.revision {
            return Err(Error::invalid_input(format!(
                "pattern `{}` is already at revision {}",
                new_pattern.id, new_pattern.revision
            )));
        }
        let mut cleared = Vec::new();
        for (cell, slot) in self.placed.iter().enumerate() {
            if slot.is_none() {
                continue;
            }
            if !new_pattern.is_valid(cell) {
                cleared.push(cell);
            }
        }
        if !cleared.is_empty() && policy == MigrationPolicy::Reject {
            return Err(Error::stale(format!(
                "following pattern `{}` revision {} would drop {} placed bead(s) at cells {:?}",
                new_pattern.id,
                new_pattern.revision,
                cleared.len(),
                cleared
            )));
        }
        let revision_before = self.revision;
        let from_pattern_revision = self.pattern_revision;
        for cell in &cleared {
            self.placed[*cell] = None;
        }
        self.placed.resize(new_pattern.cell_count(), None);
        self.pattern_revision = new_pattern.revision;
        self.revision += 1;
        Ok(Migration {
            from_pattern_revision,
            to_pattern_revision: self.pattern_revision,
            cleared,
            revision_before,
            revision_after: self.revision,
        })
    }

    /// Evaluates every cell against the pattern.
    ///
    /// # Errors
    /// Same as [`Work::bind`].
    pub fn report(&self, pattern: &Pattern) -> Result<Vec<CellReport>, Error> {
        self.bind(pattern)?;
        let mut out = Vec::with_capacity(self.placed.len());
        for (cell, placed) in self.placed.iter().enumerate() {
            let (x, y) = pattern.coord_of(cell);
            let verdict = if !pattern.valid[cell] {
                CellVerdict::Hole
            }
            else {
                match (pattern.target[cell], *placed) {
                    (Some(want), Some(got)) if want == got => CellVerdict::Correct,
                    (Some(_), Some(_)) => CellVerdict::Wrong,
                    (Some(_), None) => CellVerdict::Missing,
                    (None, Some(_)) => CellVerdict::Extra,
                    (None, None) => CellVerdict::Empty,
                }
            };
            out.push(CellReport { cell, x, y, target: pattern.target[cell], placed: *placed, verdict });
        }
        Ok(out)
    }

    /// Counts the work against the pattern: correct, wrong, missing, extra,
    /// beads actually placed, per-slot usage and accuracy.
    ///
    /// # Errors
    /// Same as [`Work::bind`].
    pub fn evaluate(&self, pattern: &Pattern) -> Result<WorkStats, Error> {
        let cells = self.report(pattern)?;
        let mut stats = WorkStats {
            task_cells: 0,
            placed: 0,
            correct: 0,
            wrong: 0,
            missing: 0,
            extra: 0,
            used: Vec::new(),
            accuracy_percent: None,
        };
        let mut used: BTreeMap<Slot, usize> = BTreeMap::new();
        for cell in &cells {
            if let Some(slot) = cell.placed {
                stats.placed += 1;
                *used.entry(slot).or_default() += 1;
            }
            if cell.target.is_some() {
                stats.task_cells += 1;
            }
            match cell.verdict {
                CellVerdict::Correct => stats.correct += 1,
                CellVerdict::Wrong => stats.wrong += 1,
                CellVerdict::Missing => stats.missing += 1,
                CellVerdict::Extra => stats.extra += 1,
                CellVerdict::Hole | CellVerdict::Empty => {}
            }
        }
        stats.used = used.into_iter().collect();
        stats.accuracy_percent = (stats.task_cells > 0)
            .then(|| stats.correct as f64 * 100.0 / stats.task_cells as f64);
        Ok(stats)
    }
}

/// Lists the cells whose actual state differs between two readings of the
/// same board size: `a` against `b`, in ascending cell order.
#[must_use]
pub fn diff(a: &[Option<Slot>], b: &[Option<Slot>]) -> Vec<(usize, Option<Slot>, Option<Slot>)> {
    let len = a.len().max(b.len());
    let mut out = Vec::new();
    for cell in 0..len {
        let before = a.get(cell).copied().flatten();
        let after = b.get(cell).copied().flatten();
        if before != after {
            out.push((cell, before, after));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(id: &str, rgba: [u8; 4]) -> SlotDef {
        SlotDef { id: id.to_string(), rgba: Some(rgba) }
    }

    /// The acceptance fixture: a 4×4 board with one hole (cell 5), ten targets
    /// over four slots (A and D share their display RGBA but not identity).
    fn fixture() -> Pattern {
        let slots = vec![
            slot("A", [255, 0, 0, 255]),
            slot("B", [0, 255, 0, 255]),
            slot("C", [0, 0, 255, 255]),
            slot("D", [255, 0, 0, 255]),
        ];
        let mut valid = vec![true; 16];
        valid[5] = false;
        let mut target: Vec<Option<Slot>> = vec![None; 16];
        // Ten targets: 0,1,2,3,4,6,7,8,9,10.
        for (cell, want) in [(0, 0), (1, 1), (2, 0), (3, 2), (4, 1), (6, 0), (7, 3), (8, 1), (9, 2), (10, 0)] {
            target[cell] = Some(want);
        }
        Pattern::new("bead-heart", 4, 4, valid, target, slots).expect("fixture is valid")
    }

    fn work_with_fixture_progress(pattern: &Pattern) -> Work {
        let mut work = Work::empty("desk-work", pattern).expect("empty work");
        // 7 correct: 0,1,2,3,4,6,7 — then 1 wrong at 8 (target B, place C),
        // and 1 extra at 11 (valid empty cell). Cells 5 is a hole, 9 and 10
        // stay empty: 2 missing.
        let edits = [
            WorkEdit::Place { cell: 0, slot: 0 },
            WorkEdit::Place { cell: 1, slot: 1 },
            WorkEdit::Place { cell: 2, slot: 0 },
            WorkEdit::Place { cell: 3, slot: 2 },
            WorkEdit::Place { cell: 4, slot: 1 },
            WorkEdit::Place { cell: 6, slot: 0 },
            WorkEdit::Place { cell: 7, slot: 3 },
            WorkEdit::Place { cell: 8, slot: 2 },
            WorkEdit::Place { cell: 11, slot: 1 },
        ];
        work.apply(pattern, 1, &edits).expect("batch applies");
        work
    }

    #[test]
    fn fixture_reads_seventy_percent_with_nine_placed() {
        let pattern = fixture();
        let work = work_with_fixture_progress(&pattern);
        let stats = work.evaluate(&pattern).expect("evaluates");
        assert_eq!(stats.task_cells, 10);
        assert_eq!(stats.placed, 9, "实放 9 = 7 对 + 1 错 + 1 多放");
        assert_eq!(stats.correct, 7);
        assert_eq!(stats.wrong, 1);
        assert_eq!(stats.missing, 2);
        assert_eq!(stats.extra, 1);
        assert_eq!(stats.accuracy_percent, Some(70.0), "正确率 70%");
        assert_eq!(stats.used, vec![(0, 3), (1, 3), (2, 2), (3, 1)], "每种颜色的实际用量");
        assert_eq!(stats.correct + stats.wrong + stats.missing, stats.task_cells);
        assert_eq!(stats.correct + stats.wrong + stats.extra, stats.placed);
        let report = work.report(&pattern).expect("reports");
        assert_eq!(report[5].verdict, CellVerdict::Hole);
        assert_eq!(report[9].verdict, CellVerdict::Missing);
        assert_eq!(report[11].verdict, CellVerdict::Extra);
        assert_eq!(report[12].verdict, CellVerdict::Empty);
        assert_eq!((report[8].x, report[8].y), (0, 2), "坐标与线性格一一对应");
    }

    #[test]
    fn an_empty_board_has_no_task_and_never_divides_by_zero() {
        let pattern = Pattern::new("blank", 2, 2, vec![true; 4], vec![None; 4], vec![slot("A", [1, 2, 3, 255])]).unwrap();
        let work = Work::empty("w", &pattern).unwrap();
        let stats = work.evaluate(&pattern).unwrap();
        assert_eq!(stats.task_cells, 0);
        assert_eq!(stats.accuracy_percent, None, "零目标返回无任务");
        assert_eq!((stats.placed, stats.correct, stats.wrong, stats.missing, stats.extra), (0, 0, 0, 0, 0));
    }

    #[test]
    fn same_display_colour_with_another_slot_identity_is_wrong() {
        let pattern = fixture();
        let mut work = Work::empty("w", &pattern).unwrap();
        // Slot 3 (D) has the same RGBA as slot 0 (A), but cell 0 targets A.
        work.apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 3 }]).unwrap();
        let stats = work.evaluate(&pattern).unwrap();
        assert_eq!((stats.correct, stats.wrong), (0, 1), "同色异号算错");
        assert_eq!(stats.used, vec![(3, 1)], "用量记在实际放置的槽号上");
        // Changing only the display colour never changes the verdict.
        let mut shown = pattern.clone();
        shown.set_display(3, Some([0, 255, 0, 255])).unwrap();
        assert_eq!(work.evaluate(&shown).unwrap().wrong, 1);
    }

    #[test]
    fn placing_on_a_hole_or_past_the_board_writes_nothing() {
        let pattern = fixture();
        let mut work = Work::empty("w", &pattern).unwrap();
        let before = serde_json::to_string(&work).unwrap();
        let hole = work.apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 0 }, WorkEdit::Place { cell: 5, slot: 0 }]);
        assert!(hole.unwrap_err().message.contains("hole"), "在孔位放珠被拒");
        let outside = work.apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 0 }, WorkEdit::Place { cell: 16, slot: 0 }]);
        assert!(outside.unwrap_err().message.contains("outside"), "越界格被拒");
        let unknown = work.apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 9 }]);
        assert!(unknown.unwrap_err().message.contains("unknown colour slot"), "未知色槽被拒");
        assert_eq!(serde_json::to_string(&work).unwrap(), before, "整批失败不写任何一格，包括批内合法的那一条");
        assert_eq!(work.revision, 1);
    }

    #[test]
    fn a_pattern_with_a_target_on_a_hole_or_duplicate_slot_is_rejected() {
        let bad_hole = Pattern::new("p", 2, 1, vec![false, true], vec![Some(0), None], vec![slot("A", [0; 4])]);
        assert!(bad_hole.unwrap_err().message.contains("hole"));
        let bad_slot = Pattern::new("p", 1, 1, vec![true], vec![Some(2)], vec![slot("A", [0; 4])]);
        assert!(bad_slot.unwrap_err().message.contains("unknown slot"));
        let bad_dup = Pattern::new("p", 1, 1, vec![true], vec![None], vec![slot("A", [0; 4]), slot("A", [1; 4])]);
        assert!(bad_dup.unwrap_err().message.contains("declared twice"));
        let bad_size = Pattern::new("p", 2, 2, vec![true; 3], vec![None; 4], Vec::new());
        assert!(bad_size.unwrap_err().message.contains("needs 4 cells"));
    }

    #[test]
    fn rotation_keeps_the_edge_cells_and_four_turns_return_the_original() {
        // 3×2 board, hole at (2,1) — the bottom-right edge cell.
        let pattern = Pattern::new(
            "edge",
            3,
            2,
            vec![true, true, true, true, true, false],
            vec![Some(0), None, None, None, Some(1), None],
            vec![slot("A", [1; 4]), slot("B", [2; 4])],
        )
        .unwrap();
        let turned = pattern.rotated(1).unwrap();
        assert_eq!((turned.width, turned.height), (2, 3), "90° 顺时针后宽高互换");
        assert_eq!(turned.revision, pattern.revision + 1);
        // old (2,1) → new (h-1-y, x) = (0,2)
        let moved_hole = turned.index_of(0, 2).unwrap();
        assert!(!turned.valid[moved_hole], "边缘孔位随旋转到达 (0,2)");
        assert_eq!(turned.target[moved_hole], None);
        // old (0,0) → new (1,0)
        assert_eq!(turned.target[turned.index_of(1, 0).unwrap()], Some(0), "目标色跟着格走");
        assert_eq!(turned.target[turned.index_of(0, 1).unwrap()], Some(1));
        let back = turned.rotated(3).unwrap();
        assert_eq!((back.width, back.height), (pattern.width, pattern.height));
        assert_eq!(back.valid, pattern.valid);
        assert_eq!(back.target, pattern.target);
        assert!(pattern.rotated(4).unwrap_err().message.contains("full turn"));
        let flipped = pattern.flipped(true);
        assert_eq!(flipped.valid[flipped.index_of(0, 1).unwrap()], false, "左右翻转把孔位送到 (0,1)");
    }

    #[test]
    fn a_stale_revision_is_a_conflict_with_no_write() {
        let pattern = fixture();
        let mut work = work_with_fixture_progress(&pattern);
        let before = serde_json::to_string(&work).unwrap();
        let err = work.apply(&pattern, 1, &[WorkEdit::Clear { cell: 0 }]).unwrap_err();
        assert_eq!(err.code(), "stale_revision", "过期修订冲突");
        assert_eq!(serde_json::to_string(&work).unwrap(), before);
    }

    #[test]
    fn one_undo_restores_the_exact_pre_batch_bytes_across_reopen() {
        let pattern = fixture();
        let mut work = Work::empty("desk", &pattern).unwrap();
        let first = work
            .apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 0 }, WorkEdit::Place { cell: 4, slot: 1 }, WorkEdit::Place { cell: 1, slot: 1 }])
            .unwrap();
        let frozen = serde_json::to_string(&work).unwrap();

        // Reopen: deserialize both sides, then apply a batch that touches the
        // same cell twice so the undo record must keep the pre-batch value.
        let reopened_pattern: Pattern = serde_json::from_str(&serde_json::to_string(&pattern).unwrap()).unwrap();
        let mut reopened: Work = serde_json::from_str(&frozen).unwrap();
        reopened.bind(&reopened_pattern).unwrap();
        let batch = reopened
            .apply(
                &reopened_pattern,
                reopened.revision,
                &[
                    WorkEdit::Clear { cell: 0 },
                    WorkEdit::Place { cell: 0, slot: 2 },
                    WorkEdit::Place { cell: 9, slot: 2 },
                ],
            )
            .unwrap();
        reopened.undo(&reopened_pattern, &batch).unwrap();
        assert_eq!(serde_json::to_string(&reopened).unwrap(), frozen, "撤销后重开数据逐字节一致");

        // The earlier batch is still undoable back to the empty work.
        let empty = Work::empty("desk", &pattern).unwrap();
        work.undo(&pattern, &first).unwrap();
        assert_eq!(serde_json::to_string(&work).unwrap(), serde_json::to_string(&empty).unwrap());
        // A second undo of the same batch is stale.
        assert_eq!(work.undo(&pattern, &first).unwrap_err().code(), "stale_revision");
    }

    #[test]
    fn a_snapshot_does_not_move_when_the_work_keeps_going() {
        let pattern = fixture();
        let mut work = Work::empty("desk", &pattern).unwrap();
        work.apply(&pattern, 1, &[WorkEdit::Place { cell: 0, slot: 0 }]).unwrap();
        let wall = work.snapshot();
        work.apply(&pattern, 2, &[WorkEdit::Place { cell: 0, slot: 2 }, WorkEdit::Place { cell: 1, slot: 1 }]).unwrap();
        assert_eq!(wall.placed[0], Some(0), "墙上快照保持冻结");
        assert_eq!(wall.work_revision, 2);
        assert_eq!(work.placed[0], Some(2), "桌上的在制状态继续前进");
    }

    #[test]
    fn following_a_changed_pattern_refuses_or_reports_collisions() {
        let pattern = fixture();
        let mut work = work_with_fixture_progress(&pattern);
        let before = serde_json::to_string(&work).unwrap();

        // The new pattern revision turns the peg under cell 11 (the extra bead) into a hole.
        let mut valid = pattern.valid.clone();
        valid[11] = false;
        let mut next = Pattern::new(pattern.id.clone(), 4, 4, valid, pattern.target.clone(), pattern.slots.clone()).unwrap();
        next.revision = pattern.revision + 1;

        assert_eq!(work.follow(&next, MigrationPolicy::Reject).unwrap_err().code(), "stale_revision");
        assert_eq!(serde_json::to_string(&work).unwrap(), before, "拒绝迁移不改任何状态");

        let migration = work.follow(&next, MigrationPolicy::ClearIncompatible).unwrap();
        assert_eq!(migration.cleared, vec![11]);
        assert_eq!((migration.from_pattern_revision, migration.to_pattern_revision), (1, 2));
        assert_eq!(work.pattern_revision, 2);
        assert_eq!(work.placed[11], None);
        assert_eq!(work.placed[0], Some(0), "兼容的珠子保留");
        let stats = work.evaluate(&next).unwrap();
        assert_eq!((stats.wrong, stats.extra, stats.missing), (1, 0, 2));

        // Following a revision that has not moved is refused.
        assert!(work.follow(&next, MigrationPolicy::Reject).unwrap_err().message.contains("already"));
    }

    #[test]
    fn diff_lists_only_the_changed_cells() {
        let a = vec![None, Some(0), Some(1)];
        let b = vec![Some(0), Some(0), None];
        assert_eq!(diff(&a, &b), vec![(0, None, Some(0)), (2, Some(1), None)]);
    }
}